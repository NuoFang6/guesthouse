// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A net helper for a VMM that can't start one, as it runs in a container that has no network and starts no
//! programs. Whoever starts the VMM starts the helper before it, in a jail of its own, and has the VMM
//! inherit its side.
//!
//! The two share the rings, and nothing else of the guest's: the VMM copies each frame between them and the
//! guest's memory. A helper that was taken over can read, change and make up the guest's traffic, and can
//! write nonsense into the rings, which the VMM checks. It gets at no memory of the guest or the VMM.

use super::super::datagrams::{GuestDatagrams, pipe};
use super::super::helper::{NetHelperProgram, NetHelperSetup, bind_forwards};
use super::super::init_net_shm;
use super::{Introduced, Shared, introduce, limited};
use crate::fd::{AsRawFd, OwnedFd, RawFd};
use crate::shm::new_event;
use crate::{NetConfig, NetHostFwd};
use guesthouse_jail::windows::{Handles, Jail, Jailed, name_handles, take_named};
use std::ffi::{OsStr, OsString};
use std::io;
use std::net::Ipv4Addr;
use std::os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle, OwnedHandle};
use std::path::Path;
use windows_sys::Win32::Foundation::HANDLE;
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
    /// The way to the guest's UDP ports for this process alone. Nothing is open on this PC for it. That of a
    /// bridged guest has ended from the start.
    pub datagrams: GuestDatagrams,
}

/// The forwards that other devices reach too, and not this PC alone. Whoever asks for them sees to the firewall,
/// which keeps others out of them until it's told not to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForOthers {
    /// Where they are listened for: every address of this PC's, unless it's a test, for which Windows would ask
    /// the user about its firewall.
    pub at: Ipv4Addr,
    /// This PC's ports of these forwards, TCP ones all of them.
    pub ports: Vec<u16>,
}

impl Default for ForOthers {
    /// None of them.
    fn default() -> Self {
        Self { at: Ipv4Addr::UNSPECIFIED, ports: Vec::new() }
    }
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
        let option = name_handles(NAMES, &handles);
        (handles.into(), option)
    }

    /// Takes the handles that `option` names, and has no child of this process inherit them.
    ///
    /// # Safety
    /// They have to be this process's for nothing but this, and may be taken only once.
    pub unsafe fn from_option(option: &str) -> io::Result<Self> {
        // SAFETY: as the caller says.
        let handles = unsafe { take_named("net helper", NAMES, option) }?;
        let [section, wake, tx_doorbell, rx_doorbell, reset, helper, lifeline] = handles;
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
    start_net_helper_for_others(program, setup, &ForOthers::default(), machine)
}

/// The same with forwards that other devices reach too.
pub fn start_net_helper_for_others(
    program: &NetHelperProgram,
    setup: &NetHelperSetup,
    for_others: &ForOthers,
    machine: u128,
) -> io::Result<StartedNetHelper> {
    let jail = if setup.host_loopback && !setup.host_only {
        Jail::for_network_with_this_pc(machine)
    } else {
        Jail::for_network(machine)
    };
    start(program, setup, for_others, None, jail)
}

/// Starts `program` as the helper of a guest that is bridged onto a network. It only passes frames between the
/// guest and `switch_port`, a card's handle as Windows' `vmsif.dll` gives one, which has to be open for
/// overlapped use. Its jail lets it at no network by itself. The guest speaks as `mac` alone, and gets its
/// address from the network. Whoever has the handle keeps it for as long as the helper runs.
pub fn start_bridged_helper(
    program: &NetHelperProgram,
    mac: [u8; 6],
    mtu: u32,
    switch_port: BorrowedHandle<'_>,
    machine: u128,
) -> io::Result<StartedNetHelper> {
    let setup = NetHelperSetup { mac, mtu, host_loopback: false, host_only: false, host_fwds: Vec::new() };
    let switch_port = RawFd::Handle(switch_port.as_raw_handle() as isize);
    start(program, &setup, &ForOthers::default(), Some(switch_port), Jail::for_helper("bridge", machine))
}

fn start(
    program: &NetHelperProgram,
    setup: &NetHelperSetup,
    for_others: &ForOthers,
    switch_port: Option<RawFd>,
    jail: Jail,
) -> io::Result<StartedNetHelper> {
    let config = NetConfig { mac: setup.mac, num_queues: 1, mtu: setup.mtu, ..NetConfig::default() };
    let init = init_net_shm(Path::new(""), &config)?;
    let forwards = bind_forwards(&setup.host_fwds, for_others)?;
    let bound = setup.host_fwds.iter().zip(forwards.bound_ports());
    let host_fwds = bound.map(|(fwd, (port, _))| NetHostFwd { host_port: *port, ..*fwd }).collect();
    let setup = NetHelperSetup { mac: init.mac, mtu: init.mtu, host_fwds, ..setup.clone() };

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
    let ((its_from, to_guest), (from_guest, its_to)) = (pipe()?, pipe()?);
    let [its_from, its_to] = [its_from, its_to].map(OwnedFd::Handle);
    let shared = Shared {
        section: init.shm.as_raw_fd(),
        wake: wake.as_raw_fd(),
        tx_doorbell: tx_doorbell.as_raw_fd(),
        rx_doorbell: rx_doorbell.as_raw_fd(),
        switch_port,
        // A bridged guest has an address of its own for them.
        datagrams: switch_port.is_none().then(|| [its_from.as_raw_fd(), its_to.as_raw_fd()]),
    };
    let process: HANDLE = helper.as_handle().as_raw_handle().cast();
    let sockets = forwards.shared_with(helper.id())?;
    // The sockets stay open here until the helper has its own.
    let Introduced { lifeline, reset, ports } = introduce(process, input, output, &setup, &shared, sockets)?;
    drop(forwards);
    // The helper has its own of these too. Its end shows only once nobody else has any.
    drop((its_from, its_to));
    let datagrams = GuestDatagrams::over(from_guest, to_guest)?;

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
    Ok(StartedNetHelper { helper, ports, for_vmm, datagrams })
}
