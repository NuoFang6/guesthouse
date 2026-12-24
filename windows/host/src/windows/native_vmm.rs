//! Runs a machine on Guesthouse's own VMM: starts `guesthouse-vmm`, which has this one machine and ends
//! with it, and the helpers that are its network and play its sound, follows what they and the guest say, and
//! ends them. They are in jobs that end them with this process, however that goes, so a machine never runs on
//! with nothing watching it.
//!
//! What keeps the VMM from the rest of this PC is [`keeper`]'s. The command line, the files that it's let at,
//! and what is refused before anything starts, are `crate::native_vmm`'s.

use super::boot::{INSTALL_SILENCE, NEVER_SPOKE, end_earlier, keep_set_up, says_set_up};
use super::linux::refresh_disk;
use super::silence::Silence;
use super::{print_guest_report, refresh_windows_report};
use crate::events::{Event, Sink, State};
use crate::firmware_state::{Held, held, held_beside_a_drive};
use crate::guest::hosts_file;
use crate::guest_ctl::GuestCtl;
use crate::identity::MachineId;
use crate::machine::Guest;
use crate::native_vmm::{
    Firmware, GuestNetwork, HeldShares, Launch, Needs, Pipes, Start, Tpm, call_port, has_a_tpm,
    is_setting_up, needs,
};
use crate::printable::{LINE_LIMIT, printable};
use crate::record::{Record, files_disk};
use crate::screen::fingerprint_in;
use crate::settings::{BootSettings, Share};
use crate::ssh::HAS_THE_PORT;
pub use bridge::{Plugged, Switch};
use calls::Calls;
use camera::Films;
use console::{Following, empty, lets_ask, read_guest};
use guesthouse_basics::awake::Patience;
use guesthouse_control::{Forward, NativeVmm};
use guesthouse_hcs::control::VmmControl;
#[cfg(test)]
use guesthouse_hcs::job::Job;
use guesthouse_hcs::native_control::NativeControl;
use guesthouse_hcs::network::mac_from;
#[cfg(test)]
use guesthouse_hcs::process::Process;
use guesthouse_hcs::{host, serial, whp};
use guesthouse_jail::windows::Jailed;
use guesthouse_relay::Through;
use keeper::{Beside, Child, Keeper};
use kosm_bus_host::net::can_listen;
use partitions::Partitions;
use pause::Hold;
use restarts::Restarts;
use shares::Shares;
use sound::{HeardBy, Plays, Sound, ThisPc};
pub(super) use state::copy_tpm;
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::io::{BufRead, BufReader, ErrorKind, PipeReader, Read};
use std::net::Ipv4Addr;
use std::os::windows::io::OwnedHandle;
use std::os::windows::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};
use stopping::{LATE_AFTER, Stopping};

mod bridge;
mod calls;
mod camera;
mod console;
mod keeper;
pub mod move_over;
mod partitions;
mod pause;
mod restarts;
mod shares;
mod sound;
mod state;
mod stopping;
#[cfg(test)]
mod tests;

/// The VMM, beside this program.
const VMM: &str = "guesthouse-vmm.exe";
/// What plays a guest's sound to whoever hears it, beside it too.
const SOUND_HELPER: &str = "guesthouse-kosm-helper.exe";
/// What has the PC's camera for a guest, beside it too.
const CAMERA_HELPER: &str = "guesthouse-camera-helper.exe";
/// The full TPM of a Windows guest, beside it too.
const TPM: &str = "guesthouse-tpm.exe";
/// What serves the folders that a machine shares, beside it too.
const FOLDERS: &str = "guesthouse-folders.exe";
/// The folder beside it with what every machine starts from.
const FIRMWARE: &str = "firmware";
/// How it ends when the guest restarts and has to be started again for that.
const RESTARTS: u32 = 75;
/// What it puts before all it says.
const PREFIX: &str = "guesthouse-vmm: ";
/// How often the VMM is looked at.
const POLL: Duration = Duration::from_millis(200);
/// How long its control pipe may take to answer once it has started, for which it makes the whole machine.
const PIPE_PATIENCE: Duration = Duration::from_secs(20);
/// How long a guest has to shut down before it's asked once more, now by its power button, as on the Mac. The first
/// press only wakes a Windows whose screen is off. One that is shutting down already takes no notice of the second.
const SECOND_PRESS_AFTER: Duration = Duration::from_secs(5);
/// How long it may take to end by itself when it's to stop at once and hasn't answered.
const QUIT_PATIENCE: Duration = Duration::from_secs(5);
/// And once it has answered. It gives the last writes of its disks 15 seconds, and says then what is missing.
const LAST_WRITES: Duration = Duration::from_secs(17);
/// How long the last it said may take to be read once it has ended.
const WORDS_PATIENCE: Duration = Duration::from_secs(2);
/// How long to wait before it's started again for a guest that restarts.
const RESTART_PAUSE: Duration = Duration::from_secs(1);
const SETS_UP: &str =
    "This start installs Linux from its installer. The machine turns itself off when it's done.";

/// Whether a machine of the app's may start on Guesthouse's own VMM. **This is the one place that switches it on.**
///
/// It's off until the service's checks of a machine's disk are complete. Until then nothing of it shows in the app,
/// and no machine starts.
const MAY_START: bool = false;
const NOT_YET: &str = "Guesthouse's own VMM isn't ready to run machines yet. Turn off Native Backend on the \
                       machine's Hardware page, and Hyper-V runs it.";

/// Whether this PC can run a machine on it: all of its parts are here, and Windows has what it runs on. There is no
/// reason while it's switched off for every PC, as nobody could do anything about that.
pub fn available() -> NativeVmm {
    if !MAY_START {
        return NativeVmm::default();
    }
    let reason = Parts::installed().and_then(|parts| parts.are_there()).and_then(|()| whp::available()).err();
    NativeVmm { available: reason.is_none(), reason }
}

/// What machines are run with.
#[derive(Debug, Clone)]
pub struct Parts {
    pub vmm: PathBuf,
    /// Without one the guests have no sound card.
    pub sound_helper: Option<PathBuf>,
    /// Without one the guests have no camera.
    pub camera_helper: Option<PathBuf>,
    /// The full TPM's program.
    pub tpm: PathBuf,
    /// What serves the folders that a machine shares.
    pub folders: PathBuf,
    pub start: Option<Start>,
    /// Without one no machine is bridged.
    pub switch: Option<Arc<dyn Switch>>,
}

impl Parts {
    /// Those beside this program, for the machines of the app.
    fn installed() -> Result<Self, String> {
        if !MAY_START {
            return Err(NOT_YET.into());
        }
        let program = std::env::current_exe().map_err(|error| error.to_string())?;
        program.parent().map(Self::in_folder).ok_or_else(|| "Guesthouse's own folder isn't known.".into())
    }

    /// Those in `folder`, where the installer puts them.
    pub fn in_folder(folder: &Path) -> Self {
        Self {
            vmm: folder.join(VMM),
            sound_helper: Some(folder.join(SOUND_HELPER)),
            camera_helper: Some(folder.join(CAMERA_HELPER)),
            tpm: folder.join(TPM),
            folders: folder.join(FOLDERS),
            start: Some(Start::Firmware(Firmware::in_folder(&folder.join(FIRMWARE)))),
            switch: bridge::installed(),
        }
    }

    /// Whether everything is there that any machine needs, or what isn't, in words for the person. Without the
    /// sound's helper a machine only has no sound, and without the camera's no camera, but they're installed with
    /// the others.
    #[allow(clippy::disallowed_methods)] // the host's own files
    pub fn are_there(&self) -> Result<(), String> {
        let firmware = match &self.start {
            Some(Start::Firmware(Firmware { code, empty, with_keys })) => vec![code, empty, with_keys],
            Some(Start::Kernel { kernel, initrd, .. }) => vec![kernel, initrd],
            None => return Err("Guesthouse's own VMM has no firmware to start a machine from.".into()),
        };
        let programs = [&self.vmm, &self.tpm, &self.folders]
            .into_iter()
            .chain(&self.sound_helper)
            .chain(&self.camera_helper);
        // An empty one is what an installer that was cut short can leave.
        let is_there = |part: &Path| part.metadata().is_ok_and(|file| file.is_file() && file.len() > 0);
        let missing: Vec<_> = programs
            .chain(firmware)
            .filter(|part| !is_there(part))
            .map(|part| part.display().to_string())
            .collect();
        if missing.is_empty() {
            return Ok(());
        }
        Err(format!(
            "Guesthouse's own VMM isn't all installed: there is no {}. Installing Guesthouse again puts it back, if \
             this version has it.",
            missing.join(" and no ")
        ))
    }

    /// The full TPM's program, for the machine with this state.
    #[allow(clippy::disallowed_methods)] // the host's own program
    fn with_tpm(&self, state: PathBuf) -> Result<(PathBuf, PathBuf), String> {
        if self.tpm.is_file() {
            Ok((self.tpm.clone(), state))
        } else {
            Err(format!("The machine's TPM isn't installed: there is no {}.", self.tpm.display()))
        }
    }

    #[allow(clippy::disallowed_methods)] // the host's own program
    fn has_vmm(&self) -> Result<(), String> {
        if self.vmm.is_file() {
            Ok(())
        } else {
            Err(format!("Guesthouse's own VMM isn't installed: there is no {}.", self.vmm.display()))
        }
    }
}

/// Where a machine that runs is seen and asked. A guest that restarts can have a new one.
#[derive(Debug, Clone)]
pub struct Reach {
    pub pipes: Pipes,
    /// The VMM's process, by its ID: whoever opens a pipe makes sure that it's this one's.
    pub process: u32,
    /// Where the guest's pictures are (`guesthouse_frames_core::memory`). A VMM that is in no container has none,
    /// and puts them into the process that opened its pipe.
    pub memory: Option<Arc<OwnedHandle>>,
    /// How other devices' datagrams get to remoteman in the guest, if that has a network. It's another one each
    /// time the VMM starts, and leads nowhere once that has ended.
    pub view: Option<Through>,
    /// The machine's own ID, which stays the same however often it starts.
    pub machine: Option<MachineId>,
}

/// The machines it runs now, so that one can be ended and seen by others than the thread that watches it.
#[derive(Default)]
pub struct Running {
    machines: Mutex<HashMap<String, Arc<Vmm>>>,
    /// Nothing for those that are installed.
    parts: Option<Parts>,
}

impl Running {
    /// With parts from elsewhere, for a test.
    pub fn with(parts: Parts) -> Self {
        Self { parts: Some(parts), ..Self::default() }
    }

    /// Where the machine called `name` is seen and asked, if it runs here now.
    pub fn reach(&self, name: &str) -> Option<Reach> {
        self.all().get(name).and_then(|vmm| vmm.reach().clone())
    }

    /// The ports of this PC that lead to the guest of the machine called `name` and are meant for other devices too,
    /// which Windows' firewall has to let in. They are there from the first time that they are listened on until the
    /// machine has ended, also while its guest restarts.
    pub fn ports_for_others(&self, name: &str) -> Vec<u16> {
        self.all().get(name).map(|vmm| vmm.ports_for_others().clone()).unwrap_or_default()
    }

    /// Ends the machine called `name` at once, or says that none of that name runs here.
    pub fn end(&self, name: &str) -> Option<Result<(), String>> {
        let found = self.all().get(name).cloned();
        found.map(|vmm| vmm.end())
    }

    /// Has the machine called `name`, whose guest was asked to shut down, do so without waiting for its programs or
    /// for anybody in front of it.
    pub fn hurry(&self, name: &str) {
        if let Some(vmm) = self.all().get(name) {
            vmm.hurries.store(true, Ordering::SeqCst);
        }
    }

    /// Pauses the machine called `name`, or has it go on, and tells `sink` where it stands then. The answer is
    /// there once it's done, as the VMM writes out what the guest's disks still have for a pause. An error is what
    /// follows the machine's name.
    pub fn pause(&self, name: &str, on: bool, sink: &dyn Sink) -> Result<(), String> {
        let vmm = self.all().get(name).cloned();
        let vmm = vmm.ok_or("isn't running on Guesthouse's own VMM.")?;
        let reach = vmm.reach().clone().ok_or("is still starting.")?;
        let control = NativeControl::new(&reach.pipes.control, reach.process);
        if on { vmm.hold.pause(&control, sink) } else { vmm.hold.go_on(&control, sink) }
    }

    fn all(&self) -> MutexGuard<'_, HashMap<String, Arc<Vmm>>> {
        self.machines.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn begin(&self, name: &str) -> Result<Listed<'_>, String> {
        let vmm = Arc::new(Vmm::new()?);
        self.all().insert(name.to_owned(), Arc::clone(&vmm));
        Ok(Listed { running: self, name: name.to_owned(), vmm })
    }
}

struct Vmm {
    /// That of what stands in for the VMM.
    #[cfg(test)]
    job: Job,
    /// The VMM's process, which has a job of its own.
    jailed: Mutex<Option<Arc<Jailed>>>,
    /// Whether it was ended from here, so how it went is no fault of its own.
    ended: AtomicBool,
    /// Whether the guest is to go without waiting for its programs, until it's told so.
    hurries: AtomicBool,
    /// Whether this is the run in which Windows sets itself up, until the guest says that it's done.
    sets_windows_up: AtomicBool,
    /// Whether the VMM presses the guest's power button at first and has Hyper-V's shutdown service to ask it by
    /// force, as for Linux.
    button_first: AtomicBool,
    /// Nothing while no process of it runs.
    reach: Mutex<Option<Reach>>,
    /// Whether its guest is paused.
    hold: Hold,
    /// See [`Running::ports_for_others`].
    ports_for_others: Mutex<Vec<u16>>,
}

impl Vmm {
    fn new() -> Result<Self, String> {
        Ok(Self {
            #[cfg(test)]
            job: Job::new().map_err(|error| error.to_string())?,
            jailed: Mutex::default(),
            ended: AtomicBool::new(false),
            hurries: AtomicBool::new(false),
            sets_windows_up: AtomicBool::new(false),
            button_first: AtomicBool::new(false),
            reach: Mutex::default(),
            hold: Hold::default(),
            ports_for_others: Mutex::default(),
        })
    }

    fn reach(&self) -> MutexGuard<'_, Option<Reach>> {
        self.reach.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn ports_for_others(&self) -> MutexGuard<'_, Vec<u16>> {
        self.ports_for_others.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn jailed(&self) -> MutexGuard<'_, Option<Arc<Jailed>>> {
        self.jailed.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn end(&self) -> Result<(), String> {
        self.ended.store(true, Ordering::SeqCst);
        let vmm = self.jailed().clone().map_or(Ok(()), |vmm| {
            // One that has ended by itself can't be.
            vmm.kill()
                .or_else(|error| if matches!(vmm.try_wait(), Ok(Some(_))) { Ok(()) } else { Err(error) })
        });
        #[cfg(test)]
        self.job.end().map_err(|error| error.to_string())?;
        vmm.map_err(|error| error.to_string())
    }

    fn was_ended(&self) -> bool {
        self.ended.load(Ordering::SeqCst)
    }
}

/// A machine in [`Running`] for as long as this is held.
struct Listed<'a> {
    running: &'a Running,
    name: String,
    vmm: Arc<Vmm>,
}

impl Drop for Listed<'_> {
    fn drop(&mut self) {
        self.running.all().remove(&self.name);
    }
}

/// Runs the machine `settings` names until it stops, or until `stop` is set: once to ask the guest to
/// shut down, and again to stop it at once. It says what it does as `boot::boot_with` does.
pub fn boot(
    settings: &BootSettings,
    held: &HeldShares,
    sink: Arc<dyn Sink>,
    stop: Arc<AtomicBool>,
    ctl: GuestCtl,
    running: &Running,
) -> Result<(), String> {
    sink.state(State::Starting);
    let ran = ready(settings, held, running).and_then(|mut ready| {
        // One left on Hyper-V would still have the disk open.
        end_earlier(&settings.name, sink.as_ref());
        if let Some(choice) = &settings.drive {
            // Locked until the machine has ended, also while its guest restarts.
            ready.partitions = Some(Partitions::lock(choice, sink.as_ref())?);
        } else if running.parts.is_none() {
            // Those of a test are files that Windows takes for no disk.
            let shares = ready.shares.as_ref().map(Shares::list).unwrap_or_default();
            refresh(settings, &shares, sink.as_ref())?;
        }
        for event in &ready.told {
            sink.event(event.clone());
        }
        let ran = run(&ready, &sink, &stop, &ctl, running);
        // As on Hyper-V, once the VMM has let go of the disk.
        if running.parts.is_none()
            && Record::load(&settings.disk).is_ok_and(|record| record.guest == Guest::Windows)
        {
            print_guest_report(&settings.disk, sink.as_ref());
        }
        ran
    });
    ctl.end();
    sink.state(State::Off);
    ran
}

/// What the host gives a guest at each start, as on Hyper-V: who may sign in with a password or reach its Remote
/// Desktop, which folders are shared with it, and to Windows its report too. Linux has it on its files disk, which also
/// loses the account's password once the guest is set up, and Windows on its own.
fn refresh(settings: &BootSettings, shares: &[Share], sink: &dyn Sink) -> Result<(), String> {
    let record = Record::load(&settings.disk)?;
    let bridged = settings.bridge.is_some();
    let hosts = settings.host_addresses.as_ref().map(|addresses| hosts_file(bridged, addresses));
    let hosts = hosts.as_deref();
    match record.guest {
        Guest::Windows => refresh_windows_report(&settings.disk, shares, hosts, sink),
        Guest::Linux => refresh_disk(&files_disk(&settings.disk), None, shares, &record, hosts, sink),
    }
}

/// All it takes to start the VMM.
struct Ready {
    /// The machine's.
    name: String,
    disk: PathBuf,
    guest: Guest,
    /// The machine's disk and guest, if that isn't set up yet.
    to_set_up: Option<(PathBuf, Guest)>,
    program: PathBuf,
    keeper: Keeper,
    /// What plays its sound, and to whom.
    sound: Option<(PathBuf, HeardBy)>,
    /// What has this PC's camera for it, and as whom. Only for a machine whose camera is turned on.
    camera: Option<(PathBuf, HeardBy)>,
    /// All of the VMM's command line but its pipes, and what it's given beside them.
    line: Vec<OsString>,
    network: Option<GuestNetwork>,
    /// What a bridged machine's card is plugged into.
    switch: Option<Arc<dyn Switch>>,
    /// The full TPM's program and its state, if the machine has that one.
    tpm: Option<(PathBuf, PathBuf)>,
    /// The folders that it shares, if there are any.
    shares: Option<Shares>,
    /// The disk of a machine that starts from a drive's partitions, once they are locked.
    partitions: Option<Partitions>,
    console_log: PathBuf,
    /// How long the VMM's control pipe may take to answer once it has started.
    patience: Duration,
    second_press_after: Duration,
    /// As in [`Vmm`].
    button_first: bool,
    /// How long an installer may say nothing on the serial port, from its start or the last key. There is no limit for
    /// a guest that installs nothing.
    silence: Option<Duration>,
    restart_pause: Duration,
    /// How the guest is reached from this PC, said once nothing keeps the machine from starting.
    told: Vec<Event>,
    /// The port of this PC that leads to the guest's SSH without a network.
    calls: Option<u16>,
    /// Whether what the guest writes is read in the jail.
    jail: bool,
    /// Whether the guest has a use for the clipboard's port ([`Pipes::clipboard_words`]).
    has_clipboard: bool,
    /// Kept until the machine has ended.
    _new: Option<state::New>,
}

fn ready(settings: &BootSettings, held_shares: &HeldShares, running: &Running) -> Result<Ready, String> {
    // A snapshot cut short by a crash is finished or undone first, as for Hyper-V.
    crate::snapshots::repair(&settings.disk, &super::RealDisks)?;
    let mut record = Record::load(&settings.disk)?;
    let before = record.clone();
    if settings.drive.is_some() {
        // As on Hyper-V, whatever is on the partitions.
        (record.guest, record.installed) = (Guest::Linux, true);
    }
    if settings.network && record.mac.is_none() {
        record.mac = Some(mac_from(&host::new_guid().map_err(|error| error.to_string())?));
    }
    let keeper = Keeper::of(record.identify(&settings.disk, new_id)?);
    let parts = running.parts.clone().map_or_else(Parts::installed, Ok)?;
    // What a test starts needs nothing of this PC's Windows.
    let asks_windows = running.parts.is_none();
    if asks_windows {
        whp::available()?;
    }
    let held = match settings.drive {
        Some(_) => held_beside_a_drive(&settings.disk)?,
        None => held(&settings.disk, &before)?,
    };
    let launch = Launch {
        start: parts.start.clone(),
        held,
        tpm: match held {
            _ if !has_a_tpm(settings, &record) => None,
            // It's made below, if a start that was cut short didn't.
            Held::Nobody => Some(state::tpm_of(&settings.disk)?.unwrap_or(Tpm::Full)),
            _ => state::tpm_of(&settings.disk)?,
        },
        can_have_hyper_vs_devices: !asks_windows || whp::has_hyper_vs_devices(),
        can_bridge: parts.switch.is_some(),
        no_nesting: if asks_windows { whp::can_nest().err() } else { None },
        has_few_rights: keeper.is_a_jail(),
        console_log: settings.disk.with_extension("console.log"),
    };
    // Windows would ask the user of a test whether its firewall may let others in.
    let listens_at = if asks_windows { Ipv4Addr::UNSPECIFIED } else { Ipv4Addr::LOCALHOST };
    let (forwards, of_forwards) = forwards_to_make(settings, &record, listens_at);
    let (shares, of_shares) = Shares::of(settings, held_shares, &parts.folders, record.guest);
    let shared = shares.as_ref().map(Shares::list).unwrap_or_default();
    let asked = call_port(settings, &record);
    let calls = asked.filter(|_| launch.gives_hyper_vs_devices(settings));
    // The machine starts without it, as it's no reason to refuse one that started before.
    let of_calls = (asked != calls).then(|| {
        let why = if launch.can_have_hyper_vs_devices {
            "it may run virtual machines of its own, and then it has no Hyper-V sockets"
        } else {
            "this version of Windows is too old to give it Hyper-V's sockets"
        };
        Event::Problem(format!("There is no SSH to it, as {why}, which SSH without a network needs."))
    });
    let settings_now = BootSettings { forwards, shares: shared, ..settings.clone() };
    let Needs { line, files, network, tpm } = needs(&settings_now, &record, &launch)?;
    let network = network.map(|network| GuestNetwork { listens_at, ..network });
    parts.has_vmm()?;
    let tpm = tpm.map(|state| parts.with_tpm(state)).transpose()?;
    shares.as_ref().map_or(Ok(()), Shares::has_program)?;
    // Now that nothing keeps it from starting. Before that, it could still be Hyper-V that runs it first.
    let new = match &launch.start {
        Some(Start::Firmware(firmware)) if !record.installed => {
            if held == Held::Nobody {
                state::make(&settings.disk, record.guest, firmware)?;
            }
            Some(state::New::of(&settings.disk, record.guest, firmware))
        }
        // Its system is there already, and only the firmware is new to it.
        Some(Start::Firmware(firmware)) if settings.drive.is_some() && held == Held::Nobody => {
            state::make(&settings.disk, record.guest, firmware)?;
            None
        }
        _ => None,
    };
    // Before a file is let to the machine by the ID.
    if record != before {
        record.save(&settings.disk)?;
    }
    let keeper = keeper.with(&files, &crate::snapshots::set_aside(&settings.disk)?)?;
    // Without a network it's said once the port is there.
    let ssh = settings.ssh_port.filter(|_| settings.network && record.guest == Guest::Linux).map(|port| {
        if settings.bridge.is_some() {
            return "SSH to it is at its own address, which it has from the network that it's bridged onto."
                .into();
        }
        format!("SSH to it: {}, once the guest is up.", guesthouse_control::ssh_line(port, "USER"))
    });
    let heard_by = HeardBy::of(settings.owner.as_deref());
    let wanted = parts.camera_helper.filter(|_| settings.camera);
    let (camera, of_camera) =
        camera::that_may_film(wanted, &heard_by, host::has_few_rights(), &camera::windows_folder());
    let sets_up = is_setting_up(&record).then(|| Event::Note(SETS_UP.into()));
    let told = sets_up
        .into_iter()
        .chain(ssh.map(Event::Note))
        .chain(of_calls)
        .chain(of_forwards)
        .chain(of_shares)
        .chain(of_camera)
        .collect();
    let button_first = record.guest == Guest::Linux && launch.gives_hyper_vs_devices(settings);
    Ok(Ready {
        name: settings.name.clone(),
        disk: settings.disk.clone(),
        guest: record.guest,
        to_set_up: (!record.installed).then(|| (settings.disk.clone(), record.guest)),
        program: parts.vmm,
        keeper,
        sound: parts.sound_helper.map(|program| (program, heard_by)),
        camera,
        line,
        network,
        switch: parts.switch,
        tpm,
        shares,
        partitions: None,
        console_log: launch.console_log,
        patience: PIPE_PATIENCE,
        second_press_after: SECOND_PRESS_AFTER,
        button_first,
        silence: is_setting_up(&record).then_some(INSTALL_SILENCE),
        restart_pause: RESTART_PAUSE,
        told,
        calls,
        jail: settings.jail,
        has_clipboard: record.guest == Guest::Linux,
        _new: new,
    })
}

fn new_id() -> Result<MachineId, String> {
    let digits = serial::pipe_tag().map_err(|error| error.to_string())?;
    u128::from_str_radix(&digits, 16).map(MachineId).map_err(|error| error.to_string())
}

/// The forwards that can be made at `address`, and what there is to say of each. The machine doesn't start with a
/// port that is taken, so those are left out. The service has the firewall let other devices reach them.
fn forwards_to_make(
    settings: &BootSettings,
    record: &Record,
    address: Ipv4Addr,
) -> (Vec<Forward>, Vec<Event>) {
    if !settings.network || settings.bridge.is_some() {
        return Default::default();
    }
    let ssh = settings.ssh_port.filter(|_| record.guest == Guest::Linux);
    let (mut made, mut told) = (Vec::new(), Vec::new());
    for forward in &settings.forwards {
        let Forward { host_port: here, guest_port: there } = forward;
        let why_not = if ssh == Some(*here) {
            Some(HAS_THE_PORT)
        } else {
            (!can_listen(address, *here)).then_some("another program is using it.")
        };
        told.push(match why_not {
            Some(why) => {
                Event::Problem(format!("Port {here} of this PC isn't forwarded to the guest: {why}"))
            }
            None => {
                made.push(*forward);
                Event::Note(format!("Port {here} of this PC leads to port {there} of the guest."))
            }
        });
    }
    (made, told)
}

fn run(
    ready: &Ready,
    sink: &Arc<dyn Sink>,
    stop: &AtomicBool,
    ctl: &GuestCtl,
    running: &Running,
) -> Result<(), String> {
    let listed = running.begin(&ready.name)?;
    let (vmm, mut restarts) = (&listed.vmm, Restarts::default());
    vmm.sets_windows_up.store(matches!(ready.to_set_up, Some((_, Guest::Windows))), Ordering::SeqCst);
    vmm.button_first.store(ready.button_first, Ordering::SeqCst);
    // For all of its restarts, so that nobody else has the port in between.
    let calls = ready.calls.map(|port| Calls::listen(port, sink));
    // A stop asked for while no VMM runs has nothing to stop but the next one's start.
    while !vmm.was_ended() && !stop.swap(false, Ordering::SeqCst) {
        let started = Instant::now();
        if !once(ready, vmm, calls.as_ref(), sink, stop, ctl)? {
            return Ok(());
        }
        // Linux' installer turns the machine off. If it ever restarted it, the first disk would still be the one
        // that it starts from, and it would install again. Windows is on its own disk and may restart.
        if let Some((disk, Guest::Linux)) = &ready.to_set_up
            && Record::load(disk)?.installed
        {
            break;
        }
        restarts.again_after(started.elapsed())?;
        sink.note("The guest restarts.");
        let paused = Instant::now();
        while paused.elapsed() < ready.restart_pause && !vmm.was_ended() && !stop.load(Ordering::SeqCst) {
            thread::sleep(POLL.min(ready.restart_pause));
        }
    }
    sink.note("The machine stopped.");
    Ok(())
}

impl Ready {
    /// The ports of this PC that lead to the guest.
    fn forwards(&self) -> Vec<Forward> {
        let made = self.network.iter().flat_map(|network| &network.forwards);
        made.map(|&(host_port, guest_port)| Forward { host_port, guest_port }).collect()
    }
}

/// One process of the VMM, from its start to its end. True if the guest restarts in another one.
fn once(
    ready: &Ready,
    vmm: &Arc<Vmm>,
    calls: Option<&Calls>,
    sink: &Arc<dyn Sink>,
    stop: &AtomicBool,
    ctl: &GuestCtl,
) -> Result<bool, String> {
    let console = &ready.console_log;
    let console = empty(console).map_err(|error| format!("{}: {error}", console.display()))?;
    let tag = serial::pipe_tag().map_err(|error| error.to_string())?;
    let (its_pipes, pipes) = ready.keeper.pipes(&ready.name, &tag)?;
    let container = ready.keeper.container()?;
    // Both before the VMM, and they go when it has. It finds the sound's pipe or has no sound card.
    let sound = ready.sound.as_ref().and_then(|(program, heard_by)| {
        let plays = Plays {
            program: program.clone(),
            machine: ready.keeper.machine(),
            name: ready.name.clone(),
            heard_by: heard_by.clone(),
            sink: Arc::clone(sink),
        };
        let started = Sound::start(&pipes.sound, container.as_deref(), || Box::new(ThisPc::new(plays)), sink);
        started.inspect_err(|error| sink.problem(format!("It has no sound this time: {error}."))).ok()
    });
    let camera = ready.camera.as_ref().and_then(|(program, as_whom)| {
        let films = Films::new(program.clone(), as_whom.clone(), sink);
        let started = Sound::start(&pipes.camera, container.as_deref(), move || Box::new(films), sink);
        started.inspect_err(|error| sink.problem(format!("It has no camera this time: {error}."))).ok()
    });
    let tpm = ready.tpm.as_ref().map(|(program, state)| (program.as_path(), state.as_path()));
    // Before the VMM too, and it's over with this function: the next process of the VMM has another.
    let disk = ready.partitions.as_ref().map(|partitions| partitions.serve(sink)).transpose()?;
    let (_serving, of_disk) = disk.unzip();
    let network = (ready.network.as_ref(), ready.switch.as_deref());
    let mut beside = ready.keeper.beside(&ready.program, network, tpm, ready.shares.as_ref(), calls, sink)?;
    if let Some((handles, words)) = of_disk {
        beside.handles.extend(handles);
        beside.words.extend(words);
    }
    if let Some(network) = &ready.network {
        vmm.ports_for_others().clone_from(&network.for_others);
    }
    let (child, errors) = start(ready, &its_pipes, vmm, (sound.is_some(), camera.is_some()), &mut beside)?;
    // Its network has had these ports since before the VMM started.
    sink.forwards(&ready.forwards());
    let words = words(errors, sink);
    let control = NativeControl::new(&pipes.control, child.id());
    let over = Arc::new(AtomicBool::new(false));
    let asks = {
        let (pipe, process, how) =
            (pipes.serial.clone(), child.id(), (ready.guest == Guest::Windows, ready.jail));
        let (over, ctl, sink) = (Arc::clone(&over), ctl.clone(), Arc::clone(sink));
        thread::spawn(move || lets_ask(&pipe, process, how, &ctl, sink.as_ref(), &over))
    };
    let (memory, view, machine) = (beside.memory.clone(), beside.view.clone(), Some(ready.keeper.machine()));
    *vmm.reach() = Some(Reach { pipes, process: child.id(), memory, view, machine });
    let guest = {
        let (sink, ctl, jail, vmm) = (Arc::clone(sink), ctl.clone(), ready.jail, Arc::clone(vmm));
        let console = Following { file: console, over: Arc::clone(&over) };
        let mut to_set_up = ready.to_set_up.clone();
        let (of_windows, mut screen_kept) =
            ((ready.guest == Guest::Windows).then(|| ready.disk.clone()), false);
        thread::spawn(move || {
            let mut on_line = |line: &str| {
                if let (Some(disk), Some(fingerprint)) = (&of_windows, fingerprint_in(line)) {
                    match Record::keep_screen(disk, fingerprint, &mut screen_kept) {
                        Ok(true) => {
                            sink.note("remoteman in the guest is ready, and other devices can know it.")
                        }
                        Ok(false) => {}
                        Err(error) => sink.problem(error),
                    }
                }
                if let Some((disk, _)) = to_set_up.take_if(|(_, guest)| says_set_up(*guest, line)) {
                    vmm.sets_windows_up.store(false, Ordering::SeqCst);
                    match keep_set_up(&disk) {
                        Ok(()) => sink.note("The guest is set up."),
                        Err(error) => sink.problem(error),
                    }
                }
            };
            read_guest(console, jail, &mut on_line, sink.as_ref(), &ctl)
        })
    };
    let waits = Waits {
        patience: ready.patience,
        second_press_after: ready.second_press_after,
        silence: ready.silence,
        network_is_gone: &|| beside.network_is_gone(),
    };
    let watched = watch(&child, vmm, &control, sink.as_ref(), stop, waits);
    sink.forwards(&[]);
    *vmm.reach() = None;
    vmm.hold.over();
    if watched.is_err() {
        // Not left to run with nobody watching it.
        let _ = vmm.end();
    }
    *vmm.jailed() = None;
    over.store(true, Ordering::SeqCst);
    let _ = asks.join();
    // Whoever waits for an answer isn't given one by the next.
    ctl.detach();
    let _ = guest.join();
    let (status, asked) = watched?;
    let said = words.recv_timeout(WORDS_PATIENCE).unwrap_or_default();
    if vmm.was_ended() {
        return Ok(false);
    }
    // In Windows' words.
    let shown = ExitStatus::from_raw(status);
    match status {
        0 => {
            sink.note("The machine stopped.");
            Ok(false)
        }
        // One that was asked to stop isn't started again.
        RESTARTS if asked => {
            sink.note("The machine stopped.");
            Ok(false)
        }
        RESTARTS => Ok(true),
        _ if said.is_empty() => Err(format!("Guesthouse's own VMM failed ({shown}), and said nothing.")),
        _ => Err(format!("Guesthouse's own VMM failed ({shown}). The last it said: {said}")),
    }
}

/// Starts the VMM's process, with what comes of its errors. It has the only copies of what it inherits.
fn start(
    ready: &Ready,
    pipes: &Pipes,
    vmm: &Vmm,
    (has_sound, has_camera): (bool, bool),
    beside: &mut Beside,
) -> Result<(Child, PipeReader), String> {
    let of_pipes = pipes.all_words(has_sound, has_camera, ready.has_clipboard);
    let of_pipes = of_pipes.iter().map(OsStr::new);
    let given = beside.words.iter().map(OsStr::new);
    let line: Vec<&OsStr> = ready.line.iter().map(OsString::as_os_str).chain(of_pipes).chain(given).collect();
    let handles = std::mem::take(&mut beside.handles);
    let started = ready.keeper.start(vmm, &ready.program, &line, handles)?;
    // Ended before it was in the job.
    if vmm.was_ended() {
        let _ = vmm.end();
    }
    Ok(started)
}

/// Starts what stands in for the VMM.
#[cfg(test)]
fn start_in(vmm: &Vmm, program: &Path, line: &[impl AsRef<OsStr>]) -> Result<(Process, PipeReader), String> {
    let (errors, write) = std::io::pipe().map_err(|error| error.to_string())?;
    let started = vmm.job.start(program, line, write.into());
    let process = started.map_err(|error| format!("{} didn't start: {error}", program.display()))?;
    Ok((process, errors))
}

/// What is waited for beside the VMM's end, and for how long.
struct Waits<'a> {
    /// See [`Ready`] for these three.
    patience: Duration,
    second_press_after: Duration,
    silence: Option<Duration>,
    /// The guest goes on without its network if that ends first, and no port leads to it then.
    network_is_gone: &'a dyn Fn() -> bool,
}

/// Waits for the VMM's end, and stops it when that's asked for. How it ended, and whether it was asked.
fn watch(
    child: &Child,
    vmm: &Vmm,
    control: &dyn VmmControl,
    sink: &dyn Sink,
    stop: &AtomicBool,
    waits: Waits<'_>,
) -> Result<(u32, bool), String> {
    let Waits { patience, second_press_after, mut silence, network_is_gone } = waits;
    let mut has_network = true;
    let started = Instant::now();
    // Since the last key, too, and since the end of a pause.
    let mut silent = Silence::from(started);
    let (mut up, mut stopping) = (false, Stopping::new(second_press_after, LATE_AFTER));
    loop {
        if let Some(status) = child.try_wait().map_err(|error| error.to_string())? {
            return Ok((status, stopping.wished()));
        }
        // Said by the VMM, if it wasn't the VMM that let go of it as it ends.
        if has_network && network_is_gone() {
            has_network = false;
            sink.forwards(&[]);
        }
        if !up {
            up = match control.is_running() {
                Ok(_) => true,
                Err(_) if started.elapsed() < patience => false,
                Err(error) => {
                    sink.problem(format!("The VMM doesn't answer on its control pipe: {error}"));
                    true
                }
            };
            if up {
                vmm.hold.is_up(sink);
            }
        }
        if vmm.hold.is_silent() {
            silent = Silence::from(Instant::now());
        }
        // Before the VMM is asked anything here, as one that doesn't answer isn't a PC that slept.
        let quiet_for = silent.lasts(Instant::now());
        // The VMM knows whether the installer has said something, as what the firmware or GRUB shows comes to the serial
        // port too. If it doesn't answer it's asked again, and nothing is stopped for that.
        if let Some(most) = silence
            && quiet_for >= most
            && let (Ok(said), Ok(typed)) = (control.system_said(), control.last_key())
        {
            if said != Some(false) {
                silence = None;
                continue;
            }
            // Somebody who works in the firmware's menu gets the whole time again with each key.
            if let Some(ago) = typed.filter(|ago| *ago < most) {
                silent.was_broken(ago);
            } else {
                sink.problem(NEVER_SPOKE);
                silence = None;
                stopping.is_ended(Instant::now());
                stop_at_once(child, vmm, control, Instant::now)?;
                continue;
            }
        }
        if stop.swap(false, Ordering::SeqCst) {
            if stopping.wished() {
                sink.note("Stopping it now.");
                stop_at_once(child, vmm, control, Instant::now)?;
                continue;
            }
            stopping.wish(up, vmm, sink);
        }
        if up {
            stopping.go_on(Instant::now(), vmm, control, sink);
        }
        thread::sleep(POLL);
    }
}

/// Asks the VMM to end, which lets it finish what it's writing, and ends it if it doesn't. A sleep of this PC takes
/// none of its time.
fn stop_at_once(
    child: &Child,
    vmm: &Vmm,
    control: &dyn VmmControl,
    clock: impl Fn() -> Instant,
) -> Result<(), String> {
    let time = match control.quit() {
        Ok(()) => LAST_WRITES,
        // It may have heard it all the same.
        Err(error) if error.kind() == ErrorKind::TimedOut => QUIT_PATIENCE,
        Err(_) => return vmm.end(),
    };
    let ended = Patience::by(clock, time).wait_for(|_| {
        let ended = child.try_wait().transpose();
        if ended.is_none() {
            thread::sleep(POLL);
        }
        ended
    });
    match ended {
        Some(ended) => ended.map(drop).map_err(|error| error.to_string()),
        None => vmm.end(),
    }
}

/// Notes each line the VMM says. The last one comes back at its end, as why it failed if it did.
fn words(errors: PipeReader, sink: &Arc<dyn Sink>) -> Receiver<String> {
    let (send, last) = channel();
    let sink = Arc::clone(sink);
    thread::spawn(move || {
        let mut said = String::new();
        each_line(errors, |line| {
            sink.note(line);
            if let Some(line) = line.strip_prefix(PREFIX) {
                said = line.to_owned();
            }
        });
        let _ = send.send(said);
    });
    last
}

/// Each line made printable, as some of what the VMM says is the guest's doing.
#[allow(clippy::disallowed_methods)] // each read is taken to LINE_LIMIT, and a longer line goes on as the next
fn each_line(source: impl Read, mut then: impl FnMut(&str)) {
    let (mut source, mut line) = (BufReader::new(source), Vec::new());
    while source.by_ref().take(LINE_LIMIT as u64 + 1).read_until(b'\n', &mut line).is_ok_and(|read| read > 0)
    {
        then(&printable(&line));
        line.clear();
    }
}
