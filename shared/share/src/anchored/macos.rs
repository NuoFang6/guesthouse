// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! macOS root confinement by component-by-component directory-fd traversal with `O_NOFOLLOW`.

use super::{Info, MOST_DEPTH, Root, THIS_FOLDER, info_from_stat, same_entry};
use rustix::fs::{AtFlags, CWD, Mode, OFlags, fstat, openat, readlinkat, statat};
use rustix::io::{Errno, dup};
use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::io::{self, ErrorKind};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::Path;

const MOST_LINKS: u32 = 40;
const DIR_FLAGS: OFlags = OFlags::RDONLY.union(OFlags::DIRECTORY).union(OFlags::CLOEXEC);

fn push_components(target: &Path, queue: &mut VecDeque<OsString>, front: bool) -> io::Result<()> {
    let mut items = Vec::new();
    for component in target.components() {
        match component {
            std::path::Component::Normal(name) => {
                if name.as_bytes().contains(&0) {
                    return Err(ErrorKind::InvalidInput.into());
                }
                items.push(name.to_owned());
            }
            std::path::Component::ParentDir => items.push(OsString::from_vec(b"..".to_vec())),
            std::path::Component::RootDir | std::path::Component::CurDir => {}
            std::path::Component::Prefix(_) => return Err(ErrorKind::InvalidInput.into()),
        }
    }
    if front {
        for item in items.into_iter().rev() {
            queue.push_front(item);
        }
    } else {
        queue.extend(items);
    }
    Ok(())
}

impl Root {
    pub fn new(folder: &Path) -> io::Result<Self> {
        Ok(Self {
            handle: openat(CWD, folder, DIR_FLAGS | OFlags::NOFOLLOW, Mode::empty())?,
            strict: false,
            quarantine: false,
        })
    }

    /// Resolves `path` strictly within `&self.handle`. Returns the parent directory fd (at least
    /// `&self.handle`) and the final entry name inside it, or `None` when referring to the
    /// directory fd itself (such as root).
    fn resolve(&self, path: &Path) -> io::Result<(OwnedFd, Option<OsString>)> {
        let mut stack: Vec<OwnedFd> = Vec::new();
        let mut queue = VecDeque::new();
        push_components(path, &mut queue, false)?;
        let mut links: u32 = 0;

        while let Some(name) = queue.pop_front() {
            if name == ".." {
                stack.pop();
                continue;
            }
            if name.is_empty() || name == "." {
                continue;
            }
            if !queue.is_empty() {
                let opened = openat(
                    stack.last().unwrap_or(&self.handle),
                    &name,
                    DIR_FLAGS | OFlags::NOFOLLOW,
                    Mode::empty(),
                );
                match opened {
                    Ok(dir) => stack.push(dir),
                    Err(Errno::LOOP) => self.follow_link(&name, &mut stack, &mut queue, &mut links)?,
                    Err(Errno::NOTDIR)
                        if readlinkat(stack.last().unwrap_or(&self.handle), &name, Vec::new()).is_ok() =>
                    {
                        self.follow_link(&name, &mut stack, &mut queue, &mut links)?;
                    }
                    Err(error) => return Err(error.into()),
                }
                continue;
            }
            let link_check = readlinkat(stack.last().unwrap_or(&self.handle), &name, Vec::new());
            match link_check {
                Ok(_) => self.follow_link(&name, &mut stack, &mut queue, &mut links)?,
                Err(Errno::INVAL | Errno::NOENT) => {
                    return Ok((dup(stack.last().unwrap_or(&self.handle))?, Some(name)));
                }
                Err(error) => return Err(error.into()),
            }
        }
        Ok((dup(stack.last().unwrap_or(&self.handle))?, None))
    }

    fn follow_link(
        &self,
        name: &OsStr,
        stack: &mut Vec<OwnedFd>,
        queue: &mut VecDeque<OsString>,
        links: &mut u32,
    ) -> io::Result<()> {
        if self.strict {
            return Err(ErrorKind::PermissionDenied.into());
        }
        *links += 1;
        if *links > MOST_LINKS {
            return Err(io::Error::from(Errno::LOOP));
        }
        let target = readlinkat(stack.last().unwrap_or(&self.handle), name, Vec::new())?;
        let target_path = Path::new(OsStr::from_bytes(target.as_bytes()));
        if target_path.is_absolute() {
            stack.clear();
        }
        push_components(target_path, queue, true)
    }

    pub(super) fn open(&self, path: &Path, flags: OFlags, mode: Mode) -> io::Result<OwnedFd> {
        let (parent, name) = self.resolve(path)?;
        let open_flags = flags | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let fd = match name {
            Some(name) => openat(&parent, &name, open_flags, mode)?,
            None => openat(&parent, THIS_FOLDER, open_flags, mode)?,
        };
        Ok(fd)
    }

    /// What's at this path, following links strictly inside root. `None` if there's nothing.
    pub fn info(&self, path: &Path) -> Option<Info> {
        let (parent, name) = self.resolve(path).ok()?;
        let found = match name {
            Some(name) => statat(&parent, &name, AtFlags::SYMLINK_NOFOLLOW).ok()?,
            None => fstat(&parent).ok()?,
        };
        (!self.strict || super::visible(&found)).then(|| info_from_stat(found))
    }

    /// Whether `folder` is `at` or one of the folders above it, up to the root.
    pub(super) fn lies_in(&self, folder: &rustix::fs::Stat, at: &OwnedFd) -> io::Result<bool> {
        let root = fstat(&self.handle)?;
        let mut here = fstat(at)?;
        let mut handle: Option<OwnedFd> = None;
        for _ in 0..MOST_DEPTH {
            if same_entry(&here, folder) {
                return Ok(true);
            }
            if same_entry(&here, &root) {
                return Ok(false);
            }
            let up = openat(handle.as_ref().map_or(at.as_fd(), AsFd::as_fd), "..", DIR_FLAGS, Mode::empty())?;
            here = fstat(&up)?;
            handle = Some(up);
        }
        Ok(true)
    }
}
