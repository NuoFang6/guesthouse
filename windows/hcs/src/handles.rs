//! What this process has open, for another one that couldn't open it itself or is to be able to do less with
//! it, and memory that two processes share.

use std::io;
use std::os::windows::io::{AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, PAGE_READWRITE, SEC_RESERVE, SECTION_MAP_READ, SECTION_MAP_WRITE,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcess, PROCESS_DUP_HANDLE};

/// What the other process may do with what it's given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rights {
    /// All that this one may.
    Same,
    /// Look at memory that is shared, and not change it.
    Read,
    /// Look at it and change it.
    ReadAndWrite,
}

impl Rights {
    /// The rights, and how Windows is to take them.
    fn of_memory(self) -> (u32, u32) {
        match self {
            Rights::Same => (0, DUPLICATE_SAME_ACCESS),
            Rights::Read => (SECTION_MAP_READ, 0),
            Rights::ReadAndWrite => (SECTION_MAP_READ | SECTION_MAP_WRITE, 0),
        }
    }
}

/// Puts a copy of `handle` into the process with this ID, and gives its number there. It's that process's to
/// close, and goes with it.
pub fn give(handle: BorrowedHandle, process: u32, rights: Rights) -> io::Result<u64> {
    // SAFETY: a plain call.
    let opened = unsafe { OpenProcess(PROCESS_DUP_HANDLE, 0, process) };
    if opened.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a new handle that nothing else owns.
    let process = unsafe { OwnedHandle::from_raw_handle(opened) };
    let (rights, options) = rights.of_memory();
    let mut there = null_mut();
    // SAFETY: both handles are open, and `there` is a place for the number.
    let copied = unsafe {
        let (this, handle) = (GetCurrentProcess(), handle.as_raw_handle());
        DuplicateHandle(this, handle, process.as_raw_handle(), &mut there, rights, 0, options)
    };
    if copied == 0 { Err(io::Error::last_os_error()) } else { Ok(there as u64) }
}

/// Another handle of this process's own, good for `rights`.
pub fn copy(handle: BorrowedHandle, rights: Rights) -> io::Result<OwnedHandle> {
    let copy = give(handle, std::process::id(), rights)?;
    // SAFETY: a new handle of this process, which nothing else owns.
    Ok(unsafe { OwnedHandle::from_raw_handle(copy as _) })
}

/// Memory of `size` bytes to be shared, by nothing but its handle. It takes up none of this PC's until somebody
/// asks for a part of it, and gives nothing back before the last handle and view of it are gone.
pub fn shared_memory(size: usize) -> io::Result<OwnedHandle> {
    let (high, low) = ((size as u64 >> 32) as u32, size as u32);
    // SAFETY: no file, no attributes and no name.
    let made = unsafe {
        CreateFileMappingW(INVALID_HANDLE_VALUE, null(), PAGE_READWRITE | SEC_RESERVE, high, low, null())
    };
    if made.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a new handle that nothing else owns.
    Ok(unsafe { OwnedHandle::from_raw_handle(made) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::io::AsHandle;
    use windows_sys::Win32::System::Memory::{
        FILE_MAP_READ, FILE_MAP_WRITE, MEM_COMMIT, MapViewOfFile, UnmapViewOfFile, VirtualAlloc,
    };

    #[test]
    fn who_may_only_read_the_memory_sees_what_is_written_and_can_not_change_it() {
        const SIZE: usize = 1 << 30;
        let memory = shared_memory(SIZE).unwrap();
        let writer = copy(memory.as_handle(), Rights::ReadAndWrite).unwrap();
        let reader = copy(memory.as_handle(), Rights::Read).unwrap();
        drop(memory);
        let map = |handle: &OwnedHandle, how| {
            // SAFETY: a view of all of it, unmapped below.
            unsafe { MapViewOfFile(handle.as_raw_handle(), how, 0, 0, SIZE) }
        };
        assert!(map(&reader, FILE_MAP_WRITE).Value.is_null());
        let (written, read) = (map(&writer, FILE_MAP_WRITE), map(&reader, FILE_MAP_READ));
        assert!(!written.Value.is_null() && !read.Value.is_null());
        // SAFETY: the last page of each view, which is there once it's asked for, and both views are this test's.
        unsafe {
            let last = SIZE - 0x1000;
            let page = VirtualAlloc(written.Value.byte_add(last), 0x1000, MEM_COMMIT, PAGE_READWRITE);
            page.cast::<u32>().write_volatile(0x5a5a_1234);
            assert_eq!(read.Value.byte_add(last).cast::<u32>().read_volatile(), 0x5a5a_1234);
            UnmapViewOfFile(written);
            UnmapViewOfFile(read);
        }
    }

    #[test]
    fn a_process_that_is_gone_is_given_nothing() {
        let memory = shared_memory(0x1000).unwrap();
        // The numbers of processes end in two zero bits.
        assert!(give(memory.as_handle(), 3 + 4 * 0x1000_0000, Rights::Same).is_err());
    }
}
