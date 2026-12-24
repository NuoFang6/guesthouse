// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! One viewer, one subscription and one input queue. Layout and app controls travel
//! separately from pixels. AppKit gets only complete, bounded snapshots on its main thread.
use super::*;
use cells::{Desktop, GuestMessage, Launch, Model, Request, Size, Surface};
use guesthouse_core::app_windows as control;
use guesthouse_core::screen_size::{self, Room};
use guesthouse_window_cells_core as cells;
use serde_json::json;
use std::collections::VecDeque;
use std::io::{BufReader, Write};
use std::net::Shutdown;
use std::os::unix::net::{UnixDatagram, UnixStream};
use std::path::Path;
use std::sync::atomic::AtomicU64;
use std::sync::{OnceLock, mpsc};

mod connection;
mod controls;
mod fit;
pub(super) mod layout;
mod pack;
mod rest;
mod size;
mod wheel;
use connection::{Connection, Notice, Phase};
use controls::*;
use fit::*;
use size::*;
use wheel::Wheels;
pub(crate) use wheel::{FineWheel, fine_wheel, turn_wheel};

unsafe extern "C" {
    fn gh_apps_update(ui: GHScreenUIPtr, json: *const c_char);
    fn gh_apps_backing_percent() -> i32;
}

enum Event {
    Command(String),
    Ask(Request),
    AskFocus(String, u64),
    AskBlur(u64),
    Wheel(i32, i32),
    Line(u64, String, mpsc::Sender<()>),
    Gone(u64),
    Wake,
    StateChanged,
    Connected,
    Quit,
}

const MAX_LAUNCHES: usize = 16;
const MAX_EVENTS: usize = 64;
// Longer than the helper's focus wait (800 ms) and AppKit's queued-key discard (1 s).
const FOCUS_HOLD_MAX: Duration = Duration::from_secs(2);
// How long a program waits for the larger desktop and its scaling. Windows sizes it by what it finds.
const ROOM_WAIT: Duration = Duration::from_secs(3);
static EVENTS: OnceLock<mpsc::SyncSender<Event>> = OnceLock::new();
static STOPPED: Mutex<Option<mpsc::Receiver<()>>> = Mutex::new(None);
static RETURN_TO_DESKTOP: AtomicBool = AtomicBool::new(false);
static FOCUS_SEQ: AtomicU64 = AtomicU64::new(0);

pub(super) fn initial(machine: &store::Machine) -> Option<String> {
    (machine.kind == guesthouse_core::launch::WINDOWS
        && Path::new(&machine.folder).join("app-windows").is_file())
    .then(|| std::env::var(control::INITIAL).ok())
    .flatten()
    .filter(|key| program(key).is_some() && machine.launch.is_some())
}

pub(super) fn start(s: &Arc<ScreenSession>, initial_app: Option<String>) {
    if s.machine.kind != guesthouse_core::launch::WINDOWS {
        return;
    }
    let Some(launch) = &s.machine.launch else { return };
    let run = launch.run_dir.clone();
    // Leave the ordinary viewer alone unless this boot actually has the port.
    if initial_app.is_none() && launch.app_windows_socket.is_none() && !run.join("apps.sock").exists() {
        return;
    }
    if store::make_run_folder_private(&run).is_err() {
        s.apps.store(false, Ordering::Release);
        post(s, json!({"desktop":true,"error":"Could not prepare the private viewer folder."}), None);
        return;
    }
    let path = run.join(control::CONTROL);
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(run.join("apps.active"));
    let (tx, rx) = mpsc::sync_channel(MAX_EVENTS);
    if EVENTS.set(tx.clone()).is_err() {
        return;
    }
    post(s, json!({"folder":s.machine.folder}), None);
    if let Some(key) = initial_app {
        let _ = tx.send(Event::Command(key));
    }
    if let Ok(sock) = UnixDatagram::bind(path) {
        let tx = tx.clone();
        thread::spawn(move || {
            let mut buf = [0; 8192];
            while let Ok(n) = sock.recv(&mut buf) {
                if let Ok(cmd) = std::str::from_utf8(&buf[..n])
                    && tx.send(Event::Command(cmd.to_owned())).is_err()
                {
                    break;
                }
            }
        });
    }
    let s = s.clone();
    let (done, stopped) = mpsc::channel();
    *STOPPED.lock().unwrap() = Some(stopped);
    thread::spawn(move || {
        controller(s, run, rx, tx);
        let _ = done.send(());
    });
}

pub(super) fn stop(s: &ScreenSession) {
    if let Some(tx) = EVENTS.get() {
        // A full queue already wakes the controller, which checks stopping.
        let _ = tx.try_send(Event::Quit);
        // Let the controller send "end" before process exit, even on a busy port.
        if let Some(done) = STOPPED.lock().unwrap().take() {
            // Two sizes for one machine are a second apart (screen_size::PACE).
            let _ = done.recv_timeout(Duration::from_millis(1500));
        }
        if let Some(l) = &s.machine.launch {
            let _ = std::fs::remove_file(l.run_dir.join(control::CONTROL));
            let _ = std::fs::remove_file(l.run_dir.join("apps.active"));
        }
    }
}

pub(super) fn notify_state() {
    if let Some(tx) = EVENTS.get() {
        let _ = tx.try_send(Event::StateChanged);
    }
}

pub(super) fn notify_connected(s: &Arc<ScreenSession>) {
    if let Some(tx) = EVENTS.get() {
        let _ = tx.try_send(Event::Connected);
    } else if !s.apps.load(Ordering::Acquire) {
        rest::report_screen_async(s);
    }
}

pub(super) unsafe extern "C" fn pins(folder: *const c_char) -> *mut c_char {
    let Ok(path) = unsafe { CStr::from_ptr(folder) }.to_str() else { return std::ptr::null_mut() };
    let data = json!(control::pins(Path::new(path))).to_string();
    unsafe { libc::strdup(cstr(&data).as_ptr()) }
}

pub(super) unsafe extern "C" fn targets(ctx: *mut c_void, visible: bool) {
    let Some(s) = (unsafe { callbacks::weak_session(ctx) }) else { return };
    let drawing = s.apps_visible.swap(visible, Ordering::AcqRel);
    let mut m = s.metal.0.lock().unwrap();
    if visible {
        // Even when another window kept drawing, this one needs the last frame again.
        if drawing {
            m.redraw = true;
        } else {
            m.uncover(true);
        }
        s.metal.1.notify_one();
    } else if s.covered() {
        m.was_covered = true;
    }
}

fn program(key: &str) -> Option<Request> {
    if !control::program_key(key) {
        return None;
    }
    let launch = match key.strip_prefix("menu:") {
        Some(id) => Launch::App(id.to_owned()),
        None => Launch::Path { path: key.into(), args: String::new() },
    };
    Some(Request::Launch(launch))
}

fn text_requests(payload: &str) -> Vec<Request> {
    let (cell_id, text) = match payload.split_once('\n') {
        Some((cell_id, text)) => (cell_id, text),
        None => ("", payload),
    };
    if text.is_empty()
        || text.chars().any(char::is_control)
        || text.encode_utf16().count() > 4096
        || (!cell_id.is_empty() && !cell_id.bytes().all(|b| b.is_ascii_digit()))
    {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut chunk = String::new();
    let mut units = 0usize;
    for ch in text.chars() {
        let need = ch.len_utf16();
        if units + need > 128 && !chunk.is_empty() {
            out.push(Request::Text { id: cell_id.to_owned(), text: std::mem::take(&mut chunk) });
            units = 0;
        }
        chunk.push(ch);
        units += need;
    }
    if !chunk.is_empty() {
        out.push(Request::Text { id: cell_id.to_owned(), text: chunk });
    }
    out
}

#[unsafe(no_mangle)]
unsafe extern "C" fn gh_apps_action(action: *const c_char, id: *const c_char, w: i32, h: i32) {
    let Some(tx) = EVENTS.get() else { return };
    let action = unsafe { CStr::from_ptr(action) }.to_bytes();
    let id = unsafe { CStr::from_ptr(id) }.to_string_lossy().into_owned();
    let event = match action {
        b"command" => Event::Command(id),
        b"focus" => {
            let seq = FOCUS_SEQ.load(Ordering::Acquire).wrapping_add(1);
            if tx.try_send(Event::AskFocus(id, seq)).is_ok() {
                FOCUS_SEQ.store(seq, Ordering::Release);
            }
            return;
        }
        b"blur" => {
            let seq = FOCUS_SEQ.load(Ordering::Acquire).wrapping_add(1);
            if tx.try_send(Event::AskBlur(seq)).is_ok() {
                FOCUS_SEQ.store(seq, Ordering::Release);
            }
            return;
        }
        b"text" => {
            for req in text_requests(&id) {
                if tx.try_send(Event::Ask(req)).is_err() {
                    break;
                }
            }
            return;
        }
        b"minimize" => Event::Ask(Request::Minimize { id }),
        b"restore" => Event::Ask(Request::Restore { id }),
        b"close" => Event::Ask(Request::Close { id }),
        b"resize" => Event::Ask(Request::Resize { id, w: w.clamp(1, 5120), h: h.clamp(1, 2880) }),
        b"wake" => Event::Wake,
        _ => return,
    };
    // AppKit must never wait for a controller which itself waits for AppKit.
    if let Err(mpsc::TrySendError::Full(Event::Command(key))) = tx.try_send(event)
        && key == "desktop"
    {
        RETURN_TO_DESKTOP.store(true, Ordering::Release);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn gh_apps_point(ctx: *mut c_void, id: *const c_char, x: f64, y: f64, w: f64, h: f64) {
    let Some(s) = (unsafe { callbacks::weak_session(ctx) }) else { return };
    if s.status.lock().unwrap().state == "paused" {
        return;
    }
    let id = unsafe { CStr::from_ptr(id) }.to_string_lossy();
    let model = s.cells.lock().unwrap();
    let Some(cell) = model.get(&id) else { return };
    let screen = model.screen();
    let p = cells::guest_point(cell, Surface { w, h }, x, y, screen);
    drop(model);
    let pic = s.frames.lock().unwrap().picture_size;
    let mut inp = s.input.lock().unwrap();
    if !inp.pointer_taken
        && let Some((pw, ph)) = pic
        && let Some(conn) = inp.conn.as_mut()
        && let Some((px, py)) = conn.pointer(p.x.into(), p.y.into(), screen.w.into(), screen.h.into(), pw, ph)
    {
        s.fast_input.record_appkit_abs(px, py);
    }
}

enum Payload {
    Json(String),
    Layout { cells: Vec<cells::Cell>, screen: Size, scale: u32, blocked: bool, focus_seq: Option<u64> },
}

struct Update(Arc<ScreenSession>, Payload, Option<(Model, HashSet<String>)>, mpsc::Sender<()>);
unsafe extern "C" fn apply(raw: *mut c_void) {
    let Update(s, payload, model, done) = *unsafe { Box::from_raw(raw.cast::<Update>()) };
    if !s.stopping.load(Ordering::Acquire) {
        if let Some((model, explorers)) = model {
            *s.cells.lock().unwrap() = model;
            *s.explorer_cells.lock().unwrap() = explorers;
        }
        let active =
            s.apps.load(Ordering::Acquire) && s.cells.lock().unwrap().desktop_now() == Desktop::Normal;
        let switched = {
            let mut inp = s.input.lock().unwrap();
            let changed = inp.apps_active != active;
            if changed {
                inp.apps_active = active;
                inp.pointer_inside = false;
                inp.apps_cursor_inside = false;
                inp.live_resizing = false;
                inp.release_chord = crate::chord::ReleaseChord::default();
                if active {
                    inp.give_pointer_back(s.ui);
                    s.fast_input.set_pointer_taken(false);
                }
            }
            changed
        };
        let body = match payload {
            Payload::Json(s) => s,
            Payload::Layout { cells, screen, scale, blocked, focus_seq } => {
                // Withhold focus if the main thread has already issued a newer focus or blur.
                let hold_focus = focus_seq.is_none_or(|seq| seq != FOCUS_SEQ.load(Ordering::Acquire));
                let cells = cells_for_ui(&cells, hold_focus, None);
                json!({"cells": cells, "screen": screen, "scale": scale, "blocked": blocked}).to_string()
            }
        };
        unsafe { gh_apps_update(s.ui, cstr(&body).as_ptr()) }
        if switched {
            s.sync_metal_cursor();
        }
        if !s.apps.load(Ordering::Acquire) {
            // A new pool can arrive just before Show Screen, without its first frame.
            {
                let mut f = s.frames.lock().unwrap();
                let m = s.metal.0.lock().unwrap();
                if f.ring.shown.is_none() && m.gpu_slots.held_count() == 0 && !m.mailbox.has_pending() {
                    f.showing = false;
                }
            }
            s.refresh_ui();
        }
        // The layout can follow the last frame of an idle desktop. Replay the
        // still-held slot in order on the same queue, without copying its pixels.
        if s.use_metal.load(Ordering::Acquire) && !s.apps_visible.load(Ordering::Acquire) {
            s.metal.0.lock().unwrap().redraw = true;
            s.metal.1.notify_one();
        }
    }
    let _ = done.send(());
}
fn post(s: &Arc<ScreenSession>, body: serde_json::Value, model: Option<Model>) -> mpsc::Receiver<()> {
    let (done, applied) = mpsc::channel();
    let state = model.map(|m| (m, HashSet::new()));
    let ptr = Box::into_raw(Box::new(Update(s.clone(), Payload::Json(body.to_string()), state, done)));
    unsafe { gh_screen_dispatch_main_async(Some(apply), ptr.cast()) }
    applied
}
fn post_layout(
    s: &Arc<ScreenSession>,
    cells: Vec<cells::Cell>,
    focus_seq: Option<u64>,
    model: Model,
    explorers: HashSet<String>,
) -> mpsc::Receiver<()> {
    let (done, applied) = mpsc::channel();
    let (screen, scale) = (model.screen(), model.scale_percent().clamp(100, 500));
    let blocked = model.desktop_now() != Desktop::Normal;
    let payload = Payload::Layout { cells, screen, scale, blocked, focus_seq };
    let ptr = Box::into_raw(Box::new(Update(s.clone(), payload, Some((model, explorers)), done)));
    unsafe { gh_screen_dispatch_main_async(Some(apply), ptr.cast()) }
    applied
}

// Controller thread only. Back pressure reaches the port reader instead of
// accumulating snapshots on the main queue during a live resize.
fn update(s: &Arc<ScreenSession>, body: serde_json::Value) {
    wait_for_ui(s, post(s, body, None));
}

fn wait_for_ui(s: &ScreenSession, applied: mpsc::Receiver<()>) {
    // At quit the main thread is waiting for us.
    while !s.stopping.load(Ordering::Acquire) {
        if !matches!(applied.recv_timeout(Duration::from_millis(100)), Err(mpsc::RecvTimeoutError::Timeout)) {
            return;
        }
    }
}

fn reader(stream: UnixStream, seq: u64, tx: mpsc::SyncSender<Event>) {
    thread::spawn(move || {
        let mut reader = BufReader::new(stream);
        let mut next = control::wait_ready(&mut reader).map(|()| "ready".to_owned());
        while let Ok(line) = next {
            // Only one record from this reader may occupy the event queue.
            let (done, consumed) = mpsc::channel();
            if tx.send(Event::Line(seq, line, done)).is_err() || consumed.recv().is_err() {
                return;
            }
            next = control::record(&mut reader, cells::MOST_LINE_BYTES);
        }
        let _ = tx.send(Event::Gone(seq));
    });
}

fn roomy(screen: Size) -> bool {
    (screen.w as u32, screen.h as u32) == screen_size::MOST_PIXELS
}

struct Session {
    socket: UnixStream,
    model: Model,
    explorers: HashSet<String>,
    pending: Vec<Request>,
    room: Option<Instant>,
    percent: u32,
    scale: ScaleAsk,
    fits: Fits,
    errors: ErrorGate,
    number: u64,
    icons: PendingIcons,
    controls: Controls,
    wheels: Wheels,
    connection: Connection,
    opened: layout::Opened,
    ending: Option<Instant>,
    launches: std::collections::HashSet<u64>,
    catalog: HashMap<u64, String>,
}

impl Session {
    fn new(socket: UnixStream, req: Request) -> Self {
        Self {
            socket,
            model: Model::new(),
            explorers: HashSet::new(),
            pending: vec![req],
            room: None,
            percent: 0,
            scale: ScaleAsk::default(),
            fits: Fits::new(Instant::now()),
            errors: ErrorGate::default(),
            number: 0,
            icons: PendingIcons::default(),
            controls: Controls::default(),
            wheels: Wheels::new(),
            connection: Connection::new(Instant::now()),
            opened: layout::Opened::new(Instant::now()),
            ending: None,
            launches: Default::default(),
            catalog: HashMap::new(),
        }
    }

    fn launch(&mut self, req: Request, paused: bool) -> std::io::Result<()> {
        if self.pending.len() + self.launches.len() + self.catalog.len() >= MAX_LAUNCHES {
            return Err(std::io::ErrorKind::WouldBlock.into());
        }
        if !paused && self.model.session().is_some() && self.room.is_none() {
            self.start_program(req)
        } else {
            self.pending.push(req);
            Ok(())
        }
    }

    fn is_empty(&self) -> bool {
        rest::is_empty(
            self.connection.phase,
            &self.model,
            self.pending.len(),
            self.launches.len(),
            self.catalog.len(),
            self.ending.is_some(),
        )
    }

    // Windows picks 450 % for the larger desktop by itself, which would leave no more room than
    // before. At the Mac's own scaling a guest pixel is a Mac pixel. The helper keeps it and gives
    // the former one back at the end.
    fn fit_scale(&mut self, now: Instant) -> std::io::Result<()> {
        if self.scale.asked.is_some()
            || self.scale.refused > 5
            || self.scale.again.is_some_and(|at| now < at)
            || !roomy(self.model.screen())
        {
            return Ok(());
        }
        self.ask(Request::Scale { percent: self.percent })?;
        self.scale.asked = Some(self.number);
        Ok(())
    }

    // Once the desktop has its size and scaling, or has not in time.
    fn start_pending(&mut self, now: Instant) -> std::io::Result<()> {
        let ready = roomy(self.model.screen()) && self.model.scale_percent() == self.percent;
        if self.room.is_some_and(|until| now < until && !ready) {
            return Ok(());
        }
        self.room = None;
        for req in std::mem::take(&mut self.pending) {
            self.start_program(req)?;
        }
        Ok(())
    }

    // A saved shortcut (including the Dock menu) may outlive its Start menu entry.
    // Ask on this session, even on a cold boot. Never launch the target string.
    fn start_program(&mut self, req: Request) -> std::io::Result<()> {
        if let Request::Launch(Launch::App(id)) = req {
            self.ask(Request::Apps { icons: false })?;
            self.catalog.insert(self.number, id);
            Ok(())
        } else {
            self.ask(req)
        }
    }

    fn launch_from_catalog(&mut self, id: &str, a: cells::Answer) -> std::io::Result<Option<&'static str>> {
        let Some(apps) = a.apps.filter(|apps| a.ok && apps.len() <= 2048) else {
            return Ok(Some("Windows could not read the Start menu. Try opening the program again."));
        };
        let Some(app) = apps
            .into_iter()
            .find(|app| app.id == id && control::menu_id(&app.id) && !control::label(&app.name).is_empty())
        else {
            return Ok(Some(
                "This program is no longer in the Windows Start menu. Remove its shortcut in Osmose.",
            ));
        };
        self.ask(Request::Launch(Launch::App(app.id)))?;
        Ok(None)
    }

    fn ask(&mut self, req: Request) -> std::io::Result<()> {
        self.number += 1;
        if matches!(req, Request::Launch(_)) {
            self.launches.insert(self.number);
        }
        if let Request::Icon { id, .. } = &req
            && let Some(cell) = self.model.get(id)
        {
            self.icons.track(self.number, cell);
        }
        writeln!(self.socket, "{}", req.line(self.number))
    }

    fn ask_user(&mut self, req: Request) -> std::io::Result<()> {
        self.number += 1;
        self.controls.track(self.number, &req, &self.model, Instant::now());
        writeln!(self.socket, "{}", req.line(self.number))
    }

    fn publish_layout(&self, s: &Arc<ScreenSession>, seen_focus_seq: u64) {
        let hold = self.controls.has_pending_focus();
        let cells = cells_for_ui(self.model.cells(), hold, self.controls.suppressed_focus());
        let focus_seq = (!hold).then_some(seen_focus_seq);
        let applied = post_layout(s, cells, focus_seq, self.model.clone(), self.explorers.clone());
        wait_for_ui(s, applied);
    }

    fn line(
        &mut self,
        s: &Arc<ScreenSession>,
        desktop: &DesktopSize,
        line: &str,
        seen_focus_seq: u64,
    ) -> std::io::Result<()> {
        if self.ending.is_some() {
            return Ok(());
        }
        let Some(msg) = self.connection.receive(line, Instant::now())? else {
            return writeln!(self.socket, "begin");
        };
        match msg {
            GuestMessage::Hello(hello) => {
                self.model.hello(&hello);
                self.ask(Request::Can { maximize: true })?;
                self.ask(Request::Wheel { up: 0, left: 0 })?;
                self.wheels.probed(self.number);
                self.ask(Request::Layout)?;
                self.percent = unsafe { gh_apps_backing_percent() } as u32;
                self.room = Some(Instant::now() + ROOM_WAIT);
                let _ = desktop.set(SizeChange::Large);
                self.fit_scale(Instant::now())?;
            }
            GuestMessage::Display(display) => {
                self.model.display(&display);
                self.fit_scale(Instant::now())?;
                self.start_pending(Instant::now())?;
            }
            GuestMessage::Layout(mut layout) => {
                let explorers = layout::prepare(&mut layout)?;
                self.opened.add(&self.model, &layout, Instant::now())?;
                let reidentified = reidentified_cells(&self.model, &layout);
                self.explorers = explorers;
                let changes = self.model.layout(&layout).changes;
                self.fit_scale(Instant::now())?;
                self.start_pending(Instant::now())?;
                self.icons.prune(&self.model);
                self.controls.on_layout(&self.model);
                let came: Vec<_> = changes
                    .iter()
                    .filter_map(|c| match c {
                        cells::Change::Added(w) if !w.popup && w.owner.is_empty() => Some(w.id.as_str()),
                        _ => None,
                    })
                    .collect();
                if !came.is_empty() && self.fits.allow(Instant::now()) {
                    let (screen, scale) = (self.model.screen(), self.model.scale_percent());
                    for request in fit_row(screen, self.model.cells(), scale, &came) {
                        self.ask(request)?;
                    }
                }
                for change in changes {
                    if let cells::Change::Added(cell) = change
                        && !cell.popup
                    {
                        self.ask(Request::Icon { id: cell.id, size: 64 })?;
                    }
                }
                for id in reidentified {
                    self.ask(Request::Icon { id, size: 64 })?;
                }
            }
            GuestMessage::Desktop(kind) => {
                self.model.desktop(kind);
            }
            GuestMessage::Answer(a) if self.scale.asked == Some(a.re) => {
                // Refused while Windows shows on another monitor for a moment. Asked again on a later tick.
                if !a.ok {
                    self.scale.asked = None;
                    self.scale.refused += 1;
                    // Each layout asks too, and Windows needs a moment to come back.
                    let wait = Duration::from_secs(self.scale.refused.into());
                    self.scale.again = Some(Instant::now() + wait);
                }
                return Ok(());
            }
            GuestMessage::Answer(a) => {
                if let Some(refused) = self.wheels.answer(a.re, a.ok) {
                    if let Some((up, left)) = refused {
                        s.input.lock().unwrap().turn_notches(up, left);
                    }
                    return Ok(());
                }
                if let Some(id) = self.catalog.remove(&a.re) {
                    if let Some(error) = self.launch_from_catalog(&id, a)?
                        && self.errors.allow(Instant::now())
                    {
                        update(s, json!({"error":error}));
                    }
                } else if let Some((id, pid)) = self.icons.take(a.re, &self.model) {
                    if let Some(icon) = a.icon.filter(|i| a.ok && i.len() < 128 * 1024) {
                        if let (Some(cell), Some(launch)) = (self.model.get(&id), &s.machine.launch) {
                            static SLOT: std::sync::atomic::AtomicUsize =
                                std::sync::atomic::AtomicUsize::new(0);
                            let slot = SLOT.fetch_add(1, Ordering::Relaxed);
                            let _ = control::remember_icon(
                                &launch.run_dir,
                                slot,
                                &cell.app,
                                &cell.exe,
                                &cell.name,
                                &icon,
                            );
                        }
                        update(s, json!({"icon":icon,"id":id,"pid":pid}));
                    }
                } else if self.launches.remove(&a.re) && !a.ok {
                    if self.errors.allow(Instant::now()) {
                        update(
                            s,
                            json!({"error":"Windows could not open this program. Check that it is still installed."}),
                        );
                    }
                } else {
                    let target =
                        (a.ok && self.controls.is_focus(a.re)).then(|| answer_target(line)).flatten();
                    match self.controls.finish(a.re, a.ok, target.as_deref(), &self.model) {
                        ControlOutcome::None => {}
                        ControlOutcome::ConfirmedFocus => self.publish_layout(s, seen_focus_seq),
                        ControlOutcome::Refused { kind, id, pid, error, show_screen } => {
                            let error = error.filter(|_| self.errors.allow(Instant::now()));
                            update(
                                s,
                                json!({
                                    "refused": kind,
                                    "id": id,
                                    "pid": pid,
                                    "error": error,
                                    "show_screen": show_screen && error.is_some(),
                                }),
                            );
                        }
                        ControlOutcome::RedirectedFocus { from, pid, to } => {
                            update(s, json!({"redirected": {"from": from, "pid": pid, "to": to}}));
                        }
                    }
                }
                return Ok(());
            }
            GuestMessage::Other(_) => return Ok(()),
        }
        self.publish_layout(s, seen_focus_seq);
        Ok(())
    }

    fn end(&mut self) -> bool {
        self.ending = Some(Instant::now());
        self.connection.phase != Phase::Waiting && writeln!(self.socket, "end").is_ok()
    }
}

fn controller(s: Arc<ScreenSession>, run: PathBuf, rx: mpsc::Receiver<Event>, tx: mpsc::SyncSender<Event>) {
    let desktop = DesktopSize::new(s.machine.id.clone(), run.clone());
    // Until the former size is back. A quit waits for it too, also when Show Screen asked.
    let mut going_back: Option<mpsc::Receiver<()>> = None;
    let mut epoch = 0;
    let mut reopen = None;
    let mut next = None;
    let mut session: Option<Session> = None;
    let mut error = None;
    let mut seen_focus_seq = FOCUS_SEQ.load(Ordering::Acquire);
    let mut rest_link = rest::RestLink::default();
    let active = run.join("apps.active");
    let folder = Path::new(&s.machine.folder);
    loop {
        let event = if RETURN_TO_DESKTOP.swap(false, Ordering::AcqRel) {
            Some(Event::Command("desktop".into()))
        } else if next.is_some() {
            next.take()
        } else if session.is_some() {
            rx.recv_timeout(Duration::from_secs(1)).ok()
        } else {
            rx.recv().ok()
        };
        if matches!(event, Some(Event::Quit)) || s.stopping.load(Ordering::Acquire) {
            if let Some(mut old) = session.take() {
                rest_link.closed(&s);
                if old.ending.is_none() {
                    old.end();
                }
                going_back = Some(desktop.set(SizeChange::Back));
            }
            // `stop` waits for this, but not for long.
            if let Some(done) = going_back {
                let _ = done.recv();
            }
            break;
        }
        let mut finished = false;
        let mut paused = s.status.lock().unwrap().state == "paused";
        let result = (|| -> std::io::Result<()> {
            match event {
                Some(Event::Command(key)) if key == "desktop" => {
                    reopen = None;
                    next = None;
                    rest_link.screen(&s);
                    if let Some(sess) = &mut session {
                        if sess.ending.is_none() {
                            finished = !sess.end();
                            if !finished {
                                update(
                                    &s,
                                    json!({"notice":"Returning to the Windows desktop…","suspended":true,"activate":true}),
                                );
                            }
                        }
                    } else {
                        update(&s, json!({"desktop":true,"activate":true}));
                    }
                }
                Some(Event::Command(key)) if folder.join("app-windows").is_file() => {
                    let Some(req) = program(&key) else { return Ok(()) };
                    rest_link.opening(&s, paused);
                    paused = s.status.lock().unwrap().state == "paused";
                    if let Some(sess) = &mut session {
                        if sess.ending.is_some() {
                            // A second Open can arrive while Windows restores the desktop.
                            // The controller starts a new session after the old one exits.
                            reopen = Some(key);
                        } else {
                            sess.launch(req, paused)?;
                            update(&s, json!({"activate":true}));
                        }
                    } else {
                        let socket = UnixStream::connect(run.join("apps.sock"))?;
                        socket.set_write_timeout(Some(Duration::from_secs(2)))?;
                        epoch += 1;
                        reader(socket.try_clone()?, epoch, tx.clone());
                        session = Some(Session::new(socket, req));
                        let _ = std::fs::write(&active, b"");
                        s.use_metal.store(true, Ordering::Release);
                        s.apps.store(true, Ordering::Release);
                        update(
                            &s,
                            json!({"begin":true,"activate":true,"folder":s.machine.folder,"notice":Notice::Waiting.text()}),
                        );
                    }
                }
                Some(Event::AskFocus(id, seq)) => {
                    seen_focus_seq = seq;
                    if s.cells.lock().unwrap().cells().iter().find(|c| c.focus).is_some_and(|c| c.id != id) {
                        s.input.lock().unwrap().transfers.input_may_change_target();
                    }
                    if let Some(sess) = &mut session
                        && sess.ending.is_none()
                        && !paused
                        && !sess.connection.notice.suspended()
                        && sess.connection.phase == Phase::Running
                        && sess.model.desktop_now() == Desktop::Normal
                    {
                        for resize in reveal_for_focus(
                            sess.model.screen(),
                            sess.model.cells(),
                            sess.model.scale_percent(),
                            &id,
                        ) {
                            sess.ask(resize)?;
                        }
                        sess.ask_user(Request::Focus { id })?
                    }
                }
                Some(Event::AskBlur(seq)) => {
                    seen_focus_seq = seq;
                    s.input.lock().unwrap().transfers.input_may_change_target();
                    if let Some(sess) = &mut session
                        && sess.ending.is_none()
                        && !paused
                        && !sess.connection.notice.suspended()
                        && sess.connection.phase == Phase::Running
                        && sess.model.desktop_now() == Desktop::Normal
                    {
                        sess.ask_user(Request::Blur)?
                    }
                }
                Some(Event::Wheel(up, left)) => {
                    if let Some(sess) = &mut session
                        && sess.ending.is_none()
                        && !paused
                        && !sess.connection.notice.suspended()
                        && sess.connection.phase == Phase::Running
                        && sess.model.desktop_now() == Desktop::Normal
                    {
                        sess.ask(Request::Wheel { up, left })?;
                        sess.wheels.sent(sess.number, up, left);
                    }
                }
                Some(Event::Ask(req)) => {
                    if matches!(req, Request::Text { .. } | Request::Close { .. } | Request::Minimize { .. })
                    {
                        s.input.lock().unwrap().transfers.input_may_change_target();
                    }
                    if let Some(sess) = &mut session
                        && sess.ending.is_none()
                        && !paused
                        && !sess.connection.notice.suspended()
                        && sess.connection.phase == Phase::Running
                        && sess.model.desktop_now() == Desktop::Normal
                    {
                        sess.ask_user(req)?
                    }
                }
                Some(Event::Line(seq, line, done)) if seq == epoch => {
                    let _ = done.send(());
                    if let Some(sess) = &mut session {
                        if line == "stopped" {
                            finished = true;
                        } else {
                            sess.line(&s, &desktop, &line, seen_focus_seq)?;
                        }
                    }
                }
                Some(Event::Gone(seq)) if seq == epoch && session.is_some() => finished = true,
                Some(Event::Wake) => {
                    if paused && session.is_some() {
                        rest_link.wake_paused(&s, Instant::now());
                    }
                }
                Some(Event::Connected) => {
                    rest_link.on_reconnected();
                    if session.is_none() && !s.apps.load(Ordering::Acquire) {
                        rest_link.screen(&s);
                    }
                }
                _ => {}
            }
            if let Some(sess) = &mut session {
                if finished && sess.ending.is_none() {
                    return Err(std::io::ErrorKind::ConnectionReset.into());
                }
                if let Some(end) = sess.ending {
                    finished |= paused || end.elapsed() >= Duration::from_secs(3);
                    return Ok(());
                }
                let now = Instant::now();
                if let Some(notice) = sess.connection.tick(now, paused)? {
                    if !paused {
                        rest_link.on_resumed();
                    }
                    update(
                        &s,
                        json!({"notice":notice.text(),"suspended":notice.suspended(),"paused":paused}),
                    );
                }
                if sess.connection.phase == Phase::Running {
                    sess.controls.expire_focus(now);
                    if paused {
                        // Windows stands still too, and its answer is still to come.
                        sess.room = sess.room.map(|_| now + ROOM_WAIT);
                    } else {
                        sess.fit_scale(now)?;
                        sess.start_pending(now)?;
                    }
                }
                if sess.connection.ping_due(now) {
                    writeln!(sess.socket, "ping")?;
                }
                rest_link.observe(&s, sess.is_empty(), paused, now);
            }
            Ok(())
        })();
        if let Err(e) = result {
            finished = true;
            if let Some(sess) = &mut session {
                if sess.ending.is_none() {
                    error = Some(sess.connection.failure(e.kind()));
                    // A rejected layout can still have a live overlay. Give it the same
                    // bounded wait for "stopped" as Show Screen.
                    if sess.end() && !paused && e.kind() != std::io::ErrorKind::ConnectionReset {
                        update(&s, json!({"notice":"Returning to the Windows desktop…","suspended":true}));
                        finished = false;
                    }
                }
            } else {
                error = Some(
                    "The Osmose port is unavailable. Enable Osmose and restart this machine to add the port.",
                );
            }
        }
        if finished {
            rest_link.closed(&s);
            if let Some(sess) = session.take() {
                let _ = sess.socket.shutdown(Shutdown::Both);
            }
            let _ = std::fs::remove_file(&active);
            s.apps.store(false, Ordering::Release);
            going_back = Some(desktop.set(SizeChange::Back));
            let applied = post(&s, json!({"desktop":true,"error":error.take()}), Some(Model::new()));
            wait_for_ui(&s, applied);
            next = reopen.take().map(Event::Command);
        }
    }
}

#[cfg(test)]
mod tests;
