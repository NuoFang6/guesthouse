// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What the rest of this crate passes around as a descriptor, on Windows: a socket, or the handle of an
//! event or a section. The names are those of `std::os::fd`, which the other hosts use, so that the NAT is
//! the same code on all of them.

use std::os::windows::io::{AsRawHandle, AsRawSocket, OwnedHandle, OwnedSocket};

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Networking::WinSock::SOCKET;

/// As with the other hosts' descriptors, nothing says that it is still open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RawFd {
    Socket(SOCKET),
    /// A `HANDLE` as a number, which threads may share.
    Handle(isize),
}

impl RawFd {
    /// The handle to call Windows with. A socket has none that an event's functions take.
    pub(crate) fn handle(self) -> HANDLE {
        match self {
            Self::Handle(handle) => handle as HANDLE,
            Self::Socket(_) => std::ptr::null_mut(),
        }
    }
}

#[derive(Debug)]
pub enum OwnedFd {
    Socket(OwnedSocket),
    Handle(OwnedHandle),
}

pub trait AsRawFd {
    fn as_raw_fd(&self) -> RawFd;
}

impl AsRawFd for OwnedFd {
    fn as_raw_fd(&self) -> RawFd {
        match self {
            Self::Socket(socket) => RawFd::Socket(socket.as_raw_socket() as SOCKET),
            Self::Handle(handle) => RawFd::Handle(handle.as_raw_handle() as isize),
        }
    }
}
