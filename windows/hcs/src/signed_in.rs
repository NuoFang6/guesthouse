//! Who is signed in at this PC's console, for the service, which starts a program for them.

use crate::error::{Error, Result, hresult_from_win32};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::{
    ERROR_CTX_WINSTATION_NOT_FOUND, ERROR_FILE_NOT_FOUND, ERROR_NO_TOKEN, GetLastError, HANDLE, LocalFree,
    WIN32_ERROR,
};
use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows_sys::Win32::Security::{
    GetTokenInformation, TOKEN_ACCESS_MASK, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_QUERY,
    TOKEN_STATISTICS, TOKEN_USER, TokenStatistics, TokenUser,
};
use windows_sys::Win32::System::RemoteDesktop::{WTSGetActiveConsoleSessionId, WTSQueryUserToken};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// The account that Windows' services run as.
const SYSTEM: &str = "S-1-5-18";
/// What it takes to start a program with a token.
const RIGHTS: TOKEN_ACCESS_MASK = TOKEN_QUERY | TOKEN_DUPLICATE | TOKEN_ASSIGN_PRIMARY;
/// What Windows says for the console's session while there is none.
const NO_SESSION: u32 = u32::MAX;

/// Somebody who is signed in.
#[derive(Debug)]
pub struct SignedIn {
    /// The account's SID.
    pub user: String,
    /// The number of this one time that they signed in, which no other time has until this PC restarts.
    pub logon: u64,
    /// A primary token of theirs, with no more rights than their own programs have.
    pub token: OwnedHandle,
}

/// Whoever is signed in at the console now, if anybody is. Windows says it to the system alone.
pub fn at_the_console() -> Result<Option<SignedIn>> {
    // SAFETY: a plain question.
    let session = unsafe { WTSGetActiveConsoleSessionId() };
    if session == NO_SESSION {
        return Ok(None);
    }
    let mut token: HANDLE = null_mut();
    // SAFETY: the token comes back in a place for it.
    if unsafe { WTSQueryUserToken(session, &mut token) } == 0 {
        // SAFETY: only reads this thread's error value.
        let error = unsafe { GetLastError() };
        return if is_nobody(error) {
            Ok(None)
        } else {
            Err(Error::new("Asking who is signed in", hresult_from_win32(error), None))
        };
    }
    // SAFETY: a new handle that nothing else owns.
    of(unsafe { OwnedHandle::from_raw_handle(token) }).map(Some)
}

/// Whether that is Windows' way to say that nobody is signed in there, or that the session has just gone.
fn is_nobody(error: WIN32_ERROR) -> bool {
    [ERROR_NO_TOKEN, ERROR_FILE_NOT_FOUND, ERROR_CTX_WINSTATION_NOT_FOUND].contains(&error)
}

/// Whether this process runs as the system, as the installed service does.
pub fn is_the_system() -> Result<bool> {
    Ok(user_of(&own_token()?)? == SYSTEM)
}

/// Whoever runs this process, for a program that is started for them in the way that a service does it.
pub fn of_this_process() -> Result<SignedIn> {
    of(own_token()?)
}

fn own_token() -> Result<OwnedHandle> {
    let mut token: HANDLE = null_mut();
    // SAFETY: the pseudo-handle for this process needs no closing, and `token` is a place for the handle.
    if unsafe { OpenProcessToken(GetCurrentProcess(), RIGHTS, &mut token) } == 0 {
        return Err(Error::last("Opening this process's token"));
    }
    // SAFETY: a new handle that nothing else owns.
    Ok(unsafe { OwnedHandle::from_raw_handle(token) })
}

fn of(token: OwnedHandle) -> Result<SignedIn> {
    let mut found = TOKEN_STATISTICS::default();
    let (size, mut written) = (size_of_val(&found) as u32, 0);
    // SAFETY: the buffer is the structure that is asked for, as long as said.
    let asked = unsafe {
        let buffer = (&raw mut found).cast();
        GetTokenInformation(token.as_raw_handle(), TokenStatistics, buffer, size, &mut written)
    };
    if asked == 0 {
        return Err(Error::last("Reading who is signed in"));
    }
    let id = found.AuthenticationId;
    let logon = u64::from(id.HighPart as u32) << 32 | u64::from(id.LowPart);
    Ok(SignedIn { user: user_of(&token)?, logon, token })
}

fn user_of(token: &OwnedHandle) -> Result<String> {
    // A TOKEN_USER and the longest SID there is, and aligned for the first.
    let mut buffer = [0u64; 16];
    let mut written = 0;
    let mut text = null_mut();
    // SAFETY: the buffer is as long as said. What Windows writes starts with a TOKEN_USER, whose SID is in the buffer
    // too, and `text` is a place for the string, which is looked at only if there is one.
    let asked = unsafe {
        let (start, size) = (buffer.as_mut_ptr(), size_of_val(&buffer) as u32);
        GetTokenInformation(token.as_raw_handle(), TokenUser, start.cast(), size, &mut written) != 0
            && ConvertSidToStringSidW((*start.cast::<TOKEN_USER>()).User.Sid, &mut text) != 0
    };
    if !asked {
        return Err(Error::last("Reading a token's user"));
    }
    // SAFETY: Windows gave a string that ends in a zero, for the caller to free with LocalFree.
    unsafe {
        let length = (0..).take_while(|&at| *text.add(at) != 0).count();
        let copy = String::from_utf16_lossy(std::slice::from_raw_parts(text, length));
        LocalFree(text.cast());
        Ok(copy)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Foundation::ERROR_PRIVILEGE_NOT_HELD;

    /// A test isn't the system, so Windows doesn't tell it, and that isn't taken for an empty console.
    #[test]
    fn only_the_system_is_told_who_is_signed_in() {
        assert!(!is_the_system().unwrap());
        let refused = at_the_console().unwrap_err();
        assert!(refused.is_win32(ERROR_PRIVILEGE_NOT_HELD), "{refused:?}");
        assert!(is_nobody(ERROR_NO_TOKEN) && !is_nobody(ERROR_PRIVILEGE_NOT_HELD));
    }

    #[test]
    fn a_token_says_whose_it_is_and_which_time_they_signed_in() {
        let (one, two) = (of(own_token().unwrap()).unwrap(), of(own_token().unwrap()).unwrap());
        assert!(one.user.starts_with("S-1-5-21-") || one.user.starts_with("S-1-12-1-"), "{}", one.user);
        assert_eq!((&one.user, one.logon), (&two.user, two.logon));
        assert_ne!(one.logon, 0);
    }
}
