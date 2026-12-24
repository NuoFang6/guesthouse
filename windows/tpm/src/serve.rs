// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Takes the VMM's requests and gives them to the TPM.
//!
//! One thread reads and one runs the TPM, so that a command which takes long can be cancelled, and the process
//! ends soon after the VMM does.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use guesthouse_tpm::wire::{FAILURE, Reply, Request};

/// How long a command may go on when nobody waits for its answer any more. One that is being saved gets
/// through, which spares the next start a doubtful state.
const LAST_COMMAND: Duration = Duration::from_secs(2);

/// What there is to serve.
pub trait Tpm {
    fn run(&mut self, locality: u8, command: &[u8]) -> Vec<u8>;
    fn reset(&mut self);
    /// Whether everything the guest was told is on the disk.
    fn saved(&self) -> bool;
}

struct Command {
    number: u32,
    locality: u8,
    command: Vec<u8>,
}

#[derive(Default)]
struct Waiting {
    /// The commands that a reset came before. They are still to be answered, before anything else is done.
    lost: VecDeque<u32>,
    /// Comes before the command.
    reset: bool,
    command: Option<Command>,
    /// The command the TPM is at.
    running: Option<u32>,
    /// The command nobody wants any more.
    cancelled: Option<u32>,
    /// Nothing more will come, and the process ends with this code.
    over: Option<i32>,
}

struct Desk {
    waiting: Mutex<Waiting>,
    changed: Condvar,
    /// What the TPM looks at while a command runs.
    cancel: &'static AtomicBool,
}

enum Work {
    Lost(u32),
    Reset,
    Command(Command),
    Over(i32),
}

impl Desk {
    fn waiting(&self) -> MutexGuard<'_, Waiting> {
        self.waiting.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// False if the VMM doesn't keep to the rule that it sends a command once the one before has its answer or
    /// is lost in a reset. So no more than one ever waits here.
    fn take_in(&self, request: Request) -> bool {
        let mut waiting = self.waiting();
        match request {
            Request::Command { number, locality, command } => {
                let one_runs = waiting.running.is_some() && !waiting.reset;
                if one_runs || waiting.command.is_some() {
                    return false;
                }
                waiting.command = Some(Command { number, locality, command });
            }
            Request::Cancel { number } => {
                waiting.cancelled = Some(number);
                if waiting.running == Some(number) {
                    self.cancel.store(true, Ordering::Release);
                }
            }
            Request::Reset => {
                waiting.reset = true;
                if let Some(lost) = waiting.command.take() {
                    waiting.lost.push_back(lost.number);
                }
                if waiting.running.is_some() {
                    self.cancel.store(true, Ordering::Release);
                }
            }
        }
        self.changed.notify_all();
        true
    }

    fn next(&self) -> Work {
        let mut waiting = self.waiting();
        loop {
            if let Some(code) = waiting.over {
                return Work::Over(code);
            }
            if let Some(number) = waiting.lost.pop_front() {
                return Work::Lost(number);
            }
            if std::mem::take(&mut waiting.reset) {
                return Work::Reset;
            }
            if let Some(command) = waiting.command.take() {
                waiting.running = Some(command.number);
                let cancelled = waiting.cancelled == Some(command.number);
                self.cancel.store(cancelled, Ordering::Release);
                return Work::Command(command);
            }
            waiting = self.changed.wait(waiting).unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }

    fn done(&self) {
        self.waiting().running = None;
        self.changed.notify_all();
    }

    /// No more work. Returns when the command that runs is through, or has had its time.
    fn close(&self, code: i32) {
        let mut waiting = self.waiting();
        waiting.over = Some(code);
        self.cancel.store(true, Ordering::Release);
        self.changed.notify_all();
        let running = |waiting: &mut Waiting| waiting.running.is_some();
        drop(self.changed.wait_timeout_while(waiting, LAST_COMMAND, running));
    }
}

/// Says that the TPM is ready, and then serves it until the requests end. Then `end` gets the process's exit code,
/// and has to end it: a command that never comes back may still be running. If this returns first, it's with the same
/// code.
pub fn serve(
    mut tpm: impl Tpm,
    cancel: &'static AtomicBool,
    requests: impl Read + Send + 'static,
    mut replies: impl Write,
    end: impl FnOnce(i32) + Send + 'static,
) -> io::Result<i32> {
    let desk = Arc::new(Desk { waiting: Mutex::default(), changed: Condvar::new(), cancel });
    let reader = Arc::clone(&desk);
    std::thread::Builder::new().name("requests".into()).spawn(move || {
        let code = read(&reader, requests);
        reader.close(code);
        end(code);
    })?;
    Reply::Ready.write(&mut replies)?;
    loop {
        match desk.next() {
            Work::Lost(number) => {
                Reply::Answer { number, saved: tpm.saved(), answer: FAILURE.to_vec() }.write(&mut replies)?;
            }
            Work::Reset => tpm.reset(),
            Work::Command(Command { number, locality, command }) => {
                let answer = tpm.run(locality, &command);
                let saved = tpm.saved();
                desk.done();
                Reply::Answer { number, saved, answer }.write(&mut replies)?;
            }
            Work::Over(code) => return Ok(code),
        }
    }
}

/// Takes in all requests. Returns how the process should end.
fn read(desk: &Desk, mut requests: impl Read) -> i32 {
    loop {
        match Request::read(&mut requests) {
            Ok(Some(request)) => {
                if !desk.take_in(request) {
                    eprintln!("guesthouse-tpm: the VMM sent a command before the one before had its answer");
                    return 1;
                }
            }
            Ok(None) => return 0,
            Err(error) => {
                eprintln!("guesthouse-tpm: {error}");
                return 1;
            }
        }
    }
}

#[cfg(test)]
mod tests;
