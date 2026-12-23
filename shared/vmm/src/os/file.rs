// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Files a guest's data is in: opened without following a link, read and written at an offset.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::Path;

use super::RawObject;

#[cfg(unix)]
pub use std::os::unix::fs::FileExt;

/// One piece of memory in a scattered read or write.
#[cfg(unix)]
pub type IoVec = libc::iovec;
#[cfg(windows)]
#[derive(Copy, Clone, Debug)]
#[repr(C)]
pub struct IoVec {
    pub iov_base: *mut core::ffi::c_void,
    pub iov_len: usize,
}

/// What an open file may be used for.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct FileAccess {
    pub read: bool,
    /// At any offset. A file opened to append only doesn't count.
    pub write: bool,
}

/// Open `path` as `options` say, but not through a link, and without waiting for the other end of a
/// FIFO. The caller still has to check that it is a regular file.
#[cfg(unix)]
pub fn open_nofollow(options: &mut OpenOptions, path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;

    options.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK).open(path)
}

/// Open `path` as `options` say, but not through a link.
///
/// Any file with a reparse point is refused, not only links. Opened like this, one that Windows keeps in
/// another form (deduplicated, or only in the cloud) would give the guest something else than its data.
#[cfg(windows)]
pub fn open_nofollow(options: &mut OpenOptions, path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;

    on_a_disk(options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(path)?)
}

/// `file`, if it is one on a disk with all its data in it.
#[cfg(windows)]
pub(super) fn on_a_disk(file: File) -> io::Result<File> {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_TYPE_DISK, GetFileType,
    };

    // SAFETY: a live handle. Devices such as `CON` and pipes are files by name only.
    if unsafe { GetFileType(raw_handle(&file)) } != FILE_TYPE_DISK {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a file on a disk"));
    }
    if file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a link, or a file Windows keeps in another form, can't be used here",
        ));
    }
    Ok(file)
}

/// Have a file that these options make be for this account alone. On Windows a new file takes its access
/// list from its folder, which nothing here looks at yet.
pub fn make_private(options: &mut OpenOptions) -> &mut OpenOptions {
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(options, 0o600);
    options
}

/// A new file at `path` that only this account may open.
#[cfg(unix)]
pub fn create_secret(path: &Path) -> io::Result<File> {
    open_nofollow(make_private(OpenOptions::new().read(true).write(true).create_new(true)), path)
}

/// The same for a file that was there already.
pub fn keep_private(file: &File) -> io::Result<()> {
    #[cfg(unix)]
    file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    #[cfg(windows)]
    let _ = file;
    Ok(())
}

#[cfg(unix)]
pub fn file_access(file: &File) -> io::Result<FileAccess> {
    use std::os::fd::AsRawFd;

    // SAFETY: F_GETFL takes only the live descriptor and command, with no pointer arguments.
    let flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    let mode = flags & libc::O_ACCMODE;
    Ok(FileAccess {
        read: mode != libc::O_WRONLY,
        write: mode != libc::O_RDONLY && flags & libc::O_APPEND == 0,
    })
}

#[cfg(windows)]
pub fn file_access(file: &File) -> io::Result<FileAccess> {
    use windows_sys::Wdk::Storage::FileSystem::{
        FILE_ACCESS_INFORMATION, FileAccessInformation, NtQueryInformationFile,
    };
    use windows_sys::Win32::Foundation::RtlNtStatusToDosError;
    use windows_sys::Win32::Storage::FileSystem::{FILE_READ_DATA, FILE_WRITE_DATA};
    use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

    // SAFETY: plain numbers, filled in by the call.
    let mut status: IO_STATUS_BLOCK = unsafe { core::mem::zeroed() };
    let mut info = FILE_ACCESS_INFORMATION { AccessFlags: 0 };
    // SAFETY: a live handle, and `info` is what this class of information is written to.
    let rc = unsafe {
        NtQueryInformationFile(
            raw_handle(file),
            &raw mut status,
            (&raw mut info).cast(),
            size_of::<FILE_ACCESS_INFORMATION>() as u32,
            FileAccessInformation,
        )
    };
    if rc < 0 {
        // SAFETY: turns one number into another.
        return Err(io::Error::from_raw_os_error(unsafe { RtlNtStatusToDosError(rc) } as i32));
    }
    Ok(FileAccess {
        read: info.AccessFlags & FILE_READ_DATA != 0,
        write: info.AccessFlags & FILE_WRITE_DATA != 0,
    })
}

#[cfg(windows)]
fn raw_handle(file: &File) -> windows_sys::Win32::Foundation::HANDLE {
    use std::os::windows::io::AsRawHandle;

    file.as_raw_handle().cast()
}

/// Reads and writes at an offset, as `std::os::unix::fs::FileExt` has them.
///
/// They also move the file's own position, which on Unix they don't. Nothing here goes by it.
#[cfg(windows)]
pub trait FileExt {
    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize>;
    fn write_at(&self, buf: &[u8], offset: u64) -> io::Result<usize>;

    fn read_exact_at(&self, mut buf: &mut [u8], mut offset: u64) -> io::Result<()> {
        while !buf.is_empty() {
            match self.read_at(buf, offset) {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(n) => {
                    buf = &mut buf[n..];
                    offset += n as u64;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn write_all_at(&self, mut buf: &[u8], mut offset: u64) -> io::Result<()> {
        while !buf.is_empty() {
            match self.write_at(buf, offset) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => {
                    buf = &buf[n..];
                    offset += n as u64;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

#[cfg(windows)]
impl FileExt for File {
    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        std::os::windows::fs::FileExt::seek_read(self, buf, offset)
    }

    fn write_at(&self, buf: &[u8], offset: u64) -> io::Result<usize> {
        std::os::windows::fs::FileExt::seek_write(self, buf, offset)
    }
}

/// Read into `iovs` from `offset` on. Like `preadv`, it may stop early, and returns 0 at the end.
///
/// # Safety
/// Every piece in `iovs` must be writable memory.
#[cfg(unix)]
pub unsafe fn read_vectored_at(raw: RawObject, offset: u64, iovs: &[IoVec]) -> io::Result<usize> {
    // SAFETY: the caller answers for the memory, and the kernel checks the descriptor.
    let n = unsafe { libc::preadv(raw, iovs.as_ptr(), iovs.len() as libc::c_int, offset as libc::off_t) };
    if n < 0 { Err(io::Error::last_os_error()) } else { Ok(n as usize) }
}

/// Write `iovs` at `offset`. Like `pwritev`, it may stop early.
///
/// # Safety
/// Every piece in `iovs` must be readable memory.
#[cfg(unix)]
pub unsafe fn write_vectored_at(raw: RawObject, offset: u64, iovs: &[IoVec]) -> io::Result<usize> {
    // SAFETY: the caller answers for the memory, and the kernel checks the descriptor.
    let n = unsafe { libc::pwritev(raw, iovs.as_ptr(), iovs.len() as libc::c_int, offset as libc::off_t) };
    if n < 0 { Err(io::Error::last_os_error()) } else { Ok(n as usize) }
}

/// The most one call moves. Windows counts in 32 bits, and a round number keeps later pieces aligned.
#[cfg(windows)]
const MAX_TRANSFER: usize = 1 << 30;

/// Read into `iovs` from `offset` on. Windows scatters only uncached reads of whole pages, so this fills
/// the first piece that isn't empty and leaves the others to the next call.
///
/// # Safety
/// Every piece in `iovs` must be writable memory.
#[cfg(windows)]
pub unsafe fn read_vectored_at(raw: RawObject, offset: u64, iovs: &[IoVec]) -> io::Result<usize> {
    use windows_sys::Win32::Foundation::ERROR_HANDLE_EOF;
    use windows_sys::Win32::Storage::FileSystem::ReadFile;

    let Some(piece) = iovs.iter().find(|v| v.iov_len != 0) else { return Ok(0) };
    let mut at = overlapped(offset);
    let mut moved = 0u32;
    // SAFETY: the caller answers for the memory. The file isn't an overlapped one, so the call is over
    // when it returns, and `at` and `moved` live that long.
    let ok = unsafe {
        ReadFile(
            raw as _,
            piece.iov_base.cast(),
            piece.iov_len.min(MAX_TRANSFER) as u32,
            &raw mut moved,
            &raw mut at,
        )
    };
    if ok == 0 {
        let err = io::Error::last_os_error();
        return if err.raw_os_error() == Some(ERROR_HANDLE_EOF as i32) { Ok(0) } else { Err(err) };
    }
    Ok(moved as usize)
}

/// Write `iovs` at `offset`: the first piece that isn't empty, and the others with the next call.
///
/// # Safety
/// Every piece in `iovs` must be readable memory.
#[cfg(windows)]
pub unsafe fn write_vectored_at(raw: RawObject, offset: u64, iovs: &[IoVec]) -> io::Result<usize> {
    use windows_sys::Win32::Storage::FileSystem::WriteFile;

    let Some(piece) = iovs.iter().find(|v| v.iov_len != 0) else { return Ok(0) };
    let mut at = overlapped(offset);
    let mut moved = 0u32;
    // SAFETY: as in `read_vectored_at`.
    let ok = unsafe {
        WriteFile(
            raw as _,
            piece.iov_base.cast_const().cast(),
            piece.iov_len.min(MAX_TRANSFER) as u32,
            &raw mut moved,
            &raw mut at,
        )
    };
    if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(moved as usize) }
}

#[cfg(windows)]
fn overlapped(offset: u64) -> windows_sys::Win32::System::IO::OVERLAPPED {
    use windows_sys::Win32::System::IO::{OVERLAPPED, OVERLAPPED_0, OVERLAPPED_0_0};

    OVERLAPPED {
        Internal: 0,
        InternalHigh: 0,
        Anonymous: OVERLAPPED_0 {
            Anonymous: OVERLAPPED_0_0 { Offset: offset as u32, OffsetHigh: (offset >> 32) as u32 },
        },
        hEvent: core::ptr::null_mut(),
    }
}

/// Makes a symbolic link for a test. Not every account on Windows may, and then it is false there.
#[cfg(test)]
pub(crate) fn test_link(target: &Path, link: &Path) -> bool {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    if let Err(e) = std::os::windows::fs::symlink_file(target, link) {
        assert_eq!(e.raw_os_error(), Some(windows_sys::Win32::Foundation::ERROR_PRIVILEGE_NOT_HELD as i32));
        eprintln!("not tested: this account may not make symbolic links");
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::os::AsRawObject;

    fn image(dir: &Path) -> (std::path::PathBuf, File) {
        let path = dir.join("disk.raw");
        std::fs::write(&path, (0..=255u8).collect::<Vec<_>>()).unwrap();
        let file = open_nofollow(File::options().read(true).write(true), &path).unwrap();
        (path, file)
    }

    #[test]
    fn a_file_says_what_it_was_opened_for() {
        let dir = tempfile::tempdir().unwrap();
        let (path, both) = image(dir.path());
        assert_eq!(file_access(&both).unwrap(), FileAccess { read: true, write: true });
        let read = File::open(&path).unwrap();
        assert_eq!(file_access(&read).unwrap(), FileAccess { read: true, write: false });
        let append = File::options().append(true).open(&path).unwrap();
        assert_eq!(file_access(&append).unwrap(), FileAccess { read: false, write: false });
    }

    #[test]
    fn scattered_transfers_go_where_they_should_and_stop_at_the_end() {
        let dir = tempfile::tempdir().unwrap();
        let (path, file) = image(dir.path());
        let (mut a, mut b) = ([0u8; 3], [0u8; 5]);
        let mut offset = 250;
        let mut pieces = vec![
            IoVec { iov_base: core::ptr::null_mut(), iov_len: 0 },
            IoVec { iov_base: a.as_mut_ptr().cast(), iov_len: a.len() },
            IoVec { iov_base: b.as_mut_ptr().cast(), iov_len: b.len() },
        ];
        let mut got = 0;
        loop {
            // SAFETY: both arrays outlive the loop, and what was filled is taken off below.
            let mut n = unsafe { read_vectored_at(file.as_raw_object(), offset, &pieces) }.unwrap();
            if n == 0 {
                break;
            }
            got += n;
            offset += n as u64;
            for piece in &mut pieces {
                let done = n.min(piece.iov_len);
                piece.iov_base = piece.iov_base.wrapping_byte_add(done);
                piece.iov_len -= done;
                n -= done;
            }
        }
        assert_eq!((got, a, b), (6, [250, 251, 252], [253, 254, 255, 0, 0]));

        let text = *b"xyz";
        let piece = [IoVec { iov_base: text.as_ptr().cast_mut().cast(), iov_len: 3 }];
        // SAFETY: `text` is readable for its length.
        assert_eq!(unsafe { write_vectored_at(file.as_raw_object(), 7, &piece) }.unwrap(), 3);
        file.write_all_at(b"!", 10).unwrap();
        let mut back = [0; 5];
        file.read_exact_at(&mut back, 6).unwrap();
        assert_eq!(&back, b"\x06xyz!");
        assert!(file.read_exact_at(&mut back, 253).is_err(), "past the end");
        assert_eq!(std::fs::metadata(path).unwrap().len(), 256);
    }

    #[test]
    fn a_link_is_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let (path, _file) = image(dir.path());
        let link = dir.path().join("link.raw");
        if test_link(&path, &link) {
            assert!(File::open(&link).is_ok());
            assert!(open_nofollow(File::options().read(true), &link).is_err());
        }
    }
}
