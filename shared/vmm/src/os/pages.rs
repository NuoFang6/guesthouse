// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Whole pages of memory: a block of this process alone, and the shared mapping guest RAM is reached by.

use std::io;
use std::ptr::NonNull;

/// Zeroed pages that only this process has, and that take memory as they are touched.
pub struct PrivatePages {
    ptr: NonNull<u8>,
    len: usize,
}

// SAFETY: the pages belong to this object alone. Whoever writes through its pointer keeps others out.
unsafe impl Send for PrivatePages {}
unsafe impl Sync for PrivatePages {}

impl PrivatePages {
    /// At least `len` bytes, and one page if `len` is 0.
    pub fn new(len: usize) -> io::Result<Self> {
        let len = len.max(1);
        let ptr = map_private(len)?;
        Ok(Self { ptr, len })
    }

    #[inline]
    pub fn as_ptr(&self) -> *mut u8 {
        self.ptr.as_ptr()
    }

    /// From here on a write to these pages ends the process.
    pub fn protect_read_only(&self) -> io::Result<()> {
        protect_read_only(self.ptr, self.len)
    }
}

impl Drop for PrivatePages {
    fn drop(&mut self) {
        // SAFETY: the pages came from `map_private` with this length, and nothing uses them any more.
        unsafe { unmap_private(self.ptr, self.len) };
    }
}

#[cfg(unix)]
fn map_private(len: usize) -> io::Result<NonNull<u8>> {
    // SAFETY: a new anonymous mapping at an address of the system's choice.
    let raw = unsafe {
        libc::mmap(
            core::ptr::null_mut(),
            len,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANON,
            -1,
            0,
        )
    };
    if raw == libc::MAP_FAILED {
        return Err(io::Error::last_os_error());
    }
    NonNull::new(raw.cast()).ok_or_else(|| io::Error::other("mmap returned null"))
}

#[cfg(unix)]
fn protect_read_only(ptr: NonNull<u8>, len: usize) -> io::Result<()> {
    // SAFETY: our own whole mapping.
    if unsafe { libc::mprotect(ptr.as_ptr().cast(), len, libc::PROT_READ) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(unix)]
unsafe fn unmap_private(ptr: NonNull<u8>, len: usize) {
    // SAFETY: the caller passes a whole mapping of `map_private`.
    unsafe { libc::munmap(ptr.as_ptr().cast(), len) };
}

#[cfg(windows)]
fn map_private(len: usize) -> io::Result<NonNull<u8>> {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};

    // SAFETY: new pages at an address of the system's choice.
    let raw = unsafe { VirtualAlloc(core::ptr::null(), len, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
    NonNull::new(raw.cast()).ok_or_else(io::Error::last_os_error)
}

#[cfg(windows)]
fn protect_read_only(ptr: NonNull<u8>, len: usize) -> io::Result<()> {
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, VirtualProtect};

    let mut before = 0;
    // SAFETY: our own whole allocation, and a valid place for what it was.
    if unsafe { VirtualProtect(ptr.as_ptr().cast(), len, PAGE_READONLY, &raw mut before) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(windows)]
unsafe fn unmap_private(ptr: NonNull<u8>, _len: usize) {
    use windows_sys::Win32::System::Memory::{MEM_RELEASE, VirtualFree};

    // SAFETY: the caller passes a whole allocation of `map_private`. Its length has to be 0 here.
    unsafe { VirtualFree(ptr.as_ptr().cast(), 0, MEM_RELEASE) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::os::{AsRawObject, create_guest_ram_fd, host_page_size, map_guest_ram, unmap_guest_ram};

    #[test]
    fn private_pages_are_aligned_zeroed_and_writable() {
        let len = 3 * host_page_size();
        let pages = PrivatePages::new(len).unwrap();
        assert!((pages.as_ptr() as usize).is_multiple_of(host_page_size()));
        // SAFETY: `len` bytes that nothing else uses.
        let bytes = unsafe { core::slice::from_raw_parts_mut(pages.as_ptr(), len) };
        assert!(bytes.iter().all(|&b| b == 0));
        bytes.fill(0x5a);
        pages.protect_read_only().unwrap();
        // SAFETY: still readable.
        assert_eq!(unsafe { pages.as_ptr().add(len - 1).read() }, 0x5a);
        assert!(PrivatePages::new(0).is_ok());
    }

    #[test]
    fn guest_ram_shows_the_same_bytes_in_every_mapping() {
        let size = 4 << 20;
        let ram = create_guest_ram_fd(size).unwrap();
        // SAFETY: the object is as big as the mapping, here and below.
        let one = unsafe { map_guest_ram(ram.as_raw_object(), size) }.unwrap();
        let other = unsafe { map_guest_ram(ram.as_raw_object(), size) }.unwrap();
        assert_ne!(one, other);
        assert!((one.as_ptr() as usize).is_multiple_of(host_page_size()));
        // SAFETY: both mappings have `size` bytes, and only this thread uses them.
        unsafe {
            one.as_ptr().add(size - 1).write_volatile(7);
            assert_eq!(other.as_ptr().add(size - 1).read_volatile(), 7);
            assert_eq!(other.as_ptr().read_volatile(), 0);
            unmap_guest_ram(one, size);
            unmap_guest_ram(other, size);
        }
    }
}
