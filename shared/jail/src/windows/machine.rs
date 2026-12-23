//! What a jail gives a program that runs a guest, for whoever starts it. It needs three things that
//! [`Jail::new`] has no use for: the hypervisor, the machine's own files, and more memory.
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

use super::{Container, Jail, Runs, check, wide};
use std::ffi::OsStr;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{HANDLE, LocalFree};
use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows_sys::Win32::Security::{
    CreateRestrictedToken, CreateWellKnownSid, DISABLE_MAX_PRIVILEGE, DeriveCapabilitySidsFromName, PSID,
    SECURITY_CAPABILITIES, SECURITY_MAX_SID_SIZE, SID_AND_ATTRIBUTES, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE,
    TOKEN_QUERY, WinBuiltinAdministratorsSid,
};
use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows_sys::Win32::System::Threading::GetCurrentProcessId;

/// The capabilities it is given. The first is the one that Windows' hypervisor lets a program in by. With the
/// second it may read which of Windows' new features are on. The hypervisor's library asks that each time it
/// sets a processor's registers, and takes a hundred times as long where it is refused.
const CAPABILITIES: [&str; 2] = ["hypervisorPlatform", "featureStagingInfo"];
/// In `SID_AND_ATTRIBUTES`, for a capability, as in Windows' SDK.
const SE_GROUP_ENABLED: u32 = 4;

// In the SDK's securitybaseapi.h, and not in `windows-sys`.
#[link(name = "kernelbase", kind = "raw-dylib")]
unsafe extern "system" {
    fn CreateAppContainerToken(
        token: HANDLE,
        capabilities: *const SECURITY_CAPABILITIES,
        contained: *mut HANDLE,
    ) -> i32;
}

impl Jail {
    /// A jail for the program that runs the machine `id`, which its container is named after. `memory_limit`
    /// is for the guest's memory and the program's own.
    ///
    /// The id is one for the machine alone, made at random with it and kept with it, and not its name: a new
    /// machine may get the name of one that is gone. What the old one could open, this jail's program can
    /// open too, for as long as the files' access lists say so, see [`Jail::take_back`].
    pub fn for_machine(id: u128, memory_limit: usize) -> Self {
        Jail { runs: Runs::Machine, ..Jail::new(&container_name(id)).memory_limit(memory_limit) }
    }

    /// The name by which the pipe that the program makes as `\\.\pipe\LOCAL\<name>` is opened from outside.
    /// It can make them nowhere else.
    pub fn pipe(&self, name: &str) -> io::Result<String> {
        let container = Container::derive(&self.profile)?;
        let mut session = 0;
        // SAFETY: `session` is a place for the answer.
        check(unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) })?;
        let sid = text(container.sid)?;
        Ok(format!(r"\\.\pipe\Sessions\{session}\AppContainerNamedObjects\{sid}\{name}"))
    }
}

/// A number leaves no room for what Windows makes of a container's name: it takes capitals for small letters,
/// stops at a zero, and gives a program from its Store's container to whoever says its family's name.
fn container_name(id: u128) -> String {
    format!("guesthouse.machine.{id:032x}")
}

/// This process's token with as little left of the user as the machine's files need, in the container.
pub(super) fn token(container: &Container) -> io::Result<OwnedHandle> {
    let own = super::own_token(TOKEN_DUPLICATE | TOKEN_ASSIGN_PRIMARY | TOKEN_QUERY)?;
    let mut size = SECURITY_MAX_SID_SIZE;
    let mut administrators = [0u32; SECURITY_MAX_SID_SIZE as usize / size_of::<u32>()];
    let administrators: PSID = administrators.as_mut_ptr().cast();
    // SAFETY: the buffer is as long as said, which is enough for any SID.
    check(unsafe { CreateWellKnownSid(WinBuiltinAdministratorsSid, null_mut(), administrators, &mut size) })?;
    let denied = [SID_AND_ATTRIBUTES { Sid: administrators, Attributes: 0 }];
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
    let less = unsafe { OwnedHandle::from_raw_handle(less) };

    let named = CAPABILITIES.map(Capability::named).into_iter().collect::<io::Result<Vec<_>>>()?;
    let mut capabilities: Vec<_> = named
        .iter()
        .map(|capability| SID_AND_ATTRIBUTES { Sid: capability.sid(), Attributes: SE_GROUP_ENABLED })
        .collect();
    let capabilities = SECURITY_CAPABILITIES {
        AppContainerSid: container.sid,
        Capabilities: capabilities.as_mut_ptr(),
        CapabilityCount: capabilities.len() as u32,
        Reserved: 0,
    };
    let mut contained: HANDLE = null_mut();
    // SAFETY: the token is open, the SIDs outlive the call, and `contained` is a place for a handle.
    check(unsafe { CreateAppContainerToken(less.as_raw_handle(), &capabilities, &mut contained) })?;
    // SAFETY: CreateAppContainerToken gave the handle to this process, to own.
    Ok(unsafe { OwnedHandle::from_raw_handle(contained) })
}

/// The SIDs Windows makes of a capability's name: some for a token's groups, which only services look at, and
/// some for its capabilities. There is one of each for one name.
struct Capability {
    groups: (*mut PSID, u32),
    sids: (*mut PSID, u32),
}

impl Capability {
    fn named(name: &str) -> io::Result<Self> {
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

    #[test]
    fn a_machines_container_goes_by_its_id_alone() {
        assert_eq!(container_name(0xAB), "guesthouse.machine.000000000000000000000000000000ab");
        // Windows takes no longer name, and one from its Store has a `_` in it.
        assert!(container_name(u128::MAX).len() <= 64 && !container_name(u128::MAX).contains('_'));
        let pipe = |id| Jail::for_machine(id, 0).pipe("control").unwrap();
        assert_eq!(pipe(1), pipe(1));
        assert_ne!(pipe(1), pipe(1 << 127 | 1));
    }
}
