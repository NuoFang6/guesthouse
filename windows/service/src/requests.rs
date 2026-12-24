//! The answer to each request on the service's pipe. The service runs as the system for a user who
//! isn't an administrator, so it keeps every rule itself: what may be named, how big a machine may
//! be, which files it reads for the user, and what may be done to a machine in each state. The work
//! and the pipe are behind [`Work`] and [`Connection`], so all of it is tested without either.

use crate::machines::{Entry, Machines};
use crate::store::{Settings, Store, empty, usable_name};
use disk_tree::{copy_tree, remove_disks, tree};
use guesthouse_control::report::pieces;
use guesthouse_control::{
    Answer, Bridging, Card, CardInfo, DEFAULT_USER, Distro, Event, HyperV, MachineSettings, NativeVmm,
    NetworkMode, NewMachine, Request, Share, State, VmmBackend, forwards_refusal, shares_refusal,
    user_problem, valid_edition,
};
use guesthouse_host_windows::events::Sink;
use guesthouse_host_windows::guest_ctl::GuestCtl;
use guesthouse_host_windows::hyper_v::{Enabled, WindowsFeature};
use guesthouse_host_windows::machine::Guest;
use guesthouse_host_windows::network::Network;
use guesthouse_host_windows::record::Record;
use guesthouse_host_windows::settings::{self as host_settings, BootSettings, GpuChoice, PrepareSettings};
use guesthouse_host_windows::snapshots::{self, Disks};
use guesthouse_remote_view_core::pairing::Event as PairingEvent;
use guesthouse_remote_view_core::session::Sessions;
use ssh_port::keep_port;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// The smallest and largest a machine may be.
const MEMORY_MB: (u64, u64) = (2048, 256 * 1024);
const SIZE_GB: (u64, u64) = (32, 4096);
/// How often a window that's watching is checked for having gone, while nothing happens.
const CHECK: Duration = Duration::from_secs(1);
/// How much of each of a machine's own files a report takes: its end, as the newest is what matters.
const REPORT_TAIL: u64 = 2 * 1024 * 1024;
/// How long the list of cards is kept before it's read again, as the app asks for it every moment.
const CARDS_KEPT: Duration = Duration::from_secs(30);
/// How long what bridging offers is kept, for the same reason: the adapters are read from Windows.
const BRIDGING_KEPT: Duration = Duration::from_secs(30);
/// How long it's kept while Hyper-V isn't on, when no adapters are read: the host keeps its read of
/// Hyper-V's feature itself, and reads it again beside a status, never in it.
const HYPER_V_KEPT: Duration = Duration::from_secs(2);
/// How long a machine that's been ended has to take its port forwards away, as the service stops.
const UNMAKE_WAIT: Duration = Duration::from_secs(15);

/// The work done to machines, which only Windows can do.
pub trait Work: Send + Sync + 'static {
    fn prepare(&self, settings: &PrepareSettings, sink: &dyn Sink) -> Result<(), String>;
    /// Runs the machine until it stops. `ctl` is the way to ask remoteman's host in its guest while
    /// it runs, which the boot gives the guest's serial port.
    fn boot(
        &self,
        settings: &BootSettings,
        sink: Arc<dyn Sink>,
        stop: Arc<AtomicBool>,
        ctl: GuestCtl,
    ) -> Result<(), String>;
    /// The cards that can be shared with a guest.
    fn cards(&self) -> Vec<CardInfo>;
    /// Whether machines can be given Guesthouse's own VMM here.
    fn native_vmm(&self) -> NativeVmm {
        NativeVmm::default()
    }
    /// Turns on Windows' feature that it runs on, as [`Network::enable_hyper_v`] does the other one.
    fn enable_platform(&self, _progress: &mut dyn FnMut(u8)) -> Enabled {
        Enabled::NotInEdition
    }
    /// Whether this version of Windows can give its guests Hyper-V's own devices, which Windows needs there.
    fn has_hyper_vs_devices(&self) -> bool {
        true
    }
    /// Stops at once the machine known by `id`, if there is one, whatever runs it.
    fn end(&self, id: &str);
    /// The owner of the file or folder at `path`, as a SID.
    fn files_owner(&self, path: &Path) -> Option<String>;
    /// The accounts this PC keeps a profile for, as SIDs, Windows' own among them.
    fn profiles(&self) -> Vec<String>;
    /// Who may open a machine's console: its owner, if it has one, and administrators.
    fn console_access(&self, owner: Option<&str>) -> Vec<String>;
    /// Lets a stopped machine's disk grow to `size_gb`, and never shrinks it.
    fn grow(&self, disk: &Path, size_gb: u64) -> Result<(), String>;
    /// The largest the disk may grow to now, in GB, if it can be read.
    fn disk_size_gb(&self, disk: &Path) -> Option<u64>;
    /// Snapshots' disks.
    fn disks(&self) -> &dyn Disks;
    /// The host's files for a bug report, each by name with its text or why it couldn't be read: the
    /// service's own log, the installer's, and facts about this PC.
    fn report_parts(&self) -> Vec<(String, Result<String, String>)>;

    /// The host's side of machines' networks: port forwards, and bridging.
    fn network(&self) -> &dyn Network;
    /// Whether `port` on this PC's loopback can be listened on now.
    fn port_free(&self, port: u16) -> bool;
    /// Whether a remote view's relay could listen on UDP `port` on every network of this PC now.
    fn udp_port_free(&self, port: u16) -> bool;
    /// Opens a machine's remote view on this PC's network, announced by the machine's name where it
    /// can be, which stays open until what comes back is dropped, and has taken its announcement
    /// back and let go of its port once it has been.
    fn open_view(&self, view: &ViewSettings) -> Result<Opened, String>;
    /// This PC's own addresses now, which a Windows guest lets reach its screen's port.
    fn this_pcs_addresses(&self) -> Vec<std::net::Ipv4Addr> {
        guesthouse_host_windows::screen::this_pcs_addresses()
    }
    /// The address of this PC's that a packet to `guest` leaves from.
    fn source_towards(&self, guest: std::net::Ipv4Addr) -> Option<std::net::Ipv4Addr> {
        guesthouse_host_windows::screen::source_towards(guest)
    }
    /// Makes `folder`, which must not be there yet, for one machine's disks, so that only the system
    /// and administrators may open it or anything made in it. Its parent is the user's, so nothing
    /// is made but this one folder.
    fn private_folder(&self, folder: &Path) -> Result<(), String> {
        fs::create_dir(folder).map_err(|error| format!("{}: {error}", folder.display()))
    }
    /// How many bytes are free on the drive `folder` is on.
    fn free_space(&self, folder: &Path) -> Result<u64, String>;
    /// Shows the running machine HCS knows by `id` in Guesthouse's own viewer, in the user's session.
    fn open_viewer(&self, _id: &str, name: &str, _linux: bool, _card: Option<&str>) -> Result<(), String> {
        Err(format!("{name}'s screen can't be shown here."))
    }
    /// Starts the headless MCP screen helper for `id` and returns its named-pipe path.
    fn open_mcp_screen(
        &self,
        _id: &str,
        name: &str,
        _linux: bool,
        _card: Option<&str>,
    ) -> Result<String, String> {
        Err(format!("{name}'s screen can't be shown here."))
    }
    /// Captures a single overwriting JPEG preview thumbnail for `id`.
    fn capture_preview(
        &self,
        _id: &str,
        name: &str,
        _linux: bool,
        _card: Option<&str>,
    ) -> Result<(), String> {
        Err(format!("{name}'s preview isn't available here."))
    }
    /// Writes a line to the service's own log, for what no window may be watching.
    fn log(&self, _text: &str) {}
    /// This PC's GPT drives and their partitions, for a machine started from some of them.
    fn drives(&self) -> Vec<guesthouse_control::HostDrive> {
        Vec::new()
    }
    /// How a Linux distribution's installer is downloaded, if it can be here.
    fn net(&self) -> Option<&dyn crate::fetch::Net> {
        None
    }
    /// What is on the partitions `source` names, read from Windows without mounting the system.
    fn drive_check(
        &self,
        _source: &guesthouse_control::DriveSource,
    ) -> Result<guesthouse_host_windows::drive_setup::check::Found, String> {
        Err("This PC's partitions can't be looked at here.".into())
    }
    /// Readies the next start of the machine whose (absent) disk is `disk` to set up the system on
    /// `source` (or take the setup out): the setup's disk, which that start boots from.
    fn drive_setup(
        &self,
        _source: &guesthouse_control::DriveSource,
        _disk: &Path,
        _remove: bool,
        _card: &GpuChoice,
        _sink: &dyn Sink,
    ) -> Result<(), String> {
        Err("This PC's partitions can't be set up here.".into())
    }
    /// The manifest the last setup of that machine's system left, as kept beside its record.
    fn kept_drive_manifest(&self, _disk: &Path) -> Option<String> {
        None
    }
}

/// The app window a request came from.
pub trait Connection {
    fn send(&mut self, answer: &Answer) -> io::Result<()>;
    /// Whether the window has closed its end.
    fn gone(&mut self) -> bool;
    /// Whether the user asking may read the file at `path`, as the service, which may read any file,
    /// opens only what the user could. What comes back is the path of the file that opened, with
    /// every link on the way resolved, and the file held as the user opened it, so while it's held
    /// it isn't written, moved or replaced, and nor is any folder it's in.
    fn may_read(&mut self, path: &Path) -> Result<(PathBuf, Held), String>;
    /// Whether the user asking may share the folder at `path`: read it, write it unless
    /// `read_only`, and change who may open it. Sharing it lets the machine's own account open it,
    /// which the service does as the system, so only a folder the user could do that to is shared.
    /// It must be the folder itself, by its own path, and not a link to another. What comes back
    /// holds the folder open, so nothing can put another in its place while it's held.
    fn may_share(&mut self, path: &Path, read_only: bool) -> Result<Held, String>;
    /// Whether the user asking may keep a machine in the folder at `path`: make a folder in it. It
    /// must be the folder itself, by its own path, not a link and not reached through one, on one
    /// of this PC's fixed drives. What comes back holds it open while the machine's folder is made.
    fn may_place(&mut self, path: &Path) -> Result<Held, String>;
    /// Who is asking.
    fn asker(&self) -> Asker;
}

/// The folder a check holds open, for as long as it's kept.
pub use crate::store::Held;

pub use owners::Asker;
pub use remote_view::{Opened, Unannounced, ViewSettings, open_relay};

/// HCS's ID for a machine, which also names its pipes. `boot` stops any machine with its ID that's
/// still there, so it's never another program's.
pub use guesthouse_control::vm_id;

/// What a machine's place is given beyond the files being moved to it, in bytes, to be free.
const SPARE: u64 = 64 << 20;
/// A file at least this large is said to be copied, as its copy takes a while.
const LARGE_FILE: u64 = 64 << 20;

pub struct Service<W: Work> {
    machines: Arc<Machines>,
    work: Arc<W>,
    /// The machine being made, as two machines made at once fight over drive letters and diskpart.
    making: Mutex<Option<String>>,
    cards: Mutex<Option<(Instant, Vec<CardInfo>)>>,
    bridging: Mutex<Option<(Instant, Bridging)>>,
    /// How turning Hyper-V on stands, while it's done and after it failed.
    turning: Mutex<hyper_v::Turning>,
    /// Port forwards are made and taken away one machine at a time, as `netsh` is.
    forwarding: Mutex<()>,
    /// Whether the forwards and remote views' rules a stopped service left behind have been looked
    /// for. No machine's are made before they have, or they'd be taken away with the rest.
    cleaned: AtomicBool,
    /// Remote views are turned on one at a time, so two never take the same port.
    switching: Mutex<()>,
    /// What was last read of each running machine's remoteman, and its pairing.
    sessions: Sessions,
    /// Each machine's pairing is driven one step at a time.
    driving: Mutex<std::collections::HashMap<String, Arc<Mutex<()>>>>,
    /// What was found of each machine's guest's address, by the card that answers there.
    checked: Mutex<std::collections::HashMap<String, guest_address::Checked>>,
}

impl<W: Work> Service<W> {
    /// The service, with the machines in `store`. Any of them still running from before the service
    /// last stopped is stopped, as nothing is watching it now.
    pub fn new(store: Store, work: W) -> Arc<Self> {
        let machines = Machines::new(store);
        let names: Vec<String> = machines.lock().keys().cloned().collect();
        for name in names {
            work.end(&vm_id(&name));
            owners::from_files(&machines, &work, &name);
            // The disks of a machine whose place can't be used aren't touched.
            if let Some(problem) = machines.store.problem(&name) {
                work.log(&format!("{name}'s disks can't be used: {problem}"));
                continue;
            }
            // A snapshot a crash cut short is finished or undone before anything uses the disk.
            match snapshots::repair(&machines.store.disk(&name), work.disks()) {
                Ok(true) => work.log(&format!("{name}'s disk opens again. Work on it had been cut off.")),
                Ok(false) => {}
                Err(error) => eprintln!("{name}'s snapshots couldn't be put right: {error}"),
            }
            // A machine from before its disk's size was kept has it read once. One started from a
            // drive has no disk of its own (seen: a failed read logged at each start).
            {
                let mut entries = machines.lock();
                let entry = entries.get_mut(&name).expect("listed just now");
                if entry.settings.size_gb.is_none()
                    && entry.settings.drive.is_none()
                    && let Some(size_gb) = work.disk_size_gb(&machines.store.disk(&name))
                {
                    entry.settings.size_gb = Some(size_gb);
                    let _ = machines.store.save(&name, &entry.settings);
                }
            }
            // An Ubuntu guest from before the SSH port has one given now, so the app can say it.
            if let Some(said) = keep_port(&machines, &work, &name).1 {
                work.log(&format!("{name}: {said}"));
            }
        }
        let service = Arc::new(Service {
            machines,
            work: Arc::new(work),
            making: Mutex::new(None),
            cards: Mutex::new(None),
            bridging: Mutex::new(None),
            turning: Mutex::default(),
            forwarding: Mutex::new(()),
            cleaned: AtomicBool::new(false),
            switching: Mutex::new(()),
            sessions: Sessions::default(),
            driving: Mutex::default(),
            checked: Mutex::default(),
        });
        // Port forwards a stopped service left behind are no use to anyone, and hold their ports.
        // Listing the firewall's rules takes seconds, and the service manager is waiting for the
        // service to run, so it's done on a thread of its own.
        let service_again = Arc::clone(&service);
        thread::spawn(move || {
            service_again.clear_leftover_forwards();
            service_again.clear_leftover_views();
            service_again.cleaned.store(true, Ordering::SeqCst);
        });
        service
    }

    pub fn machines(&self) -> &Arc<Machines> {
        &self.machines
    }

    /// Answers `request` on `connection`. A write that fails means the window has gone, and the
    /// work it asked for goes on without it.
    /// A machine that isn't the asker's is answered as one that isn't there.
    pub fn answer(self: &Arc<Self>, request: Request, connection: &mut dyn Connection) {
        let asker = connection.asker();
        self.take_unowned(&asker);
        if let Some(answer) = owners::named(&request).and_then(|asked| self.not_theirs(asked, &asker)) {
            let _ = connection.send(&answer);
            return;
        }
        if let Some(answer) = self.drive_refusal(&request, &asker) {
            let _ = connection.send(&answer);
            return;
        }
        let answer = match request {
            Request::Status => self.status(&asker),
            Request::Drives => self.drives(&asker),
            Request::DriveCheck { source } => self.drive_check(&source, &asker),
            Request::ConfirmDrive { name, source } => self.confirm_drive(&name, &source, &asker),
            Request::DriveSetupPlan { name, remove } => self.drive_setup_plan(&name, remove, &asker),
            Request::DriveSetup { name, remove } => self.drive_setup(&name, remove, &asker),
            Request::Create { machine } => return self.create(machine, connection),
            Request::Start { name } => self.start(&name, connection),
            Request::Stop { name } => self.stop(&name),
            Request::End { name } => self.end(&name),
            Request::Screen { name } => self.screen(&name),
            Request::View { name } => self.view(&name),
            Request::Delete { name } => self.delete(&name),
            Request::Change { name, settings } => self.change(&name, settings, connection),
            Request::Grow { name, size_gb } => self.grow(&name, size_gb),
            Request::Move { name, folder } => self.move_machine(&name, folder, connection),
            Request::Snapshot { name, label } => self.take_snapshot(&name, label),
            Request::Revert { name, id } => self.revert(&name, id),
            Request::DeleteSnapshot { name, id } => self.delete_snapshot(&name, id),
            Request::Account { name } => self.account(&name),
            Request::Watch { name } => return self.watch(&name, connection),
            Request::ReportFiles { machine } => return self.report_files(machine, connection),
            Request::Share { name, on, pairing, pairing_seconds } => {
                self.share(&name, on, pairing, pairing_seconds)
            }
            Request::RemoteView { name } => self.remote_view(&name),
            Request::PairClose { name } => self.pairing_event(&name, PairingEvent::Stop),
            Request::PairAccept { name } => self.accept(&name),
            Request::PairDecline { name } => self.pairing_event(&name, PairingEvent::Decline),
            Request::DeviceAllow { name, fingerprint, what, on } => {
                self.device(&name, |policy| policy.device_allow(&fingerprint, &what, on))
            }
            Request::DeviceRevoke { name, fingerprint } => self.revoke_device(&name, &fingerprint),
            Request::EnableHyperV => return self.enable(WindowsFeature::HyperV, connection),
            Request::EnableHypervisorPlatform => {
                return self.enable(WindowsFeature::HypervisorPlatform, connection);
            }
            Request::Assign { name, owner } => self.assign(&name, &owner, &asker),
            Request::SetAllowMcp { name, on } => self.set_allow_mcp(&name, on),
            Request::McpScreen { name } => self.mcp_screen(&name),
            Request::CapturePreview { name } => self.capture_preview(&name),
        };
        let _ = connection.send(&answer);
    }

    /// Asks every running machine's guest to shut down, waits up to `grace` for them, and stops
    /// the rest at once, for when the service itself stops.
    pub fn stop_all(&self, grace: Duration) {
        let until = Instant::now() + grace;
        while self.ask_all_to_stop() && Instant::now() < until {
            thread::sleep(Duration::from_millis(250));
        }
        let left: Vec<String> = self
            .machines
            .lock()
            .iter()
            .filter(|(_, entry)| entry.stop.is_some())
            .map(|(name, _)| name.clone())
            .collect();
        for name in &left {
            self.work.end(&vm_id(name));
        }
        // An ended machine's boot ends, and its forwards are taken away, on their own threads.
        let until = Instant::now() + UNMAKE_WAIT;
        while Instant::now() < until && self.machines.lock().values().any(|entry| entry.stop.is_some()) {
            thread::sleep(Duration::from_millis(50));
        }
    }

    /// Asks the guest of each machine that runs to shut down, but for one that is doing so already: asked
    /// again, that would be ended at once. One that shuts down only to start again, as Windows does on Hyper-V
    /// for its card, is asked once it has. Says whether any machine still runs.
    fn ask_all_to_stop(&self) -> bool {
        let mut any = false;
        for entry in self.machines.lock().values_mut() {
            let Some(stop) = &entry.stop else { continue };
            any = true;
            let stopping = matches!(entry.state, State::Stopping | State::StoppingStalled);
            if !entry.asked_to_stop && !stopping {
                entry.asked_to_stop = true;
                stop.store(true, Ordering::SeqCst);
            }
        }
        any
    }

    fn cards(&self) -> Vec<CardInfo> {
        let mut kept = self.cards.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        match &*kept {
            Some((when, cards)) if when.elapsed() < CARDS_KEPT => cards.clone(),
            _ => {
                let cards = self.work.cards();
                *kept = Some((Instant::now(), cards.clone()));
                cards
            }
        }
    }

    /// Whether a machine can be bridged onto this PC's network, and onto which adapters.
    fn bridging(&self) -> Bridging {
        let mut kept = self.bridging.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let bridging = match &*kept {
            Some((when, bridging))
                if when.elapsed()
                    < if bridging.hyper_v == HyperV::On { BRIDGING_KEPT } else { HYPER_V_KEPT } =>
            {
                bridging.clone()
            }
            _ => {
                let bridging = self.work.network().bridging();
                *kept = Some((Instant::now(), bridging.clone()));
                bridging
            }
        };
        drop(kept);
        self.with_turning(bridging)
    }

    /// Reads what bridging offers again at the next look.
    fn forget_bridging(&self) {
        *self.bridging.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }

    /// Holds a machine's place again, if the machine is doing nothing, as what's done to a machine
    /// that is, such as moving it, has its own hold of it.
    fn refresh(&self, name: &str) {
        if self.machines.lock().get(name).is_some_and(Entry::idle) {
            self.machines.store.refresh(name);
        }
    }

    /// Why a machine's disks can't be used, as an answer, if they can't: their place is gone, or isn't
    /// the service's own any more.
    fn unusable(&self, name: &str) -> Option<Answer> {
        self.refresh(name);
        self.machines
            .store
            .problem(name)
            .map(|problem| Answer::Refused { reason: format!("{name}'s disks can't be used now. {problem}") })
    }

    fn start(self: &Arc<Self>, asked: &str, connection: &mut dyn Connection) -> Answer {
        let Some(name) = self.machines.find(asked) else { return no_machine(asked) };
        if let Some(refused) = self.unusable(&name) {
            return refused;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let ctl = GuestCtl::new();
        {
            let mut entries = self.machines.lock();
            let Some(entry) = entries.get_mut(&name) else { return no_machine(asked) };
            if !entry.idle() {
                return Answer::Refused { reason: format!("{name} is {}.", busy_words(entry)) };
            }
            if let Some(feature) = self.turning_on() {
                return Answer::Refused {
                    reason: format!(
                        "Windows' feature {} is being turned on. Start {name} once that's done.",
                        feature.name()
                    ),
                };
            }
            entry.stop = Some(Arc::clone(&stop));
            entry.asked_to_stop = false;
            entry.ctl = Some(ctl.clone());
            entry.boot_addresses = Vec::new();
            entry.removed_told = false;
            entry.state = State::Starting;
            // What the guest said last run isn't where its forwards lead until it says it again.
            entry.run_address = None;
            entry.console_pipe = None;
        }
        let store = &self.machines.store;
        let disk = store.disk(&name);
        drop_installer(store, &name, &disk);
        let (entry_settings, remote_view) = {
            let entries = self.machines.lock();
            (entries[&name].settings.clone(), entries[&name].remote_view.allow_remote_view)
        };
        // Each share is checked again at every start, as whoever is starting the machine, and held
        // open while it runs: what was checked when it was chosen could have been put in a link's
        // place since, and the boot gives the folder to the machine as the system. One refused
        // leaves only itself out, and its slot empty, so the others keep their names in the guest.
        let mut held = Vec::new();
        let mut shares = Vec::new();
        for (slot, share) in entry_settings.shares.iter().enumerate() {
            match share_refusal(share, connection) {
                Ok(folder) => {
                    held.push(folder);
                    shares.push(host_settings::Share {
                        folder: share.folder.clone(),
                        read_only: share.read_only,
                        slot,
                    });
                }
                Err(reason) => self.machines.tell(
                    &name,
                    Event::Problem(format!("This boot doesn't share {}: {reason}", share.folder.display())),
                ),
            }
        }
        let host_addresses = self.work.this_pcs_addresses();
        if let Some(entry) = self.machines.lock().get_mut(&name) {
            entry.boot_addresses = host_addresses.clone();
        }
        // An Ubuntu guest's SSH port, chosen again if another program has taken it since.
        let (ssh_port, said) = keep_port(&self.machines, &*self.work, &name);
        if let Some(said) = said {
            self.work.log(&format!("{name}: {said}"));
            self.machines.tell(&name, Event::Note(said));
        }
        let settings = BootSettings {
            ssh_port,
            memory_mb: entry_settings.memory_mb,
            processors: entry_settings.processors,
            gpu: gpu_choice(&entry_settings.card),
            console_access: self.work.console_access(entry_settings.owner.as_deref()),
            nvapi_wrapper: entry_settings.nvapi_wrapper,
            tpm: entry_settings.tpm,
            nested_virtualization: entry_settings.nested_virtualization,
            vmm_backend: entry_settings.vmm_backend,
            network: entry_settings.network,
            shares,
            forwards: forwards::forwards_of_its_vmm(&entry_settings),
            remote_view,
            bridge: match &entry_settings.network_mode {
                NetworkMode::Shared => None,
                NetworkMode::Bridged { adapter } => Some(adapter.clone()),
            },
            // Only this PC may reach the guest's screen, whichever network it's on.
            host_addresses: Some(host_addresses.clone()),
            drive: entry_settings.drive.clone(),
            ..BootSettings::new(&vm_id(&name), disk)
        };
        if settings.bridge.is_some() && !entry_settings.forwards.is_empty() {
            self.machines.tell(
                &name,
                Event::Note(
                    "Its port forwards aren't made while it's bridged: it has an address of its own on the network, \
                     and its ports are reached there."
                        .into(),
                ),
            );
        }
        // What an earlier run read of its remoteman is not this run's.
        self.sessions.remove(&name);
        let service = Arc::clone(self);
        thread::spawn(move || {
            let sink = service.machines.sink(&name);
            // The forwards and the remote view are kept while the machine runs and taken away before
            // it counts as stopped.
            let over = Arc::new(AtomicBool::new(false));
            let forwarder = {
                let (service, name, over) = (Arc::clone(&service), name.clone(), Arc::clone(&over));
                thread::spawn(move || service.keep_forwards(&name, &over))
            };
            let viewer = {
                let (service, name, over) = (Arc::clone(&service), name.clone(), Arc::clone(&over));
                thread::spawn(move || service.keep_remote_view(&name, &over))
            };
            let pairer = {
                let (service, name, over) = (Arc::clone(&service), name.clone(), Arc::clone(&over));
                thread::spawn(move || service.keep_pairing(&name, &over))
            };
            if let Err(error) = service.work.boot(&settings, Arc::clone(&sink), stop, ctl) {
                sink.problem(error);
            }
            over.store(true, Ordering::SeqCst);
            let _ = forwarder.join();
            let _ = viewer.join();
            let _ = pairer.join();
            service.view_stopped(&name);
            drop(held);
            let mut entries = service.machines.lock();
            if let Some(entry) = entries.get_mut(&name) {
                entry.stop = None;
                entry.state = State::Off;
                entry.console_pipe = None;
            }
        });
        Answer::Ok
    }

    fn stop(&self, asked: &str) -> Answer {
        let Some(name) = self.machines.find(asked) else { return no_machine(asked) };
        let mut entries = self.machines.lock();
        let Some(entry) = entries.get_mut(&name) else { return no_machine(asked) };
        match &entry.stop {
            Some(stop) => {
                stop.store(true, Ordering::SeqCst);
                entry.asked_to_stop = true;
                Answer::Ok
            }
            None => Answer::Refused { reason: format!("{name} isn't running.") },
        }
    }

    /// Stops a running machine at once. Its boot sees it stopped and ends as for any stop.
    fn end(&self, asked: &str) -> Answer {
        let Some(name) = self.machines.find(asked) else { return no_machine(asked) };
        let running = self.machines.lock().get(&name).map(|entry| entry.stop.is_some());
        let Some(running) = running else { return no_machine(asked) };
        if !running {
            return Answer::Refused { reason: format!("{name} isn't running.") };
        }
        self.machines.tell(&name, Event::Note("Stopping it at once, as asked.".into()));
        self.work.end(&vm_id(&name));
        Answer::Ok
    }

    fn delete(&self, asked: &str) -> Answer {
        let Some(name) = self.machines.find(asked) else { return no_machine(asked) };
        let mut entries = self.machines.lock();
        let Some(entry) = entries.get(&name) else { return no_machine(asked) };
        if !entry.idle() {
            return Answer::Refused { reason: format!("{name} is {}. Stop it first.", busy_words(entry)) };
        }
        match self.machines.store.remove(&name) {
            Ok(()) => {
                entries.remove(&name);
                Answer::Ok
            }
            Err(reason) => Answer::Refused { reason },
        }
    }

    /// Lets a stopped machine's disk grow. The machines are held while it does, so nothing starts
    /// the machine meanwhile; growing a disk that grows as it's written only changes its header.
    fn grow(&self, asked: &str, size_gb: u64) -> Answer {
        let Some(name) = self.machines.find(asked) else { return no_machine(asked) };
        if let Some(refused) = self.unusable(&name) {
            return refused;
        }
        if !(SIZE_GB.0..=SIZE_GB.1).contains(&size_gb) {
            return Answer::Refused {
                reason: format!("A machine's disk is {} to {} GB.", SIZE_GB.0, SIZE_GB.1),
            };
        }
        let mut entries = self.machines.lock();
        let Some(entry) = entries.get_mut(&name) else { return no_machine(asked) };
        if !entry.idle() {
            return Answer::Refused { reason: format!("{name} is {}. Stop it first.", busy_words(entry)) };
        }
        // Deleted snapshots count too: the disk is made on them until they've gone.
        if snapshots::made_on_another(&self.machines.store.disk(&name)).unwrap_or(true) {
            return Answer::Refused {
                reason: format!(
                    "{name}'s disk is made on its snapshots, so it can't grow. Delete them first."
                ),
            };
        }
        match entry.settings.size_gb {
            Some(now) if size_gb < now => {
                return Answer::Refused {
                    reason: format!(
                        "{name}'s disk is {now} GB, and a disk only grows: a smaller one would cut into the guest's partitions."
                    ),
                };
            }
            Some(now) if size_gb == now => return Answer::Ok,
            _ => {}
        }
        if let Err(reason) = self.work.grow(&self.machines.store.disk(&name), size_gb) {
            return Answer::Refused { reason };
        }
        entry.settings.size_gb = Some(size_gb);
        let saved = self.machines.store.save(&name, &entry.settings);
        drop(entries);
        if let Err(error) = saved {
            self.machines.tell(
                &name,
                Event::Problem(format!("The disk grew, but its size couldn't be kept: {error}")),
            );
        }
        self.machines.tell(
            &name,
            Event::Note(format!(
                "Its disk may grow to {size_gb} GB now. The guest's own partition takes the room at its next start."
            )),
        );
        Answer::Ok
    }

    fn take_snapshot(self: &Arc<Self>, asked: &str, label: String) -> Answer {
        let Some(name) = self.machines.find(asked) else { return no_machine(asked) };
        if let Some(refused) = self.unusable(&name) {
            return refused;
        }
        let label = match snapshots::checked_label(&label) {
            Ok(label) => label.to_owned(),
            Err(reason) => return Answer::Refused { reason },
        };
        let disk = self.machines.store.disk(&name);
        if !Record::load(&disk).unwrap_or_default().installed {
            return Answer::Refused {
                reason: format!(
                    "{name} isn't set up yet. A machine has snapshots once its first boot has set it up."
                ),
            };
        }
        if let Some(reason) =
            snapshots::count_refusal(&name, snapshots::list(&disk).map_or(0, |list| list.len()))
        {
            return Answer::Refused { reason };
        }
        let doing = format!("Taking the snapshot {label}");
        self.in_background(&name, doing, move |service, disk| {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |since| since.as_secs());
            snapshots::take(disk, &label, now, service.work.disks())
                .map(|_| format!("Took the snapshot {label}."))
        })
    }

    fn revert(self: &Arc<Self>, asked: &str, id: u64) -> Answer {
        let Some(name) = self.machines.find(asked) else { return no_machine(asked) };
        if let Some(refused) = self.unusable(&name) {
            return refused;
        }
        let Some(label) = self.snapshot_label(&name, id) else { return no_snapshot(&name, id) };
        self.in_background(&name, format!("Going back to the snapshot {label}"), move |service, disk| {
            snapshots::revert(disk, id, service.work.disks())
                .map(|()| format!("Went back to the snapshot {label}. What the machine held since is gone."))
        })
    }

    fn delete_snapshot(self: &Arc<Self>, asked: &str, id: u64) -> Answer {
        let Some(name) = self.machines.find(asked) else { return no_machine(asked) };
        if let Some(refused) = self.unusable(&name) {
            return refused;
        }
        let Some(label) = self.snapshot_label(&name, id) else { return no_snapshot(&name, id) };
        self.in_background(&name, format!("Deleting the snapshot {label}"), move |service, disk| {
            snapshots::delete(disk, id, service.work.disks())
                .map(|()| format!("Deleted the snapshot {label}."))
        })
    }

    /// The label of one of a machine's snapshots. Only an ID the index has is ever used, as it ends
    /// up in a path the service writes.
    fn snapshot_label(&self, name: &str, id: u64) -> Option<String> {
        let list = snapshots::list(&self.machines.store.disk(name)).ok()?;
        list.into_iter().find(|snapshot| snapshot.id == id).map(|snapshot| snapshot.label)
    }

    /// Does `work` to a stopped machine on a thread of its own, as merging a disk can take minutes,
    /// with the machine marked busy so nothing else is done to it meanwhile. The answer is that it
    /// has begun; how it ended goes to the machine's log.
    fn in_background(
        self: &Arc<Self>,
        name: &str,
        doing: String,
        work: impl FnOnce(&Service<W>, &Path) -> Result<String, String> + Send + 'static,
    ) -> Answer {
        {
            let mut entries = self.machines.lock();
            // The caller found it, and it may have been deleted since.
            let Some(entry) = entries.get_mut(name) else { return no_machine(name) };
            if !entry.idle() {
                return Answer::Refused {
                    reason: format!("{name} is {}. Stop it first.", busy_words(entry)),
                };
            }
            entry.busy = Some(doing.clone());
        }
        self.machines.tell(name, Event::Note(format!("{doing}.")));
        let service = Arc::clone(self);
        let name = name.to_owned();
        thread::spawn(move || {
            let disk = service.machines.store.disk(&name);
            let ended = work(&service, &disk);
            if let Some(entry) = service.machines.lock().get_mut(&name) {
                entry.busy = None;
            }
            match ended {
                Ok(words) => service.machines.tell(&name, Event::Note(words)),
                Err(error) => service.machines.tell(&name, Event::Problem(error)),
            }
        });
        Answer::Ok
    }

    fn account(&self, asked: &str) -> Answer {
        let Some(name) = self.machines.find(asked) else { return no_machine(asked) };
        match self.machines.store.account(&name) {
            Ok((user, password)) => Answer::Account { user, password },
            Err(reason) => Answer::Refused { reason },
        }
    }

    fn watch(&self, asked: &str, connection: &mut dyn Connection) {
        let Some((history, events)) = self.machines.find(asked).and_then(|name| self.machines.watch(&name))
        else {
            let _ = connection.send(&no_machine(asked));
            return;
        };
        for event in history {
            if connection.send(&Answer::Event { event }).is_err() {
                return;
            }
        }
        loop {
            match events.recv_timeout(CHECK) {
                Ok(event) => {
                    if connection.send(&Answer::Event { event }).is_err() {
                        return;
                    }
                }
                Err(RecvTimeoutError::Timeout) if connection.gone() => return,
                Err(RecvTimeoutError::Timeout) => {}
                // The machine was deleted, or the window fell too far behind.
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }
}

fn gpu_choice(card: &Card) -> GpuChoice {
    match card {
        Card::Default => GpuChoice::Default,
        Card::Named(name) => GpuChoice::Matching(name.clone()),
        Card::None => GpuChoice::None,
    }
}

/// Why `share` can't be shared, if it can't: a folder on this PC's own drives, which the user asking
/// may read, write unless it's read-only, and give others into.
fn share_refusal(share: &Share, connection: &mut dyn Connection) -> Result<Held, String> {
    let folder = &share.folder;
    if !folder.is_absolute() || folder.to_string_lossy().starts_with(r"\\") {
        return Err(format!("{} isn't a folder on this PC's own drives.", folder.display()));
    }
    // Asked as the user first, as for an image.
    let held = connection.may_share(folder, share.read_only)?;
    if !folder.is_dir() {
        return Err(format!("{} isn't a folder.", folder.display()));
    }
    Ok(held)
}

/// The name of the card `card` means on this PC now, if any.
fn resolved<'a>(card: &'a Card, cards: &'a [CardInfo]) -> Option<&'a str> {
    match card {
        Card::Default => cards.iter().find(|known| known.default).map(|known| known.name.as_str()),
        Card::Named(name) => Some(name),
        Card::None => None,
    }
}

fn no_snapshot(name: &str, id: u64) -> Answer {
    Answer::Refused { reason: format!("{name} has no snapshot {id}.") }
}

/// Where a machine stands, in words, with what's being done to it if it's busy.
fn busy_words(entry: &Entry) -> String {
    match &entry.busy {
        Some(doing) => doing.to_lowercase(),
        None => words(entry.state),
    }
}

/// A file's text as `ReportPart` lines. An empty file is one empty part, so it's still there.
fn send_text(connection: &mut dyn Connection, name: &str, text: &str) -> io::Result<()> {
    let found = pieces(text);
    let found = if found.is_empty() { vec![""] } else { found };
    for piece in found {
        connection.send(&Answer::ReportPart { name: name.to_owned(), text: piece.to_owned() })?;
    }
    Ok(())
}

/// Also the answer for one deleted since the request found it: only a machine that is running, or that
/// something is being done to, can't be deleted meanwhile.
fn no_machine(name: &str) -> Answer {
    Answer::Refused { reason: no_machine_words(name) }
}

fn no_machine_words(name: &str) -> String {
    format!("There is no machine called {name}.")
}

/// A machine's state in the service's words: its common word, in lower case, as it's said mid-way.
fn words(state: State) -> String {
    state.name().to_lowercase()
}

#[cfg(test)]
#[path = "requests/state_words_tests.rs"]
mod state_words_tests;

/// A Linux guest's installer, as `prepare` records it, is the ISO the user named. Each boot lets
/// the machine's own account open every disk it's given, which changes the file's permissions, and
/// the service mustn't do that to a user's file, so the machine is given a copy in its folder.
fn keep_installer(store: &Store, name: &str, sink: &dyn Sink) -> Result<(), String> {
    let disk = store.disk(name);
    let mut record = Record::load(&disk)?;
    let Some(installer) = record.installer.clone().filter(|_| record.guest == Guest::Linux) else {
        return Ok(());
    };
    let copy = store.installer(name);
    if installer == copy {
        return Ok(());
    }
    sink.note("Copying the installer into the machine's folder, as the machine is only given the service's own files.");
    fs::copy(&installer, &copy)
        .map_err(|error| format!("Copying {} to {}: {error}", installer.display(), copy.display()))?;
    record.installer = Some(copy);
    record.save(&disk)
}

/// The installer's copy, once the guest has installed and it's no longer attached.
fn drop_installer(store: &Store, name: &str, disk: &Path) {
    let Ok(mut record) = Record::load(disk) else { return };
    let copy = store.installer(name);
    if record.installed
        && record.installer.as_deref() == Some(copy.as_path())
        && fs::remove_file(&copy).is_ok()
    {
        record.installer = None;
        let _ = record.save(disk);
    }
}

/// Whether `folder` is a machine's own folder, where its settings are.
fn own_folder(store: &Store, name: &str, folder: &Path) -> bool {
    same_place(folder, &store.folder(name))
}

/// A path as it's compared: the same whatever its case or its slashes, and without one at its end.
fn plain(path: &Path) -> String {
    path.to_string_lossy().to_lowercase().replace('/', "\\").trim_end_matches('\\').to_owned()
}

fn same_place(a: &Path, b: &Path) -> bool {
    plain(a) == plain(b)
}

/// Whether `path` is `folder` or in it.
fn inside(path: &Path, folder: &Path) -> bool {
    let (path, folder) = (plain(path), plain(folder));
    path == folder || path.starts_with(&format!("{folder}\\"))
}

/// A size in words, in GB when it's large and MB when it isn't.
use guesthouse_basics::words::size_in_gb_or_mb_down as size_words;

#[cfg(test)]
#[path = "requests/size_words_tests.rs"]
mod size_words_tests;

mod change;
mod create;
mod disk_tree;
mod drive;
mod drive_setup;
mod forwards;
mod guest_address;
mod hyper_v;
pub(crate) mod mcp;
mod moving;
mod own_vmm;
mod owners;
mod pairing;
mod remote_view;
mod screens;
mod ssh_port;
mod status;

#[cfg(test)]
mod tests;
