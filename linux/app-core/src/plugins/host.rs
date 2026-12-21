//! `guesthouse-plugin-host`'s work for one running machine, on one thread: a socket for each plugin it
//! runs, each plugin's program, a look at the machine each second for the plugins' events, and the
//! machine's file read again when it or a served plugin's folder changes, so a plugin turned on or off
//! while the machine runs starts or ends then, and one whose folder was replaced ends. A program is
//! started again only while its folder is still the one agreed to. The program ends with the machine,
//! and ends its plugins first.
//!
//! The links themselves, from a connection's hello to each request's answer, are `serve.rs`, and what
//! the host does for a plugin that asks, on the machine, its CPUs, its USB devices and its screen, is
//! `requests.rs`.

mod memory;
mod provider;
#[path = "requests.rs"]
mod requests;
#[path = "serve.rs"]
mod serve;

use super::companion::{Companion, Restarts, Start, end_all, how_it_stopped, new_log};
use super::events::{Look, changes};
use super::link::{Connection, Listener};
use super::machine::{Runnable, log_file, runnable};
use super::state::{HostState, PluginRun, Process, RunState, clear_state, socket_path, write_state};
use crate::context::Context;
use crate::log::write_log;
use crate::machine::Machine;
use crate::process_stat::Seen;
use crate::tasks::{State, status_looking};
use guesthouse_plugins_core::link::{Event, EventKind, settings_packet};
use guesthouse_plugins_core::{AskAgain, MACHINE_FILE, MANIFEST_FILE, Run, folder_sha256};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::os::fd::BorrowedFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// How often the machine is looked at, which is also how soon a change to its file is seen.
const LOOK_EVERY: Duration = Duration::from_secs(1);
/// What a plugin is told when Guesthouse ends it while the machine still runs.
const ENDED: &str = "Guesthouse ended the plugins.";

/// A connection whose peer has said who it is.
pub(super) struct Link {
    pub connection: Connection,
    pub subscribed: BTreeSet<EventKind>,
    /// It was handed the machine's mirror, which one plugin holds at a time, for as long as its link
    /// lasts.
    pub watches_screen: bool,
    provider: Option<provider::Session>,
}

/// One plugin, as the host serves it.
pub(super) struct Served {
    pub run: Runnable,
    pub socket: PathBuf,
    pub listener: Option<Listener>,
    /// Connections that have not said who they are yet, each with the time it has to.
    pub waiting: Vec<(Connection, Duration)>,
    pub link: Option<Link>,
    pub companion: Option<Companion>,
    /// When its program last started.
    pub started_at: Duration,
    pub restarts: Restarts,
    /// When a program that stopped starts again.
    pub start_at: Option<Duration>,
    /// When it asked for each of its last requests that the host acts on, oldest first.
    pub asked: VecDeque<Duration>,
    pub state: PluginRun,
}

impl Served {
    fn program(&self) -> Option<&str> {
        match self.run.entry.manifest.run() {
            Run::Program(program) => Some(program),
            Run::External | Run::Nothing => None,
        }
    }
}

/// The modification time and inode of each file that says what the machine runs, and of each served
/// plugin's folder and manifest, as a plugin installed again is a new folder in the old one's place.
type Stamp = Vec<Option<(SystemTime, u64)>>;

pub struct Host<'a> {
    context: &'a Context,
    machine: Machine,
    notes: PathBuf,
    uid: u32,
    plugins: BTreeMap<String, Served>,
    look: Option<Look>,
    seen: Option<(u8, Seen)>,
    memory: memory::Readings,
    next_look: Duration,
    stamp: Stamp,
    written: Option<HostState>,
    usb_listener: Option<Listener>,
    usb_waiting: Vec<(Connection, Duration)>,
    /// The plugins were told the machine stopped, which they are told once.
    told_stopped: bool,
}

impl<'a> Host<'a> {
    /// Serves the plugins the machine runs, in the context's slot.
    pub fn new(context: &'a Context, machine: Machine) -> Self {
        let mut host = Self {
            context,
            notes: context.notes_folder(None),
            uid: rustix::process::getuid().as_raw(),
            machine,
            plugins: BTreeMap::new(),
            look: None,
            seen: None,
            memory: memory::Readings::default(),
            next_look: Duration::ZERO,
            stamp: Vec::new(),
            written: None,
            usb_listener: None,
            usb_waiting: Vec::new(),
            told_stopped: false,
        };
        // The program made it with its pid file. Only this user may open it, and it holds the sockets.
        let _ = crate::context::make_private_folder(&host.notes.join(super::FOLDER));
        let files = host.files_stamp();
        host.reconcile();
        host.stamp = [files, host.folders_stamp()].concat();
        host.look_again();
        host.write();
        host
    }

    /// Whether it has any plugin to serve.
    pub fn serves_any(&self) -> bool {
        !self.plugins.is_empty()
    }

    fn files_stamp(&self) -> Stamp {
        vec![
            stamp_of(&self.machine.folder(self.context).join(MACHINE_FILE)),
            stamp_of(&self.context.paths.plugin_settings()),
        ]
    }

    fn folders_stamp(&self) -> Stamp {
        let folders = self.plugins.values().map(|served| &served.run.entry.folder);
        folders.flat_map(|folder| [stamp_of(folder), stamp_of(&folder.join(MANIFEST_FILE))]).collect()
    }

    fn log(&self, plugin: &str, text: &str) {
        let _ = write_log(self.context, &format!("plugins: {} {plugin}: {text}", self.machine.id));
    }

    /// Waits up to `wait` for something to come, serves what came, and looks at the machine when it is
    /// time. False once the machine is off.
    pub fn turn(&mut self, wait: Duration) -> bool {
        self.wait_for_something(wait);
        let now = self.context.clock.now();
        let ids: Vec<String> = self.plugins.keys().cloned().collect();
        for id in &ids {
            self.serve(id, now);
        }
        if now >= self.next_look {
            self.next_look = now + LOOK_EVERY;
            let files = self.files_stamp();
            if [files.clone(), self.folders_stamp()].concat() != self.stamp {
                self.reconcile();
                self.stamp = [files, self.folders_stamp()].concat();
            }
            self.supervise(now);
            self.look_again();
        }
        self.control(now);
        self.write();
        !self.look.as_ref().is_some_and(Look::off)
    }

    fn wait_for_something(&self, wait: Duration) {
        let mut fds: Vec<PollFd> = Vec::new();
        fds.extend(self.usb_listener.as_ref().map(|listener| PollFd::new(listener, PollFlags::IN)));
        fds.extend(self.usb_waiting.iter().map(|(c, _)| PollFd::new(c, PollFlags::IN)));
        for served in self.plugins.values() {
            fds.extend(served.listener.as_ref().map(|listener| PollFd::new(listener, PollFlags::IN)));
            fds.extend(served.waiting.iter().map(|(connection, _)| PollFd::new(connection, PollFlags::IN)));
            fds.extend(served.link.as_ref().map(|link| PollFd::new(&link.connection, PollFlags::IN)));
        }
        let timeout = Timespec { tv_sec: wait.as_secs() as i64, tv_nsec: i64::from(wait.subsec_nanos()) };
        let _ = poll(&mut fds, Some(&timeout));
    }

    /// Looks at the machine, and tells each plugin that subscribed what changed.
    fn look_again(&mut self) {
        let found = status_looking(self.context, &self.machine, self.seen, false);
        let previous = self.seen;
        self.seen = found.slot.zip(found.qemu).filter(|_| found.state == State::Running);
        let now = Look::of(self.context, &self.machine, &found);
        let events = self.look.as_ref().map(|before| changes(before, &now)).unwrap_or_default();
        let reset = now.state != State::Running
            || now.qemu.is_none()
            || self
                .look
                .as_ref()
                .is_some_and(|old| old.qemu != now.qemu || old.boots != now.boots || old.state != now.state)
            || events.iter().any(|e| {
                matches!(
                    e.kind,
                    EventKind::GuestRestarting
                        | EventKind::Stopping
                        | EventKind::Stopped
                        | EventKind::QemuReplaced
                )
            });
        self.look = Some(now);
        if reset || previous != self.seen {
            self.memory = memory::Readings::default();
        }
        self.check_usb(reset);
        for event in events {
            self.tell(&event);
        }
    }

    fn tell(&mut self, event: &Event) {
        self.told_stopped |= event.kind == EventKind::Stopped;
        let ids: Vec<String> = self.plugins.keys().cloned().collect();
        for id in ids {
            let wanted =
                self.plugins[&id].link.as_ref().is_some_and(|link| link.subscribed.contains(&event.kind));
            if wanted {
                self.send(&id, &event.packet());
            }
        }
    }

    /// Sends a packet on a plugin's link. A plugin that stopped reading loses its link.
    pub(super) fn send(&mut self, id: &str, packet: &[u8]) {
        self.send_with(id, packet, &[]);
    }

    /// The same, with file descriptors beside the packet.
    pub(super) fn send_with(&mut self, id: &str, packet: &[u8], fds: &[BorrowedFd]) {
        let Some(served) = self.plugins.get_mut(id) else { return };
        let Some(link) = &served.link else { return };
        if let Err(error) = link.connection.send(packet, fds) {
            served.link = None;
            served.state.connected = false;
            let why = if error.kind() == std::io::ErrorKind::WouldBlock {
                "its program stopped reading, so its link was closed".to_owned()
            } else {
                format!("its link closed: {error}")
            };
            self.log(id, &why);
        }
    }

    /// Starts and ends plugins so the host serves what the machine's file says now, and tells a running
    /// plugin its new settings.
    fn reconcile(&mut self) {
        let wanted: BTreeMap<String, Runnable> = runnable(self.context, &self.machine)
            .into_iter()
            .map(|run| (run.entry.manifest.id.clone(), run))
            .collect();
        let same = |served: &Served, run: &Runnable| {
            served.run.entry == run.entry
                && served.run.granted == run.granted
                && served.run.folder_sha256 == run.folder_sha256
        };
        let gone: Vec<String> = self
            .plugins
            .iter()
            .filter(|(id, served)| wanted.get(*id).is_none_or(|run| !same(served, run)))
            .map(|(id, _)| id.clone())
            .collect();
        for id in gone {
            if let Some(mut served) = self.plugins.remove(&id) {
                self.log(&id, "ended, as the machine's plugins changed");
                stop(&mut served);
            }
        }
        for (id, run) in wanted {
            match self.plugins.get_mut(&id) {
                Some(served) if served.run.settings != run.settings => {
                    served.run.settings = run.settings;
                    let packet = settings_packet(&served.run.settings);
                    self.send(&id, &packet);
                }
                Some(_) => {}
                None => self.begin(run),
            }
        }
    }

    /// Starts serving a plugin: its socket, and its program unless the user starts that.
    fn begin(&mut self, run: Runnable) {
        let id = run.entry.manifest.id.clone();
        let socket = socket_path(&self.notes, &id);
        let now = self.context.clock.now();
        let mut served = Served {
            run,
            socket: socket.clone(),
            listener: None,
            waiting: Vec::new(),
            link: None,
            companion: None,
            started_at: now,
            restarts: Restarts::default(),
            start_at: None,
            asked: VecDeque::new(),
            state: PluginRun::new(RunState::Waiting),
        };
        match Listener::bind(&socket) {
            Ok(listener) => served.listener = Some(listener),
            Err(error) => {
                served.state = PluginRun::new(RunState::Failed);
                served.state.reason = format!("its socket could not be made: {error}");
                self.log(&id, &served.state.reason);
                self.plugins.insert(id, served);
                return;
            }
        }
        if served.program().is_some() {
            new_log(&log_file(self.context, &self.machine.id, &id));
            served.start_at = Some(now);
        }
        self.plugins.insert(id.clone(), served);
        self.supervise(now);
    }

    /// Starts each program that is due, and sees which have stopped.
    fn supervise(&mut self, now: Duration) {
        let ids: Vec<String> = self.plugins.keys().cloned().collect();
        for id in ids {
            let ended = self.plugins.get_mut(&id).and_then(|served| {
                let status = served.companion.as_mut()?.ended()?;
                // Helpers it started in its group would otherwise outlive it, and the machine.
                served.companion.take().inspect(Companion::end_what_is_left);
                served.state.program = None;
                Some(status)
            });
            if let Some(status) = ended {
                let ran = now.saturating_sub(self.plugins[&id].started_at);
                if status.success() {
                    let served = self.plugins.get_mut(&id).expect("served");
                    served.state.state = RunState::Ended;
                    self.log(&id, "its program ended");
                } else {
                    self.stopped(&id, how_it_stopped(status), ran, now);
                }
            }
            if self.plugins[&id].start_at.is_some_and(|at| at <= now) {
                self.spawn(&id, now);
            }
        }
    }

    /// A program that stopped, or couldn't start, starts again after a wait, or is left off.
    fn stopped(&mut self, id: &str, how: String, ran: Duration, now: Duration) {
        let Some(served) = self.plugins.get_mut(id) else { return };
        match served.restarts.stopped(ran, now) {
            Some(wait) => {
                served.start_at = Some(now + wait);
                served.state.state = RunState::Restarting;
                served.state.reason = format!("{how}, so it starts again in {} s.", wait.as_secs());
            }
            None => {
                served.start_at = None;
                served.state.state = RunState::Crashed;
                served.state.reason = format!("{how}, and {}.", Restarts::given_up());
            }
        }
        let said = served.state.reason.clone();
        self.log(id, &said);
    }

    fn spawn(&mut self, id: &str, now: Duration) {
        let Some(served) = self.plugins.get_mut(id) else { return };
        served.start_at = None;
        // A plugin installed again is a new folder at the same path, which the user hasn't seen.
        let unseen = match folder_sha256(&served.run.entry.folder) {
            Ok(sha256) if sha256 == served.run.folder_sha256 => None,
            Ok(_) => Some(AskAgain::Changed.sentence(&served.run.entry.manifest.name)),
            Err(failure) => Some(failure.0),
        };
        if let Some(why) = unseen {
            served.state.state = RunState::Failed;
            served.state.reason.clone_from(&why);
            return self.log(id, &why);
        }
        let Some(program) = served.program() else { return };
        let log = log_file(self.context, &self.machine.id, id);
        let state = self.context.paths.plugin_data(id);
        let start = Start {
            folder: &served.run.entry.folder,
            program,
            plugin: id,
            machine: &self.machine.id,
            socket: &served.socket,
            log: &log,
            state: &state,
        };
        match Companion::spawn(&start, &self.context.processes) {
            Ok(companion) => {
                served.state.program =
                    companion.started.map(|started| Process { pid: companion.pid, started });
                served.companion = Some(companion);
                served.started_at = now;
                served.state.state = RunState::Running;
                served.state.reason.clear();
            }
            Err(error) => {
                self.stopped(id, format!("its program could not be started: {error}"), Duration::ZERO, now)
            }
        }
    }

    fn write(&mut self) {
        let state = HostState {
            usb: self.offers(),
            plugins: self.plugins.iter().map(|(id, served)| (id.clone(), served.state.clone())).collect(),
        };
        if self.written.as_ref() != Some(&state) {
            let _ = write_state(&self.notes, &state);
            self.written = Some(state);
        }
    }

    /// Tells each plugin that subscribed that the machine stopped, or that Guesthouse ended it, ends
    /// every plugin, and clears what the host made. A stop ends the host as soon as QEMU is gone, while
    /// its task still runs, so the machine is looked at again first: one whose QEMU is gone, or that is
    /// stopping, has stopped, and only one whose QEMU still runs was ended by Guesthouse.
    pub fn end(mut self) {
        if !self.told_stopped {
            self.look_again();
        }
        if !self.told_stopped {
            let event = match &self.look {
                Some(look)
                    if look.qemu.is_none()
                        || matches!(look.state, State::Stopping | State::StoppingStalled) =>
                {
                    look.stopped()
                }
                _ => Event { kind: EventKind::Stopped, reason: Some(ENDED.to_owned()) },
            };
            self.tell(&event);
        }
        for served in self.plugins.values_mut() {
            close(served);
        }
        let mut programs: Vec<&mut Companion> =
            self.plugins.values_mut().filter_map(|served| served.companion.as_mut()).collect();
        end_all(&mut programs);
        clear_state(&self.notes);
    }
}

fn stamp_of(path: &Path) -> Option<(SystemTime, u64)> {
    let found = std::fs::metadata(path).ok()?;
    Some((found.modified().ok()?, found.ino()))
}

/// Closes a plugin's link and its socket, which tells its program to end.
fn close(served: &mut Served) {
    served.link = None;
    served.waiting.clear();
    served.listener = None;
    let _ = std::fs::remove_file(&served.socket);
}

/// Closes a plugin's socket and ends its program.
fn stop(served: &mut Served) {
    close(served);
    if let Some(companion) = served.companion.as_mut() {
        companion.end();
    }
}

#[cfg(test)]
#[path = "host_tests.rs"]
mod tests;
