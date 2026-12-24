//! What this PC calls in a guest over a Hyper-V socket. The VMM has the guest's end of that, and this has a pair of
//! pipes to it for each connection that there may be at a time, which are each start's own. A machine has one of these:
//!
//! - SSH to a Linux guest without a network. As on Hyper-V, a port of this PC's loopback leads to the guest's vsock
//!   port 22 ([`crate::ssh`]), and it stays the same for as long as the machine runs.
//! - The screen helper in a Windows guest, which nothing but this program can call ([`Helper`]).

use crate::events::Sink;
use crate::ssh::{Dial, GUEST_PORT, GuestSocket, Listener};
use guesthouse_folders::link::{self, Kind};
use guesthouse_folders::windows::{Ends, name_ends, pair};
use guesthouse_frames_core::wire::SESSION_PORT;
use std::collections::VecDeque;
use std::fmt;
use std::io::{self, ErrorKind, PipeReader, PipeWriter, Read, Write};
use std::os::windows::io::OwnedHandle;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

/// How many connections for SSH there may be at a time, which is as many pipes as the VMM takes.
const MOST_SSH: usize = 16;
/// The helper serves one at a time, and the one before may not be over yet.
const MOST_HELPER: usize = 2;
/// How long the guest may take to answer, as on Hyper-V.
const CONNECT: Duration = Duration::from_secs(5);
/// How often it's called in that time. The guest can't be called while it still lets go of the connection before.
const AGAIN: Duration = Duration::from_millis(100);
/// How much of what the guest writes is kept for whoever reads it. The guest waits with the rest.
const MOST_KEPT: usize = 1 << 20;

/// The lines to one of the guest's ports.
pub(super) struct Calls {
    guest_port: u32,
    most: usize,
    lines: Arc<Lines>,
    /// SSH's, if the port could be had.
    _listener: Option<Listener>,
}

/// The way to a Windows guest's screen helper, also after the guest has restarted. No other program can use it.
#[derive(Clone)]
pub struct Helper(Arc<Lines>);

impl Dial for Helper {
    fn dial(&self) -> io::Result<Box<dyn GuestSocket>> {
        self.0.dial()
    }
}

impl fmt::Debug for Helper {
    fn fmt(&self, to: &mut fmt::Formatter) -> fmt::Result {
        to.write_str("Helper")
    }
}

impl Calls {
    /// Listens on `port` of the loopback. A machine without SSH is no reason not to run it.
    pub(super) fn listen(port: u16, sink: &Arc<dyn Sink>) -> Self {
        let lines = Arc::<Lines>::default();
        let listener = Listener::start(port, Arc::clone(&lines) as Arc<dyn Dial>, Arc::clone(sink));
        match &listener {
            Ok(_) => sink.note(format!(
                "SSH to it, with no network needed: {}, once the guest is up.",
                guesthouse_control::ssh_line(port, "USER")
            )),
            Err(error) => sink.problem(format!(
                "There is no SSH to it this boot, as port {port} can't be listened on: {error}"
            )),
        }
        Self { guest_port: GUEST_PORT, most: MOST_SSH, lines, _listener: listener.ok() }
    }

    pub(super) fn to_helper() -> Self {
        Self { guest_port: SESSION_PORT, most: MOST_HELPER, lines: Arc::default(), _listener: None }
    }

    /// The way to the helper, if these lead there.
    pub(super) fn helper(&self) -> Option<Helper> {
        (self.guest_port == SESSION_PORT).then(|| Helper(Arc::clone(&self.lines)))
    }

    /// Makes the pipes for one start of the VMM, which inherits the handles and is told the words.
    pub(super) fn start(&self) -> io::Result<(Vec<OwnedHandle>, [String; 4])> {
        let (ours, theirs): (Vec<_>, Vec<_>) =
            (0..self.most).map(|_| pair()).collect::<io::Result<Vec<_>>>()?.into_iter().unzip();
        self.lines.are_now(ours)?;
        let (option, handles) = name_ends(theirs);
        let words =
            ["--call-port".to_owned(), self.guest_port.to_string(), "--call-handles".to_owned(), option];
        Ok((handles, words))
    }
}

/// The lines to the VMM that runs now, or to the one before while there is none.
#[derive(Default)]
struct Lines(Mutex<VecDeque<Arc<Line>>>);

impl Lines {
    fn lock(&self) -> MutexGuard<'_, VecDeque<Arc<Line>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn are_now(&self, ends: Vec<Ends>) -> io::Result<()> {
        *self.lock() = ends.into_iter().map(Line::start).collect::<io::Result<_>>()?;
        Ok(())
    }
}

impl Dial for Lines {
    fn dial(&self) -> io::Result<Box<dyn GuestSocket>> {
        let (line, number) = {
            let mut lines = self.lock();
            let has_vmm = lines.iter().any(|line| line.lock().is_there);
            let free = lines.iter().enumerate().find_map(|(index, line)| Some((index, line.take()?)));
            let Some((index, number)) = free else {
                let why =
                    if has_vmm { "it has as many as there may be" } else { "the machine isn't running" };
                return Err(io::Error::new(ErrorKind::ConnectionRefused, why));
            };
            // The last to be used again, as the guest may not have let go of it by then.
            let line = lines.remove(index).ok_or(ErrorKind::NotFound)?;
            lines.push_back(Arc::clone(&line));
            (line, number)
        };
        line.call(number, CONNECT)?;
        Ok(Box::new(Call { line, number }))
    }
}

/// One pair of pipes, for one connection at a time.
struct Line {
    to: Mutex<PipeWriter>,
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    /// The VMM is there.
    is_there: bool,
    /// The last connection's number. The first is 1.
    number: u32,
    now: Now,
    /// What the guest has written and nobody has read yet.
    kept: VecDeque<u8>,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Now {
    #[default]
    Free,
    /// The guest is called.
    Calls,
    Connected,
    /// This side has had enough, and the VMM hasn't said yet that it's over.
    Ends,
    /// The VMM has said that it's over, and this side may still read.
    Over,
}

impl Line {
    fn start(ends: Ends) -> io::Result<Arc<Self>> {
        let Ends { from, to } = ends;
        let line = Arc::new(Self {
            to: Mutex::new(to),
            state: Mutex::new(State { is_there: true, ..State::default() }),
            changed: Condvar::new(),
        });
        let its = Arc::clone(&line);
        thread::Builder::new().name("guest-line".into()).spawn(move || {
            // It ends with the VMM, or with one that says nonsense.
            let _ = its.hear(&from);
            its.change(|state| state.is_there = false);
        })?;
        Ok(line)
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn change<T>(&self, change: impl FnOnce(&mut State) -> T) -> T {
        let changed = change(&mut self.lock());
        self.changed.notify_all();
        changed
    }

    fn say(&self, kind: Kind, number: u32, data: &[u8]) -> io::Result<()> {
        link::write(&*self.to.lock().unwrap_or_else(PoisonError::into_inner), kind, number, data)
    }

    /// Takes it for a new connection, and gives that its number.
    fn take(&self) -> Option<u32> {
        let mut state = self.lock();
        if !state.is_there || state.now != Now::Free {
            return None;
        }
        state.number = state.number.wrapping_add(1).max(1);
        state.now = Now::Calls;
        state.kept.clear();
        Some(state.number)
    }

    /// Calls the guest until it answers.
    fn call(&self, number: u32, patience: Duration) -> io::Result<()> {
        let end = Instant::now() + patience;
        loop {
            let said = self.say(Kind::Open, number, &[]);
            let state = self.lock();
            let still_calls = |state: &mut State| state.is_there && state.now == Now::Calls;
            let (mut state, _) = self
                .changed
                .wait_timeout_while(state, AGAIN, still_calls)
                .unwrap_or_else(PoisonError::into_inner);
            let why = if state.now != Now::Calls {
                return Ok(());
            } else if said.is_err() || !state.is_there {
                "the machine has stopped"
            } else if Instant::now() < end {
                continue;
            } else {
                "it doesn't answer"
            };
            // What the VMM may still say of this one is of no connection that there is then.
            state.now = Now::Free;
            drop(state);
            let _ = self.say(Kind::Close, number, &[]);
            return Err(io::Error::new(ErrorKind::TimedOut, why));
        }
    }

    /// Takes in what the VMM says.
    fn hear(&self, from: &PipeReader) -> io::Result<()> {
        let mut data = Vec::new();
        while let Some(frame) = link::read(from, &mut data)? {
            let mut state = self.lock();
            if frame.connection != state.number {
                continue;
            }
            match (frame.kind, state.now) {
                (Kind::Open, Now::Calls) => state.now = Now::Connected,
                (Kind::Data, Now::Connected) => {
                    let is_full = |state: &mut State| {
                        state.now == Now::Connected && state.kept.len() + data.len() > MOST_KEPT
                    };
                    state = self.changed.wait_while(state, is_full).unwrap_or_else(PoisonError::into_inner);
                    if state.now == Now::Connected {
                        state.kept.extend(&data);
                    }
                }
                (Kind::Close, Now::Connected) => state.now = Now::Over,
                (Kind::Close, Now::Ends) => state.now = Now::Free,
                _ => {}
            }
            drop(state);
            self.changed.notify_all();
        }
        Ok(())
    }
}

/// One connection to the guest.
struct Call {
    line: Arc<Line>,
    number: u32,
}

impl Read for Call {
    fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
        let state = self.line.lock();
        let waits = |state: &mut State| {
            state.number == self.number
                && state.is_there
                && state.now == Now::Connected
                && state.kept.is_empty()
        };
        let mut state = self.line.changed.wait_while(state, waits).unwrap_or_else(PoisonError::into_inner);
        if state.number != self.number || !matches!(state.now, Now::Connected | Now::Over) {
            return Ok(0);
        }
        let read = state.kept.read(into)?;
        drop(state);
        self.line.changed.notify_all();
        Ok(read)
    }
}

impl Write for Call {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let part = &data[..data.len().min(link::MOST)];
        if part.is_empty() {
            return Ok(0);
        }
        let state = self.line.lock();
        if state.number != self.number || state.now != Now::Connected {
            return Err(ErrorKind::BrokenPipe.into());
        }
        drop(state);
        // The next connection has another number, so this is lost if it has just ended.
        self.line.say(Kind::Data, self.number, part)?;
        Ok(part.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl GuestSocket for Call {
    fn try_clone(&self) -> io::Result<Box<dyn GuestSocket>> {
        Ok(Box::new(Call { line: Arc::clone(&self.line), number: self.number }))
    }

    fn close(&self) {
        let was_open = self.line.change(|state| {
            if state.number != self.number {
                return false;
            }
            let was = state.now;
            match was {
                Now::Connected => state.now = Now::Ends,
                Now::Over => state.now = Now::Free,
                _ => {}
            }
            was == Now::Connected
        });
        if was_open {
            // The VMM answers that it's over, and the line is free then.
            let _ = self.line.say(Kind::Close, self.number, &[]);
        }
    }
}

#[cfg(test)]
mod tests;
