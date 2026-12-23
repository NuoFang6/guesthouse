// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Who may open a pipe, and who made one that was opened.

use std::ffi::c_void;
use std::io;
use std::str::FromStr;

use windows::Win32::Foundation::{HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW, ConvertSidToStringSidW,
    ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1, SE_KERNEL_OBJECT,
};
use windows::Win32::Security::{
    GetTokenInformation, LABEL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
    TOKEN_USER, TokenUser,
};
use windows::Win32::Storage::FileSystem::{FILE_GENERIC_READ, FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA};
use windows::core::{HSTRING, PWSTR};

/// What a client asks for: to read, to write and to have whole packets, but not to make another pipe of this
/// name.
pub(super) const CLIENT: u32 = FILE_GENERIC_READ.0 | FILE_WRITE_DATA.0 | FILE_WRITE_ATTRIBUTES.0;

/// `GetCurrentProcessToken` of Windows' headers, which is no more than this and needs no closing.
const OWN_TOKEN: HANDLE = HANDLE(-4_isize as *mut c_void);

/// The one container that a pipe lets in besides the user's own programs, by its SID, as
/// `guesthouse_jail::windows::Jail` gives each machine's VMM one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Container(String);

impl FromStr for Container {
    type Err = String;

    fn from_str(sid: &str) -> Result<Self, String> {
        // Windows makes seven numbers of a container's name. The shorter ones are of all containers at once.
        let is_number = |text: &str| text.bytes().all(|b| b.is_ascii_digit()) && text.parse::<u32>().is_ok();
        let numbers = sid.strip_prefix("S-1-15-2-").map(|numbers| numbers.split('-').collect::<Vec<_>>());
        match numbers {
            Some(numbers) if numbers.len() == 7 && numbers.iter().all(|text| is_number(text)) => {
                Ok(Self(sid.to_owned()))
            }
            _ => Err(format!("'{sid}' is not the SID of one container")),
        }
    }
}

/// A text of Windows' own, which it wants back.
fn taken(text: PWSTR) -> io::Result<String> {
    // SAFETY: Windows made it with a zero at its end, for the caller to free, and it is copied before that.
    unsafe {
        let copy = text.to_string();
        LocalFree(Some(HLOCAL(text.0.cast())));
        copy.map_err(io::Error::other)
    }
}

/// The SID of the user whom this process runs as. In a container that is still the user.
fn own_user() -> io::Result<String> {
    // Room for the longest SID there is, and aligned for the pointer to it.
    let (mut user, mut size) = ([0_u64; 16], 0);
    let mut text = PWSTR::null();
    // SAFETY: the buffer is as long as said. What Windows writes there starts with a `TOKEN_USER`, whose SID
    // is in the buffer too.
    unsafe {
        let buffer = user.as_mut_ptr();
        GetTokenInformation(
            OWN_TOKEN,
            TokenUser,
            Some(buffer.cast()),
            size_of_val(&user) as u32,
            &raw mut size,
        )?;
        ConvertSidToStringSidW((*buffer.cast::<TOKEN_USER>()).User.Sid, &raw mut text)?;
    }
    taken(text)
}

/// A pipe's owner, access list and label.
pub(super) struct Access(pub(super) PSECURITY_DESCRIPTOR);

impl Access {
    /// All for this user, and nothing for anybody else, nor for what the user runs with less trust, such as a
    /// browser's sandbox, but for `container`.
    pub(super) fn new(container: Option<&Container>) -> io::Result<Self> {
        let user = own_user()?;
        let container = container.map_or(String::new(), |Container(sid)| format!("(A;;{CLIENT:#x};;;{sid})"));
        let text = format!("O:{user}D:P(A;;GA;;;{user}){container}S:(ML;;NWNR;;;ME)");
        let mut access = PSECURITY_DESCRIPTOR::default();
        // SAFETY: the text ends in a zero, and there is a place for the descriptor.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                &HSTRING::from(text),
                SDDL_REVISION_1,
                &raw mut access,
                None,
            )?;
        }
        Ok(Self(access))
    }

    /// The owner and the label of an open pipe.
    fn of(pipe: HANDLE) -> io::Result<Self> {
        let mut access = PSECURITY_DESCRIPTOR::default();
        let what = OWNER_SECURITY_INFORMATION | LABEL_SECURITY_INFORMATION;
        // SAFETY: the pipe is open, and there is a place for the descriptor.
        unsafe {
            GetSecurityInfo(pipe, SE_KERNEL_OBJECT, what, None, None, None, None, Some(&raw mut access))
                .ok()?;
        }
        Ok(Self(access))
    }

    /// The owner and the label in words, which are the same words for the same ones. Windows notes on the list
    /// of a pipe's label that it has looked for inherited ones, which is no part of either.
    fn maker(&self) -> io::Result<String> {
        let mut text = PWSTR::null();
        let what = OWNER_SECURITY_INFORMATION | LABEL_SECURITY_INFORMATION;
        // SAFETY: the descriptor is whole, and there is a place for the text.
        unsafe {
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                self.0,
                SDDL_REVISION_1,
                what,
                &raw mut text,
                None,
            )?;
        }
        Ok(taken(text)?.replacen("S:AI(", "S:(", 1))
    }
}

impl Drop for Access {
    fn drop(&mut self) {
        // SAFETY: Windows allocated it for us, and nothing uses it any more.
        unsafe { LocalFree(Some(HLOCAL(self.0.0))) };
    }
}

/// Whether a program of this user made the pipe, by [`Access::new`], and one that isn't contained. The owner
/// doesn't tell those apart, but Windows lets none of them give what it makes this label. It is asked of the
/// pipe and not of the process that serves it, as a VMM in a container may not look at that.
pub(super) fn is_own(pipe: HANDLE) -> io::Result<bool> {
    Ok(Access::of(pipe)?.maker()? == Access::new(None)?.maker()?)
}
