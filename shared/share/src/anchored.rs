// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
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
    pub(super) strict: bool,
    pub(super) quarantine: bool,
}

fn is_dots(name: &OsStr) -> bool {
    matches!(name.as_bytes(), b"." | b"..")
}

/// Count the top entry too. Reserve all siblings as we read them so pending
/// names across recursive calls also fit in a single request's budget.
pub(super) const TREE_DEPTH: usize = 64;
pub(super) const TREE_ENTRIES: usize = 8192;
struct Budget {
    remaining: usize,
    link_bytes: usize,
}

impl Budget {
    fn new() -> Self {
        Self { remaining: TREE_ENTRIES - 1, link_bytes: 4 << 20 }
    }

    fn children(&mut self, folder: impl AsFd, depth: usize) -> io::Result<Vec<OsString>> {
        let mut found = Vec::new();
        for entry in Dir::read_from(folder)? {
            let entry = entry?;
            let name = OsStr::from_bytes(entry.file_name().to_bytes());
            if !is_dots(name) {
                if depth >= TREE_DEPTH || self.remaining == 0 {
                    return Err(ErrorKind::FileTooLarge.into());
                }
                self.remaining -= 1;
                found.push(name.to_owned());
            }
        }
        Ok(found)
    }
}

fn depth(path: &Path) -> io::Result<usize> {
    let count = path.components().count();
    if count > TREE_DEPTH {
        return Err(ErrorKind::FileTooLarge.into());
    }
    Ok(count)
}

fn folder_at(parent: impl AsFd, name: &OsStr) -> io::Result<OwnedFd> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    Ok(openat(parent, name, flags, Mode::empty())?)
}

/// A link inside is only a name here, so it goes and what it points at stays.
fn remove_at(parent: &OwnedFd, name: &OsStr, level: usize, budget: &mut Budget) -> io::Result<()> {
    let found = statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?;
    if FileType::from_raw_mode(found.st_mode) != FileType::Directory {
        return Ok(unlinkat(parent, name, AtFlags::empty())?);
    }
    let folder = folder_at(parent, name)?;
    for child in budget.children(&folder, level)? {
        remove_at(&folder, &child, level + 1, budget)?;
    }
    Ok(unlinkat(parent, name, AtFlags::REMOVEDIR)?)
}

/// Only a regular file is read or written: a pipe or a device the PC put in the folder would hold the
/// connection, or be written to. `NONBLOCK` makes the open of one return at once, and its kind is
/// checked on the open handle.
pub(super) fn plain_file(file: OwnedFd, strict: bool) -> io::Result<File> {
    let stat = fstat(&file)?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile || (strict && stat.st_nlink > 1) {
        return Err(ErrorKind::PermissionDenied.into());
    }
    Ok(File::from(file))
}

/// Keeps links as links: following one could lead out of the share.
fn copy_at(
    root: &Root,
    (from, name): (&OwnedFd, &OsStr),
    (to, new_name): (&OwnedFd, &OsStr),
    recursive: bool,
    level: usize,
    budget: &mut Budget,
) -> io::Result<()> {
    let found = statat(from, name, AtFlags::SYMLINK_NOFOLLOW)?;
    match FileType::from_raw_mode(found.st_mode) {
        FileType::Symlink if root.strict => Err(ErrorKind::PermissionDenied.into()),
        FileType::Symlink => {
            let target = readlinkat(from, name, Vec::new())?;
            let _ = unlinkat(to, new_name, AtFlags::empty());
            Ok(symlinkat(target, to, new_name)?)
        }
        // Never merge or clear an existing tree for a shallow copy.
        FileType::Directory if !recursive => Ok(mkdirat(to, new_name, NEW_FOLDER)?),
        FileType::Directory => {
            if let Err(error) = mkdirat(to, new_name, NEW_FOLDER)
                && io::Error::from(error).kind() != ErrorKind::AlreadyExists
            {
                return Err(error.into());
            }
            let (source, target) = (folder_at(from, name)?, folder_at(to, new_name)?);
            for child in budget.children(&source, level)? {
                copy_at(root, (&source, &child), (&target, &child), true, level + 1, budget)?;
            }
            Ok(())
        }
        FileType::RegularFile => {
            let read = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | FILE_OPEN;
            let write = OFlags::WRONLY | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::CLOEXEC | FILE_OPEN;
            let mut source = plain_file(openat(from, name, read, Mode::empty())?, root.strict)?;
            let mut target = plain_file(openat(to, new_name, write, NEW_FILE)?, root.strict)?;
            if same_entry(&fstat(&source)?, &fstat(&target)?) {
                return Err(ErrorKind::InvalidInput.into());
            }
            root.mark(&target)?;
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
    recursive: bool,
    found: &mut Vec<(PathBuf, PathBuf)>,
    level: usize,
    budget: &mut Budget,
) -> io::Result<()> {
    match FileType::from_raw_mode(statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?.st_mode) {
        FileType::Symlink => {
            let text = readlinkat(parent, name, Vec::new())?;
            budget.link_bytes = budget
                .link_bytes
                .checked_sub(place.as_os_str().as_bytes().len() + text.as_bytes().len())
                .ok_or(ErrorKind::FileTooLarge)?;
            found.push((place.to_owned(), PathBuf::from(OsStr::from_bytes(text.as_bytes()))));
        }
        FileType::Directory if recursive => {
            let folder = folder_at(parent, name)?;
            for child in budget.children(&folder, level)? {
                links_at(&folder, &child, &place.join(&child), true, found, level + 1, budget)?;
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
    /// Set the mark on the checked descriptor before any guest data reaches the file.
    /// If this volume cannot keep the mark, refuse the write.
    fn mark(&self, file: &File) -> io::Result<()> {
        if !self.quarantine {
            return Ok(());
        }
        #[cfg(target_os = "macos")]
        {
            use rustix::fs::{XattrFlags, fsetxattr};
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
            let value = format!("0083;{:08x};Guesthouse;", now.as_secs());
            fsetxattr(file, "com.apple.quarantine", value.as_bytes(), XattrFlags::empty())?;
            Ok(())
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = file;
            Err(ErrorKind::Unsupported.into())
        }
    }

    /// The folder an entry is in, and its name there. The root has neither.
    pub(super) fn parent_of<'a>(&self, path: &'a Path) -> io::Result<(OwnedFd, &'a OsStr)> {
        let name = path.file_name().ok_or_else(|| io::Error::from(ErrorKind::InvalidInput))?;
        let parent = path.parent().unwrap_or(Path::new(""));
        Ok((self.open(parent, OFlags::RDONLY | OFlags::DIRECTORY, Mode::empty())?, name))
    }

    pub fn read(&self, path: &Path) -> io::Result<(File, Info)> {
        let file = self.open(path, OFlags::RDONLY | FILE_OPEN, Mode::empty())?;
        let file = plain_file(file, self.strict)?;
        let info = info_from_stat(fstat(&file)?);
        Ok((file, info))
    }

    /// One independent open per transaction. A dup would share the lock with other workers.
    /// This also covers separate processes from older QEMU command forwarding.
    pub fn mutation(&self) -> io::Result<File> {
        let folder = File::from(folder_at(&self.handle, OsStr::new(THIS_FOLDER))?);
        folder.lock()?;
        Ok(folder)
    }

    pub fn create(&self, path: &Path) -> io::Result<File> {
        depth(path)?;
        let flags = OFlags::WRONLY | OFlags::CREATE | FILE_OPEN;
        let file = plain_file(self.open(path, flags, NEW_FILE)?, self.strict)?;
        self.mark(&file)?;
        file.set_len(0)?;
        Ok(file)
    }

    pub fn set_times(&self, path: &Path, times: FileTimes) -> io::Result<()> {
        let file = self.open(path, OFlags::RDONLY | FILE_OPEN, Mode::empty())?;
        let stat = fstat(&file)?;
        let info = info_from_stat(stat);
        if !info.is_folder && (!info.is_file || (self.strict && stat.st_nlink > 1)) {
            return Err(ErrorKind::PermissionDenied.into());
        }
        File::from(file).set_times(times)
    }

    /// Makes an empty file, and leaves one that's there as it is.
    pub fn touch(&self, path: &Path) -> io::Result<()> {
        depth(path)?;
        let file = plain_file(
            self.open(path, OFlags::WRONLY | OFlags::CREATE | OFlags::APPEND | FILE_OPEN, NEW_FILE)?,
            self.strict,
        )?;
        self.mark(&file)
    }

    pub fn children(&self, path: &Path, limit: usize) -> io::Result<Vec<(OsString, Child)>> {
        let folder = self.open(path, OFlags::RDONLY | OFlags::DIRECTORY, Mode::empty())?;
        let mut children = Vec::new();
        for entry in Dir::read_from(&folder)? {
            let entry = entry?;
            let name = OsStr::from_bytes(entry.file_name().to_bytes());
            if is_dots(name) || name.as_bytes().contains(&b'\\') {
                continue;
            }
            // Read ordinary entries directly from this directory. Links go back through
            // the URL resolver so out-of-share links stay hidden.
            if let Ok(stat) = statat(&folder, name, AtFlags::SYMLINK_NOFOLLOW) {
                if self.strict && !visible(&stat) {
                    continue;
                }
                if children.len() == limit {
                    return Err(ErrorKind::FileTooLarge.into());
                }
                let info = if FileType::from_raw_mode(stat.st_mode) == FileType::Symlink {
                    Child::Link
                } else {
                    Child::Entry(info_from_stat(stat))
                };
                children.push((name.to_owned(), info));
            }
        }
        children.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
        Ok(children)
    }

    pub fn make_folder(&self, path: &Path) -> io::Result<()> {
        depth(path)?;
        let (parent, name) = self.parent_of(path)?;
        Ok(mkdirat(&parent, name, NEW_FOLDER)?)
    }

    pub fn remove(&self, path: &Path) -> io::Result<()> {
        let _guard = self.mutation()?;
        let (parent, name) = self.parent_of(path)?;
        let level = depth(path)?;
        // Preflight under the same lock, before removing even the first child.
        links_at(&parent, name, Path::new(""), true, &mut Vec::new(), level, &mut Budget::new())?;
        remove_at(&parent, name, level, &mut Budget::new())
    }

    pub fn transfer<'a>(&'a self, from: &'a Path, to: &'a Path) -> io::Result<Transfer<'a>> {
        let level = depth(to)?;
        let (source, name) = self.parent_of(from)?;
        let (target, new_name) = self.parent_of(to)?;
        Ok(Transfer { root: self, source, name, target, new_name, level })
    }
}

/// Keep both directories open from validation through the last filesystem operation.
pub struct Transfer<'a> {
    root: &'a Root,
    source: OwnedFd,
    name: &'a OsStr,
    target: OwnedFd,
    new_name: &'a OsStr,
    level: usize,
}

impl Transfer<'_> {
    pub fn exists(&self) -> io::Result<bool> {
        match statat(&self.target, self.new_name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(_) => Ok(true),
            Err(rustix::io::Errno::NOENT) => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    pub fn rename(&self) -> io::Result<()> {
        Ok(renameat(&self.source, self.name, &self.target, self.new_name)?)
    }

    pub fn copy(&self, recursive: bool) -> io::Result<()> {
        let found = statat(&self.source, self.name, AtFlags::SYMLINK_NOFOLLOW)?;
        if FileType::from_raw_mode(found.st_mode) == FileType::Directory
            && self.root.lies_in(&found, &self.target)?
        {
            return Err(ErrorKind::PermissionDenied.into());
        }
        copy_at(
            self.root,
            (&self.source, self.name),
            (&self.target, self.new_name),
            recursive,
            self.level,
            &mut Budget::new(),
        )
    }

    pub fn links(&self, recursive: bool) -> io::Result<Vec<(PathBuf, PathBuf)>> {
        let mut found = Vec::new();
        links_at(
            &self.source,
            self.name,
            Path::new(""),
            recursive,
            &mut found,
            self.level,
            &mut Budget::new(),
        )?;
        Ok(found)
    }
}

pub(super) fn visible(stat: &rustix::fs::Stat) -> bool {
    match FileType::from_raw_mode(stat.st_mode) {
        FileType::Directory => true,
        FileType::RegularFile => stat.st_nlink <= 1,
        _ => false,
    }
}
