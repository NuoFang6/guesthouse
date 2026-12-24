//! The keyboard and the pointer for a guest on Guesthouse's own VMM. They go to its input pipe in QEMU's
//! words, as the Linux app sends them (`linux/app-core/src/input.rs`).
//!
//! The VMM has a few clients, and gives the input to the one whose window the person is in, or else to the first
//! that came. It refuses what the others send. Nothing is kept before it answers, or a viewer that waited would
//! replay all that was typed at it. A thread does the talking, so the window never waits.
//!
//! The pointer is on a tablet, which has a place, or on a mouse, which only moves. A window that has captured the
//! pointer uses the mouse.

use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use guesthouse_frames_core::input::{
    AXIS_VERTICAL, BUTTON_EXTRA, BUTTON_LEFT, BUTTON_MIDDLE, BUTTON_RIGHT, BUTTON_SIDE, Input, KEY_PAUSE,
    scan_code_from_key,
};
use guesthouse_hcs::serial::SerialPort;
use serde_json::{Value, json};

/// The range of the tablet's axes.
const TABLET_RANGE: f64 = 32767.0;
/// Events in one command. A motion is two of the VMM's, which takes 128.
const MOST_AT_ONCE: usize = 64;
/// Events that wait while the VMM doesn't answer. After that only what lets something go is kept.
const MOST_WAITING: usize = 1024;
/// Steps of the wheel that one event turns.
const MOST_STEPS: u32 = 32;
/// How far apart motions are sent at least, and what comes meanwhile adds up. A mouse may say thousands a second,
/// and the VMM holds up a client with more than 4000 commands, or lets go of it.
const MOTIONS_APART: Duration = Duration::from_millis(1);
/// The VMM's answers are far shorter.
const LONGEST_LINE: usize = 64 * 1024;
/// The first Linux key that the VMM may take for another, as its numbers are scan codes there.
const FIRST_UNSURE_KEY: u32 = 128;
const NUM_LOCK: u32 = 69;
const F13: u32 = 183;
const F24: u32 = 194;
/// The furthest that one event moves the mouse, and how many of those one motion becomes at most.
const FURTHEST: i32 = 32767;
const MOST_MOVES: i32 = 8;
/// The VMM's names for the two pointers, which are QEMU's.
const TABLET: &str = "QEMU HID Tablet";
const MOUSE: &str = "QEMU HID Mouse";
/// It has two. A guest that has taken the VMM over may list any number.
const MOST_MICE: usize = 16;
/// The class of the VMM's refusal when another client has the input.
const NOT_ITS_TURN: &str = "DeviceNotActive";
const IN_USE: &str = "someone is using this machine in its window, which has the keyboard and the pointer until \
                      they switch to another window";

/// What waits to be sent.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Event {
    Input(Input),
    /// The captured pointer moved by this much, right and down.
    Moved(i32, i32),
    /// The mouse has the buttons and the wheel from here on, or the tablet again.
    Mouse(bool),
}

impl Event {
    fn is_motion(&self) -> bool {
        matches!(self, Self::Input(Input::MoveTo { .. }) | Self::Moved(..))
    }
}

/// The numbers that the VMM knows its pointers by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Mice {
    tablet: u64,
    mouse: u64,
}

#[derive(Default)]
struct Queue {
    /// Whether the VMM has answered, and the thread is there.
    open: bool,
    /// The thread has ended, as the VMM has gone.
    gone: bool,
    over: bool,
    /// The thread waits for an answer.
    busy: bool,
    events: VecDeque<Event>,
    /// Whether the person is in this window. Nothing for a viewer that has none.
    typed_in: Option<bool>,
    /// Nothing if the VMM has no mouse.
    mice: Option<Mice>,
    captured: bool,
    /// The VMM refused something, as another has the input.
    refused: bool,
    /// In their order. No two have the same place, so their number has the events' limit.
    pauses: VecDeque<Pause>,
    /// Until when nothing is sent, and the answer that ends it.
    waits: Option<(Instant, Option<u64>)>,
}

/// A wait between two events.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Pause {
    /// How many of those that wait go before it.
    after: usize,
    length: Duration,
    /// The number of the answer that ends it earlier. A later one does too.
    answer: Option<u64>,
}

#[derive(Default)]
struct Shared {
    queue: Mutex<Queue>,
    /// There is something to send.
    came: Condvar,
    /// Something was sent, or the thread has ended.
    went: Condvar,
}

impl Shared {
    fn queue(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub(crate) struct VmmInput {
    port: Arc<SerialPort>,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl VmmInput {
    pub(crate) fn start(port: SerialPort) -> io::Result<Self> {
        let (port, shared) = (Arc::new(port), Arc::<Shared>::default());
        let theirs = (Arc::clone(&port), Arc::clone(&shared));
        let thread = thread::Builder::new().name("guest input".into()).spawn(move || {
            // An error is a VMM that has gone, which the picture's pipe tells the viewer.
            let _ = talk(&theirs.0, &theirs.1);
            let mut queue = theirs.1.queue();
            (queue.open, queue.gone, queue.busy) = (false, true, false);
            drop(queue);
            theirs.1.went.notify_all();
        })?;
        Ok(Self { port, shared, thread: Some(thread) })
    }

    /// Takes what a person did, with the pointer's place as a share of the picture's `size`.
    pub(crate) fn send(&self, input: Input, size: Option<(u32, u32)>) {
        let input = match (input, size) {
            (Input::MoveTo { x, y }, Some((width, height))) => {
                Input::MoveTo { x: on_tablet(x, width), y: on_tablet(y, height) }
            }
            // There is no picture yet to point at.
            (Input::MoveTo { .. }, None) => return,
            (input, _) => input,
        };
        let mut queue = self.shared.queue();
        // A captured pointer has no place.
        let is_motion = |event: &Event| matches!(event, Event::Input(Input::MoveTo { .. }));
        let event = Event::Input(input);
        if !queue.open || (queue.captured && is_motion(&event)) {
            return;
        }
        if is_motion(&event) && queue.events.back().is_some_and(is_motion) {
            queue.events.pop_back();
        }
        let lets_go = matches!(input, Input::Key { down: false, .. } | Input::Button { down: false, .. });
        if queue.events.len() < MOST_WAITING || lets_go {
            queue.events.push_back(event);
            self.shared.came.notify_one();
        }
    }

    /// Has what is sent after this wait for `length`, once what was sent before is with the VMM, or until
    /// [`VmmInput::answered`] is told of this `answer`.
    pub(crate) fn pause(&self, length: Duration, answer: Option<u64>) {
        let mut queue = self.shared.queue();
        // Nothing is kept before the VMM answers, so there is nothing to wait either.
        if !queue.open {
            return;
        }
        let after = queue.events.len();
        match queue.pauses.back_mut().filter(|last| last.after == after) {
            Some(last) => (last.length, last.answer) = (last.length.max(length), answer.or(last.answer)),
            None => queue.pauses.push_back(Pause { after, length, answer }),
        }
        self.shared.came.notify_one();
    }

    /// The `answer` is here, so what waits for it or for an earlier one goes at that time.
    pub(crate) fn answered(&self, answer: u64, at: Instant) {
        let rest = at.saturating_duration_since(Instant::now());
        let mut queue = self.shared.queue();
        let is_it = |waits_for: Option<u64>| waits_for.is_some_and(|number| number <= answer);
        for pause in queue.pauses.iter_mut().filter(|pause| is_it(pause.answer)) {
            pause.length = pause.length.min(rest);
        }
        if let Some((until, _)) = queue.waits.as_mut().filter(|(_, waits_for)| is_it(*waits_for)) {
            *until = (*until).min(at);
        }
        self.shared.came.notify_one();
    }

    /// Whether the VMM has gone, or has let go of this client. Only a new pipe helps then.
    pub(crate) fn is_gone(&self) -> bool {
        self.shared.queue().gone
    }

    /// Says whether the person is in this window, which then has the input, or leaves it to any other viewer.
    pub(crate) fn typed_in(&self, is_so: bool) {
        let mut queue = self.shared.queue();
        if queue.typed_in.replace(is_so) != Some(is_so) {
            self.shared.came.notify_one();
        }
    }

    /// Has the guest's pointer move by steps, or be at a place again. False if this guest has no mouse for that.
    pub(crate) fn capture(&self, on: bool) -> bool {
        let mut queue = self.shared.queue();
        if on && (!queue.open || queue.mice.is_none()) {
            return false;
        }
        if std::mem::replace(&mut queue.captured, on) != on {
            // Never left out, or the tablet would have no buttons.
            queue.events.push_back(Event::Mouse(on));
            self.shared.came.notify_one();
        }
        true
    }

    /// The captured pointer moved. No step is lost while the VMM is busy: they add up.
    pub(crate) fn moved(&self, x: i32, y: i32) {
        let mut queue = self.shared.queue();
        if !queue.open || !queue.captured {
            return;
        }
        if let Some(Event::Moved(last_x, last_y)) = queue.events.back_mut() {
            (*last_x, *last_y) = (last_x.saturating_add(x), last_y.saturating_add(y));
        } else if queue.events.len() < MOST_WAITING {
            queue.events.push_back(Event::Moved(x, y));
        }
        self.shared.came.notify_one();
    }

    /// Waits until the VMM takes what is sent, for a program that has to know whether it did ([`Self::taken`]).
    pub(crate) fn ready(&self, patience: Duration) -> Result<(), String> {
        // A refusal from before is not that of what comes now.
        self.settled(patience)?.refused = false;
        Ok(())
    }

    /// Waits until the VMM has answered all that was sent so far, and says if it refused any of it.
    pub(crate) fn taken(&self, patience: Duration) -> Result<(), String> {
        if self.settled(patience)?.refused { Err(IN_USE.into()) } else { Ok(()) }
    }

    fn settled(&self, patience: Duration) -> Result<MutexGuard<'_, Queue>, String> {
        let end = Instant::now() + patience;
        let mut queue = self.shared.queue();
        while !queue.gone && (!queue.open || queue.busy || !queue.events.is_empty()) {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err("the machine doesn't answer for its keyboard and pointer".into());
            }
            let waited = self.shared.went.wait_timeout(queue, left);
            queue = waited.unwrap_or_else(PoisonError::into_inner).0;
        }
        if queue.gone {
            return Err("the machine's keyboard and pointer are gone".into());
        }
        Ok(queue)
    }
}

impl Drop for VmmInput {
    /// The VMM lets go of what is still held once the pipe is closed.
    fn drop(&mut self) {
        self.shared.queue().over = true;
        self.shared.came.notify_one();
        if let Some(thread) = self.thread.take() {
            stop(&self.port, thread);
        }
    }
}

/// Ends the thread that reads `port`, wherever it is.
pub(crate) fn stop(port: &SerialPort, thread: JoinHandle<()>) {
    while !thread.is_finished() {
        port.cancel();
        thread::sleep(Duration::from_millis(1));
    }
    let _ = thread.join();
}

/// Sends what comes until the pipe ends. Each command is answered before the next, so what comes meanwhile
/// goes together, and only the last place of the pointer.
fn talk(port: &SerialPort, shared: &Shared) -> io::Result<()> {
    let mut answers = Answers { port, unread: Vec::new() };
    answers.ask(&json!({"execute": "qmp_capabilities"}))?;
    let mice = mice_in(&answers.ask(&json!({"execute": "query-mice"}))?["return"]);
    let mut queue = shared.queue();
    (queue.open, queue.mice) = (true, mice);
    drop(queue);
    let mut typed_in = None;
    loop {
        let (commands, only_motion) = {
            let mut queue = shared.queue();
            queue.busy = false;
            shared.went.notify_all();
            loop {
                if queue.over {
                    return Ok(());
                }
                let first = queue.pauses.front().copied();
                if queue.events.is_empty() && queue.typed_in != typed_in {
                    // Nothing that was typed waits, so whose turn it is doesn't either.
                    break;
                } else if let Some((until, _)) = queue.waits {
                    let left = until.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        queue.waits = None;
                    } else {
                        let waited = shared.came.wait_timeout(queue, left);
                        queue = waited.unwrap_or_else(PoisonError::into_inner).0;
                    }
                } else if let Some(Pause { length, answer, .. }) = first.filter(|pause| pause.after == 0) {
                    queue.pauses.pop_front();
                    queue.waits = Some((Instant::now() + length, answer));
                } else if queue.events.is_empty() {
                    queue = shared.came.wait(queue).unwrap_or_else(PoisonError::into_inner);
                } else {
                    break;
                }
            }
            let before_a_pause = queue.pauses.front().map_or(usize::MAX, |pause| pause.after);
            let most = queue.events.len().min(MOST_AT_ONCE).min(before_a_pause);
            for pause in &mut queue.pauses {
                pause.after -= most;
            }
            queue.busy = true;
            let mut commands = Vec::new();
            // It has the input before what is typed in it, and until all that was typed in it is sent.
            let changed = queue.typed_in != typed_in;
            let leaves = changed && queue.typed_in == Some(false);
            if changed && !leaves {
                typed_in = queue.typed_in;
                commands.extend(typed_in.map(turn));
            }
            let only_motion = !changed && queue.events.iter().take(most).all(Event::is_motion);
            let mut words = Vec::new();
            for event in queue.events.drain(..most) {
                match event {
                    Event::Input(input) => words.extend(words_of(input)),
                    Event::Moved(x, y) => words.extend(steps(x, y)),
                    Event::Mouse(on) => {
                        send_event(&mut commands, &mut words);
                        commands
                            .extend(mice.map(|mice| mouse_set(if on { mice.mouse } else { mice.tablet })));
                    }
                }
            }
            send_event(&mut commands, &mut words);
            if leaves && queue.events.is_empty() {
                typed_in = queue.typed_in;
                commands.extend(typed_in.map(turn));
            }
            (commands, only_motion)
        };
        for command in &commands {
            if answers.ask(command)?["error"]["class"] == NOT_ITS_TURN {
                shared.queue().refused = true;
            }
        }
        if only_motion {
            thread::sleep(MOTIONS_APART);
        }
    }
}

/// Puts these into as many commands as the VMM takes them in.
fn send_event(commands: &mut Vec<Value>, words: &mut Vec<Value>) {
    let words = std::mem::take(words);
    let command = |events| json!({"execute": "input-send-event", "arguments": {"events": events}});
    commands.extend(words.chunks(2 * MOST_AT_ONCE).map(command));
}

/// The VMM's own words for whose turn it is, see `shared/vmm/src/control/qmp_words.rs`.
fn turn(typed_in: bool) -> Value {
    let name = if typed_in { "guesthouse-input-now" } else { "guesthouse-input-later" };
    json!({"execute": "qmp_capabilities", "arguments": {"enable": [name]}})
}

fn mouse_set(index: u64) -> Value {
    json!({"execute": "human-monitor-command", "arguments": {"command-line": format!("mouse_set {index}")}})
}

/// The two pointers in the VMM's list, if it has both.
fn mice_in(list: &Value) -> Option<Mice> {
    let mice = || list.as_array().into_iter().flatten().take(MOST_MICE);
    let index = |name: &str| mice().find(|mouse| mouse["name"] == name)?["index"].as_u64();
    Some(Mice { tablet: index(TABLET)?, mouse: index(MOUSE)? })
}

/// The events of a motion. One is far shorter than the longest here, which is what a VMM that hung for long gets.
fn steps(x: i32, y: i32) -> Vec<Value> {
    let axis = |axis: &str, by: i32| -> Vec<Value> {
        let mut left = by.clamp(-FURTHEST * MOST_MOVES, FURTHEST * MOST_MOVES);
        let mut events = Vec::new();
        while left != 0 {
            let step = left.clamp(-FURTHEST, FURTHEST);
            left -= step;
            events.push(json!({"type": "rel", "data": {"axis": axis, "value": step}}));
        }
        events
    };
    [axis("x", x), axis("y", y)].concat()
}

struct Answers<'a> {
    port: &'a SerialPort,
    unread: Vec<u8>,
}

impl Answers<'_> {
    /// Waits for the answer, which may be a refusal. A key that the guest has nothing to press on is one.
    fn ask(&mut self, command: &Value) -> io::Result<Value> {
        self.port.write_all(format!("{command}\n").as_bytes())?;
        loop {
            let line = self.line()?;
            // The greeting and events come in between.
            if let Ok(answer) = serde_json::from_slice::<Value>(&line)
                && (answer.get("return").is_some() || answer.get("error").is_some())
            {
                return Ok(answer);
            }
        }
    }

    fn line(&mut self) -> io::Result<Vec<u8>> {
        loop {
            if let Some(end) = self.unread.iter().position(|byte| *byte == b'\n') {
                return Ok(self.unread.drain(..=end).collect());
            }
            if self.unread.len() > LONGEST_LINE {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let mut buffer = [0; 4096];
            match self.port.read(&mut buffer)? {
                0 => return Err(io::ErrorKind::UnexpectedEof.into()),
                read => self.unread.extend_from_slice(&buffer[..read]),
            }
        }
    }
}

/// The middle of a pixel of `side`, on the tablet.
fn on_tablet(pixel: f64, side: u32) -> f64 {
    ((pixel + 0.5) * TABLET_RANGE / f64::from(side.max(1))).clamp(0.0, TABLET_RANGE).round()
}

/// The events of one input. An input that the VMM has no word for is none.
fn words_of(input: Input) -> Vec<Value> {
    let button = |name: &str, down: bool| json!({"type": "btn", "data": {"button": name, "down": down}});
    match input {
        Input::MoveTo { x, y } => [("x", x), ("y", y)]
            .map(|(axis, value)| json!({"type": "abs", "data": {"axis": axis, "value": value as i64}}))
            .to_vec(),
        Input::Button { code, down } => {
            let name = match code {
                BUTTON_LEFT => "left",
                BUTTON_RIGHT => "right",
                BUTTON_MIDDLE => "middle",
                BUTTON_SIDE => "side",
                BUTTON_EXTRA => "extra",
                _ => return Vec::new(),
            };
            vec![button(name, down)]
        }
        Input::Key { code, down } => {
            let key = name_of(code);
            key.map(|key| json!({"type": "key", "data": {"key": key, "down": down}})).into_iter().collect()
        }
        // A wheel is a button here, pressed and let go for each step.
        Input::Scroll { axis, steps } => {
            let name = match (axis == AXIS_VERTICAL, steps > 0) {
                (true, true) => "wheel-down",
                (true, false) => "wheel-up",
                (false, true) => "wheel-right",
                (false, false) => "wheel-left",
            };
            let turns = steps.unsigned_abs().min(MOST_STEPS);
            (0..turns).flat_map(|_| [button(name, true), button(name, false)]).collect()
        }
    }
}

/// What the VMM calls a key. F13 to F24 have names, as their scan codes are other keys' numbers there.
fn name_of(key: u32) -> Option<Value> {
    if (F13..=F24).contains(&key) {
        return Some(json!({"type": "qcode", "data": format!("f{}", key - F13 + 13)}));
    }
    number(key).map(|number| json!({"type": "number", "data": number}))
}

/// The number of a key: the PC's scan code, with the high bit for one that a keyboard sends an `E0` before.
/// For the others the VMM takes Linux's own number.
fn number(key: u32) -> Option<u32> {
    match (key, scan_code_from_key(key)) {
        (NUM_LOCK, _) => Some(NUM_LOCK),
        // As Ctrl+Break sends it, which the VMM knows it by.
        (KEY_PAUSE, _) => Some(0xc6),
        (_, Some((scan, true))) => Some(scan | 0x80),
        (1..FIRST_UNSURE_KEY, _) => Some(key),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
