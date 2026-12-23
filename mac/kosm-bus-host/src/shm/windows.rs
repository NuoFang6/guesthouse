// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Shared memory and what wakes its other side, on Windows: sections and events, neither with a name, so
//! that only a process that was given a handle has them.

mod view;

use crate::fd::{AsRawFd, OwnedFd, RawFd};
use guesthouse_kosm_bus_proto::KOSM_BUS_PAGE_SIZE;
use std::io;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::{NonNull, null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
use windows_sys::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
    PAGE_READWRITE, UnmapViewOfFile,
};
use windows_sys::Win32::System::Threading::{CreateEventW, ResetEvent, SetEvent, WaitForSingleObject};

pub(crate) use view::{shm_read_bytes, shm_write_bytes};

pub(crate) fn csprng_u64() -> io::Result<u64> {
    let mut bytes = [0u8; 8];
    // SAFETY: `bytes` is writable for the length given.
    let status = unsafe {
        BCryptGenRandom(null_mut(), bytes.as_mut_ptr(), bytes.len() as u32, BCRYPT_USE_SYSTEM_PREFERRED_RNG)
    };
    if status != 0 {
        return Err(io::Error::other(format!("BCryptGenRandom failed: 0x{status:08x}")));
    }
    Ok(u64::from_ne_bytes(bytes))
}

/// Takes a handle that a call has just returned, or the error it left.
fn owned(raw: HANDLE) -> io::Result<OwnedHandle> {
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a new handle that nothing else owns.
    Ok(unsafe { OwnedHandle::from_raw_handle(raw.cast()) })
}

/// A manual-reset event: like a pipe with a byte in it, it stays ready until somebody drains it.
pub(crate) fn new_event() -> io::Result<OwnedHandle> {
    // SAFETY: no attributes and no name.
    owned(unsafe { CreateEventW(null(), 1, 0, null()) })
}

/// A part of memory other processes can map too. Its size is fixed when it is made.
pub struct ShmRegion {
    section: OwnedFd,
    base: NonNull<u8>,
    size: usize,
}

// SAFETY: `ShmRegion` owns its mapping and handle. What another thread or process writes at the same time is
// read and written through atomics, or through raw pointers whose use the rings' cursors order.
unsafe impl Send for ShmRegion {}
// SAFETY: as above.
unsafe impl Sync for ShmRegion {}

impl ShmRegion {
    pub fn create_anonymous_unlinked(_dir: &Path, _prefix: &str, size: usize) -> io::Result<Self> {
        let bytes = size as u64;
        // SAFETY: backed by the page file, with no attributes and no name.
        let raw = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                null(),
                PAGE_READWRITE,
                (bytes >> 32) as u32,
                bytes as u32,
                null(),
            )
        };
        Self::map_fd(OwnedFd::Handle(owned(raw)?), size)
    }

    /// Maps a section that has at least `size` bytes, which Windows checks.
    pub(crate) fn map_fd(section: OwnedFd, size: usize) -> io::Result<Self> {
        if size == 0 || !size.is_multiple_of(KOSM_BUS_PAGE_SIZE as usize) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "SHM size must be non-zero and 16 KiB aligned",
            ));
        }
        // SAFETY: Windows picks a free address, and refuses a handle that is no section or too small a one.
        let view = unsafe {
            MapViewOfFile(section.as_raw_fd().handle(), FILE_MAP_READ | FILE_MAP_WRITE, 0, 0, size)
        };
        let base = NonNull::new(view.Value.cast::<u8>()).ok_or_else(io::Error::last_os_error)?;
        Ok(Self { section, base, size })
    }

    #[inline]
    pub fn as_raw_fd(&self) -> RawFd {
        self.section.as_raw_fd()
    }
}

impl Drop for ShmRegion {
    fn drop(&mut self) {
        // SAFETY: the view made in `map_fd`, and nothing borrowed from it is left.
        unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.base.as_ptr().cast() }) };
    }
}

/// An event with the interface the other hosts' pipe has.
///
/// Kicks that come before the event was drained cost no call into Windows. The flag is cleared after the
/// event and before the consumer looks at the shared state again, so no wake is lost.
pub struct PipePair {
    event: OwnedFd,
    pending: AtomicBool,
}

impl PipePair {
    pub fn new() -> io::Result<Self> {
        Ok(Self::from_event(OwnedFd::Handle(new_event()?)))
    }

    /// One that another process kicks.
    pub(crate) fn from_event(event: OwnedFd) -> Self {
        Self { event, pending: AtomicBool::new(false) }
    }

    #[inline]
    pub fn read_fd(&self) -> RawFd {
        self.event.as_raw_fd()
    }

    #[inline]
    pub fn write_fd(&self) -> RawFd {
        self.event.as_raw_fd()
    }

    #[inline]
    pub fn kick(&self) {
        if !self.pending.swap(true, Ordering::SeqCst) {
            kick_doorbell_fd(self.write_fd());
        }
    }

    /// Takes the wake back before the caller looks at the shared state. `true` if there was one.
    pub fn drain(&self) -> bool {
        let got = drain_doorbell_fd(self.read_fd());
        let was_pending = self.pending.swap(false, Ordering::SeqCst);
        got || was_pending
    }
}

pub(crate) type Doorbell = PipePair;

pub(crate) fn kick_doorbell_fd(fd: RawFd) {
    // SAFETY: no memory is passed, and Windows checks the handle.
    unsafe { SetEvent(fd.handle()) };
}

pub(crate) fn drain_doorbell_fd(fd: RawFd) -> bool {
    // SAFETY: as above.
    unsafe { WaitForSingleObject(fd.handle(), 0) == WAIT_OBJECT_0 && ResetEvent(fd.handle()) != 0 }
}
