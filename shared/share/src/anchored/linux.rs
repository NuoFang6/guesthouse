// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Linux root confinement via `openat2` (`RESOLVE_IN_ROOT | RESOLVE_NO_MAGICLINKS`).

use super::{Info, MOST_DEPTH, Root, THIS_FOLDER, info_from_stat, same_entry};
use rustix::fs::{CWD, Mode, OFlags, ResolveFlags, fstat, openat, openat2};
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::path::Path;

const IN_ROOT: ResolveFlags = ResolveFlags::IN_ROOT.union(ResolveFlags::NO_MAGICLINKS);
/// A walk inside the root comes back with "try again" if anything on the PC was renamed while it ran.
const MOST_WALKS: u32 = 64;

fn named(path: &Path) -> &Path {
    if path.as_os_str().is_empty() { Path::new(THIS_FOLDER) } else { path }
}

fn walk<T>(mut attempt: impl FnMut() -> rustix::io::Result<T>) -> rustix::io::Result<T> {
    for _ in 1..MOST_WALKS {
        match attempt() {
            Err(rustix::io::Errno::AGAIN) => {}
            other => return other,
        }
    }
    attempt()
}

impl Root {
    pub fn new(folder: &Path) -> io::Result<Self> {
        let flags = OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC;
        Ok(Self {
            handle: openat(CWD, folder, flags | OFlags::NOFOLLOW, Mode::empty())?,
            strict: false,
            quarantine: false,
        })
    }

    pub(super) fn open(&self, path: &Path, flags: OFlags, mode: Mode) -> io::Result<OwnedFd> {
        let resolve = if self.strict { IN_ROOT | ResolveFlags::NO_SYMLINKS } else { IN_ROOT };
        Ok(walk(|| openat2(&self.handle, named(path), flags | OFlags::CLOEXEC, mode, resolve))?)
    }

    /// What's at this path, following links. `None` if there's nothing.
    pub fn info(&self, path: &Path) -> Option<Info> {
        let found = fstat(self.open(path, OFlags::PATH, Mode::empty()).ok()?).ok()?;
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
            let up = openat(
                handle.as_ref().map_or(at.as_fd(), AsFd::as_fd),
                "..",
                OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
                Mode::empty(),
            )?;
            here = fstat(&up)?;
            handle = Some(up);
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustix::io::Errno;

    #[test]
    fn a_walk_a_rename_got_in_the_way_of_goes_again() {
        let mut left = 2;
        let walked = walk(|| {
            left -= 1;
            if left >= 0 { Err(Errno::AGAIN) } else { Ok(7) }
        });
        assert_eq!(walked, Ok(7));
    }

    #[test]
    fn a_walk_gives_up_in_the_end_and_other_errors_come_straight_back() {
        let mut walks = 0;
        let walked: rustix::io::Result<()> = walk(|| {
            walks += 1;
            Err(Errno::AGAIN)
        });
        assert_eq!((walked, walks), (Err(Errno::AGAIN), MOST_WALKS));
        let mut walks = 0;
        let walked: rustix::io::Result<()> = walk(|| {
            walks += 1;
            Err(Errno::NOENT)
        });
        assert_eq!((walked, walks), (Err(Errno::NOENT), 1));
    }
}
