//! Who may open a jailed program: its process, its threads, and what it makes without saying who may open it.
//!
//! Windows' own answer names the program's container, and so lets in every other program that runs in the same
//! one, with every right. A guest that got hold of one jailed program could then read and steer the next one,
//! another machine's among them, and take the handles that one was given. So each start gets a list of its own.
//! The program's container is not in it. In its place is a capability that only this start has and that opens
//! nothing else, as the program couldn't open what is its own otherwise, not even the pipes it makes.
//!
//! A program that uses the graphics card for one of a guest's is started from in a container, and can have no
//! capability that its starter lacks. It has a container that no other start has while it runs, and so its list
//! names that.

use super::{check, machine, own_token, token_information, wide};
use std::ffi::OsStr;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::{HANDLE, LUID, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, ConvertStringSidToSidW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    AllocateLocallyUniqueId, GetSecurityDescriptorDacl, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES,
    SID_AND_ATTRIBUTES, SetTokenInformation, TOKEN_ADJUST_DEFAULT, TOKEN_DEFAULT_DACL, TOKEN_QUERY,
    TOKEN_USER, TokenDefaultDacl, TokenUser,
};
use windows_sys::Win32::System::Threading::OpenProcessToken;

/// A capability that is in use, as in Windows' SDK.
const SE_GROUP_ENABLED: u32 = 4;

/// The list in Windows' own words: the system and the administrators, as in the lists that it makes by itself,
/// the user, and the program itself.
///
/// The user is named as the owner. Where an elevated program starts this one, the administrators would be that
/// otherwise, and the program couldn't open its own process: it runs as the user, and is in that group only for
/// what the group is denied. The owner has an entry, as Windows lets one that has none read the list and
/// change it. `rights` are the program's.
fn access_text(user: &str, own: &str, rights: &str) -> String {
    format!("O:{user}D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;OW)(A;;{rights};;;{own})")
}

/// The same for a program that runs as another user than its starter. Windows lets a service name nobody but itself
/// as the owner, so that user has an entry instead.
fn access_text_for(user: &str, capability: &str) -> String {
    format!("D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;{user})(A;;GA;;;{capability})")
}

/// The same for a program that runs as a person for whom another started it: the system, whoever started it, and none
/// of the person's own programs, though they run as the same user.
///
/// The person is the owner of the threads that it makes, and Windows would let an owner change the list. The entry for
/// the owner is there to say that they may only read it.
fn access_text_for_another(starter: &str) -> String {
    format!("D:P(A;;GA;;;SY)(A;;GA;;;{starter})(A;;RC;;;OW)")
}

/// The user that this process runs as.
pub fn own_user() -> io::Result<String> {
    user_of(&own_token(TOKEN_QUERY)?)
}

/// The user of the token.
fn user_of(token: &OwnedHandle) -> io::Result<String> {
    let found = token_information(token, TokenUser)?;
    // SAFETY: Windows filled the buffer with this structure, and the SID that it leads to is behind it there.
    machine::text(unsafe { (*found.as_ptr().cast::<TOKEN_USER>()).User.Sid })
}

/// What only one start has, and the access list that names it. Both are freed when dropped.
pub struct OwnAccess {
    /// A capability, or a container.
    named: PSID,
    descriptor: PSECURITY_DESCRIPTOR,
}

impl OwnAccess {
    pub fn new() -> io::Result<Self> {
        let user = own_user()?;
        Self::with(|capability| access_text(&user, capability, "GA"))
    }

    /// The same for a program that runs as the user of `token`.
    pub fn for_user(token: &OwnedHandle) -> io::Result<Self> {
        let user = user_of(token)?;
        Self::with(|capability| access_text_for(&user, capability))
    }

    /// For a program that runs as a person for whom `starter`, a SID, starts it.
    pub fn for_another(starter: &str) -> io::Result<Self> {
        Self::with(|_| access_text_for_another(starter))
    }

    /// `text` makes the list, for the capability that it's given.
    fn with(text: impl FnOnce(&str) -> String) -> io::Result<Self> {
        let mut number = LUID::default();
        // SAFETY: `number` is a place for the answer, which Windows gives once until this PC restarts.
        check(unsafe { AllocateLocallyUniqueId(&mut number) })?;
        // In the form of the capabilities that Windows makes of a name, of which it has none like this one.
        let capability = format!("S-1-15-3-1024-{}-{}-0-0-0-0-0-0", number.LowPart, number.HighPart as u32);
        Self::listing(&capability, &text(&capability))
    }

    /// The list that names `sid`, which is for the caller to give to nobody else.
    pub fn naming(sid: &str) -> io::Result<Self> {
        Self::with_rights(sid, "GA")
    }

    /// The same with no more than these rights for `sid`, as Windows writes them in such a list.
    pub fn with_rights(sid: &str, rights: &str) -> io::Result<Self> {
        Self::listing(sid, &access_text(&own_user()?, sid, rights))
    }

    /// `list` in Windows' own words, and `sid` for whoever is to have what it names.
    fn listing(sid: &str, list: &str) -> io::Result<Self> {
        let mut own = OwnAccess { named: null_mut(), descriptor: null_mut() };
        let sid = wide(OsStr::new(sid))?;
        // SAFETY: the text ends in a zero, and `own` has a place for the SID.
        check(unsafe { ConvertStringSidToSidW(sid.as_ptr(), &mut own.named) })?;
        let list = wide(OsStr::new(list))?;
        // SAFETY: the text ends in a zero, `own` has a place for the descriptor, and its size isn't asked for.
        check(unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                list.as_ptr(),
                SDDL_REVISION_1,
                &mut own.descriptor,
                null_mut(),
            )
        })?;
        Ok(own)
    }

    /// The capability, for the start. It must not outlive this.
    pub fn capability(&self) -> SID_AND_ATTRIBUTES {
        SID_AND_ATTRIBUTES { Sid: self.named, Attributes: SE_GROUP_ENABLED }
    }

    /// The list, for the process and its first thread as they are made. It must not outlive this.
    pub fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.descriptor,
            bInheritHandle: 0,
        }
    }

    /// Makes it the list of all that `process` makes from now on, its other threads among it. For one that
    /// hasn't run yet.
    pub fn set_for_what_it_makes(&self, process: &OwnedHandle) -> io::Result<()> {
        let (mut there, mut by_default, mut list) = (0, 0, null_mut());
        // SAFETY: the descriptor is a valid one, and the rest are places for the answers.
        check(unsafe { GetSecurityDescriptorDacl(self.descriptor, &mut there, &mut list, &mut by_default) })?;
        let mut token: HANDLE = null_mut();
        // SAFETY: the process is open, and `token` is a place for a handle.
        check(unsafe { OpenProcessToken(process.as_raw_handle(), TOKEN_ADJUST_DEFAULT, &mut token) })?;
        // SAFETY: OpenProcessToken gave the handle to this process, to own.
        let token = unsafe { OwnedHandle::from_raw_handle(token) };
        let default = TOKEN_DEFAULT_DACL { DefaultDacl: list };
        // SAFETY: the token is open for this, and the list lives in the descriptor. Windows copies it.
        check(unsafe {
            SetTokenInformation(
                token.as_raw_handle(),
                TokenDefaultDacl,
                (&raw const default).cast(),
                size_of::<TOKEN_DEFAULT_DACL>() as u32,
            )
        })
    }
}

impl Drop for OwnAccess {
    fn drop(&mut self) {
        // SAFETY: both came from calls that say to free them with LocalFree, which takes a null as well.
        unsafe {
            LocalFree(self.named);
            LocalFree(self.descriptor);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::applied::may_read;
    use super::*;
    use windows_sys::Win32::Security::{TOKEN_DUPLICATE, WinBuiltinAdministratorsSid};

    /// The user's half of Windows' check, with a token as such a program has it. The container's half is tried
    /// with real programs.
    #[test]
    fn what_an_elevated_program_starts_gets_at_what_is_its_own() {
        let own = own_token(TOKEN_QUERY | TOKEN_DUPLICATE).unwrap();
        let token = machine::less_of(&own, WinBuiltinAdministratorsSid).unwrap();
        let user = user_of(&own).unwrap();
        // The check wants a group too, and access in numbers.
        let list = access_text(&user, "S-1-15-3-1024-1-2-0-0-0-0-0-0", "GA");
        let list = list.replace("D:P", "G:SYD:P").replace("GA", "1");
        assert!(may_read(&token, &list).unwrap(), "{list}");
        let administrators = list.replace(&user, "BA");
        assert!(!may_read(&token, &administrators).unwrap(), "or this says nothing: {administrators}");
    }
}
