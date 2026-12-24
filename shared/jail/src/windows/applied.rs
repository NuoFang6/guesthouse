//! What the jail gave the process that asks, read back from Windows rather than taken on trust.

use super::{Jailed, check, first_flag, machine, own_token, token_information, token_of, wide};
use std::ffi::OsStr;
use std::io;
use std::mem::size_of;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{HANDLE, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    AccessCheck, DuplicateTokenEx, GENERIC_MAPPING, PRIVILEGE_SET, SecurityIdentification,
    TOKEN_APPCONTAINER_INFORMATION, TOKEN_DUPLICATE, TOKEN_QUERY, TokenAppContainerSid, TokenCapabilities,
    TokenImpersonation, TokenIsAppContainer,
};
use windows_sys::Win32::System::Threading::{
    ProcessChildProcessPolicy, ProcessDynamicCodePolicy, ProcessSystemCallDisablePolicy,
};

/// Files that every user may read, and with them every container, or every less privileged one too.
const FOR_EVERY_CONTAINER: &str = "O:SYG:SYD:(A;;1;;;WD)(A;;1;;;S-1-15-2-1)";
const FOR_LESS_PRIVILEGED_ONES_TOO: &str = "O:SYG:SYD:(A;;1;;;WD)(A;;1;;;S-1-15-2-2)";
/// The access that both of them give.
const READ: u32 = 1;
/// The capabilities that let a container at a network: as a client, as a server too, and at home.
const NETWORKS: [&str; 3] = ["S-1-15-3-1", "S-1-15-3-2", "S-1-15-3-3"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Applied {
    pub app_container: bool,
    /// What Windows lets every ordinary container at, it isn't let at.
    pub less_privileged: bool,
    /// It is in a container, and none of its capabilities is for a network.
    pub no_network: bool,
    pub no_win32k_calls: bool,
    pub no_dynamic_code: bool,
    pub no_child_processes: bool,
}

impl Applied {
    pub fn whole(&self) -> bool {
        self.contained() && self.no_win32k_calls && self.no_dynamic_code && self.no_child_processes
    }

    /// In a container as a jail makes them. One that is let at more doesn't count.
    pub fn contained(&self) -> bool {
        self.app_container && self.less_privileged && self.no_network
    }
}

impl Jailed {
    /// The SID of the container that Windows has the program in, if it's in one, for whoever starts it to
    /// check. It's as [`Jail::sid`](super::Jail::sid) says it.
    pub fn container(&self) -> io::Result<Option<String>> {
        container_sid(&token_of(self.process.as_raw_handle(), TOKEN_QUERY)?)
    }
}

/// The SID of the container that the token is in, if it's in one.
pub(super) fn container_sid(token: &OwnedHandle) -> io::Result<Option<String>> {
    let found = token_information(token, TokenAppContainerSid)?;
    // SAFETY: Windows filled the buffer with this structure, and the SID that it leads to is behind it there.
    let sid = unsafe { (*found.as_ptr().cast::<TOKEN_APPCONTAINER_INFORMATION>()).TokenAppContainer };
    if sid.is_null() { Ok(None) } else { machine::text(sid).map(Some) }
}

/// What this process got, for a jailed program to check, or to say. What can't be found out, it didn't get.
pub fn applied() -> Applied {
    let token = own_token(TOKEN_QUERY | TOKEN_DUPLICATE);
    let (app_container, less_privileged, no_network) =
        token.and_then(|token| container_of(&token)).unwrap_or_default();
    Applied {
        app_container,
        less_privileged,
        no_network,
        // Each policy's first flag is the one that matters here: win32k calls refused, dynamic code
        // refused, child processes refused.
        no_win32k_calls: first_flag(ProcessSystemCallDisablePolicy),
        no_dynamic_code: first_flag(ProcessDynamicCodePolicy),
        no_child_processes: first_flag(ProcessChildProcessPolicy),
    }
}

/// Whether the token is in a container, in a less privileged one, and in one without a network.
fn container_of(token: &OwnedHandle) -> io::Result<(bool, bool, bool)> {
    // Windows answers with one 32-bit word.
    let app_container = token_information(token, TokenIsAppContainer)?[0] as u32 != 0;
    let capabilities = machine::groups(token, TokenCapabilities)?;
    let networks = capabilities.iter().any(|(capability, _)| NETWORKS.contains(&capability.as_str()));
    // Windows has no name for this that a program could ask for, so it's asked for what it means.
    let less_privileged =
        !may_read(token, FOR_EVERY_CONTAINER)? && may_read(token, FOR_LESS_PRIVILEGED_ONES_TOO)?;
    Ok((app_container, app_container && less_privileged, app_container && !networks))
}

/// Whether Windows would let the token's owner read a file with the security `sddl`.
pub(super) fn may_read(token: &OwnedHandle, sddl: &str) -> io::Result<bool> {
    let mut asking: HANDLE = null_mut();
    // SAFETY: the token is open, no attributes are given, and `asking` is a place for a handle.
    check(unsafe {
        let (raw, level) = (token.as_raw_handle(), SecurityIdentification);
        DuplicateTokenEx(raw, TOKEN_QUERY, null(), level, TokenImpersonation, &mut asking)
    })?;
    // SAFETY: DuplicateTokenEx gave the handle to this process, to own.
    let asking = unsafe { OwnedHandle::from_raw_handle(asking) };
    let sddl = wide(OsStr::new(sddl))?;
    let mut descriptor = null_mut();
    // SAFETY: the text ends in a zero, and `descriptor` is a place for what Windows makes of it.
    check(unsafe {
        let text = sddl.as_ptr();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            text,
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        )
    })?;
    let mapping = GENERIC_MAPPING { GenericRead: READ, GenericWrite: 0, GenericExecute: 0, GenericAll: READ };
    let mut used = PRIVILEGE_SET::default();
    let mut size = size_of::<PRIVILEGE_SET>() as u32;
    let (mut given, mut may) = (0, 0);
    // SAFETY: the descriptor and the token are there, and the rest are places for the answers, of the length
    // said.
    let asked = check(unsafe {
        let raw = asking.as_raw_handle();
        AccessCheck(descriptor, raw, READ, &mapping, &mut used, &mut size, &mut given, &mut may)
    });
    // SAFETY: Windows made the descriptor with LocalAlloc for the caller to free.
    unsafe { LocalFree(descriptor) };
    asked.map(|()| may != 0)
}

#[cfg(test)]
mod tests {
    use super::super::{Container, OwnAccess};
    use super::*;

    #[test]
    fn a_jail_with_any_part_missing_is_not_whole() {
        let all = Applied {
            app_container: true,
            less_privileged: true,
            no_network: true,
            no_win32k_calls: true,
            no_dynamic_code: true,
            no_child_processes: true,
        };
        assert!(all.whole() && all.contained());
        let without_a_part_of_the_container = [
            Applied { app_container: false, ..all },
            Applied { less_privileged: false, ..all },
            Applied { no_network: false, ..all },
        ];
        for less in without_a_part_of_the_container {
            assert!(!less.whole() && !less.contained(), "{less:?}");
        }
        // These a process can take from itself, in a container or not.
        let without_another = [
            Applied { no_win32k_calls: false, ..all },
            Applied { no_dynamic_code: false, ..all },
            Applied { no_child_processes: false, ..all },
        ];
        for less in without_another {
            assert!(!less.whole() && less.contained(), "{less:?}");
        }
    }

    /// Tokens that no program was started with, as the jail starts none that has more than it should.
    #[test]
    fn a_container_with_more_than_a_jails_is_not_taken_for_one() {
        let of = |capabilities: &[&str]| {
            let container = Container::derive("guesthouse.jail-test.one").unwrap();
            let own_access = OwnAccess::new().unwrap();
            container_of(&machine::token(&container, capabilities, &[&own_access]).unwrap()).unwrap()
        };
        // Windows makes a container a less privileged one as it starts a program in it, and not before.
        assert_eq!(of(&machine::CAPABILITIES), (true, false, true));
        for network in ["internetClient", "internetClientServer", "privateNetworkClientServer"] {
            assert_eq!(of(&["hypervisorPlatform", network]), (true, false, false), "{network}");
        }
        let own = own_token(TOKEN_QUERY | TOKEN_DUPLICATE).unwrap();
        assert_eq!(container_of(&own).unwrap(), (false, false, false));
        assert!(!applied().contained() && !applied().whole());
    }
}
