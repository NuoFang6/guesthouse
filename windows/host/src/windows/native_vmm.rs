//! Runs a machine on Guesthouse's own VMM: starts `guesthouse-vmm`, which has this one machine and ends
//! with it, and the helpers that are its network and play its sound, follows what they and the guest say, and
//! ends them. They are in jobs that end them with this process, however that goes, so a machine never runs on
//! with nothing watching it.
//!
//! What keeps the VMM from the rest of this PC is [`keeper`]'s. The command line, the files that it's let at,
//! and what is refused before anything starts, are `crate::native_vmm`'s.

use super::boot::{end_earlier, keep_set_up, says_set_up};
use super::linux::refresh_disk;
use super::refresh_windows_report;
use crate::awake::Awake;
use crate::events::{Event, Sink, State};
use crate::firmware_state::{Held, held};
use crate::guest::hosts_file;
use crate::guest_ctl::GuestCtl;
use crate::identity::MachineId;
use crate::machine::Guest;
use crate::native_vmm::{
    Firmware, GuestNetwork, Launch, Needs, Pipes, Start, Tpm, has_a_tpm, is_setting_up, needs,
};
use crate::printable::{LINE_LIMIT, printable};
use crate::record::{Record, files_disk};
use crate::settings::BootSettings;
use crate::ssh::{HAS_THE_PORT, port_free};
use console::{Following, empty, read_guest};
use guesthouse_control::{Forward, NativeVmm};
use guesthouse_hcs::control::VmmControl;
use guesthouse_hcs::job::Job;
use guesthouse_hcs::native_control::NativeControl;
use guesthouse_hcs::network::mac_from;
use guesthouse_hcs::process::Process;
use guesthouse_hcs::{host, serial, whp};
use guesthouse_jail::windows::Jailed;
use keeper::{Beside, Child, Keeper};
use pause::Hold;
use sound::SoundHelper;
pub(super) use state::copy_tpm;
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::io::{BufRead, BufReader, ErrorKind, PipeReader, Read};
use std::os::windows::io::OwnedHandle;
use std::os::windows::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::thread;
use std::time::{Duration, Instant};
use stopping::{LATE_AFTER, Stopping};

mod console;
mod keeper;
mod pause;
mod sound;
mod state;
mod stopping;
#[cfg(test)]
mod tests;

/// The VMM, beside this program.
const VMM: &str = "guesthouse-vmm.exe";
/// What plays a guest's sound, beside it too.
const SOUND_HELPER: &str = "guesthouse-kosm-helper.exe";
/// The full TPM of a Windows guest, beside it too.
const TPM: &str = "guesthouse-tpm.exe";
/// The folder beside it with what every machine starts from.
const FIRMWARE: &str = "firmware";
/// What the installer writes last, once every file of its version is there, and deletes before it changes one: `WHOLE`
/// in `windows/setup/src/product/host.rs`.
const WHOLE: &str = "installed.txt";
/// Only an installed Guesthouse has it, and no build of the repo.
const UNINSTALLER: &str = "uninstall.exe";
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
/// How long it may take to end by itself when it's to stop at once. That's more than it takes for its last writes at
/// most: `LIMIT` in `shared/vmm/src/storage/last_saves.rs`.
const QUIT_PATIENCE: Duration = Duration::from_secs(16);
/// How long the last it said may take to be read once it has ended.
const WORDS_PATIENCE: Duration = Duration::from_secs(2);
/// How long to wait before it's started again for a guest that restarts.
const RESTART_PAUSE: Duration = Duration::from_secs(1);
/// A guest that restarts sooner than this after its start has hardly come up.
const QUICK_RESTART: Duration = Duration::from_secs(30);
/// After so many of them in a row each next pause is twice the one before, up to so many times the first. An
/// installer or a big update can restart often and go on all the same, and one that never comes up leaves this PC
/// alone for most of the time.
const QUICK_RESTARTS_WITHOUT_A_WAIT: u32 = 5;
const LONGEST_PAUSE: u32 = 16;
/// How many such restarts in a row there may be.
const MOST_QUICK_RESTARTS: u32 = 20;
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
    /// The full TPM's program.
    pub tpm: PathBuf,
    pub start: Option<Start>,
}

impl Parts {
    /// Those beside this program, for the machines of the app.
    fn installed() -> Result<Self, String> {
        if !MAY_START {
            return Err(NOT_YET.into());
        }
        let program = std::env::current_exe().map_err(|error| error.to_string())?;
        let folder = program.parent().ok_or("Guesthouse's own folder isn't known.")?;
        is_whole(folder)?;
        Ok(Self::in_folder(folder))
    }

    /// Those in `folder`, where the installer puts them.
    pub fn in_folder(folder: &Path) -> Self {
        Self {
            vmm: folder.join(VMM),
            sound_helper: Some(folder.join(SOUND_HELPER)),
            tpm: folder.join(TPM),
            start: Some(Start::Firmware(Firmware::in_folder(&folder.join(FIRMWARE)))),
        }
    }

    /// Whether everything is there that any machine needs, or what isn't, in words for the person. Without the
    /// sound's helper a machine only has no sound, but it's installed with the others.
    #[allow(clippy::disallowed_methods)] // the host's own files
    pub fn are_there(&self) -> Result<(), String> {
        let firmware = match &self.start {
            Some(Start::Firmware(Firmware { code, empty, with_keys })) => vec![code, empty, with_keys],
            Some(Start::Kernel { kernel, initrd, .. }) => vec![kernel, initrd],
            None => return Err("Guesthouse's own VMM has no firmware to start a machine from.".into()),
        };
        let programs = [&self.vmm, &self.tpm].into_iter().chain(&self.sound_helper);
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

/// Whether all that is installed in `folder` is of one version. The VMM, the TPM's program and the firmware are made
/// for each other, and an install that was cut short can leave some of each version, while the service starts again
/// with Windows.
#[allow(clippy::disallowed_methods)] // the host's own files
fn is_whole(folder: &Path) -> Result<(), String> {
    // An empty one was never written to the end.
    let was_ended = || folder.join(WHOLE).metadata().is_ok_and(|file| file.is_file() && file.len() > 0);
    if !folder.join(UNINSTALLER).exists() || was_ended() {
        return Ok(());
    }
    Err("Guesthouse's last install didn't get to its end, so its files can be of two versions. Install it \
         again, and the machine starts."
        .into())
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
}

/// How it is with a run of a machine.
#[derive(Debug, Clone)]
pub enum Now {
    Runs(Reach),
    /// It's about to have a VMM: it starts, or its guest restarts and needs a new one.
    Waits,
    /// It's over.
    Gone,
}

/// One run of a machine, from its start until it stops, with however many VMMs its guest's restarts take. The next
/// start of the machine is another one.
#[derive(Clone)]
pub struct Run {
    name: String,
    vmm: Weak<Vmm>,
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

    /// The run that the machine called `name` is in, if it runs here now.
    pub fn run(&self, name: &str) -> Option<Run> {
        self.all().get(name).map(|vmm| Run { name: name.to_owned(), vmm: Arc::downgrade(vmm) })
    }

    /// How it is with `run`. It's gone once it's over, whatever runs under its name then.
    pub fn now(&self, run: &Run) -> Now {
        match self.all().get(&run.name) {
            Some(vmm) if Weak::ptr_eq(&run.vmm, &Arc::downgrade(vmm)) => {
                vmm.reach().clone().map_or(Now::Waits, Now::Runs)
            }
            _ => Now::Gone,
        }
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
    /// The sound helper's.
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
}

impl Vmm {
    fn new() -> Result<Self, String> {
        let job = Job::new().map_err(|error| error.to_string())?;
        Ok(Self {
            job,
            jailed: Mutex::default(),
            ended: AtomicBool::new(false),
            hurries: AtomicBool::new(false),
            sets_windows_up: AtomicBool::new(false),
            button_first: AtomicBool::new(false),
            reach: Mutex::default(),
            hold: Hold::default(),
        })
    }

    fn reach(&self) -> MutexGuard<'_, Option<Reach>> {
        self.reach.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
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
    sink: Arc<dyn Sink>,
    stop: Arc<AtomicBool>,
    ctl: GuestCtl,
    running: &Running,
) -> Result<(), String> {
    sink.state(State::Starting);
    let ran = ready(settings, running).and_then(|ready| {
        // One left on Hyper-V would still have the disk open.
        end_earlier(&settings.name, sink.as_ref());
        // Those of a test are files that Windows takes for no disk.
        if running.parts.is_none() {
            refresh(settings, sink.as_ref())?;
        }
        for event in &ready.told {
            sink.event(event.clone());
        }
        run(&ready, &sink, &stop, &ctl, running)
    });
    ctl.end();
    sink.state(State::Off);
    ran
}

/// What the host gives a guest at each start, as on Hyper-V: who may sign in with a password or reach its Remote
/// Desktop, and to Windows its report too. Linux has it on its files disk, which also loses the account's password once
/// the guest is set up, and Windows on its own.
fn refresh(settings: &BootSettings, sink: &dyn Sink) -> Result<(), String> {
    let record = Record::load(&settings.disk)?;
    let hosts = settings.host_addresses.as_ref().map(|addresses| hosts_file(false, addresses));
    let hosts = hosts.as_deref();
    match record.guest {
        Guest::Windows => refresh_windows_report(&settings.disk, hosts, sink),
        Guest::Linux => refresh_disk(&files_disk(&settings.disk), None, &[], record.installed, hosts, sink),
    }
}

/// All it takes to start the VMM.
struct Ready {
    /// The machine's.
    name: String,
    /// The machine's disk and guest, if that isn't set up yet.
    to_set_up: Option<(PathBuf, Guest)>,
    program: PathBuf,
    keeper: Keeper,
    sound_helper: Option<PathBuf>,
    /// All of the VMM's command line but its pipes, and what it's given beside them.
    line: Vec<OsString>,
    network: Option<GuestNetwork>,
    /// The full TPM's program and its state, if the machine has that one.
    tpm: Option<(PathBuf, PathBuf)>,
    console_log: PathBuf,
    /// How long the VMM's control pipe may take to answer once it has started.
    patience: Duration,
    second_press_after: Duration,
    /// As in [`Vmm`].
    button_first: bool,
    restart_pause: Duration,
    /// How the guest is reached from this PC, said once nothing keeps the machine from starting.
    told: Vec<Event>,
    /// Whether what the guest writes is read in the jail.
    jail: bool,
    /// Kept until the machine has ended.
    _new: Option<state::New>,
}

fn ready(settings: &BootSettings, running: &Running) -> Result<Ready, String> {
    // A snapshot cut short by a crash is finished or undone first, as for Hyper-V.
    crate::snapshots::repair(&settings.disk, &super::RealDisks)?;
    let mut record = Record::load(&settings.disk)?;
    let before = record.clone();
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
    let held = held(&settings.disk, &before)?;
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
        has_few_rights: keeper.is_a_jail(),
        console_log: settings.disk.with_extension("console.log"),
    };
    let (forwards, of_forwards) = forwards_to_make(settings, &record);
    let settings_now = BootSettings { forwards, ..settings.clone() };
    let Needs { line, files, network, tpm } = needs(&settings_now, &record, &launch)?;
    parts.has_vmm()?;
    let tpm = tpm.map(|state| parts.with_tpm(state)).transpose()?;
    // Now that nothing keeps it from starting. Before that, it could still be Hyper-V that runs it first.
    let new = match &launch.start {
        Some(Start::Firmware(firmware)) if !record.installed => {
            if held == Held::Nobody {
                state::make(&settings.disk, record.guest, firmware)?;
            }
            Some(state::New::of(&settings.disk, record.guest, firmware))
        }
        _ => None,
    };
    // Before a file is let to the machine by the ID.
    if record != before {
        record.save(&settings.disk)?;
    }
    let keeper = keeper.with(&files, &crate::snapshots::set_aside(&settings.disk)?)?;
    let ssh = settings.ssh_port.filter(|_| record.guest == Guest::Linux).map(|port| {
        if settings.network {
            format!("SSH to it: {}, once the guest is up.", guesthouse_control::ssh_line(port, "USER"))
        } else {
            "There is no SSH to it, as Guesthouse's own VMM has that only for a machine with a network."
                .into()
        }
    });
    let (sound_helper, of_sound) = that_may_play(parts.sound_helper, host::has_few_rights());
    let sets_up = is_setting_up(&record).then(|| Event::Note(SETS_UP.into()));
    let told = sets_up.into_iter().chain(ssh.map(Event::Note)).chain(of_forwards).chain(of_sound).collect();
    Ok(Ready {
        name: settings.name.clone(),
        to_set_up: (!record.installed).then(|| (settings.disk.clone(), record.guest)),
        program: parts.vmm,
        keeper,
        sound_helper,
        line,
        network,
        tpm,
        console_log: launch.console_log,
        patience: PIPE_PATIENCE,
        second_press_after: SECOND_PRESS_AFTER,
        button_first: record.guest == Guest::Linux && launch.can_have_hyper_vs_devices,
        restart_pause: RESTART_PAUSE,
        told,
        jail: settings.jail,
        _new: new,
    })
}

fn new_id() -> Result<MachineId, String> {
    let digits = serial::pipe_tag().map_err(|error| error.to_string())?;
    u128::from_str_radix(&digits, 16).map(MachineId).map_err(|error| error.to_string())
}

/// The sound helper, if it may run, and what there is to say of it. It's in no container, as what plays sound
/// doesn't start in one, and it reads what the VMM sends it. So a guest that took the VMM over would have only
/// this one program between it and all the rights of a service.
fn that_may_play(helper: Option<PathBuf>, has_few_rights: bool) -> (Option<PathBuf>, Option<Event>) {
    if has_few_rights || helper.is_none() {
        return (helper, None);
    }
    let why = "It has no sound, as the program that plays it would run with all the rights that Guesthouse's \
               service has on this PC.";
    (None, Some(Event::Problem(why.into())))
}

/// The forwards that can be made, and what there is to say of each. They are for this PC alone, so nothing of
/// Windows is changed for them. The machine doesn't start with a port that is taken, so those are left out.
fn forwards_to_make(settings: &BootSettings, record: &Record) -> (Vec<Forward>, Vec<Event>) {
    if !settings.network {
        return Default::default();
    }
    let ssh = settings.ssh_port.filter(|_| record.guest == Guest::Linux);
    let (mut made, mut told) = (Vec::new(), Vec::new());
    for forward in &settings.forwards {
        let Forward { host_port: here, guest_port: there } = forward;
        let why_not = if ssh == Some(*here) {
            Some(HAS_THE_PORT)
        } else {
            (!port_free(*here)).then_some("another program is using it.")
        };
        told.push(match why_not {
            Some(why) => {
                Event::Problem(format!("Port {here} of this PC isn't forwarded to the guest: {why}"))
            }
            None => {
                made.push(*forward);
                Event::Note(format!(
                    "Port {here} of this PC leads to port {there} of the guest, for this PC alone."
                ))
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
    // A stop asked for while no VMM runs has nothing to stop but the next one's start.
    while !vmm.was_ended() && !stop.swap(false, Ordering::SeqCst) {
        let started = Instant::now();
        if !once(ready, vmm, sink, stop, ctl)? {
            return Ok(());
        }
        // Linux' installer turns the machine off. If it ever restarted it, the first disk would still be the one
        // that it starts from, and it would install again. Windows is on its own disk and may restart.
        if let Some((disk, Guest::Linux)) = &ready.to_set_up
            && Record::load(disk)?.installed
        {
            break;
        }
        let times = restarts.again_after(started.elapsed())?;
        sink.note("The guest restarts.");
        if times == 2 {
            sink.note("It has restarted often in a short time, so from now on each pause is longer.");
        }
        let (paused, pause) = (Instant::now(), ready.restart_pause * times);
        while paused.elapsed() < pause && !vmm.was_ended() && !stop.load(Ordering::SeqCst) {
            thread::sleep(POLL.min(ready.restart_pause));
        }
    }
    sink.note("The machine stopped.");
    Ok(())
}

/// The restarts of a guest that hardly came up in between. One that does nothing else would keep this PC
/// busy forever.
#[derive(Default)]
struct Restarts {
    quick: u32,
}

impl Restarts {
    /// Counts one after the guest ran for `ran`, and gives how many times the usual pause comes before the next
    /// start, or says that it was one too many.
    fn again_after(&mut self, ran: Duration) -> Result<u32, String> {
        self.quick = if ran < QUICK_RESTART { self.quick + 1 } else { 0 };
        if self.quick <= MOST_QUICK_RESTARTS {
            let doubled = self.quick.saturating_sub(QUICK_RESTARTS_WITHOUT_A_WAIT);
            return Ok((1 << doubled).min(LONGEST_PAUSE));
        }
        Err(format!(
            "The guest restarted {} times in a row, each time within {} seconds, so it isn't started again.",
            self.quick,
            QUICK_RESTART.as_secs()
        ))
    }
}

/// One process of the VMM, from its start to its end. True if the guest restarts in another one.
fn once(
    ready: &Ready,
    vmm: &Arc<Vmm>,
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
    let sound = ready.sound_helper.as_ref().and_then(|program| {
        let line = pipes.sound_helper_line(&ready.name, container.as_deref());
        let started = SoundHelper::start(program, &line, &pipes.sound, vmm, sink);
        started.inspect_err(|error| sink.problem(format!("It has no sound this time: {error}."))).ok()
    });
    let tpm = ready.tpm.as_ref().map(|(program, state)| (program.as_path(), state.as_path()));
    let mut beside = ready.keeper.beside(&ready.program, ready.network.as_ref(), tpm)?;
    let (child, errors) = start(ready, &its_pipes, vmm, sound.is_some(), &mut beside)?;
    let words = words(errors, sink);
    let control = NativeControl::new(&pipes.control, child.id());
    *vmm.reach() = Some(Reach { pipes, process: child.id(), memory: beside.memory.clone() });
    let over = Arc::new(AtomicBool::new(false));
    let guest = {
        let (sink, ctl, jail, vmm) = (Arc::clone(sink), ctl.clone(), ready.jail, Arc::clone(vmm));
        let console = Following { file: console, over: Arc::clone(&over) };
        let mut to_set_up = ready.to_set_up.clone();
        thread::spawn(move || {
            let mut on_line = |line: &str| {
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
    let waits = (ready.patience, ready.second_press_after);
    let watched = watch(&child, vmm, &control, sink.as_ref(), stop, waits);
    *vmm.reach() = None;
    vmm.hold.over();
    if watched.is_err() {
        // Not left to run with nobody watching it.
        let _ = vmm.end();
    }
    *vmm.jailed() = None;
    over.store(true, Ordering::SeqCst);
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
    has_sound: bool,
    beside: &mut Beside,
) -> Result<(Child, PipeReader), String> {
    let sound = has_sound.then(|| pipes.sound_words());
    let of_pipes = pipes.words().into_iter().chain(sound.into_iter().flatten()).map(OsStr::new);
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

fn start_in(vmm: &Vmm, program: &Path, line: &[impl AsRef<OsStr>]) -> Result<(Process, PipeReader), String> {
    let (errors, write) = std::io::pipe().map_err(|error| error.to_string())?;
    let started = vmm.job.start(program, line, write.into());
    let process = started.map_err(|error| format!("{} didn't start: {error}", program.display()))?;
    Ok((process, errors))
}

/// Waits for the VMM's end, and stops it when that's asked for. How it ended, and whether it was asked.
fn watch(
    child: &Child,
    vmm: &Vmm,
    control: &dyn VmmControl,
    sink: &dyn Sink,
    stop: &AtomicBool,
    (patience, second_press_after): (Duration, Duration),
) -> Result<(u32, bool), String> {
    let started = Instant::now();
    let (mut up, mut stopping) = (false, Stopping::new(second_press_after, LATE_AFTER));
    loop {
        if let Some(status) = child.try_wait().map_err(|error| error.to_string())? {
            return Ok((status, stopping.wished()));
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
    // One that didn't answer in time may have heard it all the same.
    if control.quit().err().is_none_or(|error| error.kind() == ErrorKind::TimedOut) {
        let mut awake = Awake::default();
        while awake.look(clock()) < QUIT_PATIENCE {
            if child.try_wait().map_err(|error| error.to_string())?.is_some() {
                return Ok(());
            }
            thread::sleep(POLL);
        }
    }
    vmm.end()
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
