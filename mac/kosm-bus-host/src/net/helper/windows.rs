// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The net helper of a Windows host: the NAT in a process of its own, so that the one with the guest's
//! memory needs no network and never looks into a packet. For a guest that is bridged onto a network, it's
//! what passes its frames on and holds it to its own card's address.
//!
//! It is the same program started again, by the process whose guest it serves and for that guest only. There
//! is no socket or pipe with a name that another program could find. What it needs comes over its standard
//! input, with the numbers of handles that were put into it, and its first line of output says how it went.
//! It ends when that input does, so it never outlives the machine.

use super::bridged::{BridgedBackend, BridgedNetEngine};
use super::datagrams;
use super::guard::Guarded;
use super::helper_client::ForOthers;
use super::nat::{NetEngine, NetEnvironment, NetStats, PreboundHostFwds};
use super::reach::Reach;
use super::ring::NetRingSet;
use super::switch_port::SwitchPort;
use crate::fd::{AsRawFd, OwnedFd};
use crate::shm::{Doorbell, PipePair, ShmRegion, drain_doorbell_fd, kick_doorbell_fd};
use crate::{ClockOffsetHandler, HostCallbacks, NetConfig, NetHostFwd, RaiseMsixHandler};
use guesthouse_kosm_bus_proto::{
    KOSM_BUS_BAR4_NET_SIZE, KOSM_NET_MAX_DOORBELL_QUEUES, net_arena_size_for_queues, net_rx_queue,
    net_tx_queue,
};
use smoltcp::wire::EthernetAddress;
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
use windows_sys::Win32::System::Threading::{INFINITE, WaitForSingleObject};

/// What each line for the other process begins with, as a test's own output comes the same way.
pub(super) const ANSWER: &str = "guesthouse-net-helper: ";
const READY: &str = "ready";
const FAILED: &str = "failed ";
/// More than a forward for every port takes.
const MOST_SETUP: u32 = 4 * 1024 * 1024;
/// The one ring pair a virtio card has.
const QUEUES: u16 = 1;

/// A program that ends up in [`run_net_helper`] when it is started like this.
#[derive(Clone, Debug)]
pub struct NetHelperProgram {
    pub path: PathBuf,
    pub arguments: Vec<OsString>,
}

/// What a guest's network is to be.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetHelperSetup {
    pub mac: [u8; 6],
    pub mtu: u32,
    /// The guest may reach what listens on this PC, its loopback included.
    pub host_loopback: bool,
    /// The guest reaches nothing by itself, and only answers what the forwards bring it.
    pub host_only: bool,
    /// From a port of `127.0.0.1`, or from one that Windows picks for port 0.
    pub host_fwds: Vec<NetHostFwd>,
}

/// The handles both processes have, by their numbers in the helper.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SharedHandles {
    pub(super) section: usize,
    /// Set by the helper when the other side has something to do.
    pub(super) wake: usize,
    pub(super) tx_doorbell: usize,
    pub(super) rx_doorbell: usize,
    pub(super) reset: usize,
    /// The guest's card on a virtual switch, if it's bridged onto a network. It has no NAT then.
    pub(super) switch_port: Option<usize>,
    /// Where datagrams for the guest come from and where its answers go, see [`super::datagrams`], or 0 without.
    pub(super) for_guest: usize,
    pub(super) from_guest: usize,
}

fn invalid(what: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.into())
}

/// The setup as the helper reads it: its length, then words with a name each. With `sockets`, there is one
/// for each forward, in their order.
pub(super) fn write_setup(
    to: &mut impl Write,
    setup: &NetHelperSetup,
    handles: SharedHandles,
    sockets: &[String],
) -> io::Result<()> {
    let SharedHandles { section, wake, tx_doorbell, rx_doorbell, reset, switch_port, for_guest, from_guest } =
        handles;
    let mut mac = [0u8; 8];
    mac[2..].copy_from_slice(&setup.mac);
    let mac = u64::from_be_bytes(mac);
    let mut text = format!(
        "mac={mac} mtu={} host_loopback={} host_only={} section={section} wake={wake} \
         tx_doorbell={tx_doorbell} rx_doorbell={rx_doorbell} reset={reset} \
         for_guest={for_guest} from_guest={from_guest}",
        setup.mtu,
        u8::from(setup.host_loopback),
        u8::from(setup.host_only),
    );
    if let Some(port) = switch_port {
        text.push_str(&format!(" switch_port={port}"));
    }
    for NetHostFwd { host_port, guest_port, udp } in &setup.host_fwds {
        let kind = if *udp { "udp" } else { "tcp" };
        text.push_str(&format!(" {kind}={host_port}:{guest_port}"));
    }
    for socket in sockets {
        text.push_str(&format!(" socket={socket}"));
    }
    let len = u32::try_from(text.len()).ok().filter(|len| *len <= MOST_SETUP);
    let len = len.ok_or_else(|| invalid("the net helper's setup is too long"))?;
    to.write_all(&len.to_le_bytes())?;
    to.write_all(text.as_bytes())?;
    to.flush()
}

fn read_setup(from: &mut impl Read) -> io::Result<(NetHelperSetup, SharedHandles, Vec<String>)> {
    let mut len = [0u8; 4];
    from.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len);
    if len > MOST_SETUP {
        return Err(invalid("the net helper's setup is too long"));
    }
    let mut text = vec![0u8; len as usize];
    from.read_exact(&mut text)?;
    let text = String::from_utf8(text).map_err(|_| invalid("the net helper's setup is not text"))?;

    let mut setup =
        NetHelperSetup { mac: [0; 6], mtu: 0, host_loopback: false, host_only: false, host_fwds: Vec::new() };
    let mut handles = SharedHandles {
        section: 0,
        wake: 0,
        tx_doorbell: 0,
        rx_doorbell: 0,
        reset: 0,
        switch_port: None,
        for_guest: 0,
        from_guest: 0,
    };
    let mut sockets = Vec::new();
    for word in text.split_ascii_whitespace() {
        let wrong = || invalid(format!("the net helper doesn't understand {word:?}"));
        let (name, value) = word.split_once('=').ok_or_else(wrong)?;
        if let "tcp" | "udp" = name {
            let (host, guest) = value.split_once(':').ok_or_else(wrong)?;
            setup.host_fwds.push(NetHostFwd {
                host_port: host.parse().map_err(|_| wrong())?,
                guest_port: guest.parse().map_err(|_| wrong())?,
                udp: name == "udp",
            });
            continue;
        }
        if name == "socket" {
            sockets.push(value.to_owned());
            continue;
        }
        let number: u64 = value.parse().map_err(|_| wrong())?;
        let handle = usize::try_from(number).map_err(|_| wrong())?;
        match name {
            "mac" => setup.mac.copy_from_slice(&number.to_be_bytes()[2..]),
            "mtu" => setup.mtu = u32::try_from(number).map_err(|_| wrong())?,
            "host_loopback" => setup.host_loopback = number == 1,
            "host_only" => setup.host_only = number == 1,
            "section" => handles.section = handle,
            "wake" => handles.wake = handle,
            "tx_doorbell" => handles.tx_doorbell = handle,
            "rx_doorbell" => handles.rx_doorbell = handle,
            "reset" => handles.reset = handle,
            "switch_port" => handles.switch_port = Some(handle),
            "for_guest" => handles.for_guest = handle,
            "from_guest" => handles.from_guest = handle,
            _ => return Err(wrong()),
        }
    }
    let SharedHandles { section, wake, tx_doorbell, rx_doorbell, reset, switch_port, .. } = handles;
    if [section, wake, tx_doorbell, rx_doorbell, reset, switch_port.unwrap_or(1)].contains(&0) {
        return Err(invalid("the net helper got no handles"));
    }
    Ok((setup, handles, sockets))
}

/// What the helper says once it runs, or can't: the ports its forwards listen on, in the setup's order.
fn answer_of(result: &io::Result<Vec<(u16, bool)>>) -> String {
    match result {
        Ok(ports) => {
            let ports =
                ports.iter().map(|(port, udp)| format!(" {port}/{}", if *udp { "udp" } else { "tcp" }));
            format!("{ANSWER}{READY}{}\n", ports.collect::<String>())
        }
        Err(err) => format!("{ANSWER}{FAILED}{}\n", err.to_string().replace(['\r', '\n'], " ")),
    }
}

/// Reads a line as [`answer_of`] writes it, without [`ANSWER`].
pub(super) fn read_answer(line: &str) -> io::Result<Vec<(u16, bool)>> {
    if let Some(why) = line.strip_prefix(FAILED) {
        return Err(io::Error::other(why.to_owned()));
    }
    let unknown = || invalid("the net helper gave no answer that makes sense");
    let ports = line.strip_prefix(READY).ok_or_else(unknown)?;
    let port = |word: &str| {
        let (port, kind) = word.split_once('/')?;
        Some((port.parse().ok()?, kind == "udp"))
    };
    ports.split_ascii_whitespace().map(port).collect::<Option<_>>().ok_or_else(unknown)
}

/// Runs a net helper for the process that started this one, until that one ends or closes this one's
/// input.
pub fn run_net_helper() -> io::Result<()> {
    let mut input = io::stdin().lock();
    let started =
        read_setup(&mut input).and_then(|(setup, handles, sockets)| start(&setup, handles, &sockets));
    let mut output = io::stdout().lock();
    output.write_all(answer_of(&started).as_bytes())?;
    output.flush()?;
    drop(output);
    started?;
    // Nothing more is said, so this only ends with the other process.
    while !matches!(input.read(&mut [0u8; 64]), Ok(0) | Err(_)) {}
    Ok(())
}

/// Takes a handle that the other process has put into this one.
fn taken(number: usize) -> OwnedFd {
    // SAFETY: the process that started this one made the handle for it, and told nobody else in here.
    OwnedFd::Handle(unsafe { OwnedHandle::from_raw_handle(number as *mut _) })
}

/// Opens the forwards, those `for_others` where other devices reach them. If that fails, the message names the
/// port, as a person has to free it.
pub(super) fn bind_forwards(forwards: &[NetHostFwd], for_others: &ForOthers) -> io::Result<PreboundHostFwds> {
    let ForOthers { at, ports } = for_others;
    let bind = |forwards: &[NetHostFwd]| PreboundHostFwds::bind_for_others(forwards, *at, ports);
    bind(forwards).map_err(|err| {
        let fails = |forward: &&NetHostFwd| bind(std::slice::from_ref(*forward)).is_err();
        match forwards.iter().find(fails) {
            Some(NetHostFwd { host_port, udp, .. }) => {
                let kind = if *udp { "UDP" } else { "TCP" };
                io::Error::new(err.kind(), format!("{kind} port {host_port} can't be forwarded: {err}"))
            }
            None => err,
        }
    })
}

type Doorbells = Arc<[Option<Doorbell>; KOSM_NET_MAX_DOORBELL_QUEUES as usize]>;
/// What runs on the thread of its own, for as long as there is a network.
type Engine = Box<dyn FnOnce() + Send>;

/// The guest's network behind an address of this PC's, and the ports that lead to the guest. By `pipes` come
/// datagrams for the guest, and its answers go, see [`datagrams`].
fn nat(
    setup: &NetHelperSetup,
    sockets: &[String],
    pipes: Option<(OwnedFd, OwnedFd)>,
    rings: NetRingSet,
    doorbells: Doorbells,
    reset_flag: Arc<AtomicBool>,
) -> io::Result<(Engine, Vec<(u16, bool)>)> {
    let reach = if setup.host_only { Reach::HostOnly } else { Reach::Anywhere };
    // A guest that may reach this PC may do so by every address it has, and needs nobody to hear of new ones.
    // Windows wouldn't tell its helper either, see `Jail::for_network_with_this_pc`.
    let environment = NetEnvironment::for_helper(reach, setup.host_loopback)?;
    let prebound = match sockets {
        [] => bind_forwards(&setup.host_fwds, &ForOthers::default())?,
        sockets => PreboundHostFwds::taken(&setup.host_fwds, sockets)?,
    };
    let ports = prebound.bound_ports().to_vec();
    let config = NetConfig {
        mac: setup.mac,
        num_queues: QUEUES,
        mtu: setup.mtu,
        host_loopback: setup.host_loopback,
        host_fwds: setup.host_fwds.clone(),
        guest_fwds: Vec::new(),
    };
    let mut engine = NetEngine::prepare_with_prebound(
        &config,
        setup.mtu,
        EthernetAddress(setup.mac),
        rings,
        Arc::clone(&doorbells),
        Arc::new(PipePair::new()?),
        reset_flag,
        Arc::new(NetStats::default()),
        prebound,
        environment,
        // A virtio card says nothing of checksums, so the guest checks them.
        true,
    )
    .map_err(|(_, err)| err)?
    .engine;
    if let Some((from, to)) = pipes {
        let arrived = move || {
            if let Some(doorbell) = &doorbells[0] {
                doorbell.kick();
            }
        };
        let (for_guest, from_guest) = datagrams::in_the_helper(from, to, arrived)?;
        engine.carry(for_guest, from_guest);
    }
    Ok((Box::new(move || _ = engine.run()), ports))
}

/// The network that `port` is on, for a guest with an address of its own there.
fn bridge(
    setup: &NetHelperSetup,
    port: OwnedFd,
    rings: NetRingSet,
    doorbells: Doorbells,
    reset_flag: Arc<AtomicBool>,
) -> io::Result<Engine> {
    let network = Guarded::new(SwitchPort::new(port, setup.mtu)?, setup.mac);
    let mtu = network.mtu();
    let engine = BridgedNetEngine::new(
        rings,
        doorbells,
        Arc::new(PipePair::new()?),
        Arc::default(),
        reset_flag,
        Arc::new(NetStats::default()),
        Box::new(network),
        mtu,
    )
    .map_err(|(_, err)| err)?;
    Ok(Box::new(move || _ = engine.run()))
}

fn start(setup: &NetHelperSetup, handles: SharedHandles, sockets: &[String]) -> io::Result<Vec<(u16, bool)>> {
    let shm = Arc::new(ShmRegion::map_fd(taken(handles.section), KOSM_BUS_BAR4_NET_SIZE as usize)?);
    let wake = taken(handles.wake);
    let mut doorbells: [Option<Doorbell>; KOSM_NET_MAX_DOORBELL_QUEUES as usize] =
        [const { None }; KOSM_NET_MAX_DOORBELL_QUEUES as usize];
    let of_queue_0 = [(net_tx_queue(0), handles.tx_doorbell), (net_rx_queue(0), handles.rx_doorbell)];
    for (queue, handle) in of_queue_0 {
        doorbells[queue.expect("queue 0") as usize] = Some(PipePair::from_event(taken(handle)));
    }

    let callbacks = HostCallbacks {
        // Both vectors mean the same to a card that looks at both rings.
        raise_msix: RaiseMsixHandler::Rust(Arc::new(move |_| kick_doorbell_fd(wake.as_raw_fd()))),
        clock_offset: ClockOffsetHandler::None,
    };
    let arena = net_arena_size_for_queues(QUEUES).expect("one queue has an arena");
    let rings = NetRingSet::from_mapped(shm, Arc::new(callbacks), QUEUES, arena);
    let reset_flag = Arc::new(AtomicBool::new(false));
    let doorbells = Arc::new(doorbells);
    let (engine, ports) = match handles.switch_port {
        Some(port) => {
            (bridge(setup, taken(port), rings, Arc::clone(&doorbells), Arc::clone(&reset_flag))?, Vec::new())
        }
        None => {
            let pipes = (handles.for_guest != 0 && handles.from_guest != 0)
                .then(|| (taken(handles.for_guest), taken(handles.from_guest)));
            nat(setup, sockets, pipes, rings, Arc::clone(&doorbells), Arc::clone(&reset_flag))?
        }
    };

    let reset = taken(handles.reset);
    thread::Builder::new().name("net-resets".to_owned()).spawn(move || {
        let reset = reset.as_raw_fd();
        // SAFETY: no memory is passed, and the handle is this thread's.
        while unsafe { WaitForSingleObject(reset.handle(), INFINITE) } == WAIT_OBJECT_0 {
            drain_doorbell_fd(reset);
            reset_flag.store(true, Ordering::Release);
            if let Some(doorbell) = &doorbells[0] {
                doorbell.kick();
            }
        }
    })?;
    thread::Builder::new().name("kosm-net-io".to_owned()).spawn(move || {
        engine();
        // Nobody stops it, so it can't go on. The other side sees this process end and takes the link away.
        eprintln!("guesthouse-net-helper: the network stopped by itself");
        std::process::exit(1);
    })?;
    Ok(ports)
}

#[cfg(test)]
#[path = "windows_tests.rs"]
pub(super) mod tests;
