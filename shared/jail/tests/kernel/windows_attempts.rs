//! What both of Windows' cases for a machine's program try, and what they read back from Windows.

use std::fs::File;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::{DNS_ERROR_RCODE_NAME_ERROR, DNS_ERROR_RECORD_DOES_NOT_EXIST};
use windows_sys::Win32::NetworkManagement::Dns::{DNS_QUERY_NO_WIRE_QUERY, DNS_TYPE_A, DnsQuery_W};
use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows_sys::Win32::Security::{
    GetTokenInformation, SID_AND_ATTRIBUTES, TOKEN_GROUPS, TOKEN_INFORMATION_CLASS, TOKEN_QUERY,
    TokenCapabilities,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::JobObjects::{JOBOBJECTINFOCLASS, QueryInformationJobObject};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetProcessMitigationPolicy, OpenProcessToken, PROCESS_MITIGATION_POLICY,
};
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

/// The flags of a mitigation policy of this process.
pub fn policy(policy: PROCESS_MITIGATION_POLICY) -> u32 {
    let mut flags = 0u32;
    // SAFETY: each policy that is asked for here is one 32-bit word of flags, which is what the buffer is.
    let read = unsafe {
        let buffer = (&raw mut flags).cast();
        GetProcessMitigationPolicy(GetCurrentProcess(), policy, buffer, size_of::<u32>())
    };
    assert_ne!(read, 0, "{}", io::Error::last_os_error());
    flags
}

/// What the job that this process was put in last says of `class`.
///
/// # Safety
/// `T` must be the structure that `class` is described with.
pub unsafe fn job<T: Default>(class: JOBOBJECTINFOCLASS) -> T {
    let mut found = T::default();
    // SAFETY: the structure is what the caller promised, and as long as said. No job means this process's.
    let read = unsafe {
        let buffer = (&raw mut found).cast();
        QueryInformationJobObject(null_mut(), class, buffer, size_of::<T>() as u32, null_mut())
    };
    assert_ne!(read, 0, "{}", io::Error::last_os_error());
    found
}

/// The capabilities of this process, but for the one that each start has for itself, which has to be there.
pub fn capabilities() -> Vec<String> {
    let all = groups(TokenCapabilities).into_iter().map(|(sid, _)| sid);
    let is_its_own = |sid: &String| sid.starts_with("S-1-15-3-1024-") && sid.ends_with("-0-0-0-0-0-0");
    let (own, others): (Vec<_>, Vec<_>) = all.partition(is_its_own);
    assert_eq!(own.len(), 1, "{own:?}");
    others
}

/// The groups or the capabilities of this process, each with what Windows does with it.
pub fn groups(class: TOKEN_INFORMATION_CLASS) -> Vec<(String, u32)> {
    let (mut token, mut found, mut size) = (null_mut(), vec![0u64; 4096], 0);
    // SAFETY: the token is a place for a handle. Windows fills the buffer, which is as long as said, with the
    // structure and as many entries as it counts, and gives texts that end in a zero. They are few, and the
    // process ends soon, so nobody frees them.
    unsafe {
        assert_ne!(OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token), 0);
        let token = OwnedHandle::from_raw_handle(token);
        let (buffer, length) = (found.as_mut_ptr().cast(), size_of_val(found.as_slice()) as u32);
        assert_ne!(GetTokenInformation(token.as_raw_handle(), class, buffer, length, &mut size), 0);
        let list: *const TOKEN_GROUPS = found.as_ptr().cast();
        let entries = (&raw const (*list).Groups).cast::<SID_AND_ATTRIBUTES>();
        (0..(*list).GroupCount as usize)
            .map(|index| {
                let (entry, mut text) = (*entries.add(index), null_mut());
                assert_ne!(ConvertSidToStringSidW(entry.Sid, &mut text), 0);
                let length = (0..).take_while(|&at| *text.add(at) != 0).count();
                (String::from_utf16_lossy(std::slice::from_raw_parts(text, length)), entry.Attributes)
            })
            .collect()
    }
}
