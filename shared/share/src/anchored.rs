// SPDX-License-Identifier: GPL-2.0-or-later
//! Everything the share does to the file system, from a handle on its root. Each path is stayed
//! strictly inside that root so links or `..` segments cannot escape it.

#[cfg_attr(target_os = "linux", path = "anchored/linux.rs")]
#[cfg_attr(target_os = "macos", path = "anchored/macos.rs")]
mod platform;

use rustix::fs::{
    AtFlags, Dir, FileType, Mode, OFlags, fstat, mkdirat, openat, readlinkat, renameat, statat, symlinkat,
    unlinkat,
};
use std::ffi::{OsStr, OsString};
use std::fs::{File, FileTimes};
use std::io::{self, ErrorKind, copy};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

pub(super) const NEW_FILE: Mode = Mode::from_raw_mode(0o666);
pub(super) const NEW_FOLDER: Mode = Mode::from_raw_mode(0o777);
pub(super) const THIS_FOLDER: &str = ".";
pub(super) const FILE_OPEN: OFlags = OFlags::NONBLOCK.union(OFlags::NOCTTY);
/// Past this many folders up from a copy's target the root still wasn't met, which can't be right.
pub(super) const MOST_DEPTH: u32 = 4096;

/// What a listing or a reply needs to know about an entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Info {
    pub is_folder: bool,
    pub is_file: bool,
    pub size: u64,
    pub modified: i64,
    pub created: i64,
    pub version: (u64, u32, i64, u32),
}

pub enum Child {
    Entry(Info),
    Link,
}

pub struct Root {
    pub(super) handle: OwnedFd,
}

fn is_dots(name: &OsStr) -> bool {
    matches!(name.as_bytes(), b"." | b"..")
}

fn names_in(folder: impl AsFd) -> io::Result<Vec<(OsString, FileType)>> {
    let mut found = Vec::new();
    for entry in Dir::read_from(folder)? {
        let entry = entry?;
        let name = OsStr::from_bytes(entry.file_name().to_bytes()).to_owned();
        if !is_dots(&name) {
            found.push((name, entry.file_type()));
        }
    }
    Ok(found)
}

fn folder_at(parent: impl AsFd, name: &OsStr) -> io::Result<OwnedFd> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    Ok(openat(parent, name, flags, Mode::empty())?)
}

/// A link inside is only a name here, so it goes and what it points at stays.
fn remove_at(parent: &OwnedFd, name: &OsStr) -> io::Result<()> {
    let found = statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?;
    if FileType::from_raw_mode(found.st_mode) != FileType::Directory {
        return Ok(unlinkat(parent, name, AtFlags::empty())?);
    }
    let folder = folder_at(parent, name)?;
    for (child, _) in names_in(&folder)? {
        remove_at(&folder, &child)?;
    }
    Ok(unlinkat(parent, name, AtFlags::REMOVEDIR)?)
}

/// Only a regular file is read or written: a pipe or a device the PC put in the folder would hold the
/// connection, or be written to. `NONBLOCK` makes the open of one return at once, and its kind is
/// checked on the open handle.
pub(super) fn plain_file(file: OwnedFd) -> io::Result<File> {
    if FileType::from_raw_mode(fstat(&file)?.st_mode) != FileType::RegularFile {
        return Err(ErrorKind::PermissionDenied.into());
    }
    Ok(File::from(file))
}

/// Keeps links as links: following one could lead out of the share.
fn copy_at(from: &OwnedFd, name: &OsStr, to: &OwnedFd, new_name: &OsStr) -> io::Result<()> {
    let found = statat(from, name, AtFlags::SYMLINK_NOFOLLOW)?;
    match FileType::from_raw_mode(found.st_mode) {
        FileType::Symlink => {
            let target = readlinkat(from, name, Vec::new())?;
            let _ = unlinkat(to, new_name, AtFlags::empty());
            Ok(symlinkat(target, to, new_name)?)
        }
        FileType::Directory => {
            if let Err(error) = mkdirat(to, new_name, NEW_FOLDER)
                && io::Error::from(error).kind() != ErrorKind::AlreadyExists
            {
                return Err(error.into());
            }
            let (source, target) = (folder_at(from, name)?, folder_at(to, new_name)?);
            for (child, _) in names_in(&source)? {
                copy_at(&source, &child, &target, &child)?;
            }
            Ok(())
        }
        FileType::RegularFile => {
            let read = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | FILE_OPEN;
            let write = OFlags::WRONLY | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::CLOEXEC | FILE_OPEN;
            let mut source = plain_file(openat(from, name, read, Mode::empty())?)?;
            let mut target = plain_file(openat(to, new_name, write, NEW_FILE)?)?;
            if same_entry(&fstat(&source)?, &fstat(&target)?) {
                return Err(ErrorKind::InvalidInput.into());
            }
            target.set_len(0)?;
            copy(&mut source, &mut target).map(|_| ())
        }
        _ => Err(ErrorKind::PermissionDenied.into()),
    }
}

/// Every link at or under an entry: where it is from the entry, and what it says.
fn links_at(
    parent: &OwnedFd,
    name: &OsStr,
    place: &Path,
    found: &mut Vec<(PathBuf, PathBuf)>,
) -> io::Result<()> {
    match FileType::from_raw_mode(statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?.st_mode) {
        FileType::Symlink => {
            let text = readlinkat(parent, name, Vec::new())?;
            found.push((place.to_owned(), PathBuf::from(OsStr::from_bytes(text.as_bytes()))));
        }
        FileType::Directory => {
            let folder = folder_at(parent, name)?;
            for (child, _) in names_in(&folder)? {
                links_at(&folder, &child, &place.join(&child), found)?;
            }
        }
        _ => {}
    }
    Ok(())
}

pub(super) fn same_entry(one: &rustix::fs::Stat, other: &rustix::fs::Stat) -> bool {
    one.st_dev == other.st_dev && one.st_ino == other.st_ino
}

pub(super) fn info_from_stat(found: rustix::fs::Stat) -> Info {
    let kind = FileType::from_raw_mode(found.st_mode);
    #[cfg(target_os = "macos")]
    let created = found.st_birthtime;
    #[cfg(not(target_os = "macos"))]
    let created = found.st_ctime;
    Info {
        is_folder: kind == FileType::Directory,
        is_file: kind == FileType::RegularFile,
        size: found.st_size as u64,
        modified: found.st_mtime,
        created,
        // The fractional seconds are always below one billion. Stat uses
        // signed fields on macOS and unsigned fields on Linux.
        version: (found.st_ino, found.st_mtime_nsec as u32, found.st_ctime, found.st_ctime_nsec as u32),
    }
}

impl Root {
    /// The folder an entry is in, and its name there. The root has neither.
    pub(super) fn parent_of<'a>(&self, path: &'a Path) -> io::Result<(OwnedFd, &'a OsStr)> {
        let name = path.file_name().ok_or_else(|| io::Error::from(ErrorKind::InvalidInput))?;
        let parent = path.parent().unwrap_or(Path::new(""));
        Ok((self.open(parent, OFlags::RDONLY | OFlags::DIRECTORY, Mode::empty())?, name))
    }

    pub fn read(&self, path: &Path) -> io::Result<(File, Info)> {
        let file = self.open(path, OFlags::RDONLY | FILE_OPEN, Mode::empty())?;
        let info = info_from_stat(fstat(&file)?);
        if !info.is_file {
            return Err(ErrorKind::PermissionDenied.into());
        }
        Ok((File::from(file), info))
    }

    pub fn create(&self, path: &Path) -> io::Result<File> {
        let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::TRUNC | FILE_OPEN;
        plain_file(self.open(path, flags, NEW_FILE)?)
    }

    pub fn set_times(&self, path: &Path, times: FileTimes) -> io::Result<()> {
        let file = self.open(path, OFlags::RDONLY | FILE_OPEN, Mode::empty())?;
        let info = info_from_stat(fstat(&file)?);
        if !info.is_folder && !info.is_file {
            return Err(ErrorKind::PermissionDenied.into());
        }
        File::from(file).set_times(times)
    }

    /// Makes an empty file, and leaves one that's there as it is.
    pub fn touch(&self, path: &Path) -> io::Result<()> {
        plain_file(self.open(path, OFlags::WRONLY | OFlags::CREATE | OFlags::APPEND | FILE_OPEN, NEW_FILE)?)
            .map(|_| ())
    }

    pub fn children(&self, path: &Path) -> io::Result<Vec<(OsString, Child)>> {
        let folder = self.open(path, OFlags::RDONLY | OFlags::DIRECTORY, Mode::empty())?;
        let mut children = Vec::new();
        for (name, _) in names_in(&folder)? {
            if name.as_bytes().contains(&b'\\') {
                continue;
            }
            // Read ordinary entries directly from this directory. Links go back through
            // the URL resolver so out-of-share links stay hidden.
            if let Ok(stat) = statat(&folder, &name, AtFlags::SYMLINK_NOFOLLOW) {
                let info = if FileType::from_raw_mode(stat.st_mode) == FileType::Symlink {
                    Child::Link
                } else {
                    Child::Entry(info_from_stat(stat))
                };
                children.push((name, info));
            }
        }
        children.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
        Ok(children)
    }

    pub fn make_folder(&self, path: &Path) -> io::Result<()> {
        let (parent, name) = self.parent_of(path)?;
        Ok(mkdirat(&parent, name, NEW_FOLDER)?)
    }

    pub fn remove(&self, path: &Path) -> io::Result<()> {
        let (parent, name) = self.parent_of(path)?;
        remove_at(&parent, name)
    }

    pub fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        let ((source, name), (target, new_name)) = (self.parent_of(from)?, self.parent_of(to)?);
        Ok(renameat(&source, name, &target, new_name)?)
    }

    /// A folder is never copied into itself, however the target's path is written: its folders are
    /// followed up to the root, and none may be the source.
    pub fn copy(&self, from: &Path, to: &Path) -> io::Result<()> {
        let ((source, name), (target, new_name)) = (self.parent_of(from)?, self.parent_of(to)?);
        let found = statat(&source, name, AtFlags::SYMLINK_NOFOLLOW)?;
        if FileType::from_raw_mode(found.st_mode) == FileType::Directory && self.lies_in(&found, &target)? {
            return Err(ErrorKind::PermissionDenied.into());
        }
        copy_at(&source, name, &target, new_name)
    }

    /// Every link at or under `path`, not followed: where each is from `path`, and what it says.
    pub fn links(&self, path: &Path) -> io::Result<Vec<(PathBuf, PathBuf)>> {
        let (parent, name) = self.parent_of(path)?;
        let mut found = Vec::new();
        links_at(&parent, name, Path::new(""), &mut found)?;
        Ok(found)
    }
}
