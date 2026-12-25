//! What a jail gives the program that has the graphics card copy a guest's screen. The one that starts the guest's
//! other programs starts it too, and it has the same jail as those (`gpu_program.rs`), and a token for the
//! registry, where AMD's driver reads its settings as it starts, and Windows how to check a signature, as NVIDIA's asks
//! for that of its own files first. The token is for one of its threads and for that time only, see
//! [`super::registry`].

use super::machine::{self, Capability};
use super::own_access::OwnAccess;
use super::{Container, Jail, Runs, check};
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Security::{
    DuplicateTokenEx, SecurityImpersonation, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_IMPERSONATE,
    TOKEN_QUERY, TokenImpersonation,
};

/// Windows' name for being let at the registry's keys that it opens to packages, to read them. The starter has it.
const REGISTRY: &str = "registryRead";
/// TOKEN_QUERY, as Windows writes it in an access list.
const ASKED: &str = "0x8";
/// Its container's name below the starter's. A program's is a number.
const NAME: &str = "copier";

impl Jail {
    /// A jail for what copies the screen of a guest. Only a program in the jail of [`Jail::for_gpu_starter`] can start
    /// it, and there may be one of it at a time.
    pub fn for_gpu_copier() -> Self {
        Jail { runs: Runs::GpuCopier, ..Jail::new(NAME) }
    }
}

/// The program's token once more, for a thread, and with the registry. It's only good to be put on and to be asked
/// what it is. By its access list the program may ask that too: Windows' cryptography does as it's used.
pub(super) fn token_with_registry(container: &Container) -> io::Result<OwnedHandle> {
    let own = super::own_token(TOKEN_DUPLICATE | TOKEN_ASSIGN_PRIMARY | TOKEN_QUERY)?;
    let registry = Capability::named(REGISTRY)?;
    let token = machine::contained(&own, container, &mut [registry.enabled()])?;
    let (access, mut for_thread): (u32, HANDLE) = (TOKEN_IMPERSONATE | TOKEN_QUERY, null_mut());
    let (level, kind) = (SecurityImpersonation, TokenImpersonation);
    let asked = OwnAccess::with_rights(&machine::text(container.sid)?, ASKED)?;
    let list = asked.attributes();
    // SAFETY: the token is open, the list outlives the call, and `for_thread` is a place for a handle.
    check(unsafe { DuplicateTokenEx(token.as_raw_handle(), access, &list, level, kind, &mut for_thread) })?;
    // SAFETY: DuplicateTokenEx gave the handle to this process, to own.
    Ok(unsafe { OwnedHandle::from_raw_handle(for_thread) })
}
