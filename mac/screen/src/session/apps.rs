// SPDX-License-Identifier: GPL-2.0-or-later
//! One viewer, one subscription and one input queue. Layout and app controls travel
//! separately from pixels. AppKit gets only complete, bounded snapshots on its main thread.
use super::*;
use cells::{Desktop, GuestMessage, Launch, Model, Request, Size, Surface};
use guesthouse_basics::capped_line::read_capped_line;
use guesthouse_core::app_windows as control;
use guesthouse_window_cells_core as cells;
use serde_json::json;
use std::io::{BufReader, Write};
use std::net::Shutdown;
use std::os::unix::net::{UnixDatagram, UnixStream};
use std::path::Path;
use std::sync::{OnceLock, mpsc};

unsafe extern "C" {
    fn gh_apps_update(ui: GHScreenUIPtr, json: *const c_char);
}

enum Event {
    Command(String),
    Ask(Request),
    Line(u64, String),
    Gone(u64),
    Quit,
}

static EVENTS: OnceLock<mpsc::Sender<Event>> = OnceLock::new();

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
        update(s, json!({"desktop":true,"error":"Could not prepare the private viewer folder."}));
        return;
    }
    let path = run.join(control::CONTROL);
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(run.join("apps.active"));
    let (tx, rx) = mpsc::channel();
    if EVENTS.set(tx.clone()).is_err() {
        return;
    }
    update(s, json!({"folder":s.machine.folder}));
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
        let _ = tx.send(Event::Quit);
        if let Some(l) = &s.machine.launch {
            let _ = std::fs::remove_file(l.run_dir.join(control::CONTROL));
            let _ = std::fs::remove_file(l.run_dir.join("apps.active"));
        }
    }
}

fn program(key: &str) -> Option<Request> {
    let launch = match key {
        "notepad.exe" | "calc.exe" | "explorer.exe" => Launch::Path { path: key.into(), args: String::new() },
        _ => Launch::App(key.strip_prefix("menu:").filter(|id| !id.is_empty())?.to_owned()),
    };
    Some(Request::Launch(launch))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn gh_apps_action(action: *const c_char, id: *const c_char, w: i32, h: i32) {
    let Some(tx) = EVENTS.get() else { return };
    let action = unsafe { CStr::from_ptr(action) }.to_bytes();
    let id = unsafe { CStr::from_ptr(id) }.to_string_lossy().into_owned();
    let _ = tx.send(match action {
        b"command" => Event::Command(id),
        b"focus" => Event::Ask(Request::Focus { id }),
        b"minimize" => Event::Ask(Request::Minimize { id }),
        b"restore" => Event::Ask(Request::Restore { id }),
        b"close" => Event::Ask(Request::Close { id }),
        b"resize" => Event::Ask(Request::Resize { id, w: w.clamp(1, 5120), h: h.clamp(1, 2880) }),
        _ => return,
    });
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

struct Update(Arc<ScreenSession>, String);
unsafe extern "C" fn apply(raw: *mut c_void) {
    let Update(s, body) = *unsafe { Box::from_raw(raw.cast::<Update>()) };
    if !s.stopping.load(Ordering::Acquire) {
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
}
fn update(s: &Arc<ScreenSession>, body: serde_json::Value) {
    let ptr = Box::into_raw(Box::new(Update(s.clone(), body.to_string())));
    unsafe { gh_screen_dispatch_main_async(Some(apply), ptr.cast()) }
}

fn reader(stream: UnixStream, seq: u64, tx: mpsc::Sender<Event>) {
    thread::spawn(move || {
        let mut reader = BufReader::new(stream);
        while let Ok(Some(line)) = read_capped_line(&mut reader, cells::MOST_LINE_BYTES) {
            if tx.send(Event::Line(seq, line)).is_err() {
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
    last_ping: Instant,
    last_reply: Instant,
    ending: Option<Instant>,
    launches: std::collections::HashSet<u64>,
}

impl Session {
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
        self.last_reply = Instant::now();
        if self.ending.is_some() {
            return Ok(());
        }
        if line == "ready" && self.model.session().is_none() {
            return writeln!(self.socket, "begin");
        }
        let msg = cells::parse_guest_line(line, cells::MOST_LINE_BYTES).map_err(std::io::Error::other)?;
        match msg {
            GuestMessage::Hello(hello) => {
                self.model.hello(&hello);
                self.ask(Request::Can { maximize: true })?;
                self.ask(Request::Layout)?;
                for req in std::mem::take(&mut self.pending) {
                    self.ask(req)?;
                }
            }
            GuestMessage::Display(display) => {
                self.model.display(&display);
            }
            GuestMessage::Layout(layout) => {
                let changes = self.model.layout(&layout).changes;
                if changes
                    .iter()
                    .any(|c| matches!(c,cells::Change::Added(w) if !w.popup && w.owner.is_empty()))
                {
                    for request in fit_pair(self.model.screen(), self.model.cells()) {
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
                if let Some((id, pid)) = self.icons.remove(&a.re) {
                    if let Some(icon) = a.icon.filter(|i| i.len() < 128 * 1024) {
                        update(s, json!({"icon":icon,"id":id,"pid":pid}));
                    }
                } else if self.launches.remove(&a.re) && !a.ok {
                    update(s, json!({"error":a.error}));
                }
                return Ok(());
            }
            GuestMessage::Other(_) => return Ok(()),
        }
        *s.cells.lock().unwrap() = self.model.clone();
        update(
            s,
            json!({"cells":self.model.cells(),"screen":self.model.screen(),"scale":self.model.scale_percent().clamp(100,500),
            "blocked":self.model.desktop_now()!=Desktop::Normal}),
        );
        Ok(())
    }
}

// Keep Kosmodrom at the user's resolution and DPI. A display change can
// change Windows' DPI and the requested packing size yet again. Only fit
// an arriving pair or make room when the user explicitly selects a covered
// window. Never constrain a manual resize or resize a dialog, popup or minimized window.
fn fit_pair(screen: Size, cells: &[cells::Cell]) -> Vec<Request> {
    let main: Vec<_> = cells
        .iter()
        .filter(|c| !c.popup && c.owner.is_empty() && c.state != cells::State::Minimized)
        .collect();
    let [a, b] = main.as_slice() else { return vec![] };
    if !main.iter().any(|c| c.state == cells::State::Covered || c.overflow) {
        return vec![];
    }
    let space = screen.w.saturating_sub(16);
    let mut result = vec![];
    for (one, other) in [(a, b), (b, a)] {
        if !one.resizable {
            continue;
        }
        let reserve = if other.resizable { other.frame.w.min(space / 2) } else { other.frame.w };
        let w = space.saturating_sub(reserve);
        if w >= 320 && one.frame.w > w && one.frame.h > 0 {
            result.push(Request::Resize { id: one.id.clone(), w, h: one.frame.h });
        }
    }
    result
}

fn reveal_for_focus(screen: Size, cells: &[cells::Cell], id: &str) -> Vec<Request> {
    if cells.iter().any(|c| c.id == id && !c.popup && c.owner.is_empty() && c.state == cells::State::Covered)
    {
        fit_pair(screen, cells)
    } else {
        vec![]
    }
}

fn controller(s: Arc<ScreenSession>, run: PathBuf, rx: mpsc::Receiver<Event>, tx: mpsc::Sender<Event>) {
    let mut epoch = 0;
    let mut reopen = None;
    let mut session: Option<Session> = None;
    let active = run.join("apps.active");
    let folder = Path::new(&s.machine.folder);
    loop {
        let event =
            if session.is_some() { rx.recv_timeout(Duration::from_secs(1)).ok() } else { rx.recv().ok() };
        if matches!(event, Some(Event::Quit)) || s.stopping.load(Ordering::Acquire) {
            if let Some(mut old) = session.take() {
                let _ = writeln!(old.socket, "end");
            }
            break;
        }
        let mut error = None;
        let mut finished = false;
        let result = (|| -> std::io::Result<()> {
            match event {
                Some(Event::Command(key)) if key == "desktop" => {
                    reopen = None;
                    if let Some(sess) = &mut session {
                        if sess.ending.is_none() {
                            sess.ending = Some(Instant::now());
                            writeln!(sess.socket, "end")?;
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
                            if sess.model.session().is_some() {
                                sess.ask(req)?
                            } else {
                                sess.pending.push(req);
                            }
                        }
                    } else {
                        let socket = UnixStream::connect(run.join("apps.sock"))?;
                        socket.set_write_timeout(Some(Duration::from_secs(2)))?;
                        epoch += 1;
                        reader(socket.try_clone()?, epoch, tx.clone());
                        session = Some(Session {
                            socket,
                            model: Model::new(),
                            pending: vec![req],
                            number: 0,
                            icons: HashMap::new(),
                            last_ping: Instant::now(),
                            last_reply: Instant::now(),
                            ending: None,
                            launches: Default::default(),
                        });
                        let _ = std::fs::write(&active, b"");
                        s.use_metal.store(true, Ordering::Release);
                        s.apps.store(true, Ordering::Release);
                        update(&s, json!({"begin":true,"folder":s.machine.folder}));
                    }
                }
                Some(Event::Ask(req)) => {
                    if let Some(sess) = &mut session
                        && sess.ending.is_none()
                        && sess.model.desktop_now() == Desktop::Normal
                    {
                        if let Request::Focus { id } = &req {
                            for resize in reveal_for_focus(sess.model.screen(), sess.model.cells(), id) {
                                sess.ask(resize)?;
                            }
                        }
                        sess.ask(req)?
                    }
                }
                Some(Event::Line(seq, line)) if seq == epoch => {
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
                if sess.ending.is_some_and(|t| t.elapsed() > Duration::from_secs(3)) {
                    finished = true;
                }
                let wait = if sess.model.session().is_none() { 75 } else { 12 };
                if sess.last_reply.elapsed() > Duration::from_secs(wait) {
                    return Err(std::io::ErrorKind::TimedOut.into());
                }
                if sess.model.session().is_some()
                    && sess.ending.is_none()
                    && sess.last_ping.elapsed() >= Duration::from_secs(2)
                {
                    writeln!(sess.socket, "ping")?;
                    sess.last_ping = Instant::now();
                }
            }
            Ok(())
        })();
        if let Err(e) = result {
            error = Some(format!(
                "Osmose is unavailable ({e}). Check the Osmose helper in Windows and restart the machine."
            ));
        }
        if finished || error.is_some() {
            if let Some(sess) = session.take() {
                let _ = sess.socket.shutdown(Shutdown::Both);
            }
            let _ = std::fs::remove_file(&active);
            *s.cells.lock().unwrap() = Model::new();
            s.apps.store(false, Ordering::Release);
            update(&s, json!({"desktop":true,"error":error}));
            if let Some(key) = reopen.take() {
                let _ = tx.send(Event::Command(key));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
        assert!(fit_pair(size, &[a.clone(), b.clone()]).is_empty());
        b.state = cells::State::Covered;
        let fit = fit_pair(size, &[a.clone(), b.clone()]);
        assert_eq!(fit.len(), 2);
        assert!(fit.iter().all(|r| matches!(r, Request::Resize { w: 952, .. })));
        b.owner = a.id.clone();
        assert!(fit_pair(size, &[a.clone(), b.clone()]).is_empty());
        b.owner.clear();
        b.state = cells::State::Minimized;
        assert!(fit_pair(size, &[a, b]).is_empty());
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
        assert!(reveal_for_focus(screen, &cells, "explorer").is_empty());
        assert_eq!(
            reveal_for_focus(screen, &cells, &cells[0].id),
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
    }
}
