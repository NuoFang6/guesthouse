// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! `<run_dir>/input.sock`: the keyboard and pointer of the VM's window, in the words QEMU's own monitor
//! takes them in, so that a window needn't know what runs its VM (`Guest` in `linux/app-core/src/input.rs`).
//!
//! What is said is in `qmp_words`. One client is served at a time and the next waits, as with QEMU, so two
//! windows never type at once. Keys and buttons a client leaves held are let go when it goes.

use std::io::{self, ErrorKind};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread::{self, JoinHandle};

use super::held::InputTarget;
use super::qmp_words::Talk;
use super::{bind_socket_0600, configure_client_socket, remove_owned_socket};
use crate::os::{EventPoller, PollEvent, WakePipe, verify_peer_euid};
use crate::traits::VmControlTarget;

struct Shared {
    stop: AtomicBool,
    resets: AtomicU32,
    wake: WakePipe,
}

/// The socket, before the VMM confines itself, when it can still be made.
pub struct BoundInputSocket {
    path: PathBuf,
    inode: u64,
    listener: Option<UnixListener>,
    poller: Option<EventPoller>,
    shared: Arc<Shared>,
}

/// The socket at work. It stops and its name goes when this does.
pub struct InputSocket {
    path: PathBuf,
    inode: u64,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl BoundInputSocket {
    pub fn bind(path: &Path) -> io::Result<Self> {
        let (listener, inode) = bind_socket_0600(path)?;
        let ready = || -> io::Result<(EventPoller, WakePipe)> {
            listener.set_nonblocking(true)?;
            let (poller, wake) = (EventPoller::new()?, WakePipe::new()?);
            poller.register(wake.read_raw(), wake.read_raw() as u64, true, false)?;
            Ok((poller, wake))
        };
        let (poller, wake) = ready().inspect_err(|_| remove_owned_socket(path, inode))?;
        let shared = Arc::new(Shared { stop: AtomicBool::new(false), resets: AtomicU32::new(0), wake });
        Ok(Self { path: path.to_path_buf(), inode, listener: Some(listener), poller: Some(poller), shared })
    }

    pub fn start(mut self, target: Arc<dyn VmControlTarget>) -> io::Result<InputSocket> {
        let listener = self.listener.take().expect("the socket is started once");
        let poller = self.poller.take().expect("the socket is started once");
        let shared = Arc::clone(&self.shared);
        let mut socket = InputSocket {
            path: std::mem::take(&mut self.path),
            inode: self.inode,
            shared: Arc::clone(&self.shared),
            thread: None,
        };
        socket.thread = Some(
            thread::Builder::new()
                .name("vmm-input".into())
                .spawn(move || serve(&listener, &poller, &shared, target.as_ref()))?,
        );
        Ok(socket)
    }
}

impl Drop for BoundInputSocket {
    fn drop(&mut self) {
        if self.listener.take().is_some() {
            remove_owned_socket(&self.path, self.inode);
        }
    }
}

impl InputSocket {
    /// The guest restarted. Whoever is on the socket hears of it.
    pub fn guest_reset(&self) {
        self.shared.resets.fetch_add(1, Ordering::Release);
        self.shared.wake.force_wake();
    }
}

impl Drop for InputSocket {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        self.shared.wake.force_wake();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        remove_owned_socket(&self.path, self.inode);
    }
}

fn serve(listener: &UnixListener, poller: &EventPoller, shared: &Shared, target: &dyn VmControlTarget) {
    let target = &InputTarget::new(target);
    let door = listener.as_raw_fd();
    let mut events = [PollEvent::default(); 4];
    let mut client: Option<Client> = None;
    let mut told = 0;
    if poller.register(door, door as u64, true, false).is_err() {
        return;
    }
    while !shared.stop.load(Ordering::Acquire) {
        target.settle();
        let count = match poller.wait(&mut events, target.next_try()) {
            Ok(count) => count,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        let came = |fd: i32| events[..count].iter().any(|event| event.token == fd as u64);
        if came(shared.wake.read_raw()) {
            shared.wake.drain();
        }
        let resets = shared.resets.load(Ordering::Acquire);
        if let Some(served) = &mut client {
            for _ in told..resets {
                served.talk.tell_reset();
            }
            let fd = served.stream.as_raw_fd();
            let goes_on = !came(fd) || served.talk.read(&mut served.stream, target, &shared.stop).is_ok();
            let sent = goes_on && served.flush(poller).is_ok();
            if !sent {
                let _ = poller.deregister(fd);
                if let Some(gone) = client.take() {
                    // The window closed, or crashed, with these held.
                    target.let_go(gone.talk.held);
                }
                // The next in the queue, if there is one, is there at once.
                if poller.register(door, door as u64, true, false).is_err() {
                    break;
                }
            }
        } else if came(door)
            && let Ok(new) = Client::accept(listener, poller)
        {
            let _ = poller.deregister(door);
            client = Some(new);
        }
        told = resets;
    }
    if let Some(last) = client {
        target.let_go(last.talk.held);
    }
}

struct Client {
    stream: UnixStream,
    talk: Talk,
    waits_to_send: bool,
}

impl Client {
    fn accept(listener: &UnixListener, poller: &EventPoller) -> io::Result<Self> {
        let (stream, _) = listener.accept()?;
        let fd = stream.as_raw_fd();
        verify_peer_euid(fd)?;
        configure_client_socket(&stream)?;
        poller.register(fd, fd as u64, true, false)?;
        let mut client = Self { stream, talk: Talk::new(), waits_to_send: false };
        client.flush(poller)?;
        Ok(client)
    }

    /// An error is a client to let go of.
    fn flush(&mut self, poller: &EventPoller) -> io::Result<()> {
        self.talk.flush(&mut self.stream)?;
        let waits = self.talk.waits_to_send();
        if waits != self.waits_to_send {
            let fd = self.stream.as_raw_fd();
            poller.modify(fd, fd as u64, true, waits)?;
            self.waits_to_send = waits;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::held::InputOrder;
    use crate::control::qmp_words::{MOST_COMMANDS, RELEASE_TRIES, RELEASE_WAIT, WINDOW};
    use crate::control::{ControlServer, MAX_INPUT_EVENTS_PER_RPC};
    use crate::traits::{AccelStats, BlockStats, VmStatus, VmmInputEvent};
    use serde_json::{Value, json};
    use std::io::{BufReader, Read, Write};
    use std::os::unix::fs::MetadataExt;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    const SOON: Duration = Duration::from_secs(5);

    #[derive(Default)]
    struct Guest {
        got: Mutex<Vec<VmmInputEvent>>,
        chosen: Mutex<Vec<bool>>,
        paused: AtomicBool,
        /// How many sends are refused, as by a full queue.
        refuses: AtomicU32,
        no_mouse: bool,
        /// More events at once are refused, as by a queue that is nearly full.
        most: Mutex<Option<usize>>,
        /// Refuses each batch with a button in it, as with nothing to point with.
        no_pointer: bool,
        order: Arc<InputOrder>,
    }

    impl Guest {
        fn take(&self) -> Vec<VmmInputEvent> {
            std::mem::take(&mut self.got.lock().unwrap())
        }

        fn wait_for(&self, wanted: &[VmmInputEvent]) {
            let end = Instant::now() + SOON;
            while *self.got.lock().unwrap() != wanted {
                assert!(Instant::now() < end, "{:?} is not {wanted:?}", self.got.lock().unwrap());
                thread::sleep(Duration::from_millis(1));
            }
            self.take();
        }
    }

    impl VmControlTarget for Guest {
        fn status(&self) -> VmStatus {
            let paused = self.paused.load(Ordering::SeqCst);
            VmStatus { running: !paused, paused, online_vcpus: 1, total_vcpus: 1, exit_reason: None }
        }
        fn stop(&self) -> Result<(), String> {
            Ok(())
        }
        fn cont(&self) -> Result<(), String> {
            Ok(())
        }
        fn powerdown(&self) -> Result<(), String> {
            Ok(())
        }
        fn reset(&self) -> Result<(), String> {
            Ok(())
        }
        fn quit(&self) {}
        fn send_key(&self, _qcode: &str) -> Result<(), String> {
            Ok(())
        }
        fn send_input(&self, events: &[VmmInputEvent]) -> Result<(), String> {
            let refused = |left: u32| left.checked_sub(1);
            if self.refuses.try_update(Ordering::SeqCst, Ordering::SeqCst, refused).is_ok() {
                return Err("full".into());
            }
            if self.most.lock().unwrap().is_some_and(|most| events.len() > most) {
                return Err("nearly full".into());
            }
            if self.no_pointer && events.iter().any(|event| matches!(event, VmmInputEvent::Button { .. })) {
                return Err("no pointer".into());
            }
            self.got.lock().unwrap().extend(events);
            Ok(())
        }
        fn input_order(&self) -> Option<Arc<InputOrder>> {
            Some(Arc::clone(&self.order))
        }
        fn has_relative_mouse(&self) -> bool {
            !self.no_mouse
        }
        fn select_pointer(&self, relative: bool) -> Result<(), String> {
            self.chosen.lock().unwrap().push(relative);
            Ok(())
        }
        fn block_stats(&self) -> BlockStats {
            BlockStats::default()
        }
        fn audio_mixer(&self, _desired: Option<(u8, bool)>) -> Result<(u8, bool), String> {
            Err(String::new())
        }
        fn accel_stats(&self) -> AccelStats {
            AccelStats::default()
        }
    }

    struct Window(BufReader<UnixStream>);

    fn line_of(reader: &mut BufReader<UnixStream>) -> io::Result<Vec<u8>> {
        let mut line = Vec::new();
        for byte in reader.bytes() {
            match byte? {
                b'\n' => return Ok(line),
                byte => line.push(byte),
            }
        }
        Err(ErrorKind::UnexpectedEof.into())
    }

    impl Window {
        fn open(path: &Path) -> Self {
            let stream = UnixStream::connect(path).unwrap();
            stream.set_read_timeout(Some(SOON)).unwrap();
            Self(BufReader::new(stream))
        }

        /// One that has said what a window says first.
        fn ready(path: &Path) -> Self {
            let mut window = Self::open(path);
            assert!(window.hear()["QMP"]["version"].is_object());
            assert_eq!(window.ask(json!({"execute": "qmp_capabilities"})), json!({"return": {}}));
            window
        }

        fn hear(&mut self) -> Value {
            serde_json::from_slice(&line_of(&mut self.0).unwrap()).unwrap()
        }

        fn say(&mut self, line: &str) {
            self.0.get_mut().write_all(format!("{line}\n").as_bytes()).unwrap();
        }

        fn ask(&mut self, request: Value) -> Value {
            self.say(&request.to_string());
            self.hear()
        }

        fn events(&mut self, events: Value) -> Value {
            self.ask(json!({"execute": "input-send-event", "arguments": {"events": events}}))
        }
    }

    fn serving(guest: Guest) -> (tempfile::TempDir, PathBuf, Arc<Guest>, InputSocket) {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("input.sock");
        let guest = Arc::new(guest);
        let socket = BoundInputSocket::bind(&path).unwrap().start(guest.clone()).unwrap();
        (folder, path, guest, socket)
    }

    fn key(number: u64, down: bool) -> Value {
        json!({"type": "key", "data": {"key": {"type": "number", "data": number}, "down": down}})
    }

    fn button(name: &str, down: bool) -> Value {
        json!({"type": "btn", "data": {"button": name, "down": down}})
    }

    #[test]
    fn a_window_s_words_become_the_guest_s_keys_and_pointer() {
        use VmmInputEvent::{Abs, Button, Key, Rel, Wheel};
        let (_folder, path, guest, socket) = serving(Guest::default());
        assert_eq!(std::fs::symlink_metadata(&path).unwrap().mode() & 0o777, 0o600);
        let mut window = Window::ready(&path);

        let mice = window.ask(json!({"execute": "query-mice", "id": "mice"}));
        assert_eq!(mice["id"], "mice");
        let named: Vec<_> = mice["return"].as_array().unwrap().iter().map(|mouse| &mouse["name"]).collect();
        assert_eq!(named, ["QEMU HID Tablet", "QEMU HID Mouse"]);
        for (index, relative) in [(2, true), (1, false)] {
            let set = json!({"command-line": format!("mouse_set {index}")});
            let done = window.ask(json!({"execute": "human-monitor-command", "arguments": set}));
            assert_eq!(done, json!({"return": ""}));
            assert_eq!(guest.chosen.lock().unwrap().pop(), Some(relative));
        }

        let sent = json!([
            key(30, true), key(30, false), key(0xc8, true), key(0xc8, false), key(86, true), key(86, false),
            {"type": "abs", "data": {"axis": "x", "value": 40_000}},
            {"type": "abs", "data": {"axis": "y", "value": 7}},
            button("right", true), button("right", false), button("side", true), button("side", false),
            button("wheel-up", true), button("wheel-up", false), button("wheel-down", true),
            {"type": "rel", "data": {"axis": "y", "value": -3}},
            {"type": "key", "data": {"key": {"type": "qcode", "data": "spc"}, "down": true}},
            {"type": "key", "data": {"key": {"type": "qcode", "data": "spc"}, "down": false}},
        ]);
        assert_eq!(window.events(sent), json!({"return": {}}));
        let both = |code| [Key { code, down: true }, Key { code, down: false }];
        let mut wanted = [both(30), both(103), both(86)].concat();
        wanted.extend([Abs { axis: 0, value: 32_767 }, Abs { axis: 1, value: 7 }]);
        wanted.extend([Button { code: 2, down: true }, Button { code: 2, down: false }]);
        wanted.extend([Button { code: 5, down: true }, Button { code: 5, down: false }]);
        wanted.extend([
            Wheel { axis: 0, value: 1 },
            Wheel { axis: 0, value: -1 },
            Rel { axis: 1, value: -3 },
        ]);
        wanted.extend(both(57));
        assert_eq!(guest.take(), wanted);

        socket.guest_reset();
        assert_eq!(window.hear()["event"], "RESET");
        drop(socket);
        assert!(!path.exists());
    }

    #[test]
    fn a_vm_with_no_relative_mouse_says_so() {
        let (_folder, path, _guest, _socket) = serving(Guest { no_mouse: true, ..Guest::default() });
        let mice = Window::ready(&path).ask(json!({"execute": "query-mice"}));
        assert_eq!(mice["return"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn what_a_window_leaves_held_is_let_go_and_the_next_one_is_served_only_then() {
        use VmmInputEvent::{Button, Key};
        let (_folder, path, guest, _socket) = serving(Guest::default());
        let mut window = Window::ready(&path);
        window.events(json!([key(42, true), key(30, true), key(30, false), button("left", true)]));
        // Pressed, let go and pressed again at once: held.
        window.events(json!([key(31, true), key(31, false), key(31, true)]));
        guest.take();

        let mut next = Window::open(&path);
        next.0.get_ref().set_read_timeout(Some(Duration::from_millis(100))).unwrap();
        assert!(line_of(&mut next.0).is_err(), "one at a time");
        next.0.get_ref().set_read_timeout(Some(SOON)).unwrap();
        // A guest whose queue is full just then still gets them.
        guest.refuses.store(3, Ordering::SeqCst);
        drop(window);
        assert!(next.hear()["QMP"].is_object());
        guest.wait_for(&[
            Key { code: 31, down: false },
            Key { code: 42, down: false },
            Button { code: 0, down: false },
            VmmInputEvent::Sync,
        ]);
    }

    #[test]
    fn a_key_let_go_at_a_guest_that_is_full_for_long_does_not_stay_down() {
        use VmmInputEvent::{Key, Sync};
        let (_folder, path, guest, _socket) = serving(Guest::default());
        let mut window = Window::ready(&path);
        window.events(json!([key(29, true), key(30, true), key(31, true)]));
        guest.take();
        // Longer than the window's own command waits, which it doesn't send again.
        guest.refuses.store(u32::MAX, Ordering::SeqCst);
        assert!(window.events(json!([key(30, false)]))["error"].is_object());
        guest.refuses.store(0, Ordering::SeqCst);
        guest.wait_for(&[Key { code: 30, down: false }, Sync]);

        // The same when the window closes, and the next one is served meanwhile.
        guest.refuses.store(u32::MAX, Ordering::SeqCst);
        drop(window);
        let mut next = Window::ready(&path);
        assert!(next.ask(json!({"execute": "query-mice"}))["return"].is_array());
        thread::sleep(2 * RELEASE_TRIES * RELEASE_WAIT);
        guest.refuses.store(0, Ordering::SeqCst);
        guest.wait_for(&[Key { code: 29, down: false }, Key { code: 31, down: false }, Sync]);
    }

    /// A window and a client of the control socket type at the same guest.
    #[test]
    fn a_key_let_go_late_is_let_go_before_anybody_else_presses_it() {
        use VmmInputEvent::{Key, Sync};
        let (folder, path, guest, _socket) = serving(Guest::default());
        let control = folder.path().join("vmm.sock");
        let _server = ControlServer::start(control.clone(), guest.clone()).unwrap();
        let mut other = BufReader::new(UnixStream::connect(&control).unwrap());
        other.get_ref().set_read_timeout(Some(SOON)).unwrap();
        let mut press = |code: u16| {
            let events = json!([{"kind": "key", "code": code, "down": true}]);
            let line = json!({"op": "send_input", "events": events}).to_string() + "\n";
            other.get_mut().write_all(line.as_bytes()).unwrap();
            let answer: Value = serde_json::from_slice(&line_of(&mut other).unwrap()).unwrap();
            answer["ok"] == true
        };
        assert!(press(48));
        let mut window = Window::ready(&path);
        window.events(json!([key(29, true), key(30, true)]));
        guest.take();

        // Room for one key, and not for all that the window leaves.
        *guest.most.lock().unwrap() = Some(1);
        drop(window);
        drop(Window::ready(&path));
        assert!(!press(30), "it is still down in the guest");
        assert!(!press(31), "nothing overtakes what is owed");
        assert!(guest.take().is_empty());
        *guest.most.lock().unwrap() = None;
        assert!(press(30));
        // Longer than any late one waits for its next try.
        thread::sleep(3 * WINDOW);
        let wanted = [Key { code: 29, down: false }, Key { code: 30, down: false }, Sync];
        assert_eq!(guest.take(), [&wanted[..], &[Key { code: 30, down: true }]].concat());
    }

    #[test]
    fn a_button_the_guest_cannot_have_does_not_stop_the_keys() {
        use VmmInputEvent::Key;
        let (_folder, path, guest, _socket) = serving(Guest { no_pointer: true, ..Guest::default() });
        let mut window = Window::ready(&path);
        assert!(window.events(json!([button("left", true)]))["error"].is_object());
        assert!(window.events(json!([button("left", false)]))["error"].is_object());
        assert_eq!(window.events(json!([key(30, true)])), json!({"return": {}}));
        assert_eq!(guest.take(), [Key { code: 30, down: true }]);
    }

    #[test]
    fn keys_that_cannot_be_let_go_hold_up_the_others_only_for_a_while() {
        use VmmInputEvent::{Key, Sync};
        let (_folder, path, guest, _socket) = serving(Guest::default());
        let mut window = Window::ready(&path);
        window.events(json!([key(29, true), key(30, true)]));
        guest.take();
        *guest.most.lock().unwrap() = Some(1);
        drop(window);
        let mut next = Window::ready(&path);
        let end = Instant::now() + SOON;
        while next.events(json!([key(30, true)]))["error"].is_object() {
            assert!(Instant::now() < end, "it never can type again");
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(guest.take(), [Key { code: 30, down: true }]);
        // It holds this one now, and only the other is still to be let go.
        *guest.most.lock().unwrap() = None;
        guest.wait_for(&[Key { code: 29, down: false }, Sync]);
    }

    #[test]
    fn a_paused_guest_gets_only_what_lets_go() {
        use VmmInputEvent::Key;
        let (_folder, path, guest, _socket) = serving(Guest::default());
        let mut window = Window::ready(&path);
        window.events(json!([key(29, true)]));
        guest.paused.store(true, Ordering::SeqCst);
        window.events(json!([key(30, true), button("wheel-up", true)]));
        window.events(json!([key(30, false), key(29, false)]));
        let wanted = [(29, true), (30, false), (29, false)].map(|(code, down)| Key { code, down });
        assert_eq!(guest.take(), wanted);
    }

    #[test]
    fn what_is_no_input_is_refused_whole_and_the_window_goes_on() {
        let (_folder, path, guest, _socket) = serving(Guest::default());
        let mut early = Window::open(&path);
        early.hear();
        assert_eq!(early.ask(json!({"execute": "query-mice"}))["error"]["class"], "CommandNotFound");
        drop(early);

        let mut window = Window::ready(&path);
        let many = Value::Array(vec![key(30, true); MAX_INPUT_EVENTS_PER_RPC + 1]);
        for bad in [
            many,
            json!([key(30, true), key(0, true)]),
            json!([key(30, true), {"type": "key", "data": {"key": {"type": "number", "data": 5000}, "down": true}}]),
            json!([key(30, true), button("sixth", true)]),
            json!([key(30, true), {"type": "abs", "data": {"axis": "z", "value": 1}}]),
            json!([key(30, true), {"type": "rel", "data": {"axis": "x"}}]),
            json!([key(30, true), {"type": "mtt"}]),
            json!("events"),
        ] {
            let refused = window.events(bad.clone());
            assert!(refused["error"]["desc"].is_string(), "{bad}: {refused}");
        }
        for (command, given) in
            [("quit", json!({})), ("human-monitor-command", json!({"command-line": "quit"}))]
        {
            assert!(window.ask(json!({"execute": command, "arguments": given}))["error"].is_object());
        }
        window.say("{nonsense");
        assert!(window.hear()["error"].is_object());
        assert!(guest.take().is_empty());
        assert_eq!(window.events(json!([key(30, true)])), json!({"return": {}}));

        // A line without end is no line.
        let mut stream = window.0.into_inner();
        let mut sent = Ok(());
        for _ in 0..64 {
            sent = sent.and_then(|()| stream.write_all(&[b'x'; 4096]));
        }
        let mut rest = Vec::new();
        assert!(
            sent.is_err() || stream.read_to_end(&mut rest).is_ok_and(|read| read == 0) || rest.is_empty()
        );
        let mut next = Window::ready(&path);
        assert!(next.ask(json!({"execute": "query-mice"}))["return"].is_array());
    }

    #[test]
    fn a_flood_is_held_to_its_rate_and_one_that_reads_no_answers_is_let_go() {
        let (_folder, path, _guest, _socket) = serving(Guest::default());
        let mut window = Window::ready(&path);
        let line = json!({"execute": "input-send-event", "arguments": {"events": []}}).to_string() + "\n";
        let many = 3 * MOST_COMMANDS as usize;
        let began = Instant::now();
        let mut writer = window.0.get_ref().try_clone().unwrap();
        let flood = line.repeat(many);
        let writing = thread::spawn(move || writer.write_all(flood.as_bytes()));
        for _ in 0..many {
            assert!(window.hear()["return"].is_object());
        }
        writing.join().unwrap().unwrap();
        assert!(began.elapsed() >= WINDOW, "{:?}", began.elapsed());

        // Each is answered with as much as it is long, and nobody listens. The window went first, or this one
        // would only wait for its turn.
        drop(window);
        let mut deaf = UnixStream::connect(&path).unwrap();
        deaf.set_write_timeout(Some(SOON)).unwrap();
        let long = json!({"execute": "nothing", "id": "x".repeat(30_000)}).to_string() + "\n";
        let gone = loop {
            if let Err(error) = deaf.write_all(long.as_bytes()) {
                break error.kind();
            }
        };
        assert!(matches!(gone, ErrorKind::BrokenPipe | ErrorKind::ConnectionReset), "{gone:?}");
    }
}
