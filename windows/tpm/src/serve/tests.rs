// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A VMM that keeps to the rules and one that doesn't, with a TPM whose commands take as long as they are told.

use std::io::{PipeReader, PipeWriter};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Instant;

use super::*;

/// What the TPM was asked to do.
#[derive(Debug, PartialEq)]
enum Did {
    /// The locality and the first byte after the head.
    Run(u8, u8),
    Cancelled(u8),
    Reset,
}

struct Slow {
    cancel: &'static AtomicBool,
    did: Sender<Did>,
}

/// It only ends when it is cancelled.
const LONG: u8 = 0xee;
/// It takes a while and doesn't look whether it is cancelled.
const DEAF: u8 = 0xdd;

impl Tpm for Slow {
    fn run(&mut self, locality: u8, command: &[u8]) -> Vec<u8> {
        let what = command[10];
        self.did.send(Did::Run(locality, what)).unwrap();
        if what == DEAF {
            std::thread::sleep(Duration::from_millis(300));
        }
        while what == LONG && !self.cancel.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(1));
        }
        if self.cancel.load(Ordering::Acquire) {
            self.did.send(Did::Cancelled(what)).unwrap();
        }
        answer(what)
    }

    fn reset(&mut self) {
        self.did.send(Did::Reset).unwrap();
    }

    fn saved(&self) -> bool {
        true
    }
}

fn answer(what: u8) -> Vec<u8> {
    let mut answer = vec![0x80, 1, 0, 0, 0, 11, 0, 0, 0, 0];
    answer.push(what);
    answer
}

struct Vmm {
    requests: Option<PipeWriter>,
    replies: PipeReader,
    did: Receiver<Did>,
    ended: Receiver<i32>,
    served: Receiver<io::Result<i32>>,
}

impl Vmm {
    fn new() -> Self {
        let (from_vmm, requests) = io::pipe().unwrap();
        let (replies, to_vmm) = io::pipe().unwrap();
        let (did, was_done) = channel();
        let (end, ended) = channel();
        let (returned, served) = channel();
        let cancel: &'static AtomicBool = Box::leak(Box::default());
        std::thread::spawn(move || {
            let end = move |code| end.send(code).unwrap();
            // Nobody asks in a test that is through already.
            let _ = returned.send(serve(Slow { cancel, did }, cancel, from_vmm, to_vmm, end));
        });
        let mut this = Self { requests: Some(requests), replies, did: was_done, ended, served };
        assert_eq!(this.reply(), Some(Reply::Ready));
        this
    }

    fn send(&mut self, request: Request) {
        request.write(self.requests.as_mut().unwrap()).unwrap();
    }

    fn command(&mut self, number: u32, what: u8) {
        let mut command = vec![0; 11];
        command[10] = what;
        self.send(Request::Command { number, locality: 2, command });
    }

    fn reply(&mut self) -> Option<Reply> {
        Reply::read(&mut self.replies).unwrap()
    }

    fn answered(&mut self, number: u32, what: u8) {
        let expected = Reply::Answer { number, saved: true, answer: answer(what) };
        assert_eq!(self.reply(), Some(expected));
    }

    fn did(&self, what: Did) {
        assert_eq!(self.did.recv_timeout(Duration::from_secs(20)).unwrap(), what);
    }

    /// The code the process ends with, by whichever thread is first.
    fn end(&self) -> i32 {
        let code = self.ended.recv_timeout(Duration::from_secs(20)).unwrap();
        assert_eq!(self.served.recv_timeout(Duration::from_secs(20)).unwrap().unwrap(), code);
        code
    }
}

#[test]
fn commands_are_answered_one_after_the_other() {
    let mut vmm = Vmm::new();
    for number in 1..50 {
        vmm.command(number, number as u8);
        vmm.answered(number, number as u8);
        vmm.did(Did::Run(2, number as u8));
    }
    vmm.requests = None;
    assert_eq!(vmm.end(), 0);
    assert_eq!(vmm.reply(), None);
}

#[test]
fn a_cancel_is_for_its_command_and_no_other() {
    let mut vmm = Vmm::new();
    vmm.command(1, LONG);
    vmm.did(Did::Run(2, LONG));
    // Of one that was before it, or never was.
    vmm.send(Request::Cancel { number: 0 });
    vmm.send(Request::Cancel { number: 7 });
    assert!(vmm.did.recv_timeout(Duration::from_millis(100)).is_err());
    vmm.send(Request::Cancel { number: 1 });
    vmm.did(Did::Cancelled(LONG));
    vmm.answered(1, LONG);
    // It comes too late, and the next command isn't cancelled by it.
    vmm.send(Request::Cancel { number: 1 });
    vmm.command(2, 5);
    vmm.answered(2, 5);
    vmm.did(Did::Run(2, 5));
    vmm.command(3, 6);
    vmm.answered(3, 6);
    vmm.did(Did::Run(2, 6));
}

#[test]
fn a_reset_ends_the_command_and_comes_before_the_next() {
    let mut vmm = Vmm::new();
    vmm.command(1, LONG);
    vmm.did(Did::Run(2, LONG));
    vmm.send(Request::Reset);
    vmm.did(Did::Cancelled(LONG));
    vmm.command(2, 5);
    vmm.did(Did::Reset);
    vmm.did(Did::Run(2, 5));
    vmm.answered(1, LONG);
    vmm.answered(2, 5);
    // Commands that still wait when the machine is reset again are never run, and each has its answer.
    vmm.command(3, DEAF);
    vmm.did(Did::Run(2, DEAF));
    for number in 4..100 {
        vmm.send(Request::Reset);
        vmm.command(number, 9);
    }
    vmm.did(Did::Cancelled(DEAF));
    vmm.did(Did::Reset);
    vmm.did(Did::Run(2, 9));
    vmm.answered(3, DEAF);
    for number in 4..99 {
        assert_eq!(vmm.reply(), Some(Reply::Answer { number, saved: true, answer: FAILURE.to_vec() }));
    }
    vmm.answered(99, 9);
}

#[test]
fn what_breaks_the_rules_ends_the_process() {
    let mut two_at_once = Vmm::new();
    two_at_once.command(1, LONG);
    two_at_once.did(Did::Run(2, LONG));
    two_at_once.command(2, 5);
    assert_eq!(two_at_once.end(), 1);

    let mut nonsense = Vmm::new();
    nonsense.requests.as_mut().unwrap().write_all(&[0xff; 64]).unwrap();
    assert_eq!(nonsense.end(), 1);
}

/// The process goes with the VMM, but lets a command that is being saved get through.
#[test]
fn the_end_of_the_requests_is_the_end() {
    let mut vmm = Vmm::new();
    vmm.command(1, DEAF);
    vmm.did(Did::Run(2, DEAF));
    let begin = Instant::now();
    vmm.requests = None;
    assert_eq!(vmm.end(), 0);
    vmm.did(Did::Cancelled(DEAF));
    assert!((Duration::from_millis(200)..LAST_COMMAND).contains(&begin.elapsed()), "{:?}", begin.elapsed());
}
