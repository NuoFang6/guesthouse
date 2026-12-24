// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What Windows says when it refuses something, in the numbers that a Linux guest knows. The guest's side for Windows
//! turns them back.

use std::io;

use guesthouse_p9::{Errno, Error};
use windows_sys::Win32::Foundation::{
    NTSTATUS, RtlNtStatusToDosError, STATUS_ACCESS_DENIED, STATUS_CANNOT_DELETE, STATUS_DELETE_PENDING,
    STATUS_DIRECTORY_NOT_EMPTY, STATUS_DISK_FULL, STATUS_FILE_IS_A_DIRECTORY, STATUS_FILE_LOCK_CONFLICT,
    STATUS_INVALID_PARAMETER, STATUS_IO_REPARSE_TAG_NOT_HANDLED, STATUS_MEDIA_WRITE_PROTECTED,
    STATUS_NAME_TOO_LONG, STATUS_NO_SUCH_FILE, STATUS_NOT_A_DIRECTORY, STATUS_NOT_SAME_DEVICE,
    STATUS_OBJECT_NAME_COLLISION, STATUS_OBJECT_NAME_INVALID, STATUS_OBJECT_NAME_NOT_FOUND,
    STATUS_OBJECT_PATH_NOT_FOUND, STATUS_REPARSE_POINT_ENCOUNTERED, STATUS_SHARING_VIOLATION,
    STATUS_STOPPED_ON_SYMLINK, STATUS_USER_MAPPED_FILE,
};

pub const EPERM: u32 = 1;
pub const EBADF: u32 = 9;
pub const ENOMEM: u32 = 12;
pub const EBUSY: u32 = 16;
pub const EXDEV: u32 = 18;
pub const EMFILE: u32 = 24;
pub const ENAMETOOLONG: u32 = 36;
pub const EOPNOTSUPP: u32 = 95;

/// Why something wasn't done, as a Linux error number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Refused(pub u32);

impl From<Error> for Refused {
    /// A message that isn't one.
    fn from(_: Error) -> Self {
        Refused(Errno::EINVAL)
    }
}

impl From<io::Error> for Refused {
    /// The standard library has these as Win32's errors, of which there are fewer.
    fn from(error: io::Error) -> Self {
        let known = [
            STATUS_ACCESS_DENIED,
            STATUS_DISK_FULL,
            STATUS_FILE_LOCK_CONFLICT,
            STATUS_INVALID_PARAMETER,
            STATUS_MEDIA_WRITE_PROTECTED,
        ];
        let is = |status: &NTSTATUS| error.raw_os_error() == Some(win32(*status) as i32);
        known.into_iter().find(is).map_or(Refused(Errno::EIO), refused)
    }
}

fn win32(status: NTSTATUS) -> u32 {
    // SAFETY: this only looks a number up.
    unsafe { RtlNtStatusToDosError(status) }
}

/// Whether Windows did what it was asked.
pub fn nt(status: NTSTATUS) -> Result<(), Refused> {
    if status >= 0 { Ok(()) } else { Err(refused(status)) }
}

fn refused(status: NTSTATUS) -> Refused {
    Refused(match status {
        STATUS_OBJECT_NAME_NOT_FOUND
        | STATUS_OBJECT_PATH_NOT_FOUND
        | STATUS_NO_SUCH_FILE
        | STATUS_DELETE_PENDING => Errno::ENOENT,
        // A link is never followed, so what is behind it is closed to the guest like anything else out there.
        STATUS_REPARSE_POINT_ENCOUNTERED
        | STATUS_STOPPED_ON_SYMLINK
        | STATUS_IO_REPARSE_TAG_NOT_HANDLED
        | STATUS_ACCESS_DENIED
        | STATUS_CANNOT_DELETE => Errno::EACCES,
        STATUS_SHARING_VIOLATION | STATUS_FILE_LOCK_CONFLICT | STATUS_USER_MAPPED_FILE => EBUSY,
        STATUS_OBJECT_NAME_COLLISION => Errno::EEXIST,
        STATUS_NOT_A_DIRECTORY => Errno::ENOTDIR,
        STATUS_FILE_IS_A_DIRECTORY => Errno::EISDIR,
        STATUS_DIRECTORY_NOT_EMPTY => Errno::ENOTEMPTY,
        STATUS_DISK_FULL => Errno::ENOSPC,
        STATUS_MEDIA_WRITE_PROTECTED => Errno::EROFS,
        STATUS_NOT_SAME_DEVICE => EXDEV,
        STATUS_NAME_TOO_LONG => ENAMETOOLONG,
        STATUS_INVALID_PARAMETER | STATUS_OBJECT_NAME_INVALID => Errno::EINVAL,
        _ => Errno::EIO,
    })
}
