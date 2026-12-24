//! The keyboard and the pointer for a guest on Guesthouse's own VMM. They go to its input pipe in QEMU's
//! words, as the Linux app sends them (`linux/app-core/src/input.rs`).
//!
//! The VMM serves one client and leaves the next waiting. Nothing is kept before it answers, or a viewer that
//! waited would replay all that was typed at it. A thread does the talking, so the window never waits.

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
/// The VMM's answers are far shorter.
const LONGEST_LINE: usize = 64 * 1024;
/// The first Linux key that the VMM may take for another, as its numbers are scan codes there.
const FIRST_UNSURE_KEY: u32 = 128;
const NUM_LOCK: u32 = 69;

#[derive(Default)]
struct Queue {
    /// Whether the VMM has answered, and the thread is there.
    open: bool,
    over: bool,
    events: VecDeque<Input>,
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
    came: Condvar,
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
            theirs.1.queue().open = false;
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
        if !queue.open {
            return;
        }
        let is_motion = |event: &Input| matches!(event, Input::MoveTo { .. });
        if is_motion(&input) && queue.events.back().is_some_and(is_motion) {
            queue.events.pop_back();
        }
        let lets_go = matches!(input, Input::Key { down: false, .. } | Input::Button { down: false, .. });
        if queue.events.len() < MOST_WAITING || lets_go {
            queue.events.push_back(input);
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
    shared.queue().open = true;
    loop {
        let events: Vec<Value> = {
            let mut queue = shared.queue();
            loop {
                if queue.over {
                    return Ok(());
                }
                let first = queue.pauses.front().copied();
                if let Some((until, _)) = queue.waits {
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
            let mut events = Vec::new();
            for input in queue.events.drain(..most) {
                events.extend(words(input));
            }
            events
        };
        for events in events.chunks(2 * MOST_AT_ONCE) {
            answers.ask(&json!({"execute": "input-send-event", "arguments": {"events": events}}))?;
        }
    }
}

struct Answers<'a> {
    port: &'a SerialPort,
    unread: Vec<u8>,
}

impl Answers<'_> {
    /// Waits for the answer, which may be a refusal. A key that the guest has nothing to press on is one.
    fn ask(&mut self, command: &Value) -> io::Result<()> {
        self.port.write_all(format!("{command}\n").as_bytes())?;
        loop {
            let line = self.line()?;
            // The greeting and events come in between.
            if serde_json::from_slice::<Value>(&line)
                .is_ok_and(|answer| answer.get("return").is_some() || answer.get("error").is_some())
            {
                return Ok(());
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
fn words(input: Input) -> Vec<Value> {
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
        Input::Key { code, down } => number(code)
            .map(|number| {
                let key = json!({"type": "number", "data": number});
                json!({"type": "key", "data": {"key": key, "down": down}})
            })
            .into_iter()
            .collect(),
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
