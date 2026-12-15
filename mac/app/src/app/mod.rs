// SPDX-License-Identifier: GPL-2.0-or-later
//! Main sequential event loop, machine store refresh, notifications, menu bar, and quit guard.

pub mod activity;
pub mod crash;
pub mod drivers;
pub mod message;
pub mod palette;
mod power;
pub mod screen;
pub mod thumbnails;
pub mod updates;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use guesthouse_core::driver_update;
use guesthouse_core::guest_channel;
use guesthouse_core::install::state::{self as install_state, InstallInfo, Phase as InstallPhase};
use guesthouse_core::protocol::{MachineState, Op, ShareInfo};
use guesthouse_core::security::{self, SecurityStatus};
use guesthouse_core::store::{self, Machine};
use guesthouse_core::telemetry::{self, TelemetrySnapshot};
use guesthouse_core::tools::{self, Places, Tool};
use guesthouse_ui::{AppModel, DialogVm, PathRequest, TabId, UiImage};

use self::drivers::{CachedDriverInfo, DriverChecks};
use self::message::AppMsg;
use self::screen::ScreenManager;
use self::updates::UpdateState;
use crate::actions::{self, AreaState};
use crate::agent::{AgentClient, AgentEvent, AgentPacket};
use crate::args::{LaunchOptions, SecondLaunchAsk};
use crate::shell::prefs::{Prefs, QuitBehavior};
use crate::shell::{MenuBarItem, MetalGpuInfo, QuitChoice, Shell};

#[derive(Debug, Clone)]
pub struct MachineEntry {
    pub machine: Arc<Machine>,
    pub state: String,
    pub reason: Option<String>,
    pub share: Option<ShareInfo>,
    pub install: Option<InstallInfo>,
    pub starting_since: Option<Instant>,
}

impl MachineEntry {
    pub fn is_running(&self) -> bool {
        self.state == "running"
    }

    pub fn is_busy(&self) -> bool {
        matches!(
            self.state.as_str(),
            "starting" | "running" | "paused" | "stopping" | "stopping_stalled" | "installing"
        )
    }

    pub fn is_installing(&self) -> bool {
        self.state == "installing" || self.install.as_ref().is_some_and(|i| i.state == InstallPhase::Running)
    }

    pub fn linux_iso(&self) -> Option<&Path> {
        if self.install.is_some() {
            return None;
        }
        guesthouse_core::create::linux_iso(&self.machine)
    }

    pub fn can_eject_linux_iso(&self) -> bool {
        matches!(self.state.as_str(), "off" | "stopped" | "failed") && self.linux_iso().is_some()
    }

    pub fn serial_console_dir(&self) -> Option<&Path> {
        let launch = self.machine.launch.as_ref()?;
        (self.is_running() && self.install.is_none() && launch.manual_linux)
            .then_some(launch.run_dir.as_path())
    }
}

pub struct App {
    pub support_dir: PathBuf,
    pub custom_support_dir: bool,
    pub shell: Arc<dyn Shell>,
    pub prefs: Prefs,
    pub agent: AgentClient,
    pub tx: Sender<AppMsg>,
    pub screen: ScreenManager,
    pub machines: Vec<MachineEntry>,
    pub agent_states: HashMap<String, MachineState>,
    pub share_states: HashMap<String, ShareInfo>,
    pub install_states: HashMap<String, InstallInfo>,
    pub selected: Option<String>,
    pub tab: TabId,
    pub sidebar_open: bool,
    pub more_menu_open: bool,
    pub page_to_end: u64,
    pub loaded: bool,
    pub agent_connected: bool,
    pub agent_needs_approval: bool,
    pub agent_error: Option<String>,
    pub thumbnails: HashMap<String, (Vec<u8>, Arc<UiImage>)>,
    pub driver_cache: HashMap<String, CachedDriverInfo>,
    pub driver_checks: DriverChecks,
    cache_loading: bool,
    cache_requested: bool,
    pub security_cache: HashMap<String, SecurityStatus>,
    pub telemetry: Option<TelemetrySnapshot>,
    pub gpu_info: Option<MetalGpuInfo>,
    pub toast: Option<(String, bool, Instant)>,
    pub palette_open: bool,
    pub palette_query: String,
    pub palette_selected: usize,
    pub settings_open: bool,
    pub dialog: Option<DialogVm>,
    pub logs: Vec<String>,
    pub updates: UpdateState,
    pub nightly_updates: bool,
    pub areas: AreaState,
    pub path: Option<(PathRequest, actions::PathFor)>,
    pub path_ids: u64,
    pub closing: Arc<AtomicBool>,
    pub running_count_shared: Arc<AtomicUsize>,
    pub at_login: bool,
    pub seen_installs: HashSet<String>,
    pub revealed_credentials: HashMap<String, String>,
    /// The ends of the shown machine's logs, for its Activity Log.
    pub activity: activity::ActivityTails,
    pub print_states: bool,
    pub pending_start: Option<String>,
    pub pending_shut_down: Option<String>,
    pub pending_force_off: Option<String>,
    pub pending_screen: Option<String>,
    pub pending_share: Option<String>,
    pub pending_pair: Option<String>,
    pub pending_accept: Option<String>,
    pub pending_decline: Option<String>,
    pub pending_import: Option<PathBuf>,
    last_telemetry_at: Instant,
    window_visible: bool,
    last_thumb_at: Instant,
    thumbnail_frames: thumbnails::Frames,
}

impl App {
    /// Initializes app state and triggers initial load.
    pub fn new(
        opts: &LaunchOptions,
        support_dir: PathBuf,
        custom_support_dir: bool,
        shell: Arc<dyn Shell>,
        tx: Sender<AppMsg>,
        running_count_shared: Arc<AtomicUsize>,
    ) -> Self {
        let mut prefs = Prefs::load(&support_dir, shell.as_ref(), custom_support_dir);
        if let Some(t) = opts.initial_theme {
            prefs.theme = t;
        }
        if let Some(s) = opts.initial_surface {
            prefs.surface = s;
        }
        prefs.sync_defaults(shell.as_ref(), custom_support_dir);
        let seen_installs = Prefs::seen_installs(shell.as_ref(), custom_support_dir);
        let initial_tab =
            opts.initial_tab.as_deref().and_then(crate::actions::tab_from_name).unwrap_or(TabId::Overview);
        let at_login = opts.at_login || shell.launched_as_login_item();
        let agent =
            AgentClient::start(opts, support_dir.clone(), custom_support_dir, shell.clone(), tx.clone());
        let gpu_info = shell.metal_gpu_info();
        let nightly_updates = prefs
            .nightly_updates
            .unwrap_or_else(|| guesthouse_core::updates::is_nightly_version(&shell.bundle_info().version));
        let mut app = Self {
            support_dir,
            custom_support_dir,
            shell,
            prefs,
            agent,
            tx: tx.clone(),
            screen: ScreenManager::default(),
            machines: Vec::new(),
            agent_states: HashMap::new(),
            share_states: HashMap::new(),
            install_states: HashMap::new(),
            selected: None,
            tab: initial_tab,
            sidebar_open: true,
            more_menu_open: false,
            page_to_end: 0,
            loaded: false,
            agent_connected: false,
            agent_needs_approval: false,
            agent_error: None,
            thumbnails: HashMap::new(),
            driver_cache: HashMap::new(),
            driver_checks: Default::default(),
            cache_loading: false,
            cache_requested: false,
            security_cache: HashMap::new(),
            telemetry: None,
            gpu_info,
            toast: None,
            palette_open: false,
            palette_query: String::new(),
            palette_selected: 0,
            settings_open: false,
            dialog: None,
            logs: Vec::new(),
            updates: UpdateState::default(),
            nightly_updates,
            areas: AreaState::default(),
            path: None,
            path_ids: 0,
            closing: Arc::new(AtomicBool::new(false)),
            running_count_shared,
            at_login,
            seen_installs,
            revealed_credentials: HashMap::new(),
            activity: Default::default(),
            print_states: opts.print_states,
            pending_start: opts.start_machine.clone(),
            pending_shut_down: opts.shut_down_machine.clone(),
            pending_force_off: opts.force_off_machine.clone(),
            pending_screen: opts.screen_machine.clone(),
            pending_share: opts.share_machine.clone(),
            pending_pair: opts.pair_machine.clone(),
            pending_accept: opts.accept_machine.clone(),
            pending_decline: opts.decline_machine.clone(),
            pending_import: opts.import_path.clone(),
            last_telemetry_at: Instant::now() - Duration::from_secs(10),
            window_visible: false,
            last_thumb_at: Instant::now() - Duration::from_secs(10),
            thumbnail_frames: Default::default(),
        };
        app.reload_machines();
        app.sync_menu_bar();
        app.push_log(format!(
            "Guesthouse started (support={}, transport={:?})",
            app.support_dir.display(),
            app.agent.transport()
        ));
        if app.prefs.auto_check_updates && !app.custom_support_dir {
            let ver = app.shell.bundle_info().version;
            app.updates.start_check(ver, app.prefs.skipped_version.clone(), app.nightly_updates, tx);
        }
        app
    }

    pub fn entry(&self, id: &str) -> Option<&MachineEntry> {
        self.machines.iter().find(|m| m.machine.id == id || m.machine.name == id)
    }

    pub fn current(&self) -> Option<&MachineEntry> {
        self.selected.as_deref().and_then(|id| self.entry(id)).or_else(|| self.machines.first())
    }

    pub fn current_id(&self) -> Option<String> {
        self.current().map(|m| m.machine.id.clone())
    }

    pub fn push_log(&mut self, msg: impl Into<String>) {
        let line = msg.into();
        if self.logs.len() >= 250 {
            self.logs.remove(0);
        }
        self.logs.push(line);
    }

    pub fn set_toast(&mut self, msg: impl Into<String>, bad: bool) {
        self.toast = Some((msg.into(), bad, Instant::now()));
    }

    /// Returns `<support>/Machines` passed into `store` and `telemetry`.
    pub fn machines_dir(&self) -> PathBuf {
        self.support_dir.join("Machines")
    }

    /// Reads the machine folder list from `store::list` and merges live agent/share/install maps.
    pub fn reload_machines(&mut self) {
        let machines_dir = self.machines_dir();
        let listing = store::list(&machines_dir).unwrap_or_default();
        let prev_selected = self.selected.clone();
        let mut next = Vec::with_capacity(listing.machines.len());
        for m in listing.machines {
            let live = self.agent_states.get(&m.id);
            let share = self.share_states.get(&m.id).cloned();
            let install = self
                .install_states
                .get(&m.id)
                .cloned()
                .or_else(|| install_state::load(&machines_dir.join(&m.id)));
            // A new installation can reuse the ID of a machine whose ready page was dismissed.
            if install
                .as_ref()
                .is_some_and(|i| matches!(i.state, InstallPhase::Running | InstallPhase::Failed))
                && self.seen_installs.remove(&m.id)
            {
                crate::shell::prefs::Prefs::set_seen_installs(
                    self.shell.as_ref(),
                    self.custom_support_dir,
                    &self.seen_installs,
                );
            }
            let (state, reason) = match live {
                Some(s) => (s.state.clone(), s.reason.clone()),
                None => ("stopped".to_string(), None),
            };
            let existing_start =
                self.machines.iter().find(|old| old.machine.id == m.id).and_then(|old| old.starting_since);
            let starting_since =
                if state == "starting" { Some(existing_start.unwrap_or_else(Instant::now)) } else { None };
            next.push(MachineEntry { machine: Arc::new(m), state, reason, share, install, starting_since });
        }
        self.machines = next;
        self.selected = prev_selected
            .filter(|id| self.machines.iter().any(|m| &m.machine.id == id))
            .or_else(|| self.machines.first().map(|m| m.machine.id.clone()));
        self.loaded = true;
        let running = self.machines.iter().filter(|m| m.is_busy()).count();
        self.running_count_shared.store(running, Ordering::Relaxed);
        if let Some(sel) = self.selected.clone() {
            actions::storage::refresh_snapshots(self, &sel);
        }
        actions::network::refresh_interfaces(self);
        actions::network::refresh_mtu(self);
        if self.print_states {
            self.dump_states();
        }
        self.refresh_caches_async();
        self.sync_menu_bar();
    }

    pub fn refresh_caches_async(&mut self) {
        if self.cache_loading {
            self.cache_requested = true;
            return;
        }
        self.cache_loading = true;
        let host_version = self.shell.bundle_info().version;
        let support = self.support_dir.clone();
        let machines_dir = self.machines_dir();
        let tx = self.tx.clone();
        let items: Vec<_> = self
            .machines
            .iter()
            .map(|e| {
                (
                    e.machine.id.clone(),
                    e.machine.folder.clone(),
                    drivers::supported(e),
                    e.install.as_ref().map(|i| i.guest),
                    e.is_running(),
                    e.is_busy(),
                )
            })
            .collect();
        let worker = thread::Builder::new().name("machine-cache".into()).spawn(move || {
            let mut drivers = HashMap::new();
            let mut sec = HashMap::new();
            for (id, folder_str, supported, guest, running, busy) in items {
                let m_folder = std::path::Path::new(&folder_str);
                if supported {
                    let run_dir = store::run_folder(&machines_dir, &id);
                    if running {
                        let sock = guest_channel::socket_path(&machines_dir, &id);
                        if sock.exists() {
                            let _ = guest_channel::sync_driver_version_with_timeout(
                                &sock,
                                m_folder,
                                Duration::from_secs(2),
                            );
                        }
                    }
                    let dm =
                        driver_update::Machine { support: &support, folder: m_folder, run_folder: &run_dir };
                    let status = driver_update::status(&dm, busy);
                    let mut info = CachedDriverInfo::from_status(&status);
                    info.host_advice = guest.and_then(|g| {
                        driver_update::published_host_advice(&support, g, &host_version, &status)
                    });
                    drivers.insert(id.clone(), info);
                }
                if let Ok(st) = security::status(&machines_dir, &id) {
                    sec.insert(id, st);
                }
            }
            let _ = tx.send(AppMsg::SecurityInfo(sec));
            let _ = tx.send(AppMsg::DriverInfo(drivers));
        });
        if let Err(e) = worker {
            self.cache_loading = false;
            self.push_log(format!("Machine cache refresh failed: {e}"));
        }
    }

    pub fn dump_states(&self) {
        for m in &self.machines {
            println!("state {} {} {}", m.machine.id, m.state, m.machine.name);
        }
    }

    /// Resolves a helper binary path (`Qemu`, `PvgQemu`, `PvgHost`, `Rmhost`, `Share`).
    pub fn resolved_tool(&self, tool: Tool) -> Option<String> {
        let setting = matches!(tool, Tool::Qemu | Tool::PvgQemu)
            .then(|| self.prefs.qemu_path_override.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let bundled = std::env::current_exe()
            .ok()
            .and_then(|exe| tools::helpers_beside(&exe))
            .map(|h| h.join(tool.file_name()));
        let places = Places::on_this_mac(tool, setting, bundled, self.shell.is_signed_build());
        // The agent checks capabilities. The previous fallback returned this very path
        // even when the device probe failed, after waiting for QEMU on the UI thread.
        tools::locate(tool, &places).ok().map(|f| f.path.to_string_lossy().into_owned())
    }

    /// Use the same search order as start_machine, without spawning QEMU during rendering.
    pub fn has_virtiofs_helper(&self) -> bool {
        self.launch_qemu().is_some_and(|path| tools::has_virtiofs_helper(Path::new(&path)))
    }

    /// Returns the resolved QEMU binary path if present.
    pub fn resolved_qemu(&self) -> Option<String> {
        self.resolved_tool(Tool::Qemu)
    }

    pub fn launch_qemu(&self) -> Option<String> {
        self.resolved_tool(Tool::PvgQemu).or_else(|| self.resolved_tool(Tool::Qemu))
    }

    pub fn open_screen(&mut self, machine_id: &str) {
        let force_socket = self.agent.transport() == crate::agent::AgentTransport::Socket;
        match self.screen.open(machine_id, &self.support_dir, force_socket, self.shell.as_ref(), &self.tx) {
            Ok(()) => self.push_log(format!("Opened screen viewer for '{machine_id}'")),
            Err(err) => {
                self.push_log(format!("Screen open failed: {err}"));
                self.set_toast(err, true);
            }
        }
    }

    pub fn sync_menu_bar(&self) {
        let items: Vec<MenuBarItem> = self
            .machines
            .iter()
            .filter(|m| m.is_busy())
            .map(|m| MenuBarItem {
                kind: "machine".into(),
                id: m.machine.id.clone(),
                title: if m.state == "paused" {
                    format!("{} · Paused", m.machine.name)
                } else {
                    m.machine.name.clone()
                },
                detail: String::new(),
                enabled: true,
            })
            .collect();
        let tx = self.tx.clone();
        self.shell.set_menu_bar_items(
            self.prefs.show_in_menu_bar,
            &items,
            Arc::new(move |kind, id| {
                let _ = tx.send(AppMsg::MenuBar { kind: kind.to_string(), id: id.to_string() });
            }),
        );
    }

    pub fn should_allow_close(&mut self) -> bool {
        let busy: Vec<String> =
            self.machines.iter().filter(|m| m.is_busy()).map(|m| m.machine.id.clone()).collect();
        if busy.is_empty() {
            return true;
        }
        match self.prefs.quit_behavior {
            QuitBehavior::KeepRunning => true,
            QuitBehavior::ShutDownAll => {
                for id in &busy {
                    self.shutdown_machine(id);
                }
                true
            }
            QuitBehavior::Ask => match self.shell.quit_confirm(busy.len()) {
                QuitChoice::Cancel => false,
                QuitChoice::KeepRunning { remember } => {
                    if remember {
                        self.prefs.quit_behavior = QuitBehavior::KeepRunning;
                        self.prefs.save(&self.support_dir, self.shell.as_ref(), self.custom_support_dir);
                    }
                    true
                }
                QuitChoice::ShutDownAll { remember } => {
                    if remember {
                        self.prefs.quit_behavior = QuitBehavior::ShutDownAll;
                        self.prefs.save(&self.support_dir, self.shell.as_ref(), self.custom_support_dir);
                    }
                    for id in &busy {
                        self.shutdown_machine(id);
                    }
                    true
                }
            },
        }
    }

    pub fn handle_message(&mut self, msg: AppMsg) -> (bool, bool) {
        let mut dirty = true;
        match msg {
            AppMsg::Ui(action) => {
                actions::act(self, action);
                actions::network::refresh_mtu(self);
            }
            AppMsg::Agent(ev) => self.handle_agent_event(ev),
            AppMsg::SecondLaunch(ask) => self.handle_second_launch(ask),
            AppMsg::MenuBar { kind, id } => match kind.as_str() {
                "screen" => self.open_screen(&id),
                "stop" => self.shutdown_machine(&id),
                _ => self.shell.activate_app(),
            },
            AppMsg::WindowVisible(visible) => {
                if self.print_states {
                    eprintln!(
                        "preview visible={visible} {}",
                        if visible { "refresh" } else { "skip=occluded" }
                    );
                }
                if visible && !self.window_visible {
                    self.refresh_visible(true);
                } else if !visible && self.window_visible {
                    self.thumbnail_frames.hidden();
                }
                self.window_visible = visible;
                dirty = false;
            }
            AppMsg::Tick => dirty = self.on_tick(),
            AppMsg::Telemetry(snap) => {
                self.telemetry = Some(snap);
            }
            AppMsg::DriverInfo(map) => {
                self.cache_loading = false;
                if std::mem::take(&mut self.cache_requested) {
                    self.refresh_caches_async();
                }
                self.show_driver_offers(map);
            }
            AppMsg::DriverChecked(results) => {
                self.driver_checks.checking = false;
                for (guest, result) in results {
                    if let Err(why) = &result {
                        self.push_log(format!("{} driver update check failed: {why}", guest.title()));
                    }
                    self.driver_checks.record(guest, result);
                }
                self.refresh_caches_async();
            }
            AppMsg::SecurityInfo(map) => {
                self.security_cache = map;
            }
            AppMsg::Thumbnails(batch) => {
                dirty = thumbnails::apply_batch(&mut self.thumbnails, batch);
            }
            AppMsg::UpdateChecked(res) => {
                self.updates.apply_check(res);
            }
            AppMsg::UpdateDownloaded(res) => {
                self.updates.downloading = false;
                match res {
                    Ok(dmg) => {
                        if let Err(err) =
                            updates::trigger_install(&dmg, self.shell.as_ref(), &self.support_dir)
                        {
                            self.updates.error = Some(err.clone());
                            self.set_toast(err, true);
                        } else {
                            self.updates.downloaded_dmg = Some(dmg);
                            self.set_toast("Update downloaded & staged", false);
                        }
                    }
                    Err(err) => {
                        self.updates.error = Some(err.clone());
                        self.set_toast(err, true);
                    }
                }
            }
            AppMsg::Work(msg) => actions::work::handle(self, msg),
            AppMsg::ScreenClosed(closed) => self.tell_screen_closed(closed),
            AppMsg::QuitAfterFired => {
                self.closing.store(true, Ordering::Relaxed);
                return (false, true);
            }
            AppMsg::JobFinished { label, machine, install_info, result } => {
                if label == "Driver Update" {
                    self.driver_checks.preparing = None;
                }
                if label == "Bug Report" {
                    self.areas.dialogs.report_busy = false;
                }
                if let Some(info) = install_info {
                    self.install_states.insert(info.machine.clone(), *info);
                }
                match result {
                    Ok(Some(msg)) => {
                        if label == "Bug Report" {
                            self.areas.dialogs.report_saved = Some(msg.clone());
                        }
                        self.push_log(format!("{label}: {msg}"));
                        self.set_toast(msg, false);
                    }
                    Ok(None) => self.push_log(format!("{label}: completed")),
                    Err(err) => {
                        self.push_log(format!("{label} failed: {err}"));
                        self.set_toast(err, true);
                    }
                }
                if let Some(id) = machine
                    && (self.selected.is_none() || self.entry(&id).is_none())
                {
                    self.selected = Some(id);
                }
                self.reload_machines();
            }
        }
        if let Some((_, _, t0)) = &self.toast
            && t0.elapsed() > Duration::from_secs(5)
        {
            self.toast = None;
            dirty = true;
        }
        (true, dirty)
    }

    fn handle_agent_event(&mut self, ev: AgentEvent) {
        match ev {
            AgentEvent::Connected { transport, peer_pid } => {
                self.agent_connected = true;
                self.agent_needs_approval = false;
                self.agent_error = None;
                self.push_log(format!("Agent connected ({transport:?}, pid={peer_pid:?})"));
                self.agent.send(Op::List);
            }
            AgentEvent::NeedsApproval => {
                self.agent_connected = false;
                self.agent_needs_approval = true;
                self.push_log("Agent needs Login Items approval in System Settings");
            }
            AgentEvent::Disconnected { why } => {
                actions::storage::disconnected(self);
                actions::storage::disc_disconnected(self);
                self.areas.network.mtu = None;
                self.agent_connected = false;
                self.agent_error = Some(why.clone());
                self.push_log(format!("Agent disconnected: {why}"));
            }
            AgentEvent::Packet(pkt) => match *pkt {
                AgentPacket::State(st) => {
                    let before = self.agent_states.get(&st.machine).cloned();
                    let prev = before.as_ref().map(|s| s.state.clone());
                    if !matches!(prev.as_deref(), Some("running" | "paused"))
                        && st.state == "running"
                        && self.at_login
                    {
                        self.shell.notify(
                            &format!("started.{}", st.machine),
                            "Machine Started",
                            &format!("{} is running", st.machine),
                        );
                    } else if prev.as_deref() != Some("failed") || st.state != "failed" {
                        self.tell_what_died(before.as_ref(), &st);
                    }
                    // Windows needs the person to review the licence and complete OOBE.
                    // Open once as Setup starts, never on a background machine or a progress tick.
                    let show_setup = st.state == "running"
                        && prev.as_deref() != Some("running")
                        && !self.at_login
                        && self.selected.as_ref() == Some(&st.machine)
                        && self.install_states.get(&st.machine).is_some_and(|info| {
                            info.windows_express
                                && info.state == InstallPhase::Running
                                && info.current == Some(guesthouse_core::install::plan::Step::InstallSystem)
                        });
                    if show_setup && !self.screen.is_open(&st.machine) {
                        self.open_screen(&st.machine);
                    }
                    self.agent_states.insert(st.machine.clone(), st);
                    self.reload_machines();
                }
                AgentPacket::Share(sh) => {
                    self.share_states.insert(sh.machine.clone(), sh);
                    self.reload_machines();
                }
                AgentPacket::Install(inst) => {
                    self.install_states.insert(inst.machine.clone(), inst);
                    self.reload_machines();
                }
                AgentPacket::Reply(resp) => {
                    actions::storage::reply(self, &resp);
                    actions::storage::disc_reply(self, &resp);
                    if actions::network::mtu_reply(self, &resp) {
                        return;
                    }
                    if !resp.ok
                        && let Some(err) = &resp.error
                    {
                        self.set_toast(err.clone(), true);
                        self.push_log(format!("Agent error: {err}"));
                    }
                    if let Some(list) = &resp.machines {
                        self.agent_states = list.iter().cloned().map(|s| (s.machine.clone(), s)).collect();
                    }
                    if let Some(shares) = &resp.shares {
                        self.share_states = shares.iter().cloned().map(|s| (s.machine.clone(), s)).collect();
                    }
                    if let Some(installs) = &resp.installs {
                        self.install_states =
                            installs.iter().cloned().map(|i| (i.machine.clone(), i)).collect();
                    }
                    if let Some(new_id) = &resp.machine {
                        self.selected = Some(new_id.clone());
                    }
                    self.reload_machines();
                    self.run_pending_launch_actions();
                }
            },
        }
    }

    fn run_pending_launch_actions(&mut self) {
        if let Some(target) = self.pending_start.take()
            && let Some(m) = self.entry(&target)
        {
            let id = m.machine.id.clone();
            self.selected = Some(id.clone());
            self.start_machine(&id);
        }
        if let Some(target) = self.pending_shut_down.take()
            && let Some(m) = self.entry(&target)
        {
            let id = m.machine.id.clone();
            self.shutdown_machine(&id);
        }
        if let Some(target) = self.pending_force_off.take()
            && let Some(m) = self.entry(&target)
        {
            let id = m.machine.id.clone();
            self.force_off_machine(&id);
        }
        if let Some(target) = self.pending_screen.take()
            && let Some(m) = self.entry(&target)
        {
            let id = m.machine.id.clone();
            self.selected = Some(id.clone());
            self.open_screen(&id);
        }
        if let Some(target) = self.pending_share.take()
            && let Some(m) = self.entry(&target)
        {
            let id = m.machine.id.clone();
            let rmhost = self.resolved_tool(Tool::Rmhost);
            self.agent.send(Op::Share {
                machine: id,
                on: true,
                pairing: false,
                pairing_seconds: None,
                rmhost,
            });
        }
        if let Some(target) = self.pending_pair.take()
            && let Some(m) = self.entry(&target)
        {
            let id = m.machine.id.clone();
            let rmhost = self.resolved_tool(Tool::Rmhost);
            self.agent.send(Op::Share {
                machine: id,
                on: true,
                pairing: true,
                pairing_seconds: None,
                rmhost,
            });
        }
        if let Some(target) = self.pending_accept.take()
            && let Some(m) = self.entry(&target)
        {
            self.agent.send(Op::PairAccept { machine: m.machine.id.clone() });
        }
        if let Some(target) = self.pending_decline.take()
            && let Some(m) = self.entry(&target)
        {
            self.agent.send(Op::PairDecline { machine: m.machine.id.clone() });
        }
        if let Some(path) = self.pending_import.take() {
            actions::new_machine::chosen_path(self, actions::new_machine::PathFor::ImportBundle, vec![path]);
        }
    }

    fn handle_second_launch(&mut self, ask: SecondLaunchAsk) {
        self.shell.activate_app();
        match ask {
            SecondLaunchAsk::Focus => {}
            SecondLaunchAsk::Start(name) => {
                if let Some(m) = self.entry(&name) {
                    let id = m.machine.id.clone();
                    self.selected = Some(id.clone());
                    self.start_machine(&id);
                }
            }
            SecondLaunchAsk::ShutDown(name) => {
                if let Some(m) = self.entry(&name) {
                    let id = m.machine.id.clone();
                    self.shutdown_machine(&id);
                }
            }
            SecondLaunchAsk::ForceOff(name) => {
                if let Some(m) = self.entry(&name) {
                    let id = m.machine.id.clone();
                    self.force_off_machine(&id);
                }
            }
            SecondLaunchAsk::Screen(name) => {
                if let Some(m) = self.entry(&name) {
                    let id = m.machine.id.clone();
                    self.selected = Some(id.clone());
                    self.open_screen(&id);
                }
            }
            SecondLaunchAsk::Import(path) => {
                self.pending_import = Some(path);
                self.run_pending_launch_actions();
            }
        }
    }

    pub fn refresh_telemetry_now(&mut self) {
        let dir = self.machines_dir();
        let paused: Vec<_> =
            self.machines.iter().filter(|m| m.state == "paused").map(|m| m.machine.id.clone()).collect();
        let tx = self.tx.clone();
        thread::Builder::new()
            .name("telemetry-tick".into())
            .spawn(move || {
                if let Ok(snap) = telemetry::collect_except(&dir, &paused) {
                    let _ = tx.send(AppMsg::Telemetry(snap));
                }
            })
            .ok();
        self.gpu_info = self.shell.metal_gpu_info();
    }

    fn refresh_visible(&mut self, just_shown: bool) {
        if just_shown || self.last_telemetry_at.elapsed() >= Duration::from_secs(2) {
            self.last_telemetry_at = Instant::now();
            self.refresh_telemetry_now();
        }
        if just_shown || self.last_thumb_at.elapsed() >= Duration::from_secs(3) {
            let running: Vec<String> =
                self.machines.iter().filter(|m| m.is_running()).map(|m| m.machine.id.clone()).collect();
            // The window can open before the agent's initial list arrives.
            if !running.is_empty() {
                self.last_thumb_at = Instant::now();
            }
            self.thumbnail_frames.fetch_async(
                running,
                self.support_dir.clone(),
                self.tx.clone(),
                just_shown,
                self.print_states,
            );
        }
    }

    fn on_tick(&mut self) -> bool {
        self.check_driver_releases(false);
        let mut changed = self.screen.reap();
        if self.window_visible {
            self.refresh_visible(false);
        }
        if self.machines.iter().any(|m| {
            m.state == "starting" && m.starting_since.is_some_and(|t| t.elapsed() >= Duration::from_secs(12))
        }) {
            changed = true;
        }
        changed
    }

    pub fn choose_paths(&mut self, req: PathRequest, asker: actions::PathFor) {
        self.path_ids += 1;
        let mut r = req;
        r.id = self.path_ids;
        self.path = Some((r, asker));
    }

    pub fn clear_path_if(&mut self, id: u64) -> Option<actions::PathFor> {
        if self.path.as_ref().is_some_and(|(r, _)| r.id == id) {
            return self.path.take().map(|(_, who)| who);
        }
        None
    }

    pub fn build_model(&self) -> AppModel {
        crate::view_model::build(self)
    }

    // Keep the one-second cadence for work with a visible deadline. A hidden,
    // idle app needs only its next driver check or an incoming message.
    pub(crate) fn next_tick(&self, last: Instant) -> Option<Instant> {
        if self.window_visible
            || self.screen.has_children()
            || self.toast.is_some()
            || self.machines.iter().any(|m| m.state == "starting")
        {
            Some(last + Duration::from_secs(1))
        } else {
            self.next_driver_check()
        }
    }

    /// Runs the app loop until `QuitAfterFired` or channel closes, pushing updated `AppModel`s to GPUI.
    pub fn run_event_loop(
        mut self,
        rx: Receiver<AppMsg>,
        updates: flume::Sender<AppModel>,
        quit_after_secs: Option<f64>,
    ) {
        if let Some(secs) = quit_after_secs {
            let qa_tx = self.tx.clone();
            thread::Builder::new()
                .name("quit-after".into())
                .spawn(move || {
                    thread::sleep(Duration::from_secs_f64(secs));
                    let _ = qa_tx.send(AppMsg::QuitAfterFired);
                })
                .ok();
        }

        let _ = updates.send(self.build_model());
        let mut last_tick = Instant::now();
        while let Some(first) = wait_for_message(&rx, self.next_tick(last_tick)) {
            if matches!(first, AppMsg::Tick) {
                last_tick = Instant::now();
            }
            let (mut keep, mut dirty) = self.handle_message(first);
            if keep {
                while let Ok(next) = rx.try_recv() {
                    let (k, d) = self.handle_message(next);
                    dirty |= d;
                    if !k {
                        keep = false;
                        break;
                    }
                }
            }
            if !keep {
                let mut m = self.build_model();
                m.should_close = true;
                let _ = updates.send(m);
                self.shell.request_redraw();
                break;
            }
            if dirty {
                if updates.send(self.build_model()).is_err() {
                    break;
                }
                self.shell.request_redraw();
            }
        }
        self.agent.shutdown();
    }
}

/// Only a deadline expiry injects a tick. With no deadline, sleep until a sender wakes us.
pub(crate) fn wait_for_message(rx: &Receiver<AppMsg>, deadline: Option<Instant>) -> Option<AppMsg> {
    use std::sync::mpsc::RecvTimeoutError;

    let Some(deadline) = deadline else { return rx.recv().ok() };
    match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(msg) => Some(msg),
        Err(RecvTimeoutError::Timeout) => Some(AppMsg::Tick),
        Err(RecvTimeoutError::Disconnected) => None,
    }
}
