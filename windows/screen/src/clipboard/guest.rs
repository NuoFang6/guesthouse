//! The guest's clipboard helper, at the other end of a pipe. All it says is hostile: a line has a longest
//! length, only the last text is kept, and it's heard a few times a second at most. Two threads read and write,
//! so a guest that says nothing, too much, or never reads doesn't hold up the window.

use std::io::{self, BufReader, Read};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use guesthouse_basics::capped_line::read_capped_bytes;
use guesthouse_clipboard_core::wire::{TOOK, Word, word};
use guesthouse_clipboard_core::{MOST_LINE, numbered_text_line, passes, text_line};
use guesthouse_hcs::serial::SerialPort;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Threading::{CreateEventW, SetEvent};

use super::share::Copied;
use crate::link::Event;
use crate::vmm_input::stop;

/// This end's hello, of the version that is text alone.
const HELLO: &[u8] = b"{\"hello\":1}\n";
/// The pause after each line of the guest's.
const BETWEEN_LINES: Duration = Duration::from_millis(100);
/// What comes this soon after a helper's hello may have been on the guest's clipboard before.
const SETTLES_IN: Duration = Duration::from_secs(2);

#[derive(Default)]
struct Slots {
    over: bool,
    /// How many helpers have said hello. One that restarts has a number of its own, as what the last one had is
    /// gone.
    helper: u64,
    /// How many there were in the VMMs before this one.
    before: u64,
    hello_at: Option<Instant>,
    /// Whether it says when a text is on the guest's clipboard.
    answers: bool,
    /// How many texts were given.
    given: u64,
    to_guest: Option<String>,
    copied: Option<Copied>,
    answer: Option<Answer>,
}

/// What the guest's helper says of a text that it was given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Answer {
    /// Which text it was. An earlier one that has no answer yet gets none any more.
    pub(super) number: u64,
    /// Whether it's on the guest's clipboard.
    pub(super) is_there: bool,
}

/// What becomes of a text for the guest.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Given {
    /// The helper gets it, and says so under this number.
    Answered(u64),
    /// The helper gets it, and is one that never says so.
    Unanswered,
    /// That helper has gone.
    Not,
}

impl Slots {
    /// The helper has said this of the text with that `number`, if it was given one.
    fn answered(&mut self, number: u64, is_there: bool, shared: &Shared) {
        let is_later = self.answer.is_none_or(|last| last.number < number);
        if self.answers && (1..=self.given).contains(&number) && is_later {
            self.answer = Some(Answer { number, is_there });
            shared.wake_the_window();
        }
    }
}

struct Shared {
    slots: Mutex<Slots>,
    came: Condvar,
    arrived: Event,
}

impl Shared {
    fn slots(&self) -> MutexGuard<'_, Slots> {
        self.slots.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wake_the_window(&self) {
        // SAFETY: the event lives as long as this does.
        let _ = unsafe { SetEvent(self.arrived.0) };
    }

    /// Ends both threads' waits. The pipe's own are ended by whoever calls this.
    fn end(&self) {
        self.slots().over = true;
        self.came.notify_all();
        self.wake_the_window();
    }
}

/// What the guest has said since the last look.
pub(super) struct Heard {
    /// The number of the helper that is there, 0 for none yet.
    pub(super) helper: u64,
    pub(super) copied: Option<Copied>,
    /// The last one.
    pub(super) answer: Option<Answer>,
}

pub(super) struct Guest {
    /// Not there once this has left.
    port: Option<Arc<SerialPort>>,
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
}

impl Guest {
    /// Its helpers are counted on from `before`, those that the machine's last VMMs had.
    pub(super) fn start(port: SerialPort, before: u64) -> io::Result<Self> {
        // SAFETY: a new auto-reset event, owned by `Event`.
        let event = unsafe { CreateEventW(None, false, false, None) }.map_err(io::Error::other)?;
        let slots = Mutex::new(Slots { before, ..Slots::default() });
        let shared = Shared { slots, came: Condvar::new(), arrived: Event(event) };
        // Whichever thread starts is ended by the drop, also if the other one doesn't.
        let port = Arc::new(port);
        let mut guest = Self { port: Some(Arc::clone(&port)), shared: Arc::new(shared), threads: Vec::new() };
        guest.run(&port, "guest clipboard reader", |port, shared| {
            let _ = read(port, shared);
        })?;
        guest.run(&port, "guest clipboard writer", |port, shared| {
            let _ = write(port, shared);
        })?;
        Ok(guest)
    }

    fn run(
        &mut self,
        port: &Arc<SerialPort>,
        name: &str,
        talk: fn(&Arc<SerialPort>, &Shared),
    ) -> io::Result<()> {
        let (port, shared) = (Arc::clone(port), Arc::clone(&self.shared));
        let thread = thread::Builder::new().name(name.into()).spawn(move || {
            talk(&port, &shared);
            shared.end();
        })?;
        self.threads.push(thread);
        Ok(())
    }

    pub(super) fn arrived(&self) -> HANDLE {
        self.shared.arrived.0
    }

    pub(super) fn is_over(&self) -> bool {
        self.shared.slots().over
    }

    /// How many helpers have said hello, with those of the VMMs before.
    pub(super) fn helpers(&self) -> u64 {
        let slots = self.shared.slots();
        slots.helper.max(slots.before)
    }

    /// The number of the helper that listens, if one does.
    pub(super) fn helper(&self) -> Option<u64> {
        let slots = self.shared.slots();
        (slots.helper != 0 && !slots.over).then_some(slots.helper)
    }

    pub(super) fn take(&self) -> Heard {
        let mut slots = self.shared.slots();
        Heard { helper: slots.helper, copied: slots.copied.take(), answer: slots.answer.take() }
    }

    /// Has the guest's `helper` told of `text`, in place of an earlier one that it hasn't been told of yet.
    pub(super) fn give(&self, helper: u64, text: &str) -> Given {
        let mut slots = self.shared.slots();
        if slots.helper != helper {
            return Given::Not;
        }
        slots.given += 1;
        let (line, given) = if slots.answers {
            (numbered_text_line(text, slots.given), Given::Answered(slots.given))
        } else {
            (text_line(text), Given::Unanswered)
        };
        slots.to_guest = Some(line);
        drop(slots);
        self.shared.came.notify_all();
        given
    }

    /// Takes back what the guest hasn't been told of yet. Whether there was something.
    pub(super) fn withdraw(&self) -> bool {
        self.shared.slots().to_guest.take().is_some()
    }

    /// Closes the way to it, which is over then.
    pub(super) fn leave(&mut self) {
        let Some(port) = self.port.take() else { return };
        self.shared.end();
        for thread in self.threads.drain(..) {
            stop(&port, thread);
        }
    }
}

#[cfg(test)]
impl Guest {
    /// Whether nothing waits to be told.
    pub(super) fn is_idle(&self) -> bool {
        self.shared.slots().to_guest.is_none()
    }
}

impl Drop for Guest {
    fn drop(&mut self) {
        self.leave();
    }
}

/// The port as what a line is read from.
struct Input<'a>(&'a SerialPort);

impl Read for Input<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        self.0.read(bytes)
    }
}

/// Hears the guest until its end, or until it says what can't be told from the next line. A line that is no text
/// at all is passed over like any other that means nothing here.
fn read(port: &Arc<SerialPort>, shared: &Shared) -> io::Result<()> {
    let mut lines = BufReader::new(Input(port));
    while let Some(line) = read_capped_bytes(&mut lines, MOST_LINE)? {
        let word = str::from_utf8(&line).map_or(Word::Other, word);
        let mut slots = shared.slots();
        match word {
            Word::Hello { kinds, .. } => {
                slots.helper = slots.helper.max(slots.before) + 1;
                slots.answers = kinds.iter().any(|kind| kind == TOOK);
                slots.hello_at = Some(Instant::now());
                // What came before is of one that has gone, and what waits was for that one, which may have been
                // another user's.
                (slots.copied, slots.to_guest, slots.answer) = (None, None, None);
                shared.wake_the_window();
            }
            Word::Text(text) if slots.helper != 0 && passes(&text) && !text.contains('\0') => {
                let is_old = slots.hello_at.is_none_or(|at| at.elapsed() < SETTLES_IN);
                slots.copied = Some(Copied { text, helper: slots.helper, is_old });
                shared.wake_the_window();
            }
            Word::Took(number) => slots.answered(number, true, shared),
            Word::Refuse { id, .. } => slots.answered(id, false, shared),
            // A number of bytes would follow, which nobody asked for.
            Word::Data { .. } | Word::BadData { .. } => return Ok(()),
            _ => {}
        }
        let ends = shared.came.wait_timeout_while(slots, BETWEEN_LINES, |slots| !slots.over);
        if ends.unwrap_or_else(PoisonError::into_inner).0.over {
            return Ok(());
        }
    }
    Ok(())
}

/// Tells the guest the last text that it's given, for as long as it takes to read.
fn write(port: &Arc<SerialPort>, shared: &Shared) -> io::Result<()> {
    port.write_all(HELLO)?;
    loop {
        let waits = |slots: &mut Slots| slots.to_guest.is_none() && !slots.over;
        let slots = shared.came.wait_while(shared.slots(), waits);
        let mut slots = slots.unwrap_or_else(PoisonError::into_inner);
        if slots.over {
            return Ok(());
        }
        let line = slots.to_guest.take();
        drop(slots);
        if let Some(line) = line {
            port.write_all(line.as_bytes())?;
        }
    }
}
