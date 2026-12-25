//! What a jail gives the programs that use the graphics card for those of a guest, one for each, and the one that
//! starts them. Whoever runs the guest has given up starting programs by the time that it needs one.
//!
//! Windows' graphics kernel is reached by win32k calls, so these programs may make them. They get a desktop of their
//! machine's instead of the user's (`desktop.rs`), and the job's limits hold, so each reaches no window but its own.
//!
//! The starter has what Windows asks for to start them: it may start programs, its job has room for as many as there
//! may be, it has Windows' capability `registryRead`, and it may make win32k calls, as Windows passes a ban on to
//! every program that one starts. The limits for a desktop are in each program's own job. It's on the same desktop,
//! and it reads nothing that a guest sends.
//!
//! Each program has a container of its own, so what it makes under a name is closed to the others, the machine's and
//! another machine's alike. The container is below that of the starter, as Windows lets a program in a container start
//! one in no other. As with a [machine's](super::machine), nothing of any of them is kept in the registry, where it
//! would stay after a crash.

use super::desktop::Desktop;
use super::own_access::OwnAccess;
use super::{
    Container, Jail, Runs, access, check, check_hresult, machine, own_token, token_information, wide,
};
use std::ffi::OsStr;
use std::io;
use std::os::windows::io::OwnedHandle;
use std::path::Path;
use std::ptr::null_mut;
use windows_sys::Win32::Security::Isolation::DeriveRestrictedAppContainerSidFromAppContainerSidAndRestrictedName;
use windows_sys::Win32::Security::{
    AllocateAndInitializeSid, SID_IDENTIFIER_AUTHORITY, TOKEN_APPCONTAINER_INFORMATION, TOKEN_ASSIGN_PRIMARY,
    TOKEN_DUPLICATE, TOKEN_QUERY, TokenAppContainerSid,
};
use windows_sys::Win32::Storage::FileSystem::{FILE_GENERIC_EXECUTE, FILE_GENERIC_READ};

/// What the programs may do on their machine's desktop, as Windows writes it in an access list: read and write its
/// objects (DESKTOP_READOBJECTS and DESKTOP_WRITEOBJECTS). Without either, Windows' library for drawing doesn't load.
///
/// They get no more than that: not to say who may open the desktop, and not to make a window or a menu.
const ON_THE_DESKTOP: &str = "0x81";

/// What they may do in a station that is only their machine's: what every container may in the user's, by the access list
/// that Windows gives that one.
const IN_THE_STATION: &str = "0x20327";

/// Without it Windows refuses each start that a less privileged container asks for.
const STARTS_PROGRAMS: [&str; 1] = ["registryRead"];

impl Jail {
    /// A jail for the program that starts those of [`Jail::for_gpu_program`] for the guest of `machine`, at most
    /// `most` at a time. The machine's number is one that no other on this PC has while this one runs. All of them
    /// end when this one does, or whoever started it, who can't be in a container.
    ///
    /// Windows holds each of the programs to this jail's memory limit too.
    pub fn for_gpu_starter(machine: u128, most: u32) -> Self {
        Jail { runs: Runs::GpuStarter { most }, ..Jail::new(&container_name(machine)) }
    }

    /// A jail for what uses the graphics card for the program `program` of a guest. Only a program in the jail of
    /// [`Jail::for_gpu_starter`] can start it, and no two of a machine with the same number may run at once.
    pub fn for_gpu_program(program: u32) -> Self {
        Jail { runs: Runs::GpuProgram, ..Jail::new(&format!("{program:08x}")) }
    }
}

/// Windows takes no name longer than 64 characters, and one from its Store has a `_` in it.
fn container_name(machine: u128) -> String {
    format!("guesthouse.gpu.{machine:032x}")
}

/// The starter's token, and the desktop of the programs. The token is let at it too, as Windows refuses their start
/// otherwise.
pub(super) fn for_starter(
    container: &Container,
    own_access: &OwnAccess,
) -> io::Result<(OwnedHandle, Desktop)> {
    let sid = machine::text(container.sid)?;
    let capability = desktops_capability(&sid)?;
    let programs = OwnAccess::with_rights(&capability, ON_THE_DESKTOP)?;
    let in_the_station = OwnAccess::with_rights(&capability, IN_THE_STATION)?;
    let desktop = Desktop::new(&format!("guesthouse.{sid}"), &programs, &in_the_station)?;
    Ok((machine::token(container, &STARTS_PROGRAMS, &[own_access, &programs])?, desktop))
}

/// A program's token, for the starter.
pub(super) fn for_program(container: &Container) -> io::Result<OwnedHandle> {
    let own = own_token(TOKEN_DUPLICATE | TOKEN_ASSIGN_PRIMARY | TOKEN_QUERY)?;
    let desktop = OwnAccess::naming(&desktops_capability(&own_container(&own)?)?)?;
    machine::contained(&own, container, &mut [desktop.capability()])
}

/// The capability that the machine's desktop is open to, which only the starter and the programs have. In the form of
/// those that Windows makes of a name, which have one number more than a container.
fn desktops_capability(starter: &str) -> io::Result<String> {
    let numbers = starter.strip_prefix("S-1-15-2-").ok_or_else(not_in_one)?;
    Ok(format!("S-1-15-3-1024-{numbers}-0"))
}

fn not_in_one() -> io::Error {
    io::Error::other("only a program in a container can start one for the graphics card")
}

/// The SID of the container that the token is in.
fn own_container(token: &OwnedHandle) -> io::Result<String> {
    super::applied::container_sid(token)?.ok_or_else(not_in_one)
}

/// The container below this process's own that has this name there.
pub(super) fn below_own(name: &str) -> io::Result<Container> {
    let found = token_information(&own_token(TOKEN_QUERY)?, TokenAppContainerSid)?;
    // SAFETY: Windows filled the buffer with this structure.
    let own = unsafe { (*found.as_ptr().cast::<TOKEN_APPCONTAINER_INFORMATION>()).TokenAppContainer };
    if own.is_null() {
        return Err(not_in_one());
    }
    let name = wide(OsStr::new(name))?;
    let mut sid = null_mut();
    // SAFETY: the SID is behind the structure in the buffer, the name ends in a zero, and `sid` is a place for one.
    check_hresult(unsafe {
        DeriveRestrictedAppContainerSidFromAppContainerSidAndRestrictedName(own, name.as_ptr(), &mut sid)
    })?;
    Ok(Container { sid })
}

/// Lets every container that is as closed as these start `program`. A line for each would make the program's access
/// list longer with every start. An installed program is open to them by its folder, and its list is an
/// administrator's to change. Where somebody has denied it to them, that stays, and none starts.
pub(super) fn let_run(program: &Path) -> io::Result<()> {
    let all = all_restricted()?;
    let line = access::Line::AlsoOf(all.bytes(), FILE_GENERIC_READ | FILE_GENERIC_EXECUTE);
    match access::set_for_program(program, line) {
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => Ok(()),
        done => done,
    }
}

/// The group of all containers that Windows lets at its own libraries and little else, S-1-15-2-2.
fn all_restricted() -> io::Result<Container> {
    let packages = SID_IDENTIFIER_AUTHORITY { Value: [0, 0, 0, 0, 0, 15] };
    let mut sid = null_mut();
    // SAFETY: two numbers are given, as said, and `sid` is a place for the SID.
    check(unsafe { AllocateAndInitializeSid(&packages, 2, 2, 2, 0, 0, 0, 0, 0, 0, &mut sid) })?;
    Ok(Container { sid })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_machines_starter_has_a_container_and_a_desktop_of_its_own() {
        assert!(container_name(u128::MAX).len() <= 64);
        let sid = |machine| Jail::for_gpu_starter(machine, 1).sid().unwrap();
        assert_ne!(sid(1), sid(1 << 127 | 1));
        let capability = desktops_capability(&sid(1)).unwrap();
        assert_eq!(capability.split('-').count(), 13, "as many numbers as Windows' own have: {capability}");
        assert_ne!(capability, desktops_capability(&sid(2)).unwrap());
    }

    #[test]
    fn a_program_that_is_in_no_container_cannot_start_one_for_the_card() {
        let refused = Jail::for_gpu_program(1).sid().unwrap_err();
        assert!(refused.to_string().contains("only a program in a container"), "{refused}");
    }
}
