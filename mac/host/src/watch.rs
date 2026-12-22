// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! One macOS notification for a thread that already owns a wait. Register before
//! checking the condition so a change between the check and the wait isn't lost.
//! The caller always rechecks and can fall back to a timed check on error.

use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;
use std::ptr;
use std::time::Duration;

pub(crate) struct Watch(OwnedFd);

impl Watch {
    pub(crate) fn exit(pid: i32) -> io::Result<Self> {
        Self::new(pid as usize, libc::EVFILT_PROC, libc::NOTE_EXIT)
    }

    pub(crate) fn changes(file: &File) -> io::Result<Self> {
        Self::new(
            file.as_raw_fd() as usize,
            libc::EVFILT_VNODE,
            libc::NOTE_WRITE | libc::NOTE_RENAME | libc::NOTE_DELETE,
        )
    }

    /// QEMU creates its control socket in this directory. The descriptor must
    /// stay open until the caller has finished waiting for the socket.
    pub(crate) fn parent(path: &Path) -> Option<(File, Self)> {
        let dir = File::open(path.parent()?).ok()?;
        let watch = Self::changes(&dir).ok()?;
        Some((dir, watch))
    }

    fn new(ident: usize, filter: i16, fflags: u32) -> io::Result<Self> {
        // SAFETY: kqueue returns an owned descriptor on success.
        let fd = unsafe { libc::kqueue() };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: fd was just created and has no other owner.
        let queue = Self(unsafe { OwnedFd::from_raw_fd(fd) });
        // SAFETY: this queue is private to the waiting thread.
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err(io::Error::last_os_error());
        }
        let add = libc::kevent {
            ident,
            filter,
            flags: libc::EV_ADD | libc::EV_CLEAR,
            fflags,
            data: 0,
            udata: ptr::null_mut(),
        };
        // SAFETY: one live change, no output list. The kernel copies the change.
        if unsafe { libc::kevent(fd, &add, 1, ptr::null_mut(), 0, ptr::null()) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(queue)
    }

    pub(crate) fn wait(&self, limit: Duration) -> io::Result<bool> {
        let timeout = libc::timespec { tv_sec: limit.as_secs() as _, tv_nsec: limit.subsec_nanos().into() };
        let mut event = std::mem::MaybeUninit::uninit();
        // SAFETY: room for one event, no changes. Only the return code is used.
        let n = unsafe { libc::kevent(self.0.as_raw_fd(), ptr::null(), 0, event.as_mut_ptr(), 1, &timeout) };
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(n > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::unix::net::UnixListener;
    use std::process::Command;

    const LIMIT: Duration = Duration::from_secs(2);

    #[test]
    fn changes_before_the_wait_are_not_lost_and_are_consumed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("control");
        let (_folder, created) = Watch::parent(&path).unwrap();
        let _socket = UnixListener::bind(path).unwrap();
        assert!(created.wait(LIMIT).unwrap());

        let mut file = tempfile::tempfile().unwrap();
        let writes = Watch::changes(&file).unwrap();
        assert!(!writes.wait(Duration::ZERO).unwrap());
        for _ in 0..2 {
            writeln!(file, "change").unwrap();
            assert!(writes.wait(LIMIT).unwrap());
            assert!(!writes.wait(Duration::ZERO).unwrap());
        }
    }

    #[test]
    fn watching_does_not_consume_the_child_status() {
        use std::process::Stdio;
        let mut child = Command::new("/bin/cat").stdin(Stdio::piped()).spawn().unwrap();
        let exit = Watch::exit(child.id() as i32).unwrap();
        assert!(!exit.wait(Duration::ZERO).unwrap());
        drop(child.stdin.take());
        let notified = exit.wait(LIMIT);
        assert!(child.wait().unwrap().success());
        assert!(notified.unwrap());
    }
}
