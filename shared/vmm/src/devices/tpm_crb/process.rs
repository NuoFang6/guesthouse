// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The full TPM, which runs in a process of its own (`windows/tpm`).
//!
//! What a guest sends may stop that process or take it over. So a guest's processor never waits for it: one thread
//! hands the commands on, another takes the answers, and a third ends the process when it takes too long. After that
//! the guest's commands fail, and everything else of the machine goes on.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, mpsc};
use std::time::Duration;

use guesthouse_basics::awake::Patience;
use guesthouse_tpm::log::pass_on;
use guesthouse_tpm::windows::{Jailed, Started, TpmHandles, TpmsProcess};
use guesthouse_tpm::wire::{FAILURE, Reply, Request};

use super::{Answer, TpmBackend, state_file};

/// How long the process may take.
#[derive(Clone, Copy)]
struct Limits {
    /// Until it has read its state.
    start: Duration,
    /// For one command. The longest makes an RSA key, in a second or so, or in many on a PC with much else to do.
    command: Duration,
    /// To end, once nobody has a command for it. It gives the last one two seconds.
    end: Duration,
}

const LIMITS: Limits =
    Limits { start: Duration::from_secs(30), command: Duration::from_secs(60), end: Duration::from_secs(5) };

/// So many requests wait for a process that doesn't read them. One that works reads them at once, whatever it is at.
const UNREAD: usize = 64;

/// The process, or what a test has in its place.
trait Program: Send + Sync {
    fn kill(&self);
    fn has_ended(&self) -> bool;
    #[cfg(test)]
    fn id(&self) -> u32;
}

impl Program for Jailed {
    fn kill(&self) {
        // It fails for one that has just ended by itself.
        let _ = Jailed::kill(self);
    }

    fn has_ended(&self) -> bool {
        !matches!(self.try_wait(), Ok(None))
    }

    #[cfg(test)]
    fn id(&self) -> u32 {
        Jailed::id(self)
    }
}

/// One that somebody else has started.
impl Program for TpmsProcess {
    fn kill(&self) {
        TpmsProcess::kill(self);
    }

    fn has_ended(&self) -> bool {
        TpmsProcess::has_ended(self)
    }

    #[cfg(test)]
    fn id(&self) -> u32 {
        unreachable!("the VMM isn't told")
    }
}

struct Running {
    number: u32,
    cancelled: bool,
    answer: Answer,
}

/// What the process has to do in its time.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Awaited {
    Ready,
    /// The answer to the command with this number.
    Answer(u32),
    End,
}

#[derive(Default)]
struct State {
    ready: bool,
    /// Why nothing more comes from the process.
    gone: Option<&'static str>,
    /// Whether it is to end.
    ending: bool,
    /// To the thread that writes them. Without it that closes the pipe, and the process ends.
    requests: Option<mpsc::SyncSender<Request>>,
    /// The command whose answer the guest waits for.
    running: Option<Running>,
    /// The numbers of the commands that the process hasn't answered, the oldest first. A reset takes the command from
    /// the guest and not from here: the process answers that one too, and a guest that is reset again and again can't
    /// keep one that hangs.
    owed: VecDeque<u32>,
    /// The number of the last command.
    last: u32,
    /// The TPM couldn't put its state on the disk.
    unsaved: bool,
    words: Vec<String>,
    all_said: bool,
}

struct Desk {
    state: Mutex<State>,
    changed: Condvar,
    limits: Limits,
}

impl State {
    /// Never waits, as this is a guest's processor. False if the process reads nothing any more.
    fn ask(&self, request: Request) -> bool {
        // A closed channel is for the one who reads the answers: the process has ended.
        let full = |requests: &mpsc::SyncSender<_>| {
            matches!(requests.try_send(request), Err(mpsc::TrySendError::Full(_)))
        };
        !self.requests.as_ref().is_some_and(full)
    }

    fn awaited(&self) -> Option<Awaited> {
        if self.gone.is_some() {
            None
        } else if self.ending {
            Some(Awaited::End)
        } else if !self.ready {
            Some(Awaited::Ready)
        } else {
            self.owed.front().copied().map(Awaited::Answer)
        }
    }
}

impl Desk {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn wait<'a>(&self, state: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        self.changed.wait(state).unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Nothing more is expected of the process. The command it was at fails, and so does every later one.
    fn give_up(&self, why: &'static str) {
        let mut state = self.state();
        if state.gone.is_some() {
            return;
        }
        state.gone = Some(why);
        state.requests = None;
        let running = state.running.take();
        let while_it_was_needed = state.ready && !state.ending;
        drop(state);
        self.changed.notify_all();
        if while_it_was_needed {
            eprintln!("guesthouse-vmm: the TPM {why}. The guest has none until the machine is started anew");
        }
        if let Some(running) = running {
            (running.answer)(FAILURE.to_vec());
        }
    }

    /// Takes the process's answers until there are no more. Returns why.
    fn read(&self, mut replies: impl Read) -> &'static str {
        const NONSENSE: &str = "gave an answer that makes no sense";
        loop {
            match Reply::read(&mut replies) {
                Ok(Some(Reply::Ready)) => {
                    if std::mem::replace(&mut self.state().ready, true) {
                        return NONSENSE;
                    }
                    self.changed.notify_all();
                }
                Ok(Some(Reply::Answer { number, saved, answer })) => {
                    let mut state = self.state();
                    // It answers each command once, in their order. One that a guest has taken over could otherwise
                    // keep this thread busy with answers to nothing.
                    if state.owed.pop_front() != Some(number) {
                        return NONSENSE;
                    }
                    state.unsaved = !saved;
                    // Any other was lost in a reset.
                    let running = state.running.take_if(|running| running.number == number);
                    drop(state);
                    self.changed.notify_all();
                    if let Some(running) = running {
                        (running.answer)(answer);
                    }
                }
                Ok(None) => return "has ended",
                Err(error) if error.kind() == io::ErrorKind::InvalidData => return NONSENSE,
                Err(_) => return "has ended",
            }
        }
    }

    /// Ends the process if it takes too long. A sleep of the PC takes none of its time.
    fn watch(&self, program: &dyn Program) {
        let mut state = self.state();
        while state.gone.is_none() {
            let Some(awaited) = state.awaited() else {
                state = self.wait(state);
                continue;
            };
            let (limit, why) = match awaited {
                Awaited::Ready => (self.limits.start, "wasn't ready in time"),
                Awaited::Answer(_) => (self.limits.command, "took too long with a command"),
                Awaited::End => (self.limits.end, "didn't end by itself"),
            };
            let still = |state: &State| state.awaited() == Some(awaited);
            state = Patience::new(limit).wait_on(&self.changed, state, still);
            if still(&state) {
                drop(state);
                program.kill();
                // Not left to the one who reads: something else may still have the pipe's other end.
                return self.give_up(why);
            }
        }
    }
}

/// The TPM of a machine in a process of its own.
pub struct TpmProcess {
    desk: Arc<Desk>,
    program: Arc<dyn Program>,
    locality: AtomicU8,
}

impl TpmProcess {
    /// Starts `program` in its jail, with the state in the file at `state`, which only that process has from then on.
    pub fn start(program: &Path, state: &Path) -> io::Result<Self> {
        let file = state_file::open_alone(state)?;
        let Started { process, requests, replies, log } = guesthouse_tpm::windows::start(program, file)?;
        Self::over(Arc::new(process), requests, replies, log, LIMITS)
    }

    /// Takes over a TPM that whoever started this process has started for it.
    pub fn adopt(handles: TpmHandles) -> io::Result<Self> {
        let TpmHandles { requests, replies, log, process } = handles;
        Self::over(Arc::new(process), requests, replies, log, LIMITS)
    }

    fn over(
        program: Arc<dyn Program>,
        mut requests: impl Write + Send + 'static,
        replies: impl Read + Send + 'static,
        log: impl Read + Send + 'static,
        limits: Limits,
    ) -> io::Result<Self> {
        let (sender, to_write) = mpsc::sync_channel::<Request>(UNREAD);
        let state = Mutex::new(State { requests: Some(sender), ..State::default() });
        let desk = Arc::new(Desk { state, changed: Condvar::new(), limits });
        // From here on dropping it ends the process.
        let tpm = Self { desk: Arc::clone(&desk), program: Arc::clone(&program), locality: AtomicU8::new(0) };

        let thread = |name: &str| std::thread::Builder::new().name(name.into());
        thread("tpm-watch").spawn({
            let (desk, program) = (Arc::clone(&desk), Arc::clone(&program));
            move || desk.watch(&*program)
        })?;
        thread("tpm-requests").spawn(move || {
            for request in to_write {
                if request.write(&mut requests).is_err() {
                    break; // The one who reads finds out why.
                }
            }
        })?;
        thread("tpm-words").spawn({
            let desk = Arc::clone(&desk);
            move || {
                pass_on(log, |line| {
                    eprintln!("guesthouse-vmm: the TPM says: {line}");
                    desk.state().words.push(line.to_owned());
                });
                desk.state().all_said = true;
                desk.changed.notify_all();
            }
        })?;
        thread("tpm-answers").spawn({
            let desk = Arc::clone(&desk);
            move || {
                let why = desk.read(replies);
                if !desk.state().ending {
                    program.kill();
                }
                desk.give_up(why);
            }
        })?;

        let mut state = desk.state();
        while !state.ready && state.gone.is_none() {
            state = desk.wait(state);
        }
        let Some(why) = state.gone.filter(|_| !state.ready) else {
            drop(state);
            return Ok(tpm);
        };
        // Its last words say more. They come through another pipe, so perhaps a little later.
        let (state, _) = desk
            .changed
            .wait_timeout_while(state, Duration::from_secs(1), |state| !state.all_said)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Err(io::Error::other(format!("the TPM's process {why}. {}", state.words.join(". "))))
    }

    fn end_deaf(&self) {
        self.program.kill();
        self.desk.give_up("reads nothing any more");
    }
}

impl TpmBackend for TpmProcess {
    /// Waits for the answer, so never on a guest's processor. It comes in any case, the process is watched.
    fn execute(&self, cmd: &[u8]) -> Vec<u8> {
        let (sender, answer) = mpsc::channel();
        self.execute_then(cmd, Box::new(move |answer| drop(sender.send(answer))));
        answer.recv().unwrap_or_else(|_| FAILURE.to_vec())
    }

    fn execute_then(&self, cmd: &[u8], answer: Answer) {
        let mut state = self.desk.state();
        // The registers take one command at a time.
        if state.running.is_none() && state.requests.is_some() {
            let number = state.last.wrapping_add(1);
            let locality = self.locality.load(Ordering::Relaxed);
            let asked = state.ask(Request::Command { number, locality, command: cmd.to_vec() });
            state.last = number;
            state.running = Some(Running { number, cancelled: false, answer });
            state.owed.push_back(number);
            drop(state);
            self.desk.changed.notify_all();
            if !asked {
                self.end_deaf();
            }
            return;
        }
        drop(state);
        answer(FAILURE.to_vec());
    }

    fn cancel(&self) {
        let mut state = self.desk.state();
        let Some(running) = &mut state.running else { return };
        if std::mem::replace(&mut running.cancelled, true) {
            return;
        }
        let number = running.number;
        let asked = state.ask(Request::Cancel { number });
        drop(state);
        if !asked {
            self.end_deaf();
        }
    }

    fn set_locality(&self, locality: u8) {
        if locality <= 4 {
            self.locality.store(locality, Ordering::Relaxed);
        }
    }

    /// Returns when the process has ended and let go of the file, which it is made to if it doesn't by itself.
    fn shutdown(&self) {
        let mut state = self.desk.state();
        state.requests = None;
        state.ending = true;
        self.desk.changed.notify_all();
        while state.gone.is_none() {
            state = self.desk.wait(state);
        }
        drop(state);
        for limit in [self.desk.limits.end, Duration::from_secs(1)] {
            let ended = Patience::new(limit).wait_for(|_| {
                let ended = self.program.has_ended();
                if !ended {
                    std::thread::sleep(Duration::from_millis(5));
                }
                ended.then_some(())
            });
            if ended.is_some() {
                return;
            }
            self.program.kill();
        }
    }

    fn saved(&self) -> bool {
        !self.desk.state().unsaved
    }

    fn reset(&self) -> io::Result<()> {
        let mut state = self.desk.state();
        // Its answer still comes, and is nobody's then.
        let lost = state.running.take();
        let asked = state.ask(Request::Reset);
        drop(state);
        drop(lost);
        if !asked {
            self.end_deaf();
        }
        let state = self.desk.state();
        if state.requests.is_some() {
            Ok(())
        } else {
            Err(io::Error::other(state.gone.unwrap_or("has ended")))
        }
    }

    fn backend_name(&self) -> &'static str {
        "TPM"
    }
}

impl Drop for TpmProcess {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests;
