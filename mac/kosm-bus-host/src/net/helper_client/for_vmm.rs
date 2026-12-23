// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A net helper for a VMM that can't start one, as it runs in a container that has no network and starts no
//! programs. Whoever starts the VMM starts the helper before it, in a jail of its own, and has the VMM
//! inherit its side.
//!
//! The two share the rings, and nothing else of the guest's: the VMM copies each frame between them and the
//! guest's memory. A helper that was taken over can read, change and make up the guest's traffic, and can
//! write nonsense into the rings, which the VMM checks. It gets at no memory of the guest or the VMM.

use super::super::helper::{NetHelperProgram, NetHelperSetup, bind_forwards};
use super::super::init_net_shm;
use super::{Introduced, Shared, introduce, limited};
use crate::fd::{AsRawFd, OwnedFd};
use crate::shm::new_event;
use crate::{NetConfig, NetHostFwd};
use guesthouse_jail::windows::{Handles, Jail, Jailed};
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::windows::io::{AsHandle, AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use windows_sys::Win32::Foundation::{HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation};
use windows_sys::Win32::System::Memory::{SECTION_MAP_READ, SECTION_MAP_WRITE};
use windows_sys::Win32::System::Threading::{
    EVENT_MODIFY_STATE, PROCESS_SYNCHRONIZE, SYNCHRONIZATION_SYNCHRONIZE,
};

/// A helper that runs, for a VMM that is still to be started.
pub struct StartedNetHelper {
    /// It ends when the VMM has gone. One that was taken over may not, so this has to be dropped then, which
    /// ends it in any case.
    pub helper: Jailed,
    /// The ports of this PC that lead to the guest, in the setup's order, and whether each is a UDP one.
    pub ports: Vec<(u16, bool)>,
    pub for_vmm: NetHelperHandles,
}

/// The VMM's side of a helper: handles of this process, each good for no more than the VMM needs. The VMM
/// takes them over with [`NetHelperFrameBridge::adopt`](crate::net::NetHelperFrameBridge::adopt). No other process may keep a copy, as the helper
/// runs for as long as somebody has the lifeline.
#[derive(Debug)]
pub struct NetHelperHandles {
    pub(in crate::net) section: OwnedHandle,
    pub(in crate::net) wake: OwnedHandle,
    pub(in crate::net) tx_doorbell: OwnedHandle,
    pub(in crate::net) rx_doorbell: OwnedHandle,
    pub(in crate::net) reset: OwnedHandle,
    /// Only good for waiting for its end.
    pub(in crate::net) helper: OwnedHandle,
    pub(in crate::net) lifeline: OwnedHandle,
}

/// As an option of the VMM has them, in the order of [`NetHelperHandles`].
const NAMES: [&str; 7] = ["section", "wake", "tx_doorbell", "rx_doorbell", "reset", "helper", "lifeline"];

impl NetHelperHandles {
    /// The handles that the VMM has to inherit, and what its option says of them. A handle that is inherited
    /// has the same number there.
    pub fn into_parts(self) -> (Vec<OwnedHandle>, String) {
        let Self { section, wake, tx_doorbell, rx_doorbell, reset, helper, lifeline } = self;
        let handles = [section, wake, tx_doorbell, rx_doorbell, reset, helper, lifeline];
        let words = NAMES.iter().zip(&handles).map(|(name, handle)| {
            let number = handle.as_raw_handle() as usize;
            format!("{name}={number}")
        });
        let option = words.collect::<Vec<_>>().join(",");
        (handles.into(), option)
    }

    /// Takes the handles that `option` names, and has no child of this process inherit them.
    ///
    /// # Safety
    /// They have to be this process's for nothing but this, and may be taken only once.
    pub unsafe fn from_option(option: &str) -> io::Result<Self> {
        let invalid = |why: String| io::Error::new(io::ErrorKind::InvalidInput, why);
        let mut numbers = [0usize; NAMES.len()];
        for word in option.split(',') {
            let known = word.split_once('=').and_then(|(name, number)| {
                let place = NAMES.iter().position(|known| *known == name)?;
                Some((place, number.parse().ok().filter(|number| *number != 0)?))
            });
            let Some((place, number)) = known else {
                return Err(invalid(format!("{word:?} names no handle of a net helper")));
            };
            if numbers.contains(&number) || numbers[place] != 0 {
                return Err(invalid(format!("{word:?} is there twice")));
            }
            numbers[place] = number;
        }
        if let Some(missing) = numbers.iter().position(|number| *number == 0) {
            return Err(invalid(format!("the net helper's {} is missing", NAMES[missing])));
        }
        for (name, number) in NAMES.iter().zip(numbers) {
            // SAFETY: no memory is passed, and Windows checks the handle.
            if unsafe { SetHandleInformation(number as HANDLE, HANDLE_FLAG_INHERIT, 0) } == 0 {
                let error = io::Error::last_os_error();
                return Err(io::Error::new(error.kind(), format!("the net helper's {name}: {error}")));
            }
        }
        // SAFETY: the handle is open, as it was just changed, and the caller says that it is for this.
        let take = |number: usize| unsafe { OwnedHandle::from_raw_handle(number as _) };
        let [section, wake, tx_doorbell, rx_doorbell, reset, helper, lifeline] = numbers.map(take);
        Ok(Self { section, wake, tx_doorbell, rx_doorbell, reset, helper, lifeline })
    }
}

/// Starts `program` as the net helper of the machine with this id, in a jail, and waits until its network
/// runs. The id is the one that [`Jail::for_machine`] gets.
///
/// The forwards' ports are opened here, as Windows lets nobody in to one that a container opened. A guest
/// that may reach this PC has its helper without a container, see [`Jail::for_network_with_this_pc`].
pub fn start_net_helper(
    program: &NetHelperProgram,
    setup: &NetHelperSetup,
    machine: u128,
) -> io::Result<StartedNetHelper> {
    let config = NetConfig { mac: setup.mac, num_queues: 1, mtu: setup.mtu, ..NetConfig::default() };
    let init = init_net_shm(Path::new(""), &config)?;
    let forwards = bind_forwards(&setup.host_fwds)?;
    let bound = setup.host_fwds.iter().zip(forwards.bound_ports());
    let host_fwds = bound.map(|(fwd, (port, _))| NetHostFwd { host_port: *port, ..*fwd }).collect();
    let setup = NetHelperSetup { mac: init.mac, mtu: init.mtu, host_fwds, ..setup.clone() };

    let jail = if setup.host_loopback && !setup.host_only {
        Jail::for_network_with_this_pc(machine)
    } else {
        Jail::for_network(machine)
    };
    let (its_input, input) = io::pipe()?;
    let (output, its_output) = io::pipe()?;
    let handles = Handles {
        stdin: Some(its_input.into()),
        stdout: Some(its_output.into()),
        // A program without a console has none.
        stderr: io::stderr().as_handle().try_clone_to_owned().ok(),
    };
    let arguments: Vec<&OsStr> = program.arguments.iter().map(OsString::as_os_str).collect();
    let helper = jail
        .spawn(&program.path, &arguments, handles)
        .map_err(|err| io::Error::new(err.kind(), format!("starting the net helper: {err}")))?;

    let event = || new_event().map(OwnedFd::Handle);
    let (wake, tx_doorbell, rx_doorbell) = (event()?, event()?, event()?);
    let shared = Shared {
        section: init.shm.as_raw_fd(),
        wake: wake.as_raw_fd(),
        tx_doorbell: tx_doorbell.as_raw_fd(),
        rx_doorbell: rx_doorbell.as_raw_fd(),
    };
    let process: HANDLE = helper.as_handle().as_raw_handle().cast();
    let sockets = forwards.shared_with(helper.id())?;
    // The sockets stay open here until the helper has its own.
    let Introduced { lifeline, reset, ports } = introduce(process, input, output, &setup, &shared, sockets)?;
    drop(forwards);

    let of = |fd: &OwnedFd, rights| limited(fd.as_raw_fd().handle(), rights);
    let for_vmm = NetHelperHandles {
        section: limited(shared.section.handle(), SECTION_MAP_READ | SECTION_MAP_WRITE)?,
        wake: of(&wake, SYNCHRONIZATION_SYNCHRONIZE | EVENT_MODIFY_STATE)?,
        tx_doorbell: of(&tx_doorbell, EVENT_MODIFY_STATE)?,
        rx_doorbell: of(&rx_doorbell, EVENT_MODIFY_STATE)?,
        reset: of(&reset, EVENT_MODIFY_STATE)?,
        helper: limited(process, PROCESS_SYNCHRONIZE)?,
        lifeline: limited(lifeline.as_raw_handle().cast(), SYNCHRONIZATION_SYNCHRONIZE)?,
    };
    Ok(StartedNetHelper { helper, ports, for_vmm })
}
