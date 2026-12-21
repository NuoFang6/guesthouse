// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Timeout-capable macOS `kqueue` wrapper and event tag encoding for Kosm-Net.

use crate::shm::set_cloexec;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::time::Duration;

// ---------------------------------------------------------------------------
// kqueue Tag Encoding (high 8 bits = kind, low 56 bits = id)
// ---------------------------------------------------------------------------

const TAG_SHIFT: usize = 56;
const TAG_MASK: usize = (1usize << TAG_SHIFT) - 1;

pub(super) const TAG_STOP: usize = 1;
pub(super) const TAG_DOORBELL: usize = 2;
pub(super) const TAG_HOSTFWD_TCP: usize = 3;
pub(super) const TAG_HOSTFWD_UDP: usize = 4;
pub(super) const TAG_TCP_CONN: usize = 5;
pub(super) const TAG_UDP_NAT: usize = 6;
pub(super) const TAG_DNS_UDP: usize = 7;
pub(super) const TAG_ICMP_PING: usize = 8;

#[inline]
pub(super) const fn make_tag(kind: usize, id: usize) -> usize {
    (kind << TAG_SHIFT) | (id & TAG_MASK)
}

#[inline]
pub(super) const fn split_tag(tag: usize) -> (usize, usize) {
    (tag >> TAG_SHIFT, tag & TAG_MASK)
}

// ---------------------------------------------------------------------------
// Timeout-Capable macOS kqueue Wrapper
// ---------------------------------------------------------------------------

pub(crate) struct NetKqueue {
    fd: OwnedFd,
}

impl NetKqueue {
    pub(crate) fn new() -> io::Result<Self> {
        // SAFETY: `kqueue()` takes no arguments and returns a new fd or -1.
        let raw = unsafe { libc::kqueue() };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw` was returned by `kqueue`.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        set_cloexec(fd.as_raw_fd())?;
        Ok(Self { fd })
    }

    fn apply(&self, fd: RawFd, filter: i16, flags: u16, tag: usize) -> io::Result<()> {
        let kev = libc::kevent {
            ident: fd as libc::uintptr_t,
            filter,
            flags,
            fflags: 0,
            data: 0,
            udata: tag as *mut libc::c_void,
        };
        // SAFETY: `kev` points to 1 valid kevent; null eventlist/timeout applies synchronously.
        let rc =
            unsafe { libc::kevent(self.fd.as_raw_fd(), &kev, 1, std::ptr::null_mut(), 0, std::ptr::null()) };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(crate) fn add_read(&self, fd: RawFd, tag: usize) -> io::Result<()> {
        self.apply(fd, libc::EVFILT_READ, libc::EV_ADD | libc::EV_ENABLE, tag)
    }

    pub(crate) fn disable_read(&self, fd: RawFd, tag: usize) {
        let _ = self.apply(fd, libc::EVFILT_READ, libc::EV_DISABLE, tag);
    }

    pub(crate) fn delete_read(&self, fd: RawFd) {
        let _ = self.apply(fd, libc::EVFILT_READ, libc::EV_DELETE, 0);
    }

    pub(crate) fn add_write(&self, fd: RawFd, tag: usize) -> io::Result<()> {
        self.apply(fd, libc::EVFILT_WRITE, libc::EV_ADD | libc::EV_ENABLE, tag)
    }

    pub(crate) fn delete_write(&self, fd: RawFd) {
        let _ = self.apply(fd, libc::EVFILT_WRITE, libc::EV_DELETE, 0);
    }

    /// Waits for events up to `timeout` (`None` = sleep indefinitely with 0 idle wakeups).
    pub(crate) fn wait(&self, events: &mut [libc::kevent], timeout: Option<Duration>) -> io::Result<usize> {
        let ts = timeout.map(|d| libc::timespec {
            tv_sec: d.as_secs().min(i64::MAX as u64) as libc::time_t,
            tv_nsec: d.subsec_nanos() as libc::c_long,
        });
        let ts_ptr = ts.as_ref().map_or(std::ptr::null(), |t| t as *const libc::timespec);
        loop {
            // SAFETY: `events` is a valid mutable slice; `ts_ptr` is null or valid timespec.
            let n = unsafe {
                libc::kevent(
                    self.fd.as_raw_fd(),
                    std::ptr::null(),
                    0,
                    events.as_mut_ptr(),
                    events.len() as libc::c_int,
                    ts_ptr,
                )
            };
            if n >= 0 {
                return Ok(n as usize);
            }
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(err);
        }
    }
}
