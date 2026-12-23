// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Who may open what this process makes, and who may change what it is given.
//!
//! Windows names accounts by their SID, and writes an access list down as text (SDDL).

use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{ERROR_SUCCESS, GENERIC_ALL, HANDLE, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo,
    SDDL_REVISION_1, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, GetAce, GetTokenInformation,
    OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES,
    TOKEN_APPCONTAINER_INFORMATION, TOKEN_INFORMATION_CLASS, TOKEN_QUERY, TOKEN_USER, TokenAppContainerSid,
    TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::CreateDirectoryW;
use windows_sys::Win32::System::SystemServices::{
    ACCESS_ALLOWED_ACE_TYPE, ACCESS_ALLOWED_CALLBACK_ACE_TYPE, ACCESS_DENIED_ACE_TYPE,
    ACCESS_DENIED_CALLBACK_ACE_TYPE,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// Windows itself.
pub const SYSTEM: &str = "S-1-5-18";
pub const ADMINISTRATORS: &str = "S-1-5-32-544";
/// In a folder's list, whoever makes a file in it.
pub const CREATOR_OWNER: &str = "S-1-3-0";
/// Whoever owns the thing the list is of.
pub const OWNER_RIGHTS: &str = "S-1-3-4";
const EVERYONE: &str = "S-1-1-0";

/// `text` as Windows takes it, ended by a zero.
pub(super) fn wide(text: &OsStr) -> io::Result<Vec<u16>> {
    let mut wide: Vec<u16> = text.encode_wide().collect();
    if wide.contains(&0) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "a name with a zero in it"));
    }
    wide.push(0);
    Ok(wide)
}

/// An owner and an access list in the form Windows takes them.
pub struct Descriptor(PSECURITY_DESCRIPTOR);

// SAFETY: memory that nobody writes to after it is made.
unsafe impl Send for Descriptor {}
// SAFETY: as above.
unsafe impl Sync for Descriptor {}

impl Descriptor {
    pub fn from_text(text: &str) -> io::Result<Self> {
        let text = wide(text.as_ref())?;
        let mut descriptor = null_mut();
        // SAFETY: the text ends in a zero, and there is a place for the descriptor. Its size isn't asked for.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                text.as_ptr(),
                SDDL_REVISION_1,
                &raw mut descriptor,
                null_mut(),
            )
        };
        if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(Self(descriptor)) }
    }

    /// To make something with. No child process inherits it. Valid as long as `self`.
    pub(super) fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0,
            bInheritHandle: 0,
        }
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: Windows allocated it for us, and nothing uses it any more.
        unsafe { LocalFree(self.0) };
    }
}

/// Copy a text that Windows allocated, and free it.
///
/// # Safety
/// `text` must be from `LocalAlloc` and end in a zero. It is gone after this.
unsafe fn take_text(text: *mut u16) -> String {
    // SAFETY: the caller answers for it.
    unsafe {
        let len = (0..).take_while(|&at| *text.add(at) != 0).count();
        let copy = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        LocalFree(text.cast());
        copy
    }
}

/// # Safety
/// `sid` must point to a SID.
unsafe fn sid_text(sid: PSID) -> io::Result<String> {
    let mut text: *mut u16 = null_mut();
    // SAFETY: the caller answers for the SID, and there is a place for the text.
    if unsafe { ConvertSidToStringSidW(sid, &raw mut text) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the text ends in a zero, and is ours to free.
    Ok(unsafe { take_text(text) })
}

/// The SID of the user this process runs as.
pub fn own_user() -> io::Result<String> {
    // SAFETY: a pseudo handle, which is always valid.
    user_of(unsafe { GetCurrentProcess() })
}

/// The SID of the container this process runs in, if whoever started it put it in one.
pub fn own_container() -> io::Result<Option<String>> {
    let mut container = Answer::default();
    // SAFETY: a pseudo handle, which is always valid.
    ask_token(unsafe { GetCurrentProcess() }, TokenAppContainerSid, &mut container)?;
    // SAFETY: Windows wrote such a structure there, and its SID, if there is one, is in the buffer too, which has
    // stayed where it was.
    unsafe {
        let sid = (*container.as_ptr().cast::<TOKEN_APPCONTAINER_INFORMATION>()).TokenAppContainer;
        (!sid.is_null()).then(|| sid_text(sid)).transpose()
    }
}

/// The SID of the user that a process runs as.
pub(super) fn user_of(process: HANDLE) -> io::Result<String> {
    let mut user = Answer::default();
    ask_token(process, TokenUser, &mut user)?;
    // SAFETY: Windows wrote a `TOKEN_USER` there, and its SID is in the buffer too, which has stayed where it was.
    unsafe { sid_text((*user.as_ptr().cast::<TOKEN_USER>()).User.Sid) }
}

/// Room for what a token says of one SID: a pointer into this very buffer, and the SID there, which is never longer
/// than 68 bytes. As `u64`, so that it is aligned.
type Answer = [u64; 16];

/// Asks a process's token. What the answer points to is in `answer` itself, so it isn't to be moved.
fn ask_token(process: HANDLE, class: TOKEN_INFORMATION_CLASS, answer: &mut Answer) -> io::Result<()> {
    let mut token: HANDLE = null_mut();
    // SAFETY: Windows checks the handle, and there is a place for the token.
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &raw mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a new handle that nothing else owns.
    let token = unsafe { OwnedHandle::from_raw_handle(token.cast()) };
    let mut size = size_of_val(answer) as u32;
    // SAFETY: the buffer is writable for the size given.
    let ok = unsafe {
        GetTokenInformation(
            token.as_raw_handle().cast(),
            class,
            answer.as_mut_ptr().cast(),
            size,
            &raw mut size,
        )
    };
    if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// Something that an entry of an access list lets somebody do.
#[derive(Debug, PartialEq, Eq)]
pub struct Allowed {
    pub who: String,
    /// Access rights, as bits.
    pub what: u32,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Access {
    pub owner: String,
    /// In the list's order, with what only files made in a folder inherit.
    pub allowed: Vec<Allowed>,
}

/// Who owns an open file or folder, and who may do what with it. What is forbidden is left out, so more
/// may be said to be allowed than is.
pub fn access_of(file: &impl AsRawHandle) -> io::Result<Access> {
    let mut owner: PSID = null_mut();
    let mut list: *mut ACL = null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
    // SAFETY: a live handle, and a place for each thing that is asked for.
    let code = unsafe {
        GetSecurityInfo(
            file.as_raw_handle().cast(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &raw mut owner,
            null_mut(),
            &raw mut list,
            null_mut(),
            &raw mut descriptor,
        )
    };
    if code != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(code as i32));
    }
    // The owner and the list are in it.
    let _descriptor = Descriptor(descriptor);
    // SAFETY: Windows gave a SID.
    let owner = unsafe { sid_text(owner) }?;
    if list.is_null() {
        // No list at all forbids nothing.
        return Ok(Access { owner, allowed: vec![Allowed { who: EVERYONE.into(), what: GENERIC_ALL }] });
    }
    let mut allowed = Vec::new();
    // SAFETY: a list that Windows gave.
    for index in 0..u32::from(unsafe { (*list).AceCount }) {
        let mut entry = null_mut();
        // SAFETY: as above, and `index` is one of its entries.
        if unsafe { GetAce(list, index, &raw mut entry) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: every entry begins with this.
        match u32::from(unsafe { (*entry.cast::<ACE_HEADER>()).AceType }) {
            // The second kind only sets conditions for the same.
            ACCESS_ALLOWED_ACE_TYPE | ACCESS_ALLOWED_CALLBACK_ACE_TYPE => {
                let entry = entry.cast::<ACCESS_ALLOWED_ACE>();
                // SAFETY: both kinds are laid out like this, with the SID in place of the last field.
                let (what, who) = unsafe { ((*entry).Mask, sid_text((&raw mut (*entry).SidStart).cast())) };
                allowed.push(Allowed { who: who?, what });
            }
            ACCESS_DENIED_ACE_TYPE | ACCESS_DENIED_CALLBACK_ACE_TYPE => {}
            kind => return Err(io::Error::other(format!("an access list with an entry of kind {kind}"))),
        }
    }
    Ok(Access { owner, allowed })
}

/// Make one folder with this owner and access list.
pub fn create_folder(path: &Path, access: &Descriptor) -> io::Result<()> {
    let path = wide(path.as_os_str())?;
    let attributes = access.attributes();
    // SAFETY: the path ends in a zero, and it and the attributes live through the call.
    if unsafe { CreateDirectoryW(path.as_ptr(), &raw const attributes) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Owner, access list and trust label of an open file, folder or pipe, as text.
#[cfg(test)]
pub(crate) fn access_text_of(file: &impl AsRawHandle) -> io::Result<String> {
    use windows_sys::Win32::Security::Authorization::ConvertSecurityDescriptorToStringSecurityDescriptorW;
    use windows_sys::Win32::Security::LABEL_SECURITY_INFORMATION;

    let what = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION | LABEL_SECURITY_INFORMATION;
    let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
    let handle = file.as_raw_handle().cast();
    let none = null_mut;
    // SAFETY: a live handle, and a place for the descriptor.
    let code = unsafe {
        GetSecurityInfo(
            handle,
            SE_FILE_OBJECT,
            what,
            none(),
            none(),
            null_mut(),
            null_mut(),
            &raw mut descriptor,
        )
    };
    if code != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(code as i32));
    }
    let descriptor = Descriptor(descriptor);
    let mut text: *mut u16 = null_mut();
    // SAFETY: a descriptor that Windows gave, and a place for the text.
    let ok = unsafe {
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            descriptor.0,
            SDDL_REVISION_1,
            what,
            &raw mut text,
            null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the text ends in a zero, and is ours to free.
    Ok(unsafe { take_text(text) })
}
