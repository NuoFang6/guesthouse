//! What both of Windows' cases for a machine's program try.

use std::fs::File;
use std::io;
use std::os::windows::io::AsRawHandle;
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::{DNS_ERROR_RCODE_NAME_ERROR, DNS_ERROR_RECORD_DOES_NOT_EXIST};
use windows_sys::Win32::NetworkManagement::Dns::{DNS_QUERY_NO_WIRE_QUERY, DNS_TYPE_A, DnsQuery_W};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::w;

/// From Windows' SDK.
const FSCTL_SET_REPARSE_POINT: u32 = 0x900A4;
const FSCTL_DELETE_REPARSE_POINT: u32 = 0x900AC;
/// The kind of a socket that is a file, which has nothing else in it.
const IO_REPARSE_TAG_AF_UNIX: u32 = 0x8000_0023;

/// Asks Windows' DNS service, for what it knows by itself, so that nothing goes over the network. That it
/// doesn't know is an answer too.
pub fn ask_dns() -> io::Result<()> {
    let mut found: *mut std::ffi::c_void = null_mut();
    // SAFETY: the name ends in a zero, and `found` is a place for the answer. It is small, and the process
    // ends soon, so nobody frees it.
    let error = unsafe {
        let (name, how) = (w!("guesthouse.invalid"), DNS_QUERY_NO_WIRE_QUERY);
        DnsQuery_W(name, DNS_TYPE_A, how, null_mut(), (&raw mut found).cast(), null_mut())
    };
    match error {
        0 | DNS_ERROR_RECORD_DOES_NOT_EXIST | DNS_ERROR_RCODE_NAME_ERROR => Ok(()),
        _ => Err(io::Error::from_raw_os_error(error as i32)),
    }
}

/// Makes `file` one that Windows takes for something else, and a file again.
pub fn put_a_reparse_point(file: &File) -> io::Result<()> {
    // The kind, how much comes after it, and nothing.
    let point = [IO_REPARSE_TAG_AF_UNIX, 0];
    for control in [FSCTL_SET_REPARSE_POINT, FSCTL_DELETE_REPARSE_POINT] {
        let (length, mut written) = (size_of_val(&point) as u32, 0);
        // SAFETY: the file is open, the input is as long as said, and nothing is asked for in return.
        let done = unsafe {
            let (raw, input) = (file.as_raw_handle(), point.as_ptr().cast());
            DeviceIoControl(raw, control, input, length, null_mut(), 0, &mut written, null_mut())
        };
        if done == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}
