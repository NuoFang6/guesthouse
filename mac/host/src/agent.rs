// SPDX-License-Identifier: GPL-2.0-or-later
//! The agent's machines: starts QEMU for a machine, watches it, asks it to stop, and finds it
//! again if the agent itself restarts. What it says goes out as lines of `protocol`; how those
//! lines travel (a Unix socket, XPC) is up to `server` and the Swift shell around it.
//!
//! Each machine has a slot with its status. Everything that happens to it, whether the user
//! asked or a watcher noticed, becomes a `state::Event` applied under one lock, so the status
//! and the notices sent for it never disagree. Watchers carry the run they belong to and do
//! nothing once a newer run has started.

use crate::control;
use crate::launch::{self, Launch};
use crate::process::{self, Pid};
use crate::protocol::{self, GraphicsNews, MachineState, Op, Response, StateChange};
use crate::state::{self, Event, Refused, Status};
use crate::store;
use crate::tools::{Programs, requested};
use guesthouse_remote_view_core::pairing::Event as PairEvent;
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

mod alpine;
mod clock;
mod diagnostics;
mod disc;
mod ending;
mod guard;
mod helper;
mod install;
use install::{Sizes, Tools};
mod kali;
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
const LOG_FILE: &str = "qemu.log";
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
    debug_power: bool,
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
        Self::with_power_option(config, crate::environment::text("GUESTHOUSE_DEBUG_POWER").as_deref())
    }

    fn with_power_option(config: Config, debug: Option<&str>) -> Agent {
        let agent = Agent {
            shared: Arc::new(Shared {
                debug_power: !config.signed && debug == Some("1"),
                config,
                wake: clock::Wake::new(),
                slots: Mutex::new(BTreeMap::new()),
                sleep: Mutex::new(None),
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

    /// Snapshots, simulated sleep and disc changes can wait for QEMU before answering.
    pub fn handle(&self, line: &str) -> String {
        let request = match protocol::parse_request(line) {
            Ok(request) => request,
            Err((id, why)) => return Response::error(id, why).to_line(),
        };
        let id = request.id;
        let signed = self.shared.config.signed;
        let result = match request.op {
            Op::CheckUserMtu { qemu } => {
                let mut response = Response::ok(id);
                let binary = self.start_qemu(requested(signed, qemu.as_deref()));
                response.user_mtu = Some(binary.as_deref().is_some_and(crate::probe::qemu_has_user_mtu));
                return response.to_line();
            }
            Op::List => {
                let mut response = Response::ok(id);
                response.machines = Some(self.list());
                response.shares = Some(self.shares());
                response.installs = Some(self.installs());
                response.agent = self.shared.build.get().cloned();
                return response.to_line();
            }
            Op::Start { machine, qemu, rmhost, pvg_host, scale, refresh_hz, share_program } => self.start(
                &machine,
                requested(signed, qemu.as_deref()),
                requested(signed, rmhost.as_deref()),
                requested(signed, pvg_host.as_deref()),
                StartAsk { scale, refresh_hz, share_program: requested(signed, share_program.as_deref()) },
            ),
            Op::Share { machine, on, pairing, pairing_seconds, rmhost } => self.share(
                &machine,
                on,
                pairing.then(|| pairing_seconds.unwrap_or(crate::remote::PAIRING_SECONDS)),
                requested(signed, rmhost.as_deref()),
            ),
            Op::Disc { machine, path, force } => self.change_disc(&machine, path.as_deref(), force),
            Op::Close { machine, shutdown_by_default } => self.close_machine(&machine, shutdown_by_default),
            Op::Shutdown { machine } => self.shut_down(&machine, None),
            Op::SyncClock { machine } => {
                self.sync_clock(Some(&machine));
                Ok(())
            }
            Op::ForceOff { machine } => self.force_off(&machine),
            Op::Restart { machine, qemu, rmhost, pvg_host, scale, refresh_hz, share_program } => {
                let again = StartAgain {
                    qemu: requested(signed, qemu),
                    rmhost: requested(signed, rmhost),
                    pvg_host: requested(signed, pvg_host),
                    scale,
                    refresh_hz,
                    share_program: requested(signed, share_program),
                };
                self.shut_down(&machine, Some(again))
            }
            Op::Reset { machine } => self.reset(&machine),
            Op::Pause { machine } => self.pause(&machine),
            Op::Continue { machine } => self.resume(&machine, None),
            Op::DebugPower { event } => self.debug_power(&event),
            Op::Snapshot { machine, name } => match self.snapshot(&machine, &name) {
                Ok(taken) => {
                    let mut response = Response::ok(id);
                    response.snapshot = Some(taken);
                    return response.to_line();
                }
                Err(why) => Err(why),
            },
            Op::Install {
                name,
                guest,
                file,
                windows_express,
                keep_windows_auto_logon,
                windows_sha256,
                qemu,
                pvg_host,
                driver_dir,
                cores,
                memory_mb,
                disk_gb,
                desktop,
                account,
                keychain_id,
                password,
                remote_desktop,
                ssh,
                disk_folder,
                lean,
            } => match self.install_start(
                &name,
                &guest,
                file,
                Tools {
                    windows_express,
                    keep_windows_auto_logon,
                    windows_sha256,
                    qemu: requested(signed, qemu),
                    pvg_host: requested(signed, pvg_host),
                    driver_dir: requested(signed, driver_dir).map(PathBuf::from),
                    account,
                    keychain_id,
                    password,
                    desktop,
                    remote_access: crate::install::remote_access::RemoteAccess {
                        remote_desktop: remote_desktop.unwrap_or(false),
                        ssh: ssh.unwrap_or(false),
                    },
                    disk_folder: disk_folder.as_deref().filter(|s| !s.trim().is_empty()).map(PathBuf::from),
                    lean: lean.unwrap_or(false),
                    sizes: Sizes { cores, memory_mb, disk_gb },
                },
            ) {
                Ok(machine) => {
                    let mut response = Response::ok(id);
                    response.machine = Some(machine);
                    return response.to_line();
                }
                Err(why) => Err(why),
            },
            Op::InstallChoose { machine, choice, path, password } => {
                self.install_choose(&machine, &choice, path, password)
            }
            Op::InstallStatus { machine } => {
                let mut response = Response::ok(id);
                response.installs =
                    Some(self.installs().into_iter().filter(|i| i.machine == machine).collect());
                return response.to_line();
            }
            Op::InstallCancel { machine } => self.install_cancel(&machine),
            Op::StartOver {
                machine,
                keep_windows_auto_logon,
                guest,
                file,
                qemu,
                pvg_host,
                driver_dir,
                cores,
                memory_mb,
                disk_gb,
                desktop,
                account,
                password,
                remote_desktop,
                ssh,
                lean,
            } => self.start_over(
                &machine,
                guest.as_deref(),
                file,
                Tools {
                    qemu: requested(signed, qemu),
                    pvg_host: requested(signed, pvg_host),
                    driver_dir: requested(signed, driver_dir).map(PathBuf::from),
                    account,
                    password,
                    desktop,
                    remote_access: crate::install::remote_access::RemoteAccess {
                        remote_desktop: remote_desktop.unwrap_or(false),
                        ssh: ssh.unwrap_or(false),
                    },
                    disk_folder: None,
                    windows_express: false,
                    keep_windows_auto_logon,
                    windows_sha256: None,
                    keychain_id: None,
                    lean: lean.unwrap_or(false),
                    sizes: Sizes { cores, memory_mb, disk_gb },
                },
            ),
            Op::PairClose { machine } => self.pair_event(&machine, PairEvent::Stop),
            Op::PairAccept { machine } => self.pair_event(&machine, PairEvent::Accept),
            Op::PairDecline { machine } => self.pair_event(&machine, PairEvent::Decline),
            Op::DeviceAllow { machine, fingerprint, what, on } => {
                self.device_command(&machine, |policy| policy.device_allow(&fingerprint, &what, on))
            }
            Op::DeviceRevoke { machine, fingerprint } => {
                self.device_command(&machine, |policy| policy.device_revoke(&fingerprint))
            }
            Op::DeviceDrop { machine } => {
                self.device_command(&machine, |_| Ok(guesthouse_remote_view_core::ctl::device_drop()))
            }
        };
        match result {
            Ok(()) => Response::ok(id),
            Err(why) => Response::error(id, why),
        }
        .to_line()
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
        store::run_folder(&self.shared.config.machines, id).join("qmp.sock")
    }

    /// Checks what starting needs, and starts it. The graphics process is started first, and a
    /// thread waits for its socket and then starts QEMU, so the request does not wait for it.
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
        let qemu = self.start_qemu(qemu).ok_or("No QEMU is set. Choose it in Settings, General.")?;
        if !qemu.is_file() {
            return Err(format!("QEMU is not at {}", qemu.display()));
        }
        if launch.network.mode == crate::network::NetworkMode::Bridged && !crate::probe::qemu_has_vmnet(&qemu)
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
        let hostmem_supported = launch.kind == launch::LINUX && crate::probe::qemu_has_hostmem(&qemu);
        let hostmem_mb = if launch.hostmem_mb > 0 {
            if hostmem_supported { launch.hostmem_mb } else { 0 }
        } else {
            launch::hostmem_mb_for(&launch.kind, hostmem_supported)
        };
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
        let mut launch = Launch { sound, tso, large_mtu, hostmem_mb, host_swap_mb, ..launch.clone() };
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
        let starting = crate::snapshots::lock_stopped(&self.shared.config.machines, machine)?;
        let run_dir = launch.run_dir.clone();
        store::make_run_folder_private(&run_dir)
            .map_err(|error| format!("cannot make {}: {error}", run_dir.display()))?;
        webdav::stop_leftover(&run_dir);
        for stale in [
            &launch.control_socket,
            &launch.input_socket,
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
            // The PID is published by spawn_qemu. Do not lose the lock when
            // the request returns to the client before this worker starts.
            let _starting = starting;
            let started = agent.start_host(&id, run, &launch, &host).and_then(|()| {
                agent
                    .start_tpm(&launch)
                    .and_then(|()| {
                        agent
                            .spawn_qemu(&id, run, &mut launch, &qemu)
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

    /// Starts the QEMU process and the threads that watch it.
    fn spawn_qemu(&self, id: &str, run: u64, launch: &mut Launch, qemu: &Path) -> Result<(), String> {
        let overlay = alpine::prepare(launch).or_else(|| kali::prepare(launch));
        let run_dir = &launch.run_dir;
        let log = crate::agent_log::output(&run_dir.join(LOG_FILE), false)
            .map_err(|error| format!("cannot write {}: {error}", run_dir.join(LOG_FILE).display()))?;
        let mut command = crate::environment::Child::Tool.command(qemu);
        command
            .args(launch::qemu_args(launch))
            .envs(launch::qemu_env(launch))
            .current_dir(run_dir)
            .stdin(Stdio::null())
            .stdout(log.try_clone().map_err(|error| error.to_string())?)
            .stderr(log)
            // Its own process group, so a signal meant for the agent does not reach it.
            .process_group(0);
        let webdav = webdav::start(launch)?;
        let mut child = command.spawn().map_err(|error| format!("cannot run {}: {error}", qemu.display()))?;
        let pid = process::identify(child.id() as i32).unwrap_or(Pid {
            pid: child.id() as i32,
            // It was gone before it could be looked at; the watcher is about to say so.
            started: "0.000000".into(),
        });
        if let Err(error) = process::write_file(&run_dir.join(PID_FILE), &pid) {
            // Another client must never find writable disks with an untracked QEMU.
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
        let (ready_id, socket) = (id.to_string(), launch.control_socket.clone());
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
            if control::talk(socket, None).is_ok() {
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

    /// Finds machines whose QEMU outlived the last agent: pid file and start time agree.
    fn adopt_running(&self) {
        let Some(run_root) = self.shared.config.machines.parent().map(|dir| dir.join("Run")) else {
            return;
        };
        let Ok(entries) = fs::read_dir(&run_root) else {
            return;
        };
        for entry in entries.flatten() {
            let file = entry.path().join(PID_FILE);
            let Some(pid) = process::read_file(&file) else {
                if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    webdav::stop_leftover(&entry.path());
                }
                continue;
            };
            let id = entry.file_name().to_string_lossy().into_owned();
            if !process::is_running(&pid) {
                let _ = fs::remove_file(&file);
                // A graphics process left without its QEMU is of no use to anyone.
                self.end_leftover_host(&id_of(&entry.path()), &entry.path());
                self.end_leftover_vdec(&id_of(&entry.path()), &entry.path());
                webdav::stop_leftover(&entry.path());
                continue;
            }
            eprintln!("guesthouse-agent: {id}: found running again, pid {}", pid.pid);
            let found = ending::Found::now(&entry.path());
            let status = pause::found(&id, &entry.path().join("qmp.sock"));
            let (run, ticket) = {
                let mut slots = lock(&self.shared.slots);
                let slot = slots.entry(id.clone()).or_default();
                slot.run += 1;
                slot.status = Some(status.clone().unwrap_or(Status::Unresponsive));
                slot.pid = Some(pid.clone());
                (slot.run, slot.ticket)
            };
            if status.is_none() {
                self.recheck_adopted(&id, run, ticket);
            }
            self.adopt_host(&id, run, &entry.path());
            self.adopt_vdec(&id, &entry.path());
            self.adopt_share(&id, &entry.path());
            // A machine found running with sharing allowed and no rmhost is shared now.
            if self.share_state(&id).is_none() && self.shared.config.rmhost.is_some() {
                let agent = self.clone();
                let id = id.clone();
                thread::spawn(move || agent.share_when_ready(&id));
            }
            let agent = self.clone();
            thread::spawn(move || agent.watch_found(&id, run, &pid, &file, &found));
        }
    }

    /// Watches a QEMU that is not our child, by looking for it. The exit status of a process
    /// that is not our child is not ours to know; how it ended is judged from what it left
    /// (`ending::Found`), and said as not known when nothing tells.
    fn watch_found(&self, id: &str, run: u64, pid: &Pid, pid_file: &Path, found: &ending::Found) {
        process::wait_for_exit(pid);
        let _ = fs::remove_file(pid_file);
        let ending = pid_file.parent().map(|run_dir| found.ending(run_dir)).unwrap_or_default();
        self.share_stop(id);
        if let Some(run_dir) = pid_file.parent() {
            self.stop_vdec(id, run_dir);
            webdav::stop_leftover(run_dir);
        }
        self.stop_host(id);
        if let Some(run_dir) = pid_file.parent() {
            self.stop_tpm(run_dir);
            crate::throwaway::cleanup_after_stop(&self.shared.config.machines, id, run_dir, true);
        }
        self.apply(id, Some(run), Event::Exited(ending));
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
