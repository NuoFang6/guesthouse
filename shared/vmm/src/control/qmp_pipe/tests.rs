// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What the words do is tested with the Linux socket, see `qmp_input`. Here it is that the pipe carries them.

use std::ffi::OsString;
use std::io::Write;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::*;
use crate::control::held::InputOrder;
use crate::control::qmp_words::WINDOW;
use crate::os::pipe_tests::{Client, new_name};
use crate::traits::VmmInputEvent::{self, Abs, Button, Key, Sync, Wheel};
use crate::traits::{AccelStats, BlockStats, VmStatus};

const LIMIT: Duration = Duration::from_secs(10);

#[derive(Default)]
struct Guest {
    got: Mutex<Vec<VmmInputEvent>>,
    /// Each choice between the tablet and the mouse.
    chosen: Mutex<Vec<bool>>,
    order: Arc<InputOrder>,
}

impl Guest {
    fn wait_for(&self, wanted: &[VmmInputEvent]) {
        let started = Instant::now();
        while *self.got.lock().unwrap() != wanted {
            assert!(started.elapsed() < LIMIT, "{:?} is not {wanted:?}", self.got.lock().unwrap());
            thread::sleep(Duration::from_millis(1));
        }
        self.got.lock().unwrap().clear();
    }
}

impl VmControlTarget for Guest {
    fn status(&self) -> VmStatus {
        VmStatus { running: true, paused: false, online_vcpus: 1, total_vcpus: 1, exit_reason: None }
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
        self.got.lock().unwrap().extend(events);
        Ok(())
    }
    fn has_relative_mouse(&self) -> bool {
        true
    }
    fn select_pointer(&self, relative: bool) -> Result<(), String> {
        self.chosen.lock().unwrap().push(relative);
        Ok(())
    }
    fn input_order(&self) -> Option<Arc<InputOrder>> {
        Some(Arc::clone(&self.order))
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

struct Window(Client);

impl Window {
    fn connect(name: &OsStr) -> Self {
        Self(Client::connect(name))
    }

    fn hear(&mut self) -> Value {
        serde_json::from_str(&self.0.line().expect("it was sent away")).unwrap()
    }

    fn ask(&mut self, request: &Value) -> Value {
        self.0.say(&format!("{request}\n"));
        self.hear()
    }

    /// What a window says first.
    fn greet(&mut self) {
        assert!(self.hear()["QMP"]["version"].is_object());
        assert_eq!(self.ask(&json!({"execute": "qmp_capabilities"})), json!({"return": {}}));
    }

    fn try_events(&mut self, events: Value) -> Value {
        self.ask(&json!({"execute": "input-send-event", "arguments": {"events": events}}))
    }

    fn events(&mut self, events: Value) {
        assert_eq!(self.try_events(events), json!({"return": {}}));
    }

    /// Tells whether a person types in it.
    fn turn(&mut self, name: &str) {
        let ask = json!({"execute": "qmp_capabilities", "arguments": {"enable": [name]}});
        assert_eq!(self.ask(&ask), json!({"return": {}}));
    }

    fn is_refused(&mut self) {
        assert_eq!(self.try_events(json!([key(1, true)]))["error"]["class"], "DeviceNotActive");
    }
}

const NOW: &str = "guesthouse-input-now";
const LATER: &str = "guesthouse-input-later";

fn key(number: u64, down: bool) -> Value {
    json!({"type": "key", "data": {"key": {"type": "number", "data": number}, "down": down}})
}

fn button(name: &str, down: bool) -> Value {
    json!({"type": "btn", "data": {"button": name, "down": down}})
}

fn serving() -> (OsString, Arc<Guest>, InputPipe) {
    let (name, guest) = (new_name(), Arc::new(Guest::default()));
    let pipe = BoundInputPipe::bind(&name).unwrap().start(Arc::clone(&guest) as _).unwrap();
    (name, guest, pipe)
}

#[test]
fn keys_the_pointer_and_the_wheel_come_through_the_pipe_and_a_restart_goes_back() {
    let (name, guest, pipe) = serving();
    // Nobody was there to hear of this one.
    pipe.guest_reset();
    let mut window = Window::connect(&name);
    window.greet();
    window.events(json!([
        key(30, true),
        key(30, false),
        {"type": "abs", "data": {"axis": "x", "value": 32_767}},
        {"type": "abs", "data": {"axis": "y", "value": 7}},
        button("left", true),
        button("left", false),
        button("wheel-down", true),
        button("wheel-down", false),
    ]));
    guest.wait_for(&[
        Key { code: 30, down: true },
        Key { code: 30, down: false },
        Abs { axis: 0, value: 32_767 },
        Abs { axis: 1, value: 7 },
        Button { code: 0, down: true },
        Button { code: 0, down: false },
        Wheel { axis: 0, value: -1 },
    ]);
    pipe.guest_reset();
    assert_eq!(window.hear()["event"], "RESET");
    drop(pipe);
    assert_eq!(window.0.line(), None);
    assert!(Client::try_connect(&name).is_err(), "the name is still there");
}

#[test]
fn what_a_window_leaves_held_is_let_go_and_then_the_next_one_has_the_input() {
    let (name, guest, _pipe) = serving();
    let mut window = Window::connect(&name);
    window.greet();
    window.events(json!([key(42, true), button("right", true)]));
    guest.wait_for(&[Key { code: 42, down: true }, Button { code: 2, down: true }]);
    // The next ones are let in, and can't type before their turn.
    let mut waiting: Vec<_> = (1..PLACES).map(|_| Window::connect(&name)).collect();
    assert!(Client::try_connect(&name).is_err(), "there is room for more than there should be");
    for next in &mut waiting {
        next.greet();
        next.is_refused();
    }
    window.events(json!([key(30, true)]));
    guest.wait_for(&[Key { code: 30, down: true }]);
    drop(window);
    let up = |code| Key { code, down: false };
    guest.wait_for(&[up(30), up(42), Button { code: 2, down: false }, Sync]);
    // Those that go before their turn are passed over.
    while let Some(mut next) = waiting.pop() {
        if waiting.is_empty() {
            let started = Instant::now();
            while next.try_events(json!([key(31, true)])).get("error").is_some() {
                assert!(started.elapsed() < LIMIT, "it never gets its turn");
            }
            guest.wait_for(&[Key { code: 31, down: true }]);
        }
    }
}

#[test]
fn the_window_a_person_types_in_has_the_input_and_others_have_it_while_there_is_none() {
    let (name, guest, _pipe) = serving();
    let (down, up) = (|code| Key { code, down: true }, |code| Key { code, down: false });
    let mut program = Window::connect(&name);
    program.greet();
    program.events(json!([key(42, true)]));
    guest.wait_for(&[down(42)]);
    let relative = json!({"execute": "human-monitor-command", "arguments": {"command-line": "mouse_set 2"}});
    assert_eq!(program.ask(&relative), json!({"return": ""}));

    // The window's own program holds nothing any more by the time that the first key comes.
    let mut window = Window::connect(&name);
    window.greet();
    window.is_refused();
    window.turn(NOW);
    window.events(json!([key(30, true)]));
    guest.wait_for(&[up(42), Sync, down(30)]);
    assert_eq!(*guest.chosen.lock().unwrap(), [true, false]);
    program.is_refused();
    assert_eq!(program.ask(&relative)["error"]["class"], "DeviceNotActive");
    assert!(program.ask(&json!({"execute": "query-mice"}))["return"].is_array(), "it may still ask");

    // The person goes to a second window, and then to another program.
    let mut second = Window::connect(&name);
    second.greet();
    second.turn(NOW);
    window.is_refused();
    guest.wait_for(&[up(30), Sync]);
    window.turn(LATER);
    second.turn(LATER);
    program.events(json!([key(31, true)]));
    guest.wait_for(&[down(31)]);
    window.is_refused();
    // And back to the first.
    window.turn(NOW);
    window.events(json!([key(32, true)]));
    guest.wait_for(&[up(31), Sync, down(32)]);
}

#[test]
fn a_client_without_the_input_that_says_too_much_is_let_go_and_holds_nobody_up() {
    let (name, guest, _pipe) = serving();
    let mut window = Window::connect(&name);
    window.greet();
    window.turn(NOW);
    let (over, let_go) = (AtomicBool::new(false), AtomicU32::new(0));
    let flood = || {
        let words = (json!({"execute": "qmp_capabilities"}).to_string() + "\n").repeat(500);
        while !over.load(Ordering::Acquire) {
            let mut client = Client::connect(&name);
            // It takes every answer, so that isn't what it is let go for.
            while client.pipe.write_all(words.as_bytes()).is_ok() && (0..500).all(|_| client.line().is_some())
            {
                if over.load(Ordering::Acquire) {
                    return;
                }
            }
            let_go.fetch_add(1, Ordering::Release);
        }
    };
    let wait_for_another = || {
        let (before, started) = (let_go.load(Ordering::Acquire), Instant::now());
        while let_go.load(Ordering::Acquire) == before {
            assert!(started.elapsed() < LIMIT, "it is never let go of");
            thread::sleep(Duration::from_millis(1));
        }
    };
    thread::scope(|scope| {
        scope.spawn(flood);
        // Also if this fails, or the scope would wait for the flood.
        let _over = Over(&over);
        wait_for_another();
        let started = Instant::now();
        for _ in 0..50 {
            window.events(json!([key(30, true), key(30, false)]));
        }
        // One that is held up waits for the rest of a WINDOW nearly each time.
        assert!(started.elapsed() < 20 * WINDOW, "{:?}", started.elapsed());
        wait_for_another();
    });
    let pressed = [Key { code: 30, down: true }, Key { code: 30, down: false }];
    guest.wait_for(&pressed.repeat(50));
}

/// Says so when it goes.
struct Over<'a>(&'a AtomicBool);

impl Drop for Over<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

#[test]
fn a_window_that_reads_no_answers_is_let_go() {
    let (name, _guest, _pipe) = serving();
    let mut deaf = Client::connect(&name);
    let long = json!({"execute": "nothing", "id": "x".repeat(30_000)}).to_string() + "\n";
    let started = Instant::now();
    while deaf.pipe.write_all(long.as_bytes()).is_ok() {
        assert!(started.elapsed() < LIMIT);
    }
    Window::connect(&name).greet();
}
