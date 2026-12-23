// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The program at the other end of a [`PipeEnd`]: what it says and is told, and handles that are put in it.

use std::io::{self, ErrorKind, Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{DUPLICATE_CLOSE_SOURCE, DuplicateHandle, HANDLE};
use windows_sys::Win32::System::Pipes::GetNamedPipeClientProcessId;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, PROCESS_DUP_HANDLE, PROCESS_QUERY_LIMITED_INFORMATION,
};

use super::RawObject;
use super::pipe::PipeEnd;
use super::security::{own_user, user_of};

/// Doesn't block, see [`PipeEnd::read`].
impl Read for PipeEnd {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        Self::read(self, buf)
    }
}

/// Doesn't block, see [`PipeEnd::write`].
impl Write for PipeEnd {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        Self::write(self, data)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl PipeEnd {
    /// The program that opened the other end.
    pub fn client_process(&self) -> io::Result<ClientProcess> {
        let mut id = 0;
        // SAFETY: our own pipe, and a place for the number.
        if unsafe { GetNamedPipeClientProcessId(self.raw(), &raw mut id) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let process = ClientProcess::open(id)?;
        // Windows gives the number of a program that has ended to another one. While its end of the pipe is
        // open that can only be if it left that to a third, and then the user is still the same.
        if self.client_left() { Err(ErrorKind::BrokenPipe.into()) } else { Ok(process) }
    }
}

/// Another program of this user, to put handles in. The right to do that is as good as every right to it, as
/// handles can be copied out of it as well, among them the one to itself that each program has. So this gives
/// away nothing that the user's programs don't have of each other anyway, and must never be for one that is
/// trusted with more than this one.
pub struct ClientProcess(OwnedHandle);

impl ClientProcess {
    fn open(id: u32) -> io::Result<Self> {
        // SAFETY: no memory is passed.
        let raw = unsafe { OpenProcess(PROCESS_DUP_HANDLE | PROCESS_QUERY_LIMITED_INFORMATION, 0, id) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a new handle that nothing else owns.
        let process = Self(unsafe { OwnedHandle::from_raw_handle(raw.cast()) });
        if user_of(process.raw())? != own_user()? {
            return Err(io::Error::new(ErrorKind::PermissionDenied, "a program of another user"));
        }
        Ok(process)
    }

    fn raw(&self) -> HANDLE {
        self.0.as_raw_handle().cast()
    }

    /// Put a handle to `object` in it, good for no more than `access`, and return its value there. It is that
    /// program's to close.
    pub fn give(&self, object: RawObject, access: u32) -> io::Result<u64> {
        let mut there: HANDLE = null_mut();
        // SAFETY: no memory is passed but the place for the handle, and Windows checks the others.
        let ok = unsafe {
            DuplicateHandle(GetCurrentProcess(), object as HANDLE, self.raw(), &raw mut there, access, 0, 0)
        };
        if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(there as u64) }
    }

    /// Close a handle in it that [`Self::give`] put there. Only for one that the program was not told of. Else it
    /// may have closed that itself, and something of its own may have the number now.
    pub fn take_back(&self, handle: u64) {
        // SAFETY: no memory is passed, and Windows checks the handles. A program that has ended has none.
        unsafe {
            let (source, nowhere) = (handle as HANDLE, null_mut());
            DuplicateHandle(self.raw(), source, nowhere, null_mut(), 0, 0, DUPLICATE_CLOSE_SOURCE)
        };
    }
}
