use std::io::{PipeReader, PipeWriter};

use guesthouse_messages::wire::{put_u32, set_u32, u32_at, u64_at};
use guesthouse_messages::{Command, HEADER_SIZE};

use super::*;
use crate::driver::SharedKind;
use crate::link::Behind;
use crate::program::Limits;
use crate::standin::{PLACE, PLACELESS};
use crate::{Place, ProgramId, Vendor};

/// A process, on a thread of the test's, with the VMM's ends of its pipes.
struct Process {
    to: PipeWriter,
    from: PipeReader,
    thread: thread::JoinHandle<io::Result<()>>,
    number: u64,
}

impl Process {
    fn start(vendor: Vendor) -> Self {
        let (input, to) = io::pipe().unwrap();
        let (mut from, output) = io::pipe().unwrap();
        let thread = thread::spawn(move || serve(input, output));
        assert!(!wait_for_jail(&mut from).unwrap().container, "it's a thread of this test's");
        let mut process = Self { to, from, thread, number: 0 };
        let program = ProgramId(0x40);
        let which = Which { kernel: Kernel::StandIn, vendor, at: None };
        process.send(&ToProgram::Start(Start {
            which,
            program,
            is_32_bit: false,
            limits: Limits::default(),
            memory: None,
        }));
        let FromProgram::Ready { card: text, own, shared } = process.next() else { panic!("it isn't ready") };
        assert_eq!((own, shared), crate::standin::MEMORY);
        assert_eq!(text.contains("only tried on one card"), vendor == Vendor::Nvidia, "{text}");
        process
    }

    fn send(&mut self, packet: &ToProgram) {
        pipe::send(&mut self.to, &packet.encode()).unwrap();
    }

    /// What it says next, but for the accounts: it gets whatever it wants.
    fn next(&mut self) -> FromProgram {
        loop {
            match FromProgram::read(&mut self.from).unwrap().expect("a packet") {
                FromProgram::Take { number, amount, .. } => {
                    self.send(&ToProgram::Taken { number, amount: Some(amount) });
                }
                FromProgram::GiveBack { .. } => {}
                other => return other,
            }
        }
    }

    fn message(&mut self, command: Command, words: &[u32]) {
        let mut bytes = vec![0; HEADER_SIZE];
        set_u32(&mut bytes, 8, 0x40);
        set_u32(&mut bytes, 16, command.to_wire());
        words.iter().for_each(|&word| put_u32(&mut bytes, word));
        self.number += 1;
        let (number, share_by) = (self.number, 0x100);
        self.send(&ToProgram::Message { number, linux: false, share_by, given: None, bytes });
    }

    fn answer(&mut self) -> (Vec<u8>, Sharing) {
        match self.next() {
            FromProgram::Answer { number, sharing, bytes } if number == self.number => (bytes, sharing),
            other => panic!("{other:?}"),
        }
    }

    fn end(self) -> io::Result<()> {
        drop(self.to);
        self.thread.join().unwrap()
    }
}

/// What a process says that is only to try a card. It has ended then.
fn tried(at: Option<Place>) -> FromProgram {
    let (input, mut to) = io::pipe().unwrap();
    let (mut from, output) = io::pipe().unwrap();
    let thread = thread::spawn(move || serve(input, output));
    wait_for_jail(&mut from).unwrap();
    let which = Which { kernel: Kernel::StandIn, vendor: Vendor::Amd, at };
    pipe::send(&mut to, &ToProgram::Try(which).encode()).unwrap();
    let said = FromProgram::read(&mut from).unwrap().expect("an answer");
    thread.join().unwrap().unwrap();
    assert_eq!(FromProgram::read(&mut from).unwrap(), None, "it says no more");
    said
}

#[test]
fn a_card_is_tried_by_a_process_that_does_nothing_else() {
    for at in [None, Some(PLACE)] {
        let said = tried(at);
        assert!(matches!(&said, FromProgram::Ready { card, .. } if card.contains("at 03:00.0")), "{said:?}");
    }
    for (at, why) in [
        (Place { bus: 11, device: 0, function: 0 }, "no AMD graphics at 0b:00.0, but at 03:00.0"),
        (PLACELESS, "at a place that Windows doesn't say"),
    ] {
        let said = tried(Some(at));
        assert!(matches!(&said, FromProgram::Failed(said) if said.contains(why)), "{said:?}");
    }
}

#[test]
fn what_a_program_shows_is_answered_while_it_is_busy_with_the_message() {
    for vendor in [Vendor::Amd, Vendor::Nvidia] {
        let mut process = Process::start(vendor);
        process.message(Command::CreateDevice, &[0]);
        let device = u32_at(&process.answer().0, 0).unwrap();
        // A fence that is shared.
        let mut words = [0; 24];
        (words[0], words[2], words[3]) = (device, 5, 0x3);
        process.message(Command::CreateSyncObject, &words);
        let FromProgram::Show { number, address, bytes, writable } = process.next() else {
            panic!("no show")
        };
        assert_eq!((address % 0x1000, bytes, writable), (0, 0x1000, false));
        process.send(&ToProgram::Shown { number, at: Some(0x8_0000_0000) });
        let (answer, sharing) = process.answer();
        assert_eq!(u64_at(&answer, 16), Ok(0x8_0000_0000));
        let Sharing::Offered(Shared { handle, kind: SharedKind::MonitoredFence }, behind) = sharing else {
            panic!("{sharing:?}")
        };
        assert_eq!(behind, Behind::default());
        drop(own(handle));

        process.message(Command::DestroyProcess, &[]);
        let FromProgram::Hide { number, at: 0x8_0000_0000 } = process.next() else { panic!("no hide") };
        process.send(&ToProgram::Hidden { number });
        assert_eq!(process.next(), FromProgram::LetGo(0x100));
        assert_eq!(process.answer().0[..4], [0; 4]);
        process.end().unwrap();
    }
}

#[test]
fn a_process_ends_when_the_pipe_does_even_in_the_middle_of_a_question() {
    let mut process = Process::start(Vendor::Amd);
    process.message(Command::CreateDevice, &[0]);
    let device = u32_at(&process.answer().0, 0).unwrap();
    process.message(Command::CreatePagingQueue, &[device, 0]);
    let FromProgram::Show { .. } = process.next() else { panic!("no show") };
    process.end().unwrap();
}

#[test]
fn what_makes_no_sense_ends_the_process() {
    let mut process = Process::start(Vendor::Amd);
    process.to.write_all(&[0xFF; 64]).unwrap();
    assert!(process.end().is_err());
    let (input, to) = io::pipe().unwrap();
    drop(to);
    assert!(serve(input, io::sink()).is_err());
}

#[test]
fn a_process_is_found_behind_the_noise_of_a_test_harness() {
    let mut noisy = b"\nrunning 1 test\n".to_vec();
    let jail = Jail { container: true, ..Jail::of_this_process() };
    say_hello(&mut noisy, jail).unwrap();
    noisy.push(7);
    let mut from = &noisy[..];
    assert_eq!(wait_for_jail(&mut from).unwrap(), jail);
    assert_eq!(from, [7]);
    let mut without = HELLO.to_vec();
    without.extend(FromProgram::Ready { card: "a card".into(), own: 0, shared: 0 }.encode());
    assert!(wait_for_jail(&mut &without[..]).is_err(), "it has to say what its jail is");
    assert!(wait_for_jail(&mut io::repeat(b'x')).is_err());
}
