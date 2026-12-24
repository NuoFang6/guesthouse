//! What a jail gives a guest's network, which talks to the outside for the guest and gets every packet that
//! the guest makes up. Whoever takes it over has the guest's network and should have nothing else.
//!
//! It has a container for each machine, as [`machine`](super::machine) has, with the network's capabilities in place of the
//! hypervisor's. It opens no file of the user's, sees no other program and starts none. Windows keeps such a
//! container off this PC: nothing that listens here hears from it, and what it listens on hears from nobody.
//! So whoever starts it opens the ports that lead to the guest and hands it the sockets, for which that
//! doesn't hold. Pings are Windows' own, which no container may ask for.
//!
//! A guest that may reach this PC can't have its network in a container then. That one runs as the user with
//! as little of the user as Windows takes away without one: what it opens has to be there for everybody or
//! for every user of the PC, and it changes nothing that isn't there for a program of low integrity.

use super::{Jail, Runs, check, own_token};
use std::io;
use std::mem::size_of;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Security::{
    CreateRestrictedToken, CreateWellKnownSid, DISABLE_MAX_PRIVILEGE, SECURITY_MAX_SID_SIZE,
    SID_AND_ATTRIBUTES, SetTokenInformation, TOKEN_ADJUST_DEFAULT, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE,
    TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TokenIntegrityLevel, WELL_KNOWN_SID_TYPE,
    WinBuiltinAdministratorsSid, WinBuiltinUsersSid, WinLowLabelSid, WinRestrictedCodeSid, WinWorldSid,
};

/// The internet and the network that the PC is at home in, both as a client. Windows' library for sockets
/// reads the registry when it starts, and doesn't start without the third.
pub(super) const CAPABILITIES: [&str; 3] = ["internetClient", "privateNetworkClientServer", "registryRead"];
/// Room for the buffers of a few hundred connections.
const MEMORY: usize = 512 << 20;
/// Who else has to be let at a thing that a program without a container opens, beside the user: everybody,
/// every user, or restricted programs.
const ALSO: [WELL_KNOWN_SID_TYPE; 3] = [WinWorldSid, WinBuiltinUsersSid, WinRestrictedCodeSid];
/// In `SID_AND_ATTRIBUTES`, for an integrity level, as in Windows' SDK.
const SE_GROUP_INTEGRITY: u32 = 0x20;

type Sid = [u32; SECURITY_MAX_SID_SIZE as usize / size_of::<u32>()];

fn known(which: WELL_KNOWN_SID_TYPE) -> io::Result<Sid> {
    let mut sid = Sid::default();
    let mut size = SECURITY_MAX_SID_SIZE;
    // SAFETY: the buffer is as long as said, which is enough for any SID.
    check(unsafe { CreateWellKnownSid(which, null_mut(), sid.as_mut_ptr().cast(), &mut size) })?;
    Ok(sid)
}

fn entry(sid: &mut Sid, attributes: u32) -> SID_AND_ATTRIBUTES {
    SID_AND_ATTRIBUTES { Sid: sid.as_mut_ptr().cast(), Attributes: attributes }
}

impl Jail {
    /// A jail for the network of the machine `id`, see [`Jail::for_machine`]. It reaches other computers, and
    /// this PC only through sockets that it is given.
    pub fn for_network(id: u128) -> Self {
        let name = format!("guesthouse.network.{id:032x}");
        Jail { runs: Runs::Network, ..Jail::new(&name).memory_limit(MEMORY) }
    }

    /// The same for a guest that may reach what listens on this PC. It isn't in a container.
    pub fn for_network_with_this_pc(id: u128) -> Self {
        Jail { runs: Runs::NetworkWithThisPc, ..Self::for_network(id) }
    }
}

/// The token of one that isn't in a container. Windows starts a program with it only if it's made of this
/// process's own in a single step.
pub(super) fn token_with_this_pc() -> io::Result<OwnedHandle> {
    let own = own_token(TOKEN_DUPLICATE | TOKEN_ASSIGN_PRIMARY | TOKEN_QUERY | TOKEN_ADJUST_DEFAULT)?;
    let mut administrators = known(WinBuiltinAdministratorsSid)?;
    let mut also = ALSO.map(known).into_iter().collect::<io::Result<Vec<Sid>>>()?;
    let denied = [entry(&mut administrators, 0)];
    let also: Vec<_> = also.iter_mut().map(|sid| entry(sid, 0)).collect();
    let mut token: HANDLE = null_mut();
    // SAFETY: the token is open, both lists have as many entries as said, and `token` is a place for a handle.
    check(unsafe {
        CreateRestrictedToken(
            own.as_raw_handle(),
            DISABLE_MAX_PRIVILEGE,
            denied.len() as u32,
            denied.as_ptr(),
            0,
            null(),
            also.len() as u32,
            also.as_ptr(),
            &mut token,
        )
    })?;
    // SAFETY: CreateRestrictedToken gave the handle to this process, to own.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };

    let mut low = known(WinLowLabelSid)?;
    let label = TOKEN_MANDATORY_LABEL { Label: entry(&mut low, SE_GROUP_INTEGRITY) };
    let size = (size_of_val(&label) + size_of_val(&low)) as u32;
    // SAFETY: the token is open, and the label and the SID that it points to are readable.
    check(unsafe {
        SetTokenInformation(token.as_raw_handle(), TokenIntegrityLevel, (&raw const label).cast(), size)
    })?;
    Ok(token)
}
