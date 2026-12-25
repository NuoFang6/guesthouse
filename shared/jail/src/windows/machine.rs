//! What a jail gives a program that runs a guest, for whoever starts it. It needs three things that
//! [`Jail::new`] has no use for: the hypervisor, files, and more memory.
//!
//! Each machine has a container of its own, so a guest that breaks out of one machine's program finds
//! another's files as closed as the user's. Nothing of it is kept in the registry, unlike a profile, only a
//! line in the access list of each file that it may open, which goes with the file.
//!
//! The program is also less of the user who starts it: it has no privileges but the one to pass through
//! folders, and is in the Administrators group only for what that group is denied. A file has to let in both
//! that user and the container.
//!
//! It can't make files, and Windows doesn't let it have a file take up less space again, or be sparse.
//!
//! It has no network, this PC's own services included. It's Windows' own filter that refuses each connection,
//! as the program is in a container without a capability for it.

use super::{Container, Jail, OwnAccess, Runs, check, own_token, token_information, wide};
use std::ffi::{CStr, OsStr};
use std::io;
use std::mem::transmute;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{FARPROC, HANDLE, LocalFree};
use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows_sys::Win32::Security::{
    CreateRestrictedToken, CreateWellKnownSid, DISABLE_MAX_PRIVILEGE, DeriveCapabilitySidsFromName, PSID,
    SECURITY_CAPABILITIES, SECURITY_MAX_SID_SIZE, SID_AND_ATTRIBUTES, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE,
    TOKEN_GROUPS, TOKEN_INFORMATION_CLASS, TOKEN_QUERY, WELL_KNOWN_SID_TYPE, WinBuiltinAdministratorsSid,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::w;

/// The capabilities it is given. The first is the one that Windows' hypervisor lets a program in by. With the
/// second it may read which of Windows' new features are on. The hypervisor's library asks that each time it
/// sets a processor's registers, and takes a hundred times as long where it is refused.
pub(super) const CAPABILITIES: [&str; 2] = ["hypervisorPlatform", "featureStagingInfo"];
/// The group that it is in only for what that is denied, if its user is in it.
const NOT_ITS_GROUP: WELL_KNOWN_SID_TYPE = WinBuiltinAdministratorsSid;
/// In `SID_AND_ATTRIBUTES`, for a capability, as in Windows' SDK.
const SE_GROUP_ENABLED: u32 = 4;

/// `CreateAppContainerToken`, which is in no header of the SDK and not in `windows-sys`. It takes a token and
/// a container, and gives the token in that container.
type CreateAppContainerToken =
    unsafe extern "system" fn(HANDLE, *const SECURITY_CAPABILITIES, *mut HANDLE) -> i32;

/// Looked up when it is needed, so that a Windows without it can still start the programs that have this in
/// them, and says what it lacks.
fn look_up(name: &CStr) -> io::Result<CreateAppContainerToken> {
    // SAFETY: both names end in a zero. The library is in every process from its start to its end.
    let found = unsafe { GetProcAddress(GetModuleHandleW(w!("kernelbase.dll")), name.as_ptr().cast()) };
    let missing = || io::Error::new(io::ErrorKind::Unsupported, format!("this Windows has no {name:?}"));
    // SAFETY: that is how Windows defines the one function that this is asked for.
    found
        .map(|found| unsafe { transmute::<FARPROC, CreateAppContainerToken>(Some(found)) })
        .ok_or_else(missing)
}

impl Jail {
    /// A jail for the program that runs the machine `id`, which its container is named after. `memory_limit`
    /// is for the program alone, see [`Jail::memory_limit`]: the guest's memory is a section, and isn't held
    /// to it.
    ///
    /// The id is one for the machine alone, made at random with it and kept with it, and not its name: a new
    /// machine may get the name of one that is gone. What the old one could open, this jail's program can
    /// open too, for as long as the files' access lists say so, see [`Jail::take_back`].
    pub fn for_machine(id: u128, memory_limit: usize) -> Self {
        Jail { runs: Runs::Machine, ..Jail::new(&container_name(id)).memory_limit(memory_limit) }
    }

    /// The container's SID, for the access list of something that only it is to be let at. It has that whether
    /// Windows was told of the container yet or not.
    pub fn sid(&self) -> io::Result<String> {
        text(self.container_by_name()?.sid)
    }

    /// The name by which the pipe that the program makes as `\\.\pipe\LOCAL\<name>` is opened from outside.
    /// It can make them nowhere else.
    pub fn pipe(&self, name: &str) -> io::Result<String> {
        let sid = self.sid()?;
        let mut session = 0;
        // SAFETY: `session` is a place for the answer.
        check(unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) })?;
        Ok(format!(r"\\.\pipe\Sessions\{session}\AppContainerNamedObjects\{sid}\{name}"))
    }
}

/// A number leaves no room for what Windows makes of a container's name: it takes capitals for small letters,
/// stops at a zero, and gives a program from its Store's container to whoever says its family's name.
fn container_name(id: u128) -> String {
    format!("guesthouse.machine.{id:032x}")
}

/// The token without its privileges but one, and with `group` only for what that is denied.
pub(super) fn less_of(own: &OwnedHandle, group: WELL_KNOWN_SID_TYPE) -> io::Result<OwnedHandle> {
    let mut size = SECURITY_MAX_SID_SIZE;
    let mut sid = [0u32; SECURITY_MAX_SID_SIZE as usize / size_of::<u32>()];
    let sid: PSID = sid.as_mut_ptr().cast();
    // SAFETY: the buffer is as long as said, which is enough for any SID.
    check(unsafe { CreateWellKnownSid(group, null_mut(), sid, &mut size) })?;
    let denied = [SID_AND_ATTRIBUTES { Sid: sid, Attributes: 0 }];
    let mut less: HANDLE = null_mut();
    // SAFETY: the token is open, the one list has as many entries as said, and `less` is a place for a handle.
    check(unsafe {
        CreateRestrictedToken(
            own.as_raw_handle(),
            DISABLE_MAX_PRIVILEGE,
            denied.len() as u32,
            denied.as_ptr(),
            0,
            null(),
            0,
            null(),
            &mut less,
        )
    })?;
    // SAFETY: CreateRestrictedToken gave the handle to this process, to own.
    Ok(unsafe { OwnedHandle::from_raw_handle(less) })
}

/// This process's token with as little left of the user as the machine's files need, in the container. `more` are
/// capabilities that Windows has no name for.
pub(super) fn token(
    container: &Container,
    capabilities: &[&str],
    more: &[&OwnAccess],
) -> io::Result<OwnedHandle> {
    let own = own_token(TOKEN_DUPLICATE | TOKEN_ASSIGN_PRIMARY | TOKEN_QUERY)?;
    token_of(&own, container, capabilities, more)
}

/// The same of any user's token.
pub(super) fn token_of(
    user: &OwnedHandle,
    container: &Container,
    capabilities: &[&str],
    more: &[&OwnAccess],
) -> io::Result<OwnedHandle> {
    let less = less_of(user, NOT_ITS_GROUP)?;
    let named = capabilities.iter().map(|name| Capability::named(name)).collect::<io::Result<Vec<_>>>()?;
    let mut capabilities: Vec<_> =
        named.iter().map(Capability::enabled).chain(more.iter().map(|more| more.capability())).collect();
    contained(&less, container, &mut capabilities)
}

/// The token in the container. Where it's in one already, the new one has to be below that, and can have no
/// capability that it lacks.
pub(super) fn contained(
    token: &OwnedHandle,
    container: &Container,
    capabilities: &mut [SID_AND_ATTRIBUTES],
) -> io::Result<OwnedHandle> {
    let create_app_container_token = look_up(c"CreateAppContainerToken")?;
    let capabilities = SECURITY_CAPABILITIES {
        AppContainerSid: container.sid,
        Capabilities: capabilities.as_mut_ptr(),
        CapabilityCount: capabilities.len() as u32,
        Reserved: 0,
    };
    let mut contained: HANDLE = null_mut();
    // SAFETY: the token is open, the SIDs outlive the call, and `contained` is a place for a handle.
    check(unsafe { create_app_container_token(token.as_raw_handle(), &capabilities, &mut contained) })?;
    // SAFETY: CreateAppContainerToken gave the handle to this process, to own.
    Ok(unsafe { OwnedHandle::from_raw_handle(contained) })
}

/// The token's groups, or its container's capabilities, each by its SID and with what it is good for.
pub(super) fn groups(token: &OwnedHandle, class: TOKEN_INFORMATION_CLASS) -> io::Result<Vec<(String, u32)>> {
    let found = token_information(token, class)?;
    let found: *const TOKEN_GROUPS = found.as_ptr().cast();
    // SAFETY: Windows filled the buffer with this structure, and as many entries in it as it counts.
    unsafe {
        let entries = (&raw const (*found).Groups).cast::<SID_AND_ATTRIBUTES>();
        (0..(*found).GroupCount as usize)
            .map(|index| *entries.add(index))
            .map(|entry| Ok((text(entry.Sid)?, entry.Attributes)))
            .collect()
    }
}

/// The SIDs Windows makes of a capability's name: some for a token's groups, which only services look at, and
/// some for its capabilities. There is one of each for one name.
pub(super) struct Capability {
    groups: (*mut PSID, u32),
    sids: (*mut PSID, u32),
}

impl Capability {
    pub(super) fn named(name: &str) -> io::Result<Self> {
        let name = wide(OsStr::new(name))?;
        let mut found = Capability { groups: (null_mut(), 0), sids: (null_mut(), 0) };
        // SAFETY: the name ends in a zero, and the rest are places for the two lists and their lengths.
        check(unsafe {
            DeriveCapabilitySidsFromName(
                name.as_ptr(),
                &mut found.groups.0,
                &mut found.groups.1,
                &mut found.sids.0,
                &mut found.sids.1,
            )
        })?;
        if found.sids.1 == 0 { Err(io::Error::other("Windows knows no such capability")) } else { Ok(found) }
    }

    /// For a start. It must not outlive this.
    pub(super) fn enabled(&self) -> SID_AND_ATTRIBUTES {
        SID_AND_ATTRIBUTES { Sid: self.sid(), Attributes: SE_GROUP_ENABLED }
    }

    fn sid(&self) -> PSID {
        // SAFETY: `named` made sure that there is a first one.
        unsafe { *self.sids.0 }
    }
}

impl Drop for Capability {
    fn drop(&mut self) {
        for (list, count) in [self.groups, self.sids] {
            // SAFETY: Windows allocated the lists, and each SID in them, with LocalAlloc for the caller to
            // free. Freeing null does nothing.
            unsafe {
                (0..count as usize).for_each(|index| {
                    LocalFree(*list.add(index));
                });
                LocalFree(list.cast());
            }
        }
    }
}

pub(super) fn text(sid: PSID) -> io::Result<String> {
    let mut text = null_mut();
    // SAFETY: the SID is valid, and `text` is a place for the string.
    check(unsafe { ConvertSidToStringSidW(sid, &mut text) })?;
    // SAFETY: Windows gave a string that ends in a zero, for the caller to free with LocalFree.
    unsafe {
        let length = (0..).take_while(|&index| *text.add(index) != 0).count();
        let copy = String::from_utf16_lossy(std::slice::from_raw_parts(text, length));
        LocalFree(text.cast());
        Ok(copy)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Security::{TokenGroups, WinBuiltinUsersSid};

    #[test]
    fn a_machines_container_goes_by_its_id_alone() {
        assert_eq!(container_name(0xAB), "guesthouse.machine.000000000000000000000000000000ab");
        // Windows takes no longer name, and one from its Store has a `_` in it.
        assert!(container_name(u128::MAX).len() <= 64 && !container_name(u128::MAX).contains('_'));
        let pipe = |id| Jail::for_machine(id, 0).pipe("control").unwrap();
        assert_eq!(pipe(1), pipe(1));
        assert_ne!(pipe(1), pipe(1 << 127 | 1));
    }

    /// With a group that every user is in, as this one's may be an administrator only once elevated.
    #[test]
    fn a_group_is_left_only_for_what_it_is_denied() {
        let own = own_token(TOKEN_DUPLICATE | TOKEN_QUERY).unwrap();
        let how = |token: &OwnedHandle, group: &str| {
            let groups = groups(token, TokenGroups).unwrap();
            groups.into_iter().find_map(|(sid, how)| (sid == group).then_some(how & 0x14))
        };
        let users = less_of(&own, WinBuiltinUsersSid).unwrap();
        assert_eq!([how(&own, "S-1-5-32-545"), how(&users, "S-1-5-32-545")], [Some(4), Some(0x10)]);
        let administrators = less_of(&own, NOT_ITS_GROUP).unwrap();
        assert_ne!(how(&administrators, "S-1-5-32-544"), Some(4));
        assert_eq!(how(&administrators, "S-1-5-32-545"), Some(4));
    }

    #[test]
    fn a_windows_without_the_call_says_so() {
        assert_eq!(look_up(c"CreateNoSuchToken").unwrap_err().kind(), io::ErrorKind::Unsupported);
    }
}
