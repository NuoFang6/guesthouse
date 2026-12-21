// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! One viewer, one subscription and one input queue. Layout and app controls travel
//! separately from pixels. AppKit gets only complete, bounded snapshots on its main thread.
use super::*;
use cells::{Desktop, GuestMessage, Launch, Model, Request, Size, Surface};
use guesthouse_core::app_windows as control;
use guesthouse_window_cells_core as cells;
use serde_json::json;
use std::io::{BufReader, Write};
use std::net::Shutdown;
use std::os::unix::net::{UnixDatagram, UnixStream};
use std::path::Path;
use std::sync::{OnceLock, mpsc};

mod connection;
mod layout;
use connection::{Connection, Notice, Phase};

unsafe extern "C" {
    fn gh_apps_update(ui: GHScreenUIPtr, json: *const c_char);
}

enum Event {
    Command(String),
    Ask(Request),
    Line(u64, String, mpsc::Sender<()>),
    Gone(u64),
    Quit,
}

const MAX_LAUNCHES: usize = 16;
const MAX_EVENTS: usize = 64;
static EVENTS: OnceLock<mpsc::SyncSender<Event>> = OnceLock::new();
static RETURN_TO_DESKTOP: AtomicBool = AtomicBool::new(false);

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
    thread::spawn(move || controller(s, run, rx, tx));
}

pub(super) fn stop(s: &ScreenSession) {
    if let Some(tx) = EVENTS.get() {
        // A full queue already wakes the controller, which checks stopping.
        let _ = tx.try_send(Event::Quit);
        if let Some(l) = &s.machine.launch {
            let _ = std::fs::remove_file(l.run_dir.join(control::CONTROL));
            let _ = std::fs::remove_file(l.run_dir.join("apps.active"));
        }
    }
}

pub(super) unsafe extern "C" fn pins(folder: *const c_char) -> *mut c_char {
    let Ok(path) = unsafe { CStr::from_ptr(folder) }.to_str() else { return std::ptr::null_mut() };
    let data = json!(control::pins(Path::new(path))).to_string();
    unsafe { libc::strdup(cstr(&data).as_ptr()) }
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

#[unsafe(no_mangle)]
unsafe extern "C" fn gh_apps_action(action: *const c_char, id: *const c_char, w: i32, h: i32) {
    let Some(tx) = EVENTS.get() else { return };
    let action = unsafe { CStr::from_ptr(action) }.to_bytes();
    let id = unsafe { CStr::from_ptr(id) }.to_string_lossy().into_owned();
    let event = match action {
        b"command" => Event::Command(id),
        b"focus" => Event::Ask(Request::Focus { id }),
        b"minimize" => Event::Ask(Request::Minimize { id }),
        b"restore" => Event::Ask(Request::Restore { id }),
        b"close" => Event::Ask(Request::Close { id }),
        b"resize" => Event::Ask(Request::Resize { id, w: w.clamp(1, 5120), h: h.clamp(1, 2880) }),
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
    let id = unsafe { CStr::from_ptr(id) }.to_string_lossy();
    let model = s.cells.lock().unwrap();
    let Some(cell) = model.get(&id) else { return };
    let screen = model.screen();
    let p = cells::guest_point(cell, Surface { w, h }, x, y, screen);
    drop(model);
    unsafe { cb_mouse_move(ctx, p.x.into(), p.y.into(), screen.w.into(), screen.h.into()) }
}

struct Update(Arc<ScreenSession>, String, Option<Model>, mpsc::Sender<()>);
unsafe extern "C" fn apply(raw: *mut c_void) {
    let Update(s, body, model, done) = *unsafe { Box::from_raw(raw.cast::<Update>()) };
    if !s.stopping.load(Ordering::Acquire) {
        if let Some(model) = model {
            *s.cells.lock().unwrap() = model;
        }
        unsafe { gh_apps_update(s.ui, cstr(&body).as_ptr()) }
        if !s.apps.load(Ordering::Acquire) {
            s.refresh_ui();
        }
        // The layout can follow the last frame of an idle desktop. Replay the
        // still-held slot in order on the same queue, without copying its pixels.
        if s.use_metal.load(Ordering::Acquire) {
            s.metal.0.lock().unwrap().redraw = true;
            s.metal.1.notify_one();
        }
    }
    let _ = done.send(());
}
fn post(s: &Arc<ScreenSession>, body: serde_json::Value, model: Option<Model>) -> mpsc::Receiver<()> {
    let (done, applied) = mpsc::channel();
    let ptr = Box::into_raw(Box::new(Update(s.clone(), body.to_string(), model, done)));
    unsafe { gh_screen_dispatch_main_async(Some(apply), ptr.cast()) }
    applied
}

// Controller thread only. Back pressure reaches the port reader instead of
// accumulating snapshots on the main queue during a live resize.
fn update(s: &Arc<ScreenSession>, body: serde_json::Value) {
    let _ = post(s, body, None).recv();
}

fn reader(stream: UnixStream, seq: u64, tx: mpsc::SyncSender<Event>) {
    thread::spawn(move || {
        let mut reader = BufReader::new(stream);
        while let Ok(line) = control::record(&mut reader, cells::MOST_LINE_BYTES) {
            // Only one record from this reader may occupy the event queue.
            let (done, consumed) = mpsc::channel();
            if tx.send(Event::Line(seq, line, done)).is_err() || consumed.recv().is_err() {
                return;
            }
        }
        let _ = tx.send(Event::Gone(seq));
    });
}

struct Session {
    socket: UnixStream,
    model: Model,
    pending: Vec<Request>,
    number: u64,
    icons: HashMap<u64, (String, u32)>,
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
            pending: vec![req],
            number: 0,
            icons: HashMap::new(),
            connection: Connection::new(Instant::now()),
            opened: layout::Opened::new(Instant::now()),
            ending: None,
            launches: Default::default(),
            catalog: HashMap::new(),
        }
    }

    fn launch(&mut self, req: Request) -> std::io::Result<()> {
        if self.pending.len() + self.launches.len() + self.catalog.len() >= MAX_LAUNCHES {
            return Err(std::io::ErrorKind::WouldBlock.into());
        }
        if self.model.session().is_some() {
            self.start_program(req)
        } else {
            self.pending.push(req);
            Ok(())
        }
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
            self.icons.insert(self.number, (id.clone(), cell.pid));
        }
        writeln!(self.socket, "{}", req.line(self.number))
    }

    fn line(&mut self, s: &Arc<ScreenSession>, line: &str) -> std::io::Result<()> {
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
                self.ask(Request::Layout)?;
                for req in std::mem::take(&mut self.pending) {
                    self.start_program(req)?;
                }
            }
            GuestMessage::Display(display) => {
                self.model.display(&display);
            }
            GuestMessage::Layout(mut layout) => {
                layout::prepare(&mut layout)?;
                self.opened.add(&self.model, &layout, Instant::now())?;
                let changes = self.model.layout(&layout).changes;
                self.icons
                    .retain(|_, (id, pid)| self.model.get(id).is_some_and(|c| !c.popup && c.pid == *pid));
                if changes
                    .iter()
                    .any(|c| matches!(c,cells::Change::Added(w) if !w.popup && w.owner.is_empty()))
                {
                    for request in
                        fit_row(self.model.screen(), self.model.cells(), self.model.scale_percent())
                    {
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
            }
            GuestMessage::Desktop(kind) => {
                self.model.desktop(kind);
            }
            GuestMessage::Answer(a) => {
                if let Some(id) = self.catalog.remove(&a.re) {
                    if let Some(error) = self.launch_from_catalog(&id, a)? {
                        update(s, json!({"error":error}));
                    }
                } else if let Some((id, pid)) = self.icons.remove(&a.re) {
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
                    update(
                        s,
                        json!({"error":"Windows could not open this program. Check that it is still installed."}),
                    );
                }
                return Ok(());
            }
            GuestMessage::Other(_) => return Ok(()),
        }
        let _ = post(
            s,
            json!({"cells":self.model.cells(),"screen":self.model.screen(),"scale":self.model.scale_percent().clamp(100,500),
            "blocked":self.model.desktop_now()!=Desktop::Normal}),
            Some(self.model.clone()),
        ).recv();
        Ok(())
    }
}

// Keep Kosmodrom at the user's resolution and DPI. A display change can
// change Windows' DPI and the requested packing size yet again. Only fit
// on arrival or make room when the user explicitly selects a covered
// window. Never constrain a manual resize or resize a dialog, popup or minimized window.
fn fit_row(screen: Size, cells: &[cells::Cell], scale: u32) -> Vec<Request> {
    let mut main: Vec<_> = cells
        .iter()
        .filter(|c| !c.popup && c.owner.is_empty() && c.state != cells::State::Minimized)
        .collect();
    if main.len() < 2
        || main.len() > layout::MAX_WINDOWS
        || !main.iter().any(|c| c.state == cells::State::Covered || c.overflow)
        || main.iter().any(|c| !(1..=8192).contains(&c.frame.w) || !(1..=screen.h).contains(&c.frame.h))
    {
        return vec![];
    }
    // Reserve fixed widths first. Small windows keep their width and leave
    // the rest for larger ones. The allowance includes the helper's cell gap.
    let count = main.len() as i32;
    let mut free = screen.w - 8 * count;
    let minimum = if count == 2 { 320 } else { 320 * scale.clamp(100, 500) as i32 / 100 };
    main.sort_by_key(|c| (c.resizable, c.frame.w));
    for (i, c) in main.iter().enumerate() {
        let w = free / (count - i as i32);
        if c.resizable && c.frame.w > w {
            if w < minimum {
                return vec![];
            }
            return main[i..]
                .iter()
                .map(|one| Request::Resize { id: one.id.clone(), w, h: one.frame.h })
                .collect();
        }
        free -= c.frame.w;
    }
    vec![]
}

fn reveal_for_focus(screen: Size, cells: &[cells::Cell], scale: u32, id: &str) -> Vec<Request> {
    if cells.iter().any(|c| c.id == id && !c.popup && c.owner.is_empty() && c.state == cells::State::Covered)
    {
        fit_row(screen, cells, scale)
    } else {
        vec![]
    }
}

fn controller(s: Arc<ScreenSession>, run: PathBuf, rx: mpsc::Receiver<Event>, tx: mpsc::SyncSender<Event>) {
    let mut epoch = 0;
    let mut reopen = None;
    let mut next = None;
    let mut session: Option<Session> = None;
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
                let _ = writeln!(old.socket, "end");
            }
            break;
        }
        let mut error = None;
        let mut finished = false;
        let paused = s.status.lock().unwrap().state == "paused";
        let result = (|| -> std::io::Result<()> {
            match event {
                Some(Event::Command(key)) if key == "desktop" => {
                    reopen = None;
                    next = None;
                    if let Some(sess) = &mut session {
                        if sess.ending.is_none() {
                            sess.ending = Some(Instant::now());
                            if sess.connection.phase == Phase::Waiting {
                                finished = true;
                            } else {
                                update(
                                    &s,
                                    json!({"notice":"Returning to the Windows desktop…","suspended":true}),
                                );
                                writeln!(sess.socket, "end")?;
                            }
                        }
                    } else {
                        update(&s, json!({"desktop":true}));
                    }
                }
                Some(Event::Command(key)) if folder.join("app-windows").is_file() => {
                    let Some(req) = program(&key) else { return Ok(()) };
                    if let Some(sess) = &mut session {
                        if sess.ending.is_some() {
                            // A second Open can arrive while Windows restores the desktop.
                            // The controller starts a new session after the old one exits.
                            reopen = Some(key);
                        } else {
                            sess.launch(req)?;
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
                            json!({"begin":true,"folder":s.machine.folder,"notice":Notice::Waiting.text()}),
                        );
                    }
                }
                Some(Event::Ask(req)) => {
                    if let Some(sess) = &mut session
                        && sess.ending.is_none()
                        && !paused
                        && !sess.connection.notice.suspended()
                        && sess.connection.phase == Phase::Running
                        && sess.model.desktop_now() == Desktop::Normal
                    {
                        if let Request::Focus { id } = &req {
                            for resize in reveal_for_focus(
                                sess.model.screen(),
                                sess.model.cells(),
                                sess.model.scale_percent(),
                                id,
                            ) {
                                sess.ask(resize)?;
                            }
                        }
                        sess.ask(req)?
                    }
                }
                Some(Event::Line(seq, line, done)) if seq == epoch => {
                    let _ = done.send(());
                    if let Some(sess) = &mut session {
                        if line == "stopped" {
                            finished = true;
                        } else {
                            sess.line(&s, &line)?;
                        }
                    }
                }
                Some(Event::Gone(seq)) if seq == epoch && session.is_some() => finished = true,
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
                    update(&s, json!({"notice":notice.text(),"suspended":notice.suspended()}));
                }
                if sess.connection.ping_due(now) {
                    writeln!(sess.socket, "ping")?;
                }
            }
            Ok(())
        })();
        if let Err(e) = result {
            finished = true;
            error = match &session {
                Some(sess) if sess.ending.is_some() => None,
                Some(sess) => Some(sess.connection.failure(e.kind())),
                None => Some(
                    "The Osmose port is unavailable. Enable Osmose and restart this machine to add the port.",
                ),
            };
        }
        if finished {
            if let Some(sess) = session.take() {
                if sess.ending.is_none() && sess.connection.phase != Phase::Waiting {
                    let _ = writeln!(&sess.socket, "end");
                }
                let _ = sess.socket.shutdown(Shutdown::Both);
            }
            let _ = std::fs::remove_file(&active);
            s.apps.store(false, Ordering::Release);
            let _ = post(&s, json!({"desktop":true,"error":error}), Some(Model::new())).recv();
            next = reopen.take().map(Event::Command);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn app_windows_launch_budget_includes_queued_and_unanswered_requests() {
        let (socket, _peer) = UnixStream::pair().unwrap();
        let req = program("calc.exe").unwrap();
        let mut session = Session::new(socket, req.clone());
        for _ in 1..MAX_LAUNCHES {
            session.launch(req.clone()).unwrap();
        }
        assert!(session.launch(req.clone()).is_err());
        for request in std::mem::take(&mut session.pending) {
            session.ask(request).unwrap();
        }
        assert!(session.launch(req.clone()).is_err());
        session.launches.remove(&1);
        session.launch(req).unwrap();
    }

    #[test]
    fn app_windows_reader_delivers_complete_records_in_order_under_back_pressure() {
        let (socket, mut peer) = UnixStream::pair().unwrap();
        let (tx, rx) = mpsc::sync_channel(1);
        reader(socket, 7, tx);
        peer.write_all(b"one\ntwo\npartial").unwrap();
        drop(peer);
        for expected in ["one", "two"] {
            let Event::Line(7, line, done) = rx.recv_timeout(Duration::from_secs(2)).unwrap() else {
                panic!()
            };
            assert_eq!(line, expected);
            assert!(rx.try_recv().is_err());
            done.send(()).unwrap();
        }
        assert!(matches!(rx.recv_timeout(Duration::from_secs(2)), Ok(Event::Gone(7))));
    }

    #[test]
    fn app_windows_saved_menu_launch_needs_a_current_catalog_id_and_ignores_target() {
        let (socket, peer) = UnixStream::pair().unwrap();
        let mut reader = BufReader::new(peer);
        let mut session = Session::new(socket, program("menu:Tools/Editor").unwrap());
        session.start_program(session.pending[0].clone()).unwrap();
        let line = control::record(&mut reader, 1024).unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&line).unwrap(),
            json!({"t":"apps","n":1,"icons":false})
        );
        let id = session.catalog.remove(&1).unwrap();
        let answer =
            |apps| cells::Answer { re: 1, ok: true, error: String::new(), apps: Some(apps), icon: None };
        assert!(session.launch_from_catalog(&id, answer(vec![])).unwrap().unwrap().contains("no longer"));
        assert!(session.launches.is_empty());
        let app = cells::App {
            id: id.clone(),
            name: "Editor".into(),
            target: "ignored.exe".into(),
            icon: String::new(),
            minor: false,
        };
        assert!(session.launch_from_catalog(&id, answer(vec![app])).unwrap().is_none());
        let line = control::record(&mut reader, 1024).unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&line).unwrap(),
            json!({"t":"launch","n":2,"app":"Tools/Editor"})
        );
    }

    fn notepad() -> cells::Cell {
        let line = include_str!("../../../../linux/app-core/tests/app_windows_lines/helper-lines.jsonl")
            .lines()
            .nth(2)
            .unwrap();
        let GuestMessage::Layout(layout) = cells::parse_guest_line(line, cells::MOST_LINE_BYTES).unwrap()
        else {
            panic!()
        };
        layout.cells[0].clone()
    }

    #[test]
    fn app_windows_input_uses_the_real_frame_and_windows_key_codes() {
        use guesthouse_core::input::{Fit, Input};
        let mut editor = notepad();
        editor.cell = cells::Rect { x: 0, y: 0, w: 825, h: 591 };
        editor.frame = cells::Rect { x: 480, y: 30, ..editor.cell };
        let screen = Size { w: 1920, h: 1080 };
        let p = cells::guest_point(&editor, Surface { w: 550., h: 394. }, 150., 254., screen);
        assert_eq!((p.x, p.y), (705, 411));
        let mut input = Input::default();
        let fit = Fit { view_width: 1920., view_height: 1080., picture_width: 1920., picture_height: 1080. };
        let events = input.pointer(fit, p.x.into(), p.y.into());
        assert_eq!(events.len(), 2);
        for (code, qcode) in [(4, "h"), (14, "e"), (37, "l"), (37, "l"), (31, "o")] {
            for down in [true, false] {
                let key = input.key(code, down);
                assert_eq!(key[0]["data"]["key"]["data"], qcode);
                assert_eq!(key[0]["data"]["down"], down);
            }
        }
        assert!(input.release_all().is_empty());
    }

    #[test]
    fn app_windows_fit_only_an_obscured_pair_of_independent_windows() {
        let mut a = notepad();
        a.frame.w = 1250;
        a.resizable = true;
        let mut b = a.clone();
        b.id = "2".into();
        let size = Size { w: 1920, h: 1080 };
        assert!(fit_row(size, &[a.clone(), b.clone()], 150).is_empty());
        b.state = cells::State::Covered;
        let fit = fit_row(size, &[a.clone(), b.clone()], 150);
        assert_eq!(fit.len(), 2);
        assert!(fit.iter().all(|r| matches!(r, Request::Resize { w: 952, .. })));
        b.owner = a.id.clone();
        assert!(fit_row(size, &[a.clone(), b.clone()], 150).is_empty());
        b.owner.clear();
        b.state = cells::State::Minimized;
        assert!(fit_row(size, &[a, b], 150).is_empty());
    }

    #[test]
    fn app_windows_share_one_row_without_growing_small_or_resizing_fixed_windows() {
        let screen = Size { w: 2560, h: 1440 };
        let mut row: Vec<_> = (1..=4).map(|id| cells::Cell { id: id.to_string(), ..notepad() }).collect();
        row[0].frame.w = 360;
        row[1].frame.w = 700;
        row[1].resizable = false;
        row[2].state = cells::State::Covered;
        row[3].frame.h = 701;
        let fit = reveal_for_focus(screen, &row, 150, "3");
        assert_eq!(
            fit,
            [
                Request::Resize { id: "3".into(), w: 734, h: 593 },
                Request::Resize { id: "4".into(), w: 734, h: 701 },
            ]
        );
        assert!(fit_row(screen, &row, 250).is_empty());
        row[2].state = cells::State::Shown;
        assert!(fit_row(screen, &row, 150).is_empty());
        row[2].overflow = true;
        row[1].frame.w = 2200;
        assert!(fit_row(screen, &row, 150).is_empty());
    }

    #[test]
    fn app_windows_fit_three_large_windows_only_once_and_leave_dialogs_alone() {
        let screen = Size { w: 1920, h: 1080 };
        let mut row: Vec<_> = (1..=5).map(|id| cells::Cell { id: id.to_string(), ..notepad() }).collect();
        row[0].overflow = true;
        row[3].owner = "2".into();
        row[4].state = cells::State::Minimized;
        let requests = fit_row(screen, &row, 150);
        assert_eq!(requests.len(), 3);
        for (c, req) in row.iter_mut().zip(requests) {
            assert_eq!(req, Request::Resize { id: c.id.clone(), w: 632, h: 593 });
            c.frame.w = 632;
        }
        assert!(fit_row(screen, &row, 150).is_empty());
    }
    #[test]
    fn app_windows_selecting_a_covered_modal_editor_only_shrinks_the_explorer() {
        let screen = Size { w: 1920, h: 1080 };
        let mut editor = notepad();
        editor.frame.w = 1426;
        editor.resizable = false;
        editor.state = cells::State::Covered;
        let mut explorer = notepad();
        explorer.id = "explorer".into();
        explorer.frame.w = 825;
        explorer.frame.h = 591;
        explorer.overflow = true;
        explorer.resizable = true;
        let cells = [editor, explorer];
        assert!(reveal_for_focus(screen, &cells, 150, "explorer").is_empty());
        assert_eq!(
            reveal_for_focus(screen, &cells, 150, &cells[0].id),
            [Request::Resize { id: "explorer".into(), w: 478, h: 591 }]
        );
    }

    #[test]
    fn app_windows_launch_only_known_programs_or_start_menu_ids() {
        assert_eq!(
            program("notepad.exe"),
            Some(Request::Launch(Launch::Path { path: "notepad.exe".into(), args: String::new() }))
        );
        assert_eq!(
            program("menu:Utilities/Editor"),
            Some(Request::Launch(Launch::App("Utilities/Editor".into())))
        );
        assert_eq!(program("desktop"), None);
        assert_eq!(program("arbitrary.exe"), None);
        assert_eq!(program("menu:"), None);
        assert_eq!(program("menu:/Utilities"), None);
        assert_eq!(program("menu:Tools/Editor\0Other"), None);
    }
}
