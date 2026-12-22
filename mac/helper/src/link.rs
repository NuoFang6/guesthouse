// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! One message on QEMU's socket or the keeper's. Its first byte may bring a file.

#[cfg(target_os = "macos")]
use std::{
    io, mem,
    os::fd::{AsRawFd, BorrowedFd},
    os::unix::net::UnixStream,
    ptr,
};

pub const MESSAGE_BYTES: usize = 32;
pub type Message = [u8; MESSAGE_BYTES];

/// One message, with a file if it has one.
#[cfg(target_os = "macos")]
pub fn send(stream: &UnixStream, message: &Message, file: Option<BorrowedFd>) -> io::Result<()> {
    let room = unsafe { libc::CMSG_SPACE(mem::size_of::<libc::c_int>() as u32) } as usize;
    let mut control = [0u64; 8];
    let mut part = libc::iovec { iov_base: message.as_ptr().cast_mut().cast(), iov_len: MESSAGE_BYTES };
    // SAFETY: a zeroed header is one with no parts, which the lines below fill.
    let mut header: libc::msghdr = unsafe { mem::zeroed() };
    header.msg_iov = &raw mut part;
    header.msg_iovlen = 1;
    if let Some(file) = file {
        header.msg_control = control.as_mut_ptr().cast();
        header.msg_controllen = room as _;
        // SAFETY: the control buffer has room for one header and one descriptor, as CMSG_SPACE
        // says, and is aligned as a header wants.
        unsafe {
            let entry = libc::CMSG_FIRSTHDR(&raw const header);
            (*entry).cmsg_level = libc::SOL_SOCKET;
            (*entry).cmsg_type = libc::SCM_RIGHTS;
            (*entry).cmsg_len = libc::CMSG_LEN(mem::size_of::<libc::c_int>() as u32) as _;
            ptr::write_unaligned(libc::CMSG_DATA(entry).cast::<libc::c_int>(), file.as_raw_fd());
        }
    }
    loop {
        // SAFETY: the header names one part of MESSAGE_BYTES bytes and the control buffer above.
        let sent = unsafe { libc::sendmsg(stream.as_raw_fd(), &raw const header, 0) };
        if sent == MESSAGE_BYTES as isize {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if sent >= 0 {
            return Err(io::Error::other("a message to the keeper went out in part"));
        }
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}
