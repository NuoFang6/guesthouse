//! What keeps the VMM from the rest of this PC, and what others do for it that it can't do there.
//!
//! Each machine's VMM is in a jail of its own, which lets it at the machine's files and at nothing else of the
//! user's. It can connect to nothing in there, so the guest's network is another program in another jail.
//! It can start nothing either, so a Windows guest's TPM is started beside it, in a jail of its own.
//! What serves the folders that the machine shares is started there too, and what opens them for that, with the rights
//! of the user who shares them.
//! Direct3D doesn't start in there, so the VMM puts the guest's picture in memory that it shares with the viewers.
//! Neither can it open what it's given by name, so it inherits all of this.

use super::Vmm;
use super::bridge::{Plugged, Switch};
use super::calls::Calls;
use super::shares::Shares;
#[cfg(test)]
use super::start_in;
use crate::events::Sink;
use crate::identity::MachineId;
use crate::native_vmm::{GuestNetwork, PIPES_INSIDE, Pipes, Use};
use crate::screen;
use guesthouse_folders::windows::start::Programs;
use guesthouse_frames_core::memory;
use guesthouse_hcs::handles::{Rights, copy, shared_memory};
#[cfg(test)]
use guesthouse_hcs::process::Process;
use guesthouse_jail::windows::{Handles, Jail, Jailed};
use guesthouse_relay::{Through, Way};
use guesthouse_tpm::windows::{BesideVmm, Started, open_alone};
use kosm_bus_host::NetHostFwd;
use kosm_bus_host::net::{
    ForOthers, GuestDatagrams, GuestFlow, NetHelperProgram, NetHelperSetup, StartedNetHelper,
    start_bridged_helper, start_net_helper_for_others,
};
use std::ffi::OsStr;
use std::io::{self, PipeReader};
use std::os::windows::io::{AsHandle, AsRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

/// The most that the VMM may take for itself. The guest's memory and its pictures aren't part of that.
const MEMORY: usize = 1 << 30;
/// The first word of the VMM's command line where it's to be a guest's network and nothing else.
pub(super) const NET_HELPER: &str = "net-helper";
/// The longest frame that the guest's card takes, as the VMM has it by itself.
pub(super) const MTU: u32 = 1500;
/// How long the program with a bridged machine's card may take to go once it was ended.
const PATIENCE: Duration = Duration::from_secs(10);

pub(super) enum Keeper {
    /// The machine's own.
    Jail { jail: Jail, machine: u128 },
    /// Nothing does, for what stands in for the VMM in a test.
    #[cfg(test)]
    Nothing,
}

impl Keeper {
    pub(super) fn of(machine: MachineId) -> Self {
        Keeper::Jail { jail: Jail::for_machine(machine.0, MEMORY), machine: machine.0 }
    }

    /// The machine's ID, which the containers of all that is started for it are named after.
    pub(super) fn machine(&self) -> MachineId {
        match self {
            Keeper::Jail { machine, .. } => MachineId(*machine),
            #[cfg(test)]
            Keeper::Nothing => MachineId(0),
        }
    }

    /// Whether what it starts gets at no more than it's let at. It's all that says so.
    pub(super) fn is_a_jail(&self) -> bool {
        match self {
            Keeper::Jail { .. } => true,
            #[cfg(test)]
            Keeper::Nothing => false,
        }
    }

    /// Lets the VMM at `files` each time it starts, and from now on no more at those `set_aside`, which it may
    /// have been let at before.
    pub(super) fn with(self, files: &[(PathBuf, Use)], set_aside: &[PathBuf]) -> Result<Self, String> {
        match self {
            Keeper::Jail { mut jail, machine } => {
                for file in set_aside {
                    jail.take_back(file).map_err(|error| error.to_string())?;
                }
                for (file, how) in files {
                    jail = match how {
                        Use::Reads => jail.reads(file),
                        // Its own alone. Under an ID that it lost, it would still be let at it.
                        Use::Changes => jail.changes_alone(file),
                    };
                }
                Ok(Keeper::Jail { jail, machine })
            }
            #[cfg(test)]
            Keeper::Nothing => Ok(self),
        }
    }

    /// A start's pipes, by the names that the VMM knows them by, and by those that everybody else does.
    pub(super) fn pipes(&self, name: &str, tag: &str) -> Result<(Pipes, Pipes), String> {
        match self {
            Keeper::Jail { jail, .. } => {
                let place = jail.pipe("").map_err(|error| error.to_string())?;
                Ok((Pipes::in_a_container(PIPES_INSIDE, name, tag), Pipes::in_a_container(&place, name, tag)))
            }
            #[cfg(test)]
            Keeper::Nothing => {
                let pipes = Pipes::new(crate::native_vmm::PIPES, name, tag);
                Ok((pipes.clone(), pipes))
            }
        }
    }

    /// The container that the VMM is in, for a pipe that it is to be let at.
    pub(super) fn container(&self) -> Result<Option<String>, String> {
        match self {
            Keeper::Jail { jail, .. } => jail.sid().map(Some).map_err(|error| error.to_string()),
            #[cfg(test)]
            Keeper::Nothing => Ok(None),
        }
    }

    /// Starts what the VMM needs beside it. `program` is the VMM's, and `tpm` the full TPM's with its state. What the
    /// folders' server has to say goes to `sink`.
    pub(super) fn beside(
        &self,
        program: &Path,
        (network, switch): (Option<&GuestNetwork>, Option<&dyn Switch>),
        tpm: Option<(&Path, &Path)>,
        shares: Option<&Shares>,
        calls: Option<&Calls>,
        sink: &Arc<dyn Sink>,
    ) -> Result<Beside, String> {
        match self {
            Keeper::Jail { machine, .. } => {
                let mut beside = Beside::start(program, network, switch, tpm, *machine, sink)?;
                if let Some(shares) = shares {
                    beside.share(shares, *machine, sink)?;
                }
                if let Some(calls) = calls {
                    let (handles, words) = calls
                        .start()
                        .map_err(|error| format!("The way to the guest's SSH wasn't made: {error}"))?;
                    beside.handles.extend(handles);
                    beside.words.extend(words);
                }
                Ok(beside)
            }
            #[cfg(test)]
            Keeper::Nothing => Ok(Beside::default()),
        }
    }

    /// Starts the VMM. What it says as its errors can be read.
    pub(super) fn start(
        &self,
        vmm: &Vmm,
        program: &Path,
        line: &[&OsStr],
        given: Vec<OwnedHandle>,
    ) -> Result<(Child, PipeReader), String> {
        match self {
            Keeper::Jail { jail, .. } => {
                let (errors, write) = io::pipe().map_err(|error| error.to_string())?;
                let failed = |error| format!("{} didn't start: {error}", program.display());
                let handles = Handles { stderr: Some(write.into()), ..Handles::default() };
                let started = Arc::new(jail.spawn_with(program, line, handles, given).map_err(failed)?);
                // Windows' own word for it, before anybody relies on it.
                let is_in = started.container().map_err(failed)?;
                if is_in.is_none() || is_in != self.container()? {
                    let _ = started.kill();
                    return Err(format!("{} isn't in its container, so it was ended.", program.display()));
                }
                *vmm.jailed() = Some(Arc::clone(&started));
                Ok((Child::Jailed(started), errors))
            }
            #[cfg(test)]
            Keeper::Nothing => {
                let (started, errors) = start_in(vmm, program, line)?;
                Ok((Child::Free(started), errors))
            }
        }
    }
}

/// The VMM's process.
pub(super) enum Child {
    Jailed(Arc<Jailed>),
    #[cfg(test)]
    Free(Process),
}

impl Child {
    pub(super) fn id(&self) -> u32 {
        match self {
            Child::Jailed(child) => child.id(),
            #[cfg(test)]
            Child::Free(child) => child.id(),
        }
    }

    /// Its exit code, once it has ended.
    pub(super) fn try_wait(&self) -> io::Result<Option<u32>> {
        match self {
            Child::Jailed(child) => child.try_wait(),
            #[cfg(test)]
            Child::Free(child) => child.try_wait(),
        }
    }
}

/// What is there for one process of the VMM, and goes with this. Of the network that is all of its program, as
/// one that was taken over needn't end by itself.
#[derive(Default)]
pub(super) struct Beside {
    pub(super) network: Option<Jailed>,
    /// A bridged machine's card, which that program has the frames of, and who hears of it if the program keeps it.
    plugged: Option<(Box<dyn Plugged>, Arc<dyn Sink>)>,
    /// What serves the machine's shared folders. A guest that took it over loses them with this too.
    folders: Option<Programs>,
    /// The way to remoteman in the guest, for this program alone.
    pub(super) view: Option<Through>,
    /// Where the VMM puts the guest's pictures, for each viewer to read.
    pub(super) memory: Option<Arc<OwnedHandle>>,
    /// What the VMM inherits, and what its command line says of that.
    pub(super) handles: Vec<OwnedHandle>,
    pub(super) words: Vec<String>,
    /// The last to go, as it waits for the end of all who have a handle from above. Its state is free then, for the
    /// machine's next start.
    tpm: Option<BesideVmm>,
}

impl Beside {
    /// Whether the guest had a network that has ended.
    pub(super) fn network_is_gone(&self) -> bool {
        self.network.as_ref().is_some_and(|helper| !matches!(helper.try_wait(), Ok(None)))
    }

    pub(super) fn start(
        program: &Path,
        network: Option<&GuestNetwork>,
        switch: Option<&dyn Switch>,
        tpm: Option<(&Path, &Path)>,
        machine: u128,
        sink: &Arc<dyn Sink>,
    ) -> Result<Self, String> {
        let mut beside = Self::default();
        if let Some((program, state)) = tpm {
            // The VMM isn't let at the state, and isn't told where it is.
            let (tpm, for_vmm) = open_alone(state)
                .and_then(|state| guesthouse_tpm::windows::start(program, state))
                .and_then(Started::for_vmm)
                .map_err(|error| format!("The machine's TPM didn't start: {error}"))?;
            beside.tpm = Some(tpm);
            let (handles, option) = for_vmm.into_parts();
            beside.handles.extend(handles);
            beside.words.extend(["--tpm-handles".to_owned(), option]);
        }
        if let Some(network) = network {
            let program = NetHelperProgram { path: program.to_owned(), arguments: vec![NET_HELPER.into()] };
            let started = match &network.bridge {
                None => start_network(&program, network, machine),
                Some(adapter) => {
                    let switch = switch.ok_or("This PC has no switch to bridge the machine with.")?;
                    let plugged = switch.plug(adapter, MachineId(machine), network.mac, sink.as_ref())?;
                    let started = start_bridged_helper(&program, network.mac, MTU, plugged.card(), machine);
                    beside.plugged = Some((plugged, Arc::clone(sink)));
                    started
                }
            };
            let started = started.map_err(|error| format!("The guest's network didn't start: {error}"))?;
            beside.network = Some(started.helper);
            // A bridged guest has an address of its own on the network.
            beside.view = network.bridge.is_none().then(|| to_remoteman(started.datagrams));
            let (handles, option) = started.for_vmm.into_parts();
            beside.handles.extend(handles);
            beside.words.extend(["--net-helper-handles".to_owned(), option]);
        }
        let shared = |error| format!("The memory for the guest's picture wasn't made: {error}");
        let memory = shared_memory(memory::SIZE).map_err(shared)?;
        let its_own = copy(memory.as_handle(), Rights::ReadAndWrite).map_err(shared)?;
        beside.words.extend(["--frame-memory".to_owned(), (its_own.as_raw_handle() as usize).to_string()]);
        beside.handles.push(its_own);
        beside.memory = Some(Arc::new(memory));
        Ok(beside)
    }

    fn share(&mut self, shares: &Shares, machine: u128, sink: &Arc<dyn Sink>) -> Result<(), String> {
        let (programs, handles, words) = shares
            .start(machine, sink)
            .map_err(|error| format!("The machine's shared folders didn't start: {error}"))?;
        self.folders = Some(programs);
        self.handles.extend(handles);
        self.words.extend(words);
        Ok(())
    }
}

/// Each device that the relay lets in, as the guest's network carries it.
struct Device(GuestFlow);

impl Way for Device {
    fn send(&self, data: &[u8]) -> io::Result<()> {
        self.0.send(data)
    }

    fn recv(&self, patience: Duration) -> io::Result<Vec<u8>> {
        self.0.recv(patience)
    }
}

fn to_remoteman(guest: GuestDatagrams) -> Through {
    Through::new(move || Ok(Box::new(Device(guest.open(screen::PORT)?))))
}

impl Drop for Beside {
    /// The card is known by the machine's name for as long as somebody has it, so the program with its frames has
    /// to be gone before the next start plugs one in. Windows lets it go only once the switch's driver is through
    /// with what it was asked for, and the machine's stop doesn't wait for that for ever.
    fn drop(&mut self) {
        let (Some(network), Some((_, sink))) = (&self.network, &self.plugged) else { return };
        // It fails for one that has just ended by itself.
        let _ = network.kill();
        let since = Instant::now();
        while matches!(network.try_wait(), Ok(None)) {
            if since.elapsed() > PATIENCE {
                sink.problem(format!(
                    "The program with the machine's network card (process {}) was ended, and is still there after {} \
                     seconds. The machine's next start can fail until it has gone.",
                    network.id(),
                    PATIENCE.as_secs()
                ));
                return;
            }
            thread::sleep(Duration::from_millis(5));
        }
    }
}

/// The guest gets to other computers and not to this PC, whose own services it could reach otherwise.
fn start_network(
    program: &NetHelperProgram,
    network: &GuestNetwork,
    machine: u128,
) -> io::Result<StartedNetHelper> {
    let forwards = network.forwards.iter();
    let setup = NetHelperSetup {
        mac: network.mac,
        mtu: MTU,
        host_loopback: false,
        host_only: false,
        host_fwds: forwards
            .map(|&(host_port, guest_port)| NetHostFwd { host_port, guest_port, udp: false })
            .collect(),
    };
    let for_others = ForOthers { at: network.listens_at, ports: network.for_others.clone() };
    start_net_helper_for_others(program, &setup, &for_others, machine)
}
