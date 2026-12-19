// SPDX-License-Identifier: GPL-2.0-or-later
//! The agent's machines: starts QEMU for a machine, watches it, asks it to stop, and finds it
//! again if the agent itself restarts. What it says goes out as lines of `protocol`; how those
//! lines travel (a Unix socket, XPC) is up to `server` and the Swift shell around it.
//!
//! Each machine has a slot with its status. Everything that happens to it, whether the user
//! asked or a watcher noticed, becomes a `state::Event` applied under one lock, so the status
//! and the notices sent for it never disagree. Watchers carry the run they belong to and do
//! nothing once a newer run has started.

use crate::launch::{self, Launch};
use crate::process::{self, Pid};
use crate::protocol::{GraphicsNews, MachineState, StateChange};
use crate::state::{self, Event, Refused, Status};
use crate::store;
use crate::tools::Programs;
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

mod adopt;
mod alpine;
mod clock;
mod diagnostics;
mod disc;
pub(crate) mod ending;
mod guard;
mod handle;
mod helper;
mod install;
mod kali;
mod memory_pressure;
mod pairing;
mod pause;
mod power;
mod share;
mod shared_folder;
mod shutdown;
mod snapshot;
mod start_over;
mod tpm;
mod vdec;
mod webdav;

/// The pid file in a machine's run folder, which also tells snapshots the machine runs.
pub const PID_FILE: &str = "machine.pid";
/// QEMU's own output, and so the reason it did not start.
#[cfg(test)]
const LOG_FILE: &str = crate::vmm::QEMU_LOG_FILE;
const POLL: Duration = Duration::from_millis(200);
/// How long a guest has to react to the power button press before it is pressed once more. The
/// first press may only have woken a guest whose display was off (measured on Windows 11 ARM:
/// Windows woke the display and carried on, and the next press shut it down in about 4 s). A
/// press during a shutdown already under way is ignored by Windows, so the second one does no harm.
const SECOND_PRESS_AFTER: Duration = Duration::from_secs(5);
/// How long after `quit` QEMU has to go before it is sent SIGTERM, and then how long after.
const QUIT_WAIT: Duration = Duration::from_secs(3);
const TERM_WAIT: Duration = Duration::from_secs(5);
/// A reason is one line; longer ones are cut.
const REASON_LIMIT: usize = 200;

/// What the app's start asks for beyond the programs, each left out for the machine's own.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct StartAsk<'a> {
    /// 2 for Sharp, 1 for Standard (`launch::SCALES`).
    pub scale: Option<u32>,
    /// The Mac screen's highest refresh rate.
    pub refresh_hz: Option<u16>,
    /// The `guesthouse-share` binary for Windows shared folders.
    pub share_program: Option<&'a str>,
}

/// What a restart starts the machine with once the guest has powered off: a `Start`'s inputs,
/// kept for that start.
#[derive(Debug, Default, Clone)]
struct StartAgain {
    qemu: Option<String>,
    rmhost: Option<String>,
    pvg_host: Option<String>,
    scale: Option<u32>,
    refresh_hz: Option<u16>,
    share_program: Option<String>,
}

/// What installing a guest needs that a request does not name.
#[derive(Debug, Clone, Default)]
pub struct InstallConfig {
    /// Install with a stand-in network and guest, to try the screens and the command line
    /// (`GUESTHOUSE_INSTALL_FAKE`).
    pub fake: bool,
    /// The folder the driver's build gathers its files in (`GUESTHOUSE_DRIVER_DIR`).
    pub driver_dir: Option<PathBuf>,
    /// A folder holding QEMU's firmware (`edk2-aarch64-code.fd` and the vars file) and the option
    /// ROM, tried after the folders beside QEMU (`GUESTHOUSE_FIRMWARE_DIR`).
    pub firmware_dir: Option<PathBuf>,
}

/// What the agent is told when it starts, from the environment.
#[derive(Debug, Clone)]
pub struct Config {
    pub machines: PathBuf,
    /// The QEMU binary when a request names none (`GUESTHOUSE_QEMU`).
    pub qemu: Option<PathBuf>,
    /// The rmhost program when no request has named one (`GUESTHOUSE_RMHOST`).
    pub rmhost: Option<PathBuf>,
    /// The graphics process when a request names none (`GUESTHOUSE_PVG_HOST`).
    pub pvg_host: Option<PathBuf>,
    /// The WebDAV shared-folder helper when a request names none (`GUESTHOUSE_SHARE`).
    pub share: Option<PathBuf>,
    /// The VideoToolbox decode helper for Windows machines (`GUESTHOUSE_VDEC`).
    pub vdec: Option<PathBuf>,
    /// What installing a guest needs beyond the above.
    pub install: InstallConfig,
    /// The agent's code carries a Developer ID signature: it runs the programs of its own bundle
    /// only, and answers on the team-checked XPC route only.
    pub signed: bool,
    /// How long a guest has to power off before Force Off is offered.
    pub shutdown_timeout: Duration,
    /// How long after the power button press a guest that is still running gets the one more.
    pub second_press_after: Duration,
    /// How long QEMU has to open its control socket.
    pub start_timeout: Duration,
}

impl Config {
    /// The machines folder is the app's; the timeouts can be shortened for tests with
    /// `GUESTHOUSE_SHUTDOWN_TIMEOUT_MS` and `GUESTHOUSE_START_TIMEOUT_MS`.
    ///
    /// `signed` says this agent's code carries a Developer ID signature (the one fact
    /// that decides it): it then runs the programs of its own bundle only, and no environment
    /// variable or request names one (`tools::Programs`).
    pub fn from_env(signed: bool) -> Option<Config> {
        let millis = |name: &str, default: u64| {
            let value = crate::environment::text(name).and_then(|text| text.parse().ok());
            Duration::from_millis(value.unwrap_or(default))
        };
        let exe = std::env::current_exe().and_then(std::fs::canonicalize).ok();
        let programs = Programs::choose(signed, exe.as_deref(), crate::environment::development);
        Some(Config {
            machines: store::default_folder()?,
            qemu: programs.qemu,
            rmhost: programs.rmhost,
            install: InstallConfig {
                fake: programs.fake_install,
                driver_dir: programs.driver_dir,
                firmware_dir: programs.firmware_dir,
            },
            pvg_host: programs.pvg_host,
            share: programs.share,
            vdec: programs.vdec,
            signed,
            shutdown_timeout: millis("GUESTHOUSE_SHUTDOWN_TIMEOUT_MS", 60_000),
            second_press_after: SECOND_PRESS_AFTER,
            start_timeout: millis("GUESTHOUSE_START_TIMEOUT_MS", 30_000),
        })
    }
}

#[derive(Default)]
struct Slot {
    status: Option<Status>,
    /// Counts starts: a watcher of an older run does nothing.
    run: u64,
    /// The run with a clock check in flight, if any.
    clock_check: Option<u64>,
    /// The run in which a guest helper too old for the clock was dealt with (`clock`).
    old_helper: Option<u64>,
    /// Counts what the user asked since: a shutdown timer does nothing once a force off began.
    ticket: u64,
    /// Continue was requested, but QEMU has not yet acknowledged it.
    resume_pending: bool,
    /// Serialize pause, continue and snapshots per QEMU. One silent machine must not
    /// take the other machines' entire sleep budget.
    run_state: Arc<Mutex<()>>,
    pid: Option<Pid>,
    /// The machine's graphics process.
    host: Option<Pid>,
    /// The VideoToolbox decode helper of a Windows machine.
    vdec: helper::Tracked,
    /// When a graphics process was started in the place of one that ended (`guard`).
    host_restarts: Vec<Instant>,
    /// What happened to the graphics process in this run, for the app to say.
    graphics: GraphicsNews,
    snapshotting: bool,
    /// Serializes disc changes for this run and remembers a refused eject.
    disc: Arc<Mutex<bool>>,
    /// The machine's screen sharing, when there is any.
    share: share::ShareSlot,
    /// The machine's install, when it has one.
    install: install::InstallSlot,
    /// A restart the user asked for: the machine is started again with this once it stopped.
    again: Option<StartAgain>,
}

impl Slot {
    fn status(&self) -> Status {
        self.status.clone().unwrap_or(Status::Stopped)
    }

    /// The slot as the app is told it, with `status` as its state.
    fn told(&self, id: &str, status: &Status) -> MachineState {
        let mut state = MachineState::new(id, status);
        state.snapshotting = self.snapshotting;
        state.graphics = self.graphics.is_news().then(|| self.graphics.clone());
        state
    }
}

struct Shared {
    config: Config,
    wake: clock::Wake,
    slots: Mutex<BTreeMap<String, Slot>>,
    sleep: Mutex<Option<power::Sleep>>,
    pressure: Mutex<memory_pressure::Controller>,
    debug_power: bool,
    debug_pressure: bool,
    /// Each machine's pairing, the shared host-timed one (`pairing.rs`).
    pairing: guesthouse_remote_view_core::session::Sessions,
    subscribers: Mutex<Vec<(u64, Sender<String>)>>,
    next_subscriber: Mutex<u64>,
    /// Which build this agent is, told by the program that made it (`set_build`).
    build: std::sync::OnceLock<crate::agent_build::Identity>,
}

/// The agent. Cloning gives another handle on the same machines.
#[derive(Clone)]
pub struct Agent {
    shared: Arc<Shared>,
}

/// Who is told of state changes, until it is dropped.
pub struct Subscription {
    shared: Arc<Shared>,
    id: u64,
}

impl Drop for Subscription {
    fn drop(&mut self) {
        lock(&self.shared.subscribers).retain(|(id, _)| *id != self.id);
    }
}

impl Agent {
    /// An agent for `config`, which first finds the machines still running from before.
    pub fn new(config: Config) -> Agent {
        Self::with_debug_options(
            config,
            crate::environment::text("GUESTHOUSE_DEBUG_POWER").as_deref(),
            crate::environment::text("GUESTHOUSE_DEBUG_PRESSURE").as_deref(),
        )
    }

    #[cfg(test)]
    fn with_power_option(config: Config, debug: Option<&str>) -> Agent {
        Self::with_debug_options(config, debug, None)
    }

    fn with_debug_options(config: Config, debug_power: Option<&str>, debug_pressure: Option<&str>) -> Agent {
        let agent = Agent {
            shared: Arc::new(Shared {
                debug_power: !config.signed && debug_power == Some("1"),
                debug_pressure: !config.signed && debug_pressure == Some("1"),
                config,
                wake: clock::Wake::new(),
                slots: Mutex::new(BTreeMap::new()),
                sleep: Mutex::new(None),
                pressure: Mutex::new(memory_pressure::Controller::new()),
                pairing: guesthouse_remote_view_core::session::Sessions::default(),
                subscribers: Mutex::new(Vec::new()),
                next_subscriber: Mutex::new(0),
                build: std::sync::OnceLock::new(),
            }),
        };
        agent.adopt_running();
        agent.resume_installs();
        agent
    }

    /// Tells the agent which build it is, from the bundle's version and build number: the
    /// identity (`agent_build`) of this program as it is now. Said once, when it starts.
    pub fn set_build(&self, version: &str, build: &str) {
        let identity = std::env::current_exe()
            .ok()
            .and_then(|program| crate::agent_build::identity_of(&program, version, build));
        if let Some(identity) = identity {
            let _ = self.shared.build.set(identity);
        }
    }

    /// Every machine in the machines folder, and any running one whose folder is gone.
    pub fn list(&self) -> Vec<MachineState> {
        let mut ids: Vec<String> = store::list(&self.shared.config.machines)
            .map(|listing| listing.machines.into_iter().map(|machine| machine.id).collect())
            .unwrap_or_default();
        let slots = lock(&self.shared.slots);
        for (id, slot) in slots.iter() {
            if slot.status().is_alive() && !ids.contains(id) {
                ids.push(id.clone());
            }
        }
        ids.sort();
        ids.iter()
            .map(|id| match slots.get(id) {
                Some(slot) => slot.told(id, &slot.status()),
                None => MachineState::new(id, &Status::Stopped),
            })
            .collect()
    }

    /// Sends every state change, as a line, to `sender` until the subscription is dropped.
    pub fn subscribe(&self, sender: Sender<String>) -> Subscription {
        let mut next = lock(&self.shared.next_subscriber);
        *next += 1;
        let id = *next;
        lock(&self.shared.subscribers).push((id, sender));
        Subscription { shared: self.shared.clone(), id }
    }

    /// The agent's code is Developer ID-signed (see `Config::signed`).
    pub fn is_signed(&self) -> bool {
        self.shared.config.signed
    }

    /// Nothing is running, no install is under way and nobody is listening: the agent may go. An
    /// install's download and disk come before its machine runs, and its machine is off between
    /// two of its steps; the agent stays for them.
    pub fn is_idle(&self) -> bool {
        lock(&self.shared.subscribers).is_empty()
            && !lock(&self.shared.slots)
                .values()
                .any(|slot| slot.status().is_alive() || slot.install.is_running())
    }

    fn start(
        &self,
        id: &str,
        qemu: Option<&str>,
        rmhost: Option<&str>,
        pvg_host: Option<&str>,
        ask: StartAsk,
    ) -> Result<(), String> {
        let StartAsk { scale, refresh_hz, share_program } = ask;
        let machine = store::find(&self.shared.config.machines, id)?;
        crate::snapshots::finish_going_back(&machine)?;
        crate::auto_snapshot::before_start(
            &self.shared.config.machines,
            &machine,
            crate::auto_snapshot::unix_now(),
        );
        let mut launch = machine
            .launch
            .clone()
            .ok_or("this machine has no firmware files in machine.json, so it cannot be started")?;
        if let Some(scale) = scale {
            if !launch::SCALES.contains(&scale) {
                return Err(format!("{scale} is not a scale a guest takes (1 or 2)."));
            }
            launch.scale = scale;
        }
        if let Some(hz) = refresh_hz {
            if !(1..=crate::screen_size::MAX_REFRESH_HZ).contains(&hz) {
                return Err(format!(
                    "{hz} Hz is not a refresh rate a guest takes (1 to {}).",
                    crate::screen_size::MAX_REFRESH_HZ
                ));
            }
            launch.modes = launch::modes_at_refresh(&launch.modes, hz);
        }
        if launch.kind == launch::LINUX {
            launch.keyboard = crate::keyboard_layout::mac_layout().map(|xkb| xkb.text());
        }
        let run = self.begin(id, Event::Start).map_err(|refused| refused.0)?;
        self.remember_rmhost(id, rmhost);
        if let Err(reason) = self.spawn(run, &machine, &mut launch, qemu, pvg_host, share_program) {
            let event = Event::StartRefused { reason: reason.clone() };
            self.apply(id, Some(run), event);
            return Err(reason);
        }
        crate::auto_snapshot::remember_started(&machine);
        Ok(())
    }

    fn start_qemu(&self, requested: Option<&str>) -> Option<PathBuf> {
        requested
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
            .or_else(|| self.shared.config.qemu.clone())
    }

    /// The shutdown did not work in time. Does nothing if the user has asked something since.
    fn stall(&self, id: &str, ticket: u64) {
        let current = lock(&self.shared.slots).get(id).map(|slot| slot.ticket);
        if current == Some(ticket) {
            self.apply(id, None, Event::ShutdownStalled);
        }
    }

    fn control_socket(&self, id: &str) -> PathBuf {
        crate::vmm::control_socket_for_run_dir(&store::run_folder(&self.shared.config.machines, id))
    }

    /// Checks what starting needs, and starts it. The graphics process is started first, and a
    /// thread waits for its socket and then starts the selected VMM backend (`QEMU` or native
    /// `guesthouse-vmm`), so the request does not wait for it.
    fn spawn(
        &self,
        run: u64,
        machine: &store::Machine,
        launch: &mut Launch,
        qemu: Option<&str>,
        pvg_host: Option<&str>,
        share_program: Option<&str>,
    ) -> Result<(), String> {
        let id = machine.id.as_str();
        if let Some(problem) = launch.problem() {
            return Err(problem);
        }
        let qemu_opt = self.start_qemu(qemu);
        let native_bin =
            crate::vmm::find_native_vmm_binary_for(qemu_opt.as_deref(), self.shared.config.signed);
        let mut routing = crate::vmm::VmmRoutingContext::from_machine_launch(
            machine,
            launch,
            crate::vmm::NativeBackend::is_available(native_bin.as_deref()),
            false,
        );
        if launch.kind == crate::launch::LINUX || launch.kind == crate::launch::WINDOWS {
            routing.kosm_bus_disabled = !crate::vmm::native::kosm_bus_for(&launch.kind);
        }
        let vmm_kind = crate::vmm::resolve_vmm_decision(launch.vmm, &routing).map_err(str::to_owned)?;
        if vmm_kind == crate::vmm::VmmKind::Qemu
            && crate::vmm::VmmPreference::from_env().unwrap_or(launch.vmm) == crate::vmm::VmmPreference::Auto
            && let Some(reason) = routing.auto_fallback_reason()
        {
            eprintln!("guesthouse-agent: {id}: vmm=auto selected QEMU ({reason})");
        }

        let (vmm_bin, mut launch, host) = match vmm_kind {
            crate::vmm::VmmKind::GuesthouseVmm => {
                let vmm_bin = native_bin.ok_or(
                    "guesthouse-vmm was requested, but the native VMM backend is not available.",
                )?;
                if launch.network.mode == crate::network::NetworkMode::Bridged {
                    return Err(
                        "Bridged networking requires QEMU; guesthouse-vmm supports NAT networking only."
                            .into(),
                    );
                }
                let tpm_builtin = crate::vmm::native::tpm_builtin_from_env();
                if launch.tpm_socket.is_some() && !tpm_builtin {
                    let exe = std::env::current_exe().and_then(fs::canonicalize).ok();
                    if crate::security::find_swtpm(exe.as_deref(), self.shared.config.signed).is_none() {
                        return Err(
                            "Virtual TPM 2.0 is enabled, but swtpm was not found (install with: brew install swtpm)."
                                .to_owned(),
                        );
                    }
                }
                let resolved_fsd = self.resolve_shared_folder_native(
                    machine,
                    &vmm_bin,
                    qemu_opt.as_deref(),
                    launch,
                )?;
                if let Some(problem) = launch.problem() {
                    return Err(problem);
                }
                let sound = launch.sound_on;
                let tso = launch.tso;
                let host_swap_mb = launch.host_swap_mb;
                let budget =
                    launch::resolve_memory_budget(launch, launch.kind == launch::LINUX, host_swap_mb);
                if let Some(line) = budget.log_line(id) {
                    eprintln!("{line}");
                }
                let hostmem_mb = budget.hostmem_bar2_mb;
                let kosm_bus = crate::vmm::native::kosm_bus_for(&launch.kind);
                let mut kosm_bus_services = if kosm_bus {
                    let mut svc = launch::kosm_bus_services();
                    if launch.kind != launch::LINUX {
                        svc.fs = false;
                    }
                    svc
                } else {
                    launch::KosmBusServices {
                        input: false,
                        stream: false,
                        fs: false,
                        net: false,
                        audio: false,
                    }
                };
                if kosm_bus
                    && launch.kind == launch::LINUX
                    && std::env::var_os(launch::KOSM_BUS_SERVICES_ENV).is_none()
                    && matches!(
                        &launch.shared_folder,
                        Some(launch::SharedFolder { way: launch::ShareWay::VirtioFs { .. }, .. })
                    )
                {
                    kosm_bus_services.fs = true;
                }
                if kosm_bus
                    && launch.kind == launch::LINUX
                    && sound
                    && std::env::var_os(launch::KOSM_BUS_SERVICES_ENV).is_none()
                {
                    kosm_bus_services.audio = true;
                }
                if matches!(
                    &launch.shared_folder,
                    Some(launch::SharedFolder { way: launch::ShareWay::VirtioFs { .. }, .. })
                ) && !(kosm_bus && kosm_bus_services.fs)
                {
                    return Err(
                        "VirtIO-FS on guesthouse-vmm requires Kosm-Bus with the fs service enabled (unset GUESTHOUSE_KOSM_BUS=0) or QEMU."
                            .to_owned(),
                    );
                }
                let kosm_fs_bin = resolved_fsd.or_else(|| {
                    (kosm_bus && kosm_bus_services.fs)
                        .then(|| crate::vmm::find_fsd_binary(&vmm_bin, qemu_opt.as_deref()))
                        .flatten()
                });
                let large_mtu = kosm_bus && kosm_bus_services.net;
                let mut launch = Launch {
                    sound,
                    tso,
                    large_mtu,
                    hostmem_mb,
                    host_swap_mb,
                    kosm_input: false,
                    kosm_bus,
                    kosm_bus_services,
                    kosm_fs_bin,
                    control_socket: launch.run_dir.join(crate::vmm::NATIVE_CONTROL_SOCKET),
                    ..launch.clone()
                };
                if tpm_builtin {
                    launch.tpm_state = None;
                    launch.tpm_socket = None;
                }
                if launch.secure_boot {
                    let mut dirs = Vec::new();
                    for bin in std::iter::once(vmm_bin.as_path()).chain(qemu_opt.as_deref()) {
                        if let Some(dir) = bin.parent() {
                            if let Some(contents) = dir.parent() {
                                dirs.push(contents.join("Resources/qemu"));
                            }
                            dirs.push(dir.to_path_buf());
                        }
                    }
                    if let Some(fw) = &self.shared.config.install.firmware_dir {
                        dirs.push(fw.clone());
                    }
                    launch.firmware_code = crate::security::find_secure_boot_firmware(
                        Path::new(&machine.folder),
                        &dirs,
                        self.shared.config.signed,
                    )
                    .ok_or_else(|| {
                        "Secure Boot is enabled, but edk2-aarch64-secure-code.fd was not found.".to_owned()
                    })?;
                }
                let host = self.find_graphics_host(pvg_host)?;
                let mut search_bins: Vec<&Path> = vec![vmm_bin.as_path()];
                if let Some(q) = qemu_opt.as_deref() {
                    search_bins.push(q);
                }
                self.settle_kosm_for(&mut launch, true, &search_bins, &host)?;
                (vmm_bin, launch, host)
            }
            crate::vmm::VmmKind::Qemu => {
                let qemu = qemu_opt.ok_or("No QEMU is set. Choose it in Settings, General.")?;
                if !qemu.is_file() {
                    return Err(format!("QEMU is not at {}", qemu.display()));
                }
                if launch.network.mode == crate::network::NetworkMode::Bridged
                    && !crate::probe::qemu_has_vmnet(&qemu)
                {
                    return Err("Bridged networking requires a QEMU built with vmnet support.".into());
                }
                self.resolve_shared_folder(id, machine, &qemu, share_program, launch)?;
                if let Some(problem) = launch.problem() {
                    return Err(problem);
                }
                // A machine's sound card plays on the Mac when this QEMU was built to.
                // The person's switch can turn that off, which gives it the silent backend.
                let sound = launch.sound_on && crate::probe::qemu_has_audio(&qemu, launch::SOUND_BACKEND);
                // A Linux machine's processors in x86's ordering when it asks and this QEMU knows how;
                // otherwise as any other, and the guest is not told.
                let tso = launch.tso && crate::probe::qemu_has_tso(&qemu);
                if launch.tso && !tso {
                    eprintln!(
                        "guesthouse-agent: {id}: machine.json asks for tso, but {} does not know -accel hvf,tso=on: started without it",
                        qemu.display()
                    );
                }
                let large_mtu = launch.large_mtu && crate::probe::qemu_has_user_mtu(&qemu);
                if launch.large_mtu && !large_mtu {
                    eprintln!(
                        "guesthouse-agent: {id}: {} does not advertise an MTU for user networking, using the default",
                        qemu.display()
                    );
                }
                let host_swap_mb = if launch.host_swap_mb > 0 && crate::probe::qemu_has_ram_swap(&qemu) {
                    launch.host_swap_mb
                } else {
                    if launch.host_swap_mb > 0 {
                        eprintln!(
                            "guesthouse-agent: {id}: host_swap_mb={} requested, but {} does not support blockdev ram-swap: started without it",
                            launch.host_swap_mb,
                            qemu.display()
                        );
                    }
                    0
                };
                let hostmem_supported =
                    launch.kind == launch::LINUX && crate::probe::qemu_has_hostmem(&qemu);
                let budget = launch::resolve_memory_budget(launch, hostmem_supported, host_swap_mb);
                if let Some(line) = budget.log_line(id) {
                    eprintln!("{line}");
                }
                let hostmem_mb = budget.hostmem_bar2_mb;
                let kosm_bus = launch::kosm_bus_for(
                    &launch.kind,
                    launch.kind == launch::LINUX && crate::probe::qemu_has_kosm_bus(&qemu),
                );
                let kosm_bus_services = if kosm_bus {
                    let requested = launch::kosm_bus_services();
                    launch::KosmBusServices {
                        input: requested.input,
                        stream: requested.stream,
                        fs: requested.fs && crate::probe::qemu_has_kosm_bus_property(&qemu, "fs-path"),
                        net: requested.net && crate::probe::qemu_has_kosm_bus_property(&qemu, "net-mac"),
                        audio: requested.audio
                            && crate::probe::qemu_has_kosm_bus_property(&qemu, "audio-rate"),
                    }
                } else {
                    launch::KosmBusServices::default()
                };
                let kosm_fs_bin = (kosm_bus && kosm_bus_services.fs)
                    .then(|| qemu.with_file_name("guesthouse-fsd"))
                    .filter(|path| path.is_file());
                let kosm_input = !(kosm_bus && kosm_bus_services.input)
                    && launch::kosm_input_for(
                        &launch.kind,
                        launch.kind == launch::LINUX && crate::probe::qemu_has_kosm_input(&qemu),
                    );
                let mut launch = Launch {
                    sound,
                    tso,
                    large_mtu,
                    hostmem_mb,
                    host_swap_mb,
                    kosm_input,
                    kosm_bus,
                    kosm_bus_services,
                    kosm_fs_bin,
                    ..launch.clone()
                };
                if launch.secure_boot {
                    let mut dirs = Vec::new();
                    if let Some(qdir) = qemu.parent() {
                        if let Some(contents) = qdir.parent() {
                            dirs.push(contents.join("Resources/qemu"));
                        }
                        dirs.push(qdir.to_path_buf());
                    }
                    if let Some(fw) = &self.shared.config.install.firmware_dir {
                        dirs.push(fw.clone());
                    }
                    launch.firmware_code = crate::security::find_secure_boot_firmware(
                        Path::new(&machine.folder),
                        &dirs,
                        self.shared.config.signed,
                    )
                    .ok_or_else(|| {
                        "Secure Boot is enabled, but edk2-aarch64-secure-code.fd was not found.".to_owned()
                    })?;
                }
                if launch.tpm_socket.is_some() {
                    let exe = std::env::current_exe().and_then(fs::canonicalize).ok();
                    if crate::security::find_swtpm(exe.as_deref(), self.shared.config.signed).is_none() {
                        return Err(
                            "Virtual TPM 2.0 is enabled, but swtpm was not found (install with: brew install swtpm)."
                                .to_owned(),
                        );
                    }
                }
                let host = self.check_graphics(&qemu, pvg_host)?;
                self.settle_kosm(&mut launch, &qemu, &host)?;
                (qemu, launch, host)
            }
        };

        let starting = crate::snapshots::lock_stopped(&self.shared.config.machines, machine)?;
        let run_dir = launch.run_dir.clone();
        store::make_run_folder_private(&run_dir)
            .map_err(|error| format!("cannot make {}: {error}", run_dir.display()))?;
        webdav::stop_leftover(&run_dir);
        for stale in [
            &launch.control_socket,
            &run_dir.join(crate::vmm::QEMU_CONTROL_SOCKET),
            &run_dir.join(crate::vmm::NATIVE_CONTROL_SOCKET),
            &run_dir.join(crate::vmm::NATIVE_PID_FILE),
            &run_dir.join(crate::vmm::BACKEND_MARKER_FILE),
            &launch.input_socket,
            &run_dir.join(launch::INPUT_RING_FILE),
            &run_dir.join(launch::INPUT_WAKE_FILE),
            &run_dir.join(crate::input_ring::KOSM_BUS_INPUT_SHM_FILE),
            &run_dir.join(crate::input_ring::KOSM_BUS_INPUT_WAKE_FILE),
            &run_dir.join(crate::guest_files::KOSM_STREAM_SHM_FILE),
            &run_dir.join(crate::guest_files::KOSM_STREAM_WAKE_FILE),
            &run_dir.join(crate::guest_files::KOSM_DROP_SPACE_WAKE_FILE),
            &launch.remote_socket,
            &launch.clipboard_socket,
            &launch.guest_agent_socket,
            &run_dir.join("serial.sock"),
            &run_dir.join(PID_FILE),
            &run_dir.join(launch::QEMU_PID_FILE),
            &run_dir.join(crate::security::TPM_PID_FILE),
            &run_dir.join(crate::security::TPM_SOCKET),
            &run_dir.join("apps.sock"),
            &run_dir.join(vdec::VDEC_SOCKET_FILE),
            &run_dir.join(vdec::VDEC_PID_FILE),
            &run_dir.join(vdec::VDEC_LOG_FILE),
        ] {
            let _ = fs::remove_file(stale);
        }
        crate::throwaway::prepare_run(machine, &mut launch)?;
        let agent = self.clone();
        let id = id.to_string();
        thread::spawn(move || {
            // The PID is published by spawn_vmm. Do not lose the lock when
            // the request returns to the client before this worker starts.
            let _starting = starting;
            let started = agent.start_host(&id, run, &launch, &host).and_then(|()| {
                agent
                    .start_tpm(&launch)
                    .and_then(|()| {
                        agent
                            .spawn_vmm(&id, run, &mut launch, vmm_kind, &vmm_bin)
                            .inspect(|()| agent.start_vdec(&id, &launch))
                            .inspect_err(|_| {
                                agent.stop_tpm(&launch.run_dir);
                            })
                    })
                    .inspect_err(|_| agent.stop_host(&id))
            });
            if let Err(reason) = started {
                crate::throwaway::cleanup_after_stop(
                    &agent.shared.config.machines,
                    &id,
                    &launch.run_dir,
                    false,
                );
                agent.apply(&id, Some(run), Event::StartRefused { reason });
            }
        });
        Ok(())
    }

    /// Starts the selected VMM process (`QEMU` or native `guesthouse-vmm`) and the threads that
    /// watch it.
    fn spawn_vmm(
        &self,
        id: &str,
        run: u64,
        launch: &mut Launch,
        vmm_kind: crate::vmm::VmmKind,
        binary: &Path,
    ) -> Result<(), String> {
        let overlay = if vmm_kind == crate::vmm::VmmKind::Qemu {
            alpine::prepare(launch).or_else(|| kali::prepare(launch))
        } else {
            None
        };
        let run_dir = &launch.run_dir;
        let _ = fs::write(
            run_dir.join(crate::vmm::BACKEND_MARKER_FILE),
            format!("{}\n", vmm_kind.marker_name()),
        );
        let log_file = vmm_kind.log_file_name();
        let log = crate::agent_log::output(&run_dir.join(log_file), false)
            .map_err(|error| format!("cannot write {}: {error}", run_dir.join(log_file).display()))?;
        let mut command = crate::environment::Child::Tool.command(binary);
        match vmm_kind {
            crate::vmm::VmmKind::Qemu => {
                command.args(launch::qemu_args(launch)).envs(launch::qemu_env(launch));
            }
            crate::vmm::VmmKind::GuesthouseVmm => {
                command.args(crate::vmm::native::command_args(
                    launch,
                    run_dir,
                    launch.kosm_fs_bin.as_deref(),
                    launch.kosm_bus_services,
                ));
            }
        }
        command
            .current_dir(run_dir)
            .stdin(Stdio::null())
            .stdout(log.try_clone().map_err(|error| error.to_string())?)
            .stderr(log)
            // Its own process group, so a signal meant for the agent does not reach it.
            .process_group(0);
        let webdav = webdav::start(launch)?;
        let mut child =
            command.spawn().map_err(|error| format!("cannot run {}: {error}", binary.display()))?;
        let pid = process::identify(child.id() as i32).unwrap_or(Pid {
            pid: child.id() as i32,
            // It was gone before it could be looked at; the watcher is about to say so.
            started: "0.000000".into(),
        });
        if let Err(error) = process::write_file(&run_dir.join(PID_FILE), &pid) {
            // Another client must never find writable disks with an untracked VMM.
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("Cannot record the machine process: {error}"));
        }
        if let Some(slot) = lock(&self.shared.slots).get_mut(id) {
            slot.pid = Some(pid);
        }
        let agent = self.clone();
        let (watch_id, watch_dir) = (id.to_string(), run_dir.clone());
        thread::spawn(move || {
            agent.watch_child(&watch_id, run, child, &watch_dir, webdav);
            drop(overlay);
        });
        let agent = self.clone();
        let (ready_id, socket) = (id.to_string(), run_dir.join(vmm_kind.control_socket_name()));
        thread::spawn(move || agent.wait_until_ready(&ready_id, run, &socket));
        Ok(())
    }

    /// Waits for QEMU, our own child, and tells how it ended.
    fn watch_child(
        &self,
        id: &str,
        run: u64,
        mut child: std::process::Child,
        run_dir: &Path,
        webdav: Option<webdav::Server>,
    ) {
        let status = child.wait();
        drop(webdav);
        let _ = fs::remove_file(run_dir.join(PID_FILE));
        let _ = fs::remove_file(run_dir.join(launch::INPUT_RING_FILE));
        let _ = fs::remove_file(run_dir.join(launch::INPUT_WAKE_FILE));
        let _ = fs::remove_file(run_dir.join(crate::input_ring::KOSM_BUS_INPUT_SHM_FILE));
        let _ = fs::remove_file(run_dir.join(crate::input_ring::KOSM_BUS_INPUT_WAKE_FILE));
        let _ = fs::remove_file(run_dir.join(crate::guest_files::KOSM_STREAM_SHM_FILE));
        let _ = fs::remove_file(run_dir.join(crate::guest_files::KOSM_STREAM_WAKE_FILE));
        let _ = fs::remove_file(run_dir.join(crate::guest_files::KOSM_DROP_SPACE_WAKE_FILE));
        let event = Event::Exited(ending::of_child(run_dir, status));
        self.share_stop(id);
        self.stop_vdec(id, run_dir);
        self.stop_host(id);
        self.stop_tpm(run_dir);
        crate::throwaway::cleanup_after_stop(&self.shared.config.machines, id, run_dir, true);
        self.apply(id, Some(run), event);
    }

    /// Calls the machine running once QEMU answers on its control socket.
    fn wait_until_ready(&self, id: &str, run: u64, socket: &Path) {
        let deadline = Instant::now() + self.shared.config.start_timeout;
        let mut directory = crate::watch::Watch::parent(socket);
        while Instant::now() < deadline {
            if !self.is_starting(id, run) {
                return;
            }
            if crate::vmm::control_for_socket(socket).ping().is_ok() {
                self.apply(id, Some(run), Event::Ready);
                self.share_when_ready(id);
                return;
            }
            // Creation can precede listen(). Only a QMP handshake counts,
            // and the usual retry stays in place if nothing else is written.
            let left = POLL.min(deadline.saturating_duration_since(Instant::now()));
            if let Some((_, watch)) = &directory {
                if watch.wait(left).is_err() {
                    directory = None;
                }
            } else {
                thread::sleep(left);
            }
        }
        if matches!(self.apply(id, Some(run), Event::StartTimedOut), Status::Failed { .. }) {
            let pid = lock(&self.shared.slots).get(id).and_then(|slot| slot.pid.clone());
            if let Some(pid) = pid {
                process::terminate(&pid);
            }
        }
    }

    fn is_starting(&self, id: &str, run: u64) -> bool {
        lock(&self.shared.slots)
            .get(id)
            .is_some_and(|slot| slot.run == run && slot.status() == Status::Starting)
    }

    /// A start: applies it and opens a new run.
    fn begin(&self, id: &str, event: Event) -> Result<u64, Refused> {
        let mut slots = lock(&self.shared.slots);
        let slot = slots.entry(id.to_string()).or_default();
        let new = state::next(&slot.status(), &event)?;
        slot.run += 1;
        slot.resume_pending = false;
        slot.ticket += 1;
        slot.pid = None;
        slot.graphics = GraphicsNews::default();
        slot.snapshotting = false;
        slot.again = None;
        slot.disc = Arc::default();
        self.set(id, slot, new);
        Ok(slot.run)
    }

    /// A shutdown or force off the user asked for: applies it and returns its ticket. `again` is
    /// what to start the machine with once it stopped (a restart); any other ask lets go of one
    /// asked for before.
    fn ask(&self, id: &str, event: Event, again: Option<StartAgain>) -> Result<(u64, bool), String> {
        let mut slots = lock(&self.shared.slots);
        let slot = slots.entry(id.to_string()).or_default();
        let before = slot.status();
        let new = state::next(&before, &event).map_err(|refused| refused.0)?;
        slot.ticket += 1;
        slot.again = again;
        self.set(id, slot, new);
        Ok((slot.ticket, before == Status::Paused || slot.resume_pending))
    }

    /// Applies something that happened, for the run it belongs to (or any run with `None`). A
    /// machine that stopped with a restart asked for is started again.
    fn apply(&self, id: &str, run: Option<u64>, event: Event) -> Status {
        let (new, again) = {
            let mut slots = lock(&self.shared.slots);
            let slot = slots.entry(id.to_string()).or_default();
            if run.is_some_and(|run| run != slot.run) {
                return slot.status();
            }
            // Only what the user asks can be refused; the rest changes nothing when it does not fit.
            let new = state::next(&slot.status(), &event).unwrap_or_else(|_| slot.status());
            self.set(id, slot, new.clone());
            let ended = matches!(event, Event::Exited(_));
            let again = if ended { slot.again.take() } else { None };
            (new.clone(), again.filter(|_| new == Status::Stopped))
        };
        if let Some(again) = again {
            self.start_again(id, again);
        }
        new
    }

    /// Stores a new status and tells everyone if it is a change.
    fn set(&self, id: &str, slot: &mut Slot, new: Status) {
        if slot.status() == new {
            return;
        }
        eprintln!(
            "guesthouse-agent: {id}: {}{}",
            new.name(),
            new.reason().map(|r| format!(": {r}")).unwrap_or_default()
        );
        if new == Status::Stopped {
            slot.graphics = GraphicsNews::default();
        }
        let line = StateChange::line(slot.told(id, &new));
        slot.status = Some(new);
        lock(&self.shared.subscribers).retain(|(_, sender)| sender.send(line.clone()).is_ok());
    }

    /// Storage changes leave the power state alone. Tell other windows to refresh their cards.
    fn storage_changed(&self, id: &str, slot: &Slot) {
        let line = StateChange::line(slot.told(id, &slot.status()));
        lock(&self.shared.subscribers).retain(|(_, sender)| sender.send(line.clone()).is_ok());
    }

    /// Notes what happened to the graphics process of `run`, and tells everyone the machine's
    /// state again when `tell`: news that changes no status is news all the same.
    fn note_graphics(&self, id: &str, run: u64, tell: bool, change: impl FnOnce(&mut GraphicsNews)) {
        let mut slots = lock(&self.shared.slots);
        let Some(slot) = slots.get_mut(id).filter(|slot| slot.run == run) else {
            return;
        };
        // A graphics watcher can finish after the shutdown or QEMU's own exit.
        if !slot.status().is_alive() || matches!(slot.status, Some(Status::ShuttingDown { .. })) {
            return;
        }
        change(&mut slot.graphics);
        if tell {
            let line = StateChange::line(slot.told(id, &slot.status()));
            lock(&self.shared.subscribers).retain(|(_, sender)| sender.send(line.clone()).is_ok());
        }
    }
}

/// The machine id a run folder belongs to: the folder's name.
fn id_of(run_dir: &Path) -> String {
    run_dir.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default()
}

/// A lock that a panicking thread did not poison for good: the data is plain state.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod native_vmm_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::mpsc;

    fn write_exec(path: &Path, body: &str) {
        fs::write(path, body).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn wait_for_state(events: &mpsc::Receiver<String>, machine: &str, want: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut seen = Vec::new();
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            let Ok(line) = events.recv_timeout(left) else { break };
            let ev: serde_json::Value = serde_json::from_str(&line).unwrap();
            if ev["event"] == "state" && ev["machine"] == machine {
                let st = ev["state"].as_str().unwrap_or_default().to_owned();
                seen.push(st.clone());
                if st == want {
                    return;
                }
                assert_ne!(st, "failed", "{machine} failed unexpectedly: {ev}");
            }
        }
        panic!("{machine} never reached {want}; saw {seen:?}");
    }

    #[test]
    fn agent_auto_routes_linux_to_native_guesthouse_vmm_and_runs_full_lifecycle() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let machines = dir.path().join("Machines");
        let vm = machines.join("fed");
        let helpers = dir.path().join("Helpers");
        fs::create_dir_all(&vm).unwrap();
        fs::create_dir_all(&helpers).unwrap();

        fs::write(vm.join("disk.img"), vec![0x33u8; 65_536]).unwrap();
        fs::write(vm.join("code.fd"), b"uefi-code").unwrap();
        fs::write(vm.join("vars.fd"), b"uefi-vars").unwrap();
        fs::write(vm.join("kosmfb.rom"), b"rom").unwrap();
        fs::write(
            vm.join(store::MACHINE_FILE),
            serde_json::json!({
                "name": "Fedora",
                "kind": "linux",
                "cores": 4,
                "memory_mb": 4096,
                "disk": "disk.img",
                "firmware_code": "code.fd",
                "firmware_vars": "vars.fd",
                "tso": true,
                "memory_give_back": true,
                "host_swap_mb": 1024,
                "vmm": "auto"
            })
            .to_string(),
        )
        .unwrap();

        // Fake guesthouse-pvg-host + required sibling libkosm_host.dylib.
        let fake_host = helpers.join("guesthouse-pvg-host");
        fs::write(helpers.join(launch::KOSM_DYLIB), b"dylib").unwrap();
        write_exec(
            &fake_host,
            r#"#!/usr/bin/python3
import os, signal, socket, sys, time
args = sys.argv[1:]
sock_path = args[args.index("--socket") + 1]
if os.path.exists(sock_path):
    os.unlink(sock_path)
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.bind(sock_path)
s.listen(4)
signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
while True:
    time.sleep(0.5)
"#,
        );

        // Dummy qemu-system-aarch64 (must NOT be executed when auto picks sibling guesthouse-vmm).
        let dummy_qemu = helpers.join("qemu-system-aarch64");
        write_exec(&dummy_qemu, "#!/bin/sh\necho 'QEMU SHOULD NOT RUN' >&2\nexit 99\n");

        // Fake sibling guesthouse-vmm implementing the frozen CLI flags and vmm.sock JSON RPC.
        let fake_vmm = helpers.join("guesthouse-vmm");
        write_exec(
            &fake_vmm,
            r#"#!/usr/bin/python3
import json, os, signal, socket, sys

args = sys.argv[1:]
with open("fake-vmm.args", "w", encoding="utf-8") as f:
    for a in args:
        f.write(a + "\n")

vmm_sock = args[args.index("--vmm-sock") + 1]
pid_file = args[args.index("--pid-file") + 1]
with open(pid_file, "w", encoding="ascii") as f:
    f.write(f"{os.getpid()}\n")

sys.stderr.write("guesthouse-vmm: started\n")
sys.stderr.flush()

if os.path.exists(vmm_sock):
    os.unlink(vmm_sock)
srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
srv.bind(vmm_sock)
srv.listen(8)

running = True

def cleanup(code):
    try:
        srv.close()
    except OSError:
        pass
    for p in (vmm_sock, pid_file):
        try:
            os.unlink(p)
        except OSError:
            pass
    sys.exit(code)

signal.signal(signal.SIGTERM, lambda *_: cleanup(0))

while True:
    conn, _ = srv.accept()
    with conn:
        data = b""
        while b"\n" not in data:
            chunk = conn.recv(4096)
            if not chunk:
                break
            data += chunk
        if not data:
            continue
        req = json.loads(data.decode("utf-8"))
        op = req.get("op")
        if op == "status":
            reply = {"ok": True, "running": running}
        elif op == "stop":
            running = False
            reply = {"ok": True}
        elif op == "cont":
            running = True
            reply = {"ok": True}
        elif op == "powerdown":
            conn.sendall((json.dumps({"ok": True}) + "\n").encode("utf-8"))
            cleanup(0)
        elif op == "quit":
            conn.sendall((json.dumps({"ok": True}) + "\n").encode("utf-8"))
            cleanup(0)
        else:
            reply = {"ok": False, "error": f"unknown {op}"}
        conn.sendall((json.dumps(reply) + "\n").encode("utf-8"))
"#,
        );

        let agent = Agent::new(Config {
            machines: machines.clone(),
            qemu: Some(dummy_qemu),
            rmhost: None,
            pvg_host: Some(fake_host),
            share: None,
            vdec: None,
            install: InstallConfig::default(),
            signed: false,
            shutdown_timeout: Duration::from_secs(5),
            second_press_after: Duration::from_secs(2),
            start_timeout: Duration::from_secs(10),
        });
        let (tx, rx) = mpsc::channel();
        let _sub = agent.subscribe(tx);

        // 1. Start Linux machine -> auto selects guesthouse-vmm and reaches Running via vmm.sock.
        let start_reply: serde_json::Value =
            serde_json::from_str(&agent.handle(r#"{"v":1,"id":1,"op":"start","machine":"fed"}"#)).unwrap();
        assert_eq!(start_reply["ok"], true, "{start_reply}");
        wait_for_state(&rx, "fed", "running");

        let run_dir = store::run_folder(&machines, "fed");
        assert_eq!(crate::vmm::detect_kind(&run_dir), crate::vmm::VmmKind::GuesthouseVmm);
        assert!(run_dir.join(crate::vmm::NATIVE_LOG_FILE).is_file());
        assert!(fs::read_to_string(run_dir.join(crate::vmm::NATIVE_LOG_FILE)).unwrap().contains("started"));
        assert!(!run_dir.join(crate::vmm::QEMU_CONTROL_SOCKET).exists());

        let emitted: Vec<String> = fs::read_to_string(run_dir.join("fake-vmm.args"))
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        for pair in [
            ["--guest", "linux"],
            ["--acpi", "0"],
            ["--smbios", "1"],
            ["--cpus", "4"],
            ["--memory-mb", "4096"],
            ["--disk-controller", "nvme"],
            ["--disk-serial", "win0"],
            ["--disk-queues", "4"],
            ["--disk-flush", "barrier"],
            ["--disk-nocache", "0"],
            ["--ram-swap-mb", "1024"],
            ["--tso", "1"],
            ["--balloon", "1"],
            ["--pvg-slot", "0x10"],
            ["--pvg-kosm-only", "1"],
            ["--kosm-bus", "input+stream+audio"],
            ["--audio-rate", "48000"],
        ] {
            assert!(emitted.windows(2).any(|w| w == pair), "missing {pair:?} in {emitted:?}");
        }

        // 2. Live APFS snapshot over vmm.sock (`stop` -> clone `disk.img` & `vars.fd` -> `cont`).
        let snap_reply: serde_json::Value = serde_json::from_str(
            &agent.handle(r#"{"v":1,"id":2,"op":"snapshot","machine":"fed","name":"Live Native"}"#),
        )
        .unwrap();
        assert_eq!(snap_reply["ok"], true, "{snap_reply}");
        let snap_id = snap_reply["snapshot"]["id"].as_u64().unwrap();
        assert!(vm.join("Snapshots").join(snap_id.to_string()).join("disk.img").is_file());
        assert!(vm.join("Snapshots").join(snap_id.to_string()).join("vars.fd").is_file());

        // 3. Pause and continue over vmm.sock.
        assert!(agent.handle(r#"{"v":1,"id":3,"op":"pause","machine":"fed"}"#).contains(r#""ok":true"#));
        wait_for_state(&rx, "fed", "paused");
        assert!(agent.handle(r#"{"v":1,"id":4,"op":"continue","machine":"fed"}"#).contains(r#""ok":true"#));
        wait_for_state(&rx, "fed", "running");

        // 4. Graceful shutdown over vmm.sock (`powerdown`) -> clean `off` transition.
        assert!(agent.handle(r#"{"v":1,"id":5,"op":"shutdown","machine":"fed"}"#).contains(r#""ok":true"#));
        wait_for_state(&rx, "fed", "off");
    }

    #[test]
    fn agent_explicit_native_routes_windows_to_guesthouse_vmm_with_pvg_and_kosm_bus() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let machines = dir.path().join("Machines");
        let win_native = machines.join("win11");
        let win_auto = machines.join("win11-auto");
        let win_tpm = machines.join("win11-tpm");
        let helpers = dir.path().join("Helpers");
        for d in [&win_native, &win_auto, &win_tpm, &helpers] {
            fs::create_dir_all(d).unwrap();
        }

        for (vm_dir, vmm_pref, tpm) in [
            (&win_native, "guesthouse-vmm", false),
            (&win_auto, "auto", false),
            (&win_tpm, "guesthouse-vmm", true),
        ] {
            fs::write(vm_dir.join("disk.img"), vec![0x44u8; 65_536]).unwrap();
            fs::write(vm_dir.join("code.fd"), b"uefi-code").unwrap();
            fs::write(vm_dir.join("vars.fd"), b"uefi-vars").unwrap();
            fs::write(vm_dir.join("kosmfb.rom"), b"rom").unwrap();
            fs::write(
                vm_dir.join(store::MACHINE_FILE),
                serde_json::json!({
                    "name": "Windows 11",
                    "kind": "windows",
                    "cores": 4,
                    "memory_mb": 4096,
                    "disk": "disk.img",
                    "firmware_code": "code.fd",
                    "firmware_vars": "vars.fd",
                    "tpm": tpm,
                    "vmm": vmm_pref
                })
                .to_string(),
            )
            .unwrap();
        }

        let fake_host = helpers.join("guesthouse-pvg-host");
        fs::write(helpers.join(launch::KOSM_DYLIB), b"dylib").unwrap();
        write_exec(
            &fake_host,
            r#"#!/usr/bin/python3
import os, signal, socket, sys, time
args = sys.argv[1:]
sock_path = args[args.index("--socket") + 1]
if os.path.exists(sock_path):
    os.unlink(sock_path)
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.bind(sock_path)
s.listen(4)
signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
while True:
    time.sleep(0.5)
"#,
        );

        let dummy_qemu = helpers.join("qemu-system-aarch64");
        write_exec(&dummy_qemu, "#!/bin/sh\necho 'QEMU_SELECTED' >&2\nexit 99\n");

        let fake_vmm = helpers.join("guesthouse-vmm");
        write_exec(
            &fake_vmm,
            r#"#!/usr/bin/python3
import json, os, signal, socket, sys

args = sys.argv[1:]
with open("fake-vmm.args", "w", encoding="utf-8") as f:
    for a in args:
        f.write(a + "\n")

vmm_sock = args[args.index("--vmm-sock") + 1]
pid_file = args[args.index("--pid-file") + 1]
with open(pid_file, "w", encoding="ascii") as f:
    f.write(f"{os.getpid()}\n")

if os.path.exists(vmm_sock):
    os.unlink(vmm_sock)
srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
srv.bind(vmm_sock)
srv.listen(8)

running = True

def cleanup(code):
    try:
        srv.close()
    except OSError:
        pass
    for p in (vmm_sock, pid_file):
        try:
            os.unlink(p)
        except OSError:
            pass
    sys.exit(code)

signal.signal(signal.SIGTERM, lambda *_: cleanup(0))

while True:
    conn, _ = srv.accept()
    with conn:
        data = b""
        while b"\n" not in data:
            chunk = conn.recv(4096)
            if not chunk:
                break
            data += chunk
        if not data:
            continue
        req = json.loads(data.decode("utf-8"))
        op = req.get("op")
        if op == "status":
            reply = {"ok": True, "running": running}
        elif op == "stop":
            running = False
            reply = {"ok": True}
        elif op == "cont":
            running = True
            reply = {"ok": True}
        elif op == "powerdown" or op == "quit":
            conn.sendall((json.dumps({"ok": True}) + "\n").encode("utf-8"))
            cleanup(0)
        else:
            reply = {"ok": False, "error": f"unknown {op}"}
        conn.sendall((json.dumps(reply) + "\n").encode("utf-8"))
"#,
        );

        let agent = Agent::new(Config {
            machines: machines.clone(),
            qemu: Some(dummy_qemu),
            rmhost: None,
            pvg_host: Some(fake_host),
            share: None,
            vdec: None,
            install: InstallConfig::default(),
            signed: false,
            shutdown_timeout: Duration::from_secs(5),
            second_press_after: Duration::from_secs(2),
            start_timeout: Duration::from_secs(10),
        });
        let (tx, rx) = mpsc::channel();
        let _sub = agent.subscribe(tx);

        // 1. Explicit native Windows 11 starts guesthouse-vmm with Profil B slot 0x06, ACPI,
        //    SMBIOS, NVMe, pvg-host, and kosm-bus.
        let start_reply: serde_json::Value =
            serde_json::from_str(&agent.handle(r#"{"v":1,"id":1,"op":"start","machine":"win11"}"#)).unwrap();
        assert_eq!(start_reply["ok"], true, "{start_reply}");
        wait_for_state(&rx, "win11", "running");

        let run_dir = store::run_folder(&machines, "win11");
        assert_eq!(crate::vmm::detect_kind(&run_dir), crate::vmm::VmmKind::GuesthouseVmm);
        let emitted: Vec<String> = fs::read_to_string(run_dir.join("fake-vmm.args"))
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        for pair in [
            ["--guest", "windows"],
            ["--acpi", "1"],
            ["--smbios", "1"],
            ["--disk-controller", "nvme"],
            ["--disk-serial", "win0"],
            ["--pvg-slot", "0x06"],
            ["--pvg-hostmem-mb", "0"],
            ["--pvg-kosm-only", "1"],
            ["--kosm-bus", "input+stream"],
            ["--tso", "0"],
            ["--balloon", "0"],
        ] {
            assert!(emitted.windows(2).any(|w| w == pair), "missing {pair:?} in {emitted:?}");
        }
        assert!(emitted.windows(2).any(|w| w[0] == "--pvg-socket" && w[1].ends_with("/host.sock")));

        assert!(agent.handle(r#"{"v":1,"id":2,"op":"shutdown","machine":"win11"}"#).contains(r#""ok":true"#));
        wait_for_state(&rx, "win11", "off");

        // 2. Windows with vmm="auto" stays on QEMU (refused by dummy QEMU probe, never hits native).
        let auto_reply: serde_json::Value =
            serde_json::from_str(&agent.handle(r#"{"v":1,"id":3,"op":"start","machine":"win11-auto"}"#))
                .unwrap();
        assert_eq!(auto_reply["ok"], false, "dummy qemu must reject auto-routed windows: {auto_reply}");
        assert!(!store::run_folder(&machines, "win11-auto").join("fake-vmm.args").exists());

        // 3. Windows with vmm="guesthouse-vmm" and tpm=true is allowed natively (never rejected
        //    with the legacy "Virtual TPM 2.0 requires QEMU." refusal).
        let tpm_reply: serde_json::Value =
            serde_json::from_str(&agent.handle(r#"{"v":1,"id":4,"op":"start","machine":"win11-tpm"}"#))
                .unwrap();
        if tpm_reply["ok"] == false {
            let err = tpm_reply["error"].as_str().unwrap_or_default();
            assert!(
                err.contains("swtpm was not found"),
                "expected missing swtpm error rather than QEMU-only refusal, got: {err}"
            );
        } else {
            wait_for_state(&rx, "win11-tpm", "running");
            let tpm_run = store::run_folder(&machines, "win11-tpm");
            let tpm_emitted: Vec<String> = fs::read_to_string(tpm_run.join("fake-vmm.args"))
                .unwrap()
                .lines()
                .map(str::to_owned)
                .collect();
            assert!(
                tpm_emitted.windows(2).any(|w| w[0] == "--tpm-socket" && w[1].ends_with("/tpm.sock")),
                "expected --tpm-socket in {tpm_emitted:?}"
            );
            assert!(
                agent.handle(r#"{"v":1,"id":5,"op":"shutdown","machine":"win11-tpm"}"#).contains(r#""ok":true"#)
            );
            wait_for_state(&rx, "win11-tpm", "off");
        }
    }

    #[test]
    fn agent_existing_fedora_without_vmm_key_uses_native_and_falls_back_cleanly_to_qemu() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let machines = dir.path().join("Machines");
        let helpers_with_vmm = dir.path().join("HelpersWithVmm");
        let helpers_no_vmm = dir.path().join("HelpersNoVmm");
        for d in [&machines, &helpers_with_vmm, &helpers_no_vmm] {
            fs::create_dir_all(d).unwrap();
        }

        let make_vm = |id: &str, extra: serde_json::Value| {
            let vm = machines.join(id);
            fs::create_dir_all(&vm).unwrap();
            fs::write(vm.join("disk.img"), vec![0x22u8; 65_536]).unwrap();
            fs::write(vm.join("extra.img"), vec![0x11u8; 4_096]).unwrap();
            fs::write(vm.join("code.fd"), b"uefi-code").unwrap();
            fs::write(vm.join("vars.fd"), b"uefi-vars").unwrap();
            fs::write(vm.join("kosmfb.rom"), b"rom").unwrap();
            let mut obj = serde_json::json!({
                "name": id,
                "kind": "linux",
                "cores": 4,
                "memory_mb": 2048,
                "disk": "disk.img",
                "firmware_code": "code.fd",
                "firmware_vars": "vars.fd",
                "tso": true,
                "memory_give_back": true
            });
            if let (Some(base), Some(add)) = (obj.as_object_mut(), extra.as_object()) {
                for (k, v) in add {
                    base.insert(k.clone(), v.clone());
                }
            }
            fs::write(vm.join(store::MACHINE_FILE), obj.to_string()).unwrap();
        };

        // Existing Fedora VM with NO "vmm" key at all (implicit "auto", default sound on).
        make_vm("fed-legacy", serde_json::json!({}));
        // Existing Fedora VM with sound explicitly off -> omits Kosm-Audio service.
        make_vm("fed-muted", serde_json::json!({ "sound": false }));
        // Explicit QEMU override even when guesthouse-vmm is bundled.
        make_vm("fed-qemu", serde_json::json!({ "vmm": "qemu" }));
        // Remote View enabled without "vmm" key -> must fall back to QEMU.
        make_vm("fed-remote", serde_json::json!({ "allow_remote_view": true }));
        // MCP enabled without "vmm" key -> must fall back to QEMU.
        make_vm("fed-mcp", serde_json::json!({ "allow_mcp": true }));
        // Read-only extra disk without "vmm" key -> must fall back to QEMU.
        make_vm(
            "fed-ro-extra",
            serde_json::json!({ "extra_disks": [{ "path": "extra.img", "read_only": true, "controller": "virtio-blk" }] }),
        );
        // Read-only extra disk with explicit native -> must be refused (never opened read-write).
        make_vm(
            "fed-ro-native",
            serde_json::json!({
                "vmm": "guesthouse-vmm",
                "extra_disks": [{ "path": "extra.img", "read_only": true, "controller": "virtio-blk" }]
            }),
        );

        let fake_host_script = r#"#!/usr/bin/python3
import os, signal, socket, sys, time
args = sys.argv[1:]
sock_path = args[args.index("--socket") + 1]
if os.path.exists(sock_path):
    os.unlink(sock_path)
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.bind(sock_path)
s.listen(4)
signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
while True:
    time.sleep(0.5)
"#;
        let fake_vmm_script = r#"#!/usr/bin/python3
import json, os, signal, socket, sys
args = sys.argv[1:]
with open("fake-vmm.args", "w", encoding="utf-8") as f:
    for a in args:
        f.write(a + "\n")
vmm_sock = args[args.index("--vmm-sock") + 1]
pid_file = args[args.index("--pid-file") + 1]
with open(pid_file, "w", encoding="ascii") as f:
    f.write(f"{os.getpid()}\n")
if os.path.exists(vmm_sock):
    os.unlink(vmm_sock)
srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
srv.bind(vmm_sock)
srv.listen(8)
def cleanup(code):
    try:
        srv.close()
    except OSError:
        pass
    for p in (vmm_sock, pid_file):
        try:
            os.unlink(p)
        except OSError:
            pass
    sys.exit(code)
signal.signal(signal.SIGTERM, lambda *_: cleanup(0))
while True:
    conn, _ = srv.accept()
    with conn:
        data = b""
        while b"\n" not in data:
            chunk = conn.recv(4096)
            if not chunk:
                break
            data += chunk
        if not data:
            continue
        req = json.loads(data.decode("utf-8"))
        op = req.get("op")
        if op == "status":
            conn.sendall(b'{"ok":true,"running":true}\n')
        elif op in ("powerdown", "quit"):
            conn.sendall(b'{"ok":true}\n')
            cleanup(0)
        else:
            conn.sendall(b'{"ok":true}\n')
"#;
        let sentinel_qemu_script = "#!/bin/sh\necho 'QEMU_FALLBACK_PROBE' >&2\nexit 99\n";

        for h in [&helpers_with_vmm, &helpers_no_vmm] {
            fs::write(h.join(launch::KOSM_DYLIB), b"dylib").unwrap();
            write_exec(&h.join("guesthouse-pvg-host"), fake_host_script);
            write_exec(&h.join("qemu-system-aarch64"), sentinel_qemu_script);
        }
        write_exec(&helpers_with_vmm.join("guesthouse-vmm"), fake_vmm_script);

        // A) Bundle WITH guesthouse-vmm:
        let agent_native = Agent::new(Config {
            machines: machines.clone(),
            qemu: Some(helpers_with_vmm.join("qemu-system-aarch64")),
            rmhost: None,
            pvg_host: Some(helpers_with_vmm.join("guesthouse-pvg-host")),
            share: None,
            vdec: None,
            install: InstallConfig::default(),
            signed: false,
            shutdown_timeout: Duration::from_secs(5),
            second_press_after: Duration::from_secs(2),
            start_timeout: Duration::from_secs(10),
        });
        let (tx, rx) = mpsc::channel();
        let _sub = agent_native.subscribe(tx);

        // 1. Existing Fedora without "vmm" key auto-starts on guesthouse-vmm with NVMe default.
        let r: serde_json::Value = serde_json::from_str(
            &agent_native.handle(r#"{"v":1,"id":1,"op":"start","machine":"fed-legacy"}"#),
        )
        .unwrap();
        assert_eq!(r["ok"], true, "{r}");
        wait_for_state(&rx, "fed-legacy", "running");
        let run_dir = store::run_folder(&machines, "fed-legacy");
        assert_eq!(crate::vmm::detect_kind(&run_dir), crate::vmm::VmmKind::GuesthouseVmm);
        let emitted: Vec<String> =
            fs::read_to_string(run_dir.join("fake-vmm.args")).unwrap().lines().map(str::to_owned).collect();
        assert!(emitted.windows(2).any(|w| w == ["--disk-controller", "nvme"]), "{emitted:?}");
        assert!(
            emitted.windows(2).any(|w| w == ["--kosm-bus", "input+stream+audio"]),
            "expected Kosm-Audio enabled when sound is on: {emitted:?}"
        );
        assert!(
            emitted.windows(2).any(|w| w == ["--audio-rate", "48000"]),
            "expected --audio-rate 48000 when sound is on: {emitted:?}"
        );
        assert!(
            agent_native
                .handle(r#"{"v":1,"id":2,"op":"shutdown","machine":"fed-legacy"}"#)
                .contains(r#""ok":true"#)
        );
        wait_for_state(&rx, "fed-legacy", "off");

        // 1b. Fedora with sound=false omits Kosm-Audio.
        let r_muted: serde_json::Value = serde_json::from_str(
            &agent_native.handle(r#"{"v":1,"id":21,"op":"start","machine":"fed-muted"}"#),
        )
        .unwrap();
        assert_eq!(r_muted["ok"], true, "{r_muted}");
        wait_for_state(&rx, "fed-muted", "running");
        let muted_run = store::run_folder(&machines, "fed-muted");
        let muted_emitted: Vec<String> = fs::read_to_string(muted_run.join("fake-vmm.args"))
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        assert!(
            muted_emitted.windows(2).any(|w| w == ["--kosm-bus", "input+stream"]),
            "expected Kosm-Audio omitted when sound is off: {muted_emitted:?}"
        );
        assert!(
            !muted_emitted.iter().any(|a| a == "--audio-rate"),
            "unexpected --audio-rate when sound is off: {muted_emitted:?}"
        );
        assert!(
            agent_native
                .handle(r#"{"v":1,"id":22,"op":"shutdown","machine":"fed-muted"}"#)
                .contains(r#""ok":true"#)
        );
        wait_for_state(&rx, "fed-muted", "off");

        // 2. Explicit vmm="qemu", allow_remote_view, allow_mcp, and read-only extra disk all route to QEMU
        //    (rejected by sentinel QEMU's pvg-fwd probe, never invoking fake-vmm).
        for (req_id, vm_id) in [(3, "fed-qemu"), (4, "fed-remote"), (5, "fed-mcp"), (6, "fed-ro-extra")] {
            let reply: serde_json::Value = serde_json::from_str(&agent_native.handle(&format!(
                r#"{{"v":1,"id":{req_id},"op":"start","machine":"{vm_id}"}}"#
            )))
            .unwrap();
            assert_eq!(reply["ok"], false, "{vm_id} must hit sentinel QEMU probe: {reply}");
            assert!(!store::run_folder(&machines, vm_id).join("fake-vmm.args").exists());
        }

        // 3. Explicit vmm="guesthouse-vmm" with a read-only extra disk is refused with a clear error.
        let ro_err: serde_json::Value = serde_json::from_str(
            &agent_native.handle(r#"{"v":1,"id":7,"op":"start","machine":"fed-ro-native"}"#),
        )
        .unwrap();
        assert_eq!(ro_err["ok"], false, "{ro_err}");
        assert!(
            ro_err["error"].as_str().unwrap_or_default().contains("Read-only"),
            "expected read-only blocker: {ro_err}"
        );

        // B) Bundle WITHOUT guesthouse-vmm: implicit auto on fed-legacy cleanly falls back to QEMU.
        let agent_fallback = Agent::new(Config {
            machines: machines.clone(),
            qemu: Some(helpers_no_vmm.join("qemu-system-aarch64")),
            rmhost: None,
            pvg_host: Some(helpers_no_vmm.join("guesthouse-pvg-host")),
            share: None,
            vdec: None,
            install: InstallConfig::default(),
            signed: false,
            shutdown_timeout: Duration::from_secs(5),
            second_press_after: Duration::from_secs(2),
            start_timeout: Duration::from_secs(10),
        });
        let _ = fs::remove_file(run_dir.join("fake-vmm.args"));
        let fb: serde_json::Value = serde_json::from_str(
            &agent_fallback.handle(r#"{"v":1,"id":8,"op":"start","machine":"fed-legacy"}"#),
        )
        .unwrap();
        assert_eq!(fb["ok"], false, "missing guesthouse-vmm must fall back to sentinel QEMU: {fb}");
        assert!(!run_dir.join("fake-vmm.args").exists());
    }
}
