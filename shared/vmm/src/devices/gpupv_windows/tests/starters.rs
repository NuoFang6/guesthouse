// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What the process that starts programs sees of the card, on which Windows counts what a test wants. The programs are
//! as they always are.

use std::io;
use std::sync::atomic::AtomicU32;

use guesthouse_gpupv::counts;
use guesthouse_gpupv::starter::{Arguments, UNCOUNTED, run_with};

use super::unruly::guest_with;
use super::*;
use crate::devices::gpupv_windows::program::MOST_LOOKS;

/// The card is reset too often.
const FAULTY: &str = "programs-of-a-faulty-card";
/// Windows says its count no more.
const SILENT: &str = "programs-of-a-silent-card";
/// The same, but it doesn't come back from the question.
const STUCK: &str = "programs-of-a-stuck-card";
/// Each process has much more of the card's memory than it has asked for. Not from the first moment, as one may take
/// longer to start than the VMM puts up with that.
const FULL: &str = "programs-of-a-full-card";

/// So often it's asked for a process' memory before anything happens. That is for each of them twice a second, and by
/// then the guest sees memory of two.
const HEALTHY: u32 = 20;

/// Its count is good whatever becomes of the programs, so they start for a card that isn't there too.
pub const COUNTED: &str = "programs-of-a-card-that-is-counted";

struct Card {
    is: &'static str,
    asked: AtomicU32,
}

impl counts::Card for Card {
    fn resets(&self) -> Result<u32, String> {
        let is_ill = self.asked.load(Ordering::Relaxed) >= HEALTHY;
        match self.is {
            FAULTY if is_ill => Ok(9),
            SILENT if is_ill => Err("a test wants that".into()),
            STUCK if is_ill => loop {
                thread::park();
            },
            _ => Ok(3),
        }
    }

    fn memory_of(&self, _: BorrowedHandle<'_>) -> Result<u64, String> {
        let is_ill = self.asked.fetch_add(1, Ordering::Relaxed) >= HEALTHY;
        Ok(if self.is == FULL && is_ill { 9 << 30 } else { 0 })
    }
}

/// Is the starter of these programs.
pub fn run(programs: &str) -> io::Result<()> {
    let right = screens_copier::right();
    let (programs, copier) = programs.split_once(AND_COPIER).unwrap_or((programs, &right));
    let starts = |program| Arguments { program: arguments(program), copier: arguments(copier) };
    match [FAULTY, SILENT, STUCK, FULL, COUNTED].into_iter().find(|&one| one == programs) {
        Some(is) => run_with(starts(GPU_PROGRAM), |_| Box::new(Card { is, asked: AtomicU32::new(0) })),
        None => guesthouse_gpupv::starter::run(starts(programs)),
    }
}

/// A guest that sees memory of two programs, once it sees nothing any more. Neither may have ended before.
fn sees_nothing_in_the_end(card: &'static str) -> Guest {
    let guest = guest_with(card, MOST_LOOKS);
    for program in [guest.program(), guest.program()] {
        guest.fence(program, guest.device(program));
    }
    assert_ne!(guest.mapped.count(), 0);
    let until = Instant::now() + UNCOUNTED + PATIENCE;
    while guest.mapped.count() > 0 {
        assert!(Instant::now() < until, "the guest still has the card");
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(guest.mapped.late.load(Ordering::Relaxed), 0, "their processes had ended before");
    guest
}

/// The memory that it sees is theirs, and there for as long as they are.
#[test]
fn the_guest_loses_sight_of_its_programs_before_they_end_for_a_card_that_was_reset_too_often() {
    let guest = sees_nothing_in_the_end(FAULTY);
    let common = guest.card.programs.common();
    assert!(common.brake.is_on());
    assert_eq!(guest.ask(0, &Message::new(Command::CreateDevice).u32(0, 0)), [0; 4]);
    let until = Instant::now() + PATIENCE;
    while common.starter.code().is_none() {
        assert!(Instant::now() < until, "what started them is still there");
        thread::sleep(Duration::from_millis(1));
    }
    guest.is_at_rest();
}

/// The guest restarts just as its memory is taken out, or while that can't be done. Its next kernel may run only once
/// nothing is left, and gets no program.
#[test]
fn a_guest_that_restarts_as_it_loses_the_card_waits_until_all_is_out() {
    for stuck in [false, true] {
        let guest = guest_with(FAULTY, MOST_LOOKS);
        for program in [guest.program(), guest.program()] {
            let device = guest.device(program);
            for _ in 0..4 {
                guest.fence(program, device);
            }
        }
        let mapped = &guest.mapped;
        let shown = mapped.count();
        mapped.slow.store(true, Ordering::Relaxed);
        mapped.stuck.store(stuck, Ordering::Relaxed);
        let until = Instant::now() + PATIENCE;
        while mapped.count() == shown && mapped.refused.load(Ordering::Relaxed) == 0 {
            assert!(Instant::now() < until, "nobody takes it out");
            thread::sleep(Duration::from_millis(1));
        }
        assert_ne!(mapped.count(), 0, "it was too fast for this test");
        guest.card.channels.iter().for_each(|channel| channel.on_reset());
        if stuck {
            guest.card.wait_at_rest(Duration::from_millis(500)).unwrap_err();
            assert_eq!(mapped.count(), shown);
            mapped.stuck.store(false, Ordering::Relaxed);
        }
        guest.is_at_rest();
        if !stuck {
            assert_eq!(mapped.late.load(Ordering::Relaxed), 0, "their processes had ended before");
        }
        // The next kernel makes room for the card as ever.
        guest.open();
        assert_eq!(guest.ask(0, &Message::new(Command::CreateProcess)), [0; 4]);
        assert_eq!(guest.ask(0, &Message::new(Command::CreateDevice).u32(0, 0)), [0; 4]);
        guest.is_at_rest();
    }
}

/// They may start again once it does, so the guest hasn't lost the card for good.
#[test]
fn the_guest_loses_sight_of_its_programs_before_they_end_as_nobody_counts_resets() {
    for card in [SILENT, STUCK] {
        let guest = sees_nothing_in_the_end(card);
        assert!(!guest.card.programs.common().brake.is_on(), "{card}");
        assert_eq!(guest.ask(0, &Message::new(Command::CreateDevice).u32(0, 0)), [0; 4], "{card}");
        guest.is_at_rest();
    }
}

/// The VMM can't ask Windows for this once it has confined itself, so the starter does.
#[test]
fn a_program_with_more_of_the_cards_memory_than_it_asked_for_is_ended() {
    let guest = guest_with(FULL, 8);
    let one = guest.program();
    let device = guest.device(one);
    let number = guest.card.process_number(ProgramId(one)).unwrap();
    let common = guest.card.programs.common();
    let until = Instant::now() + PATIENCE;
    let mut seen = None;
    while guest.status(one, &Message::new(Command::DestroyDevice).u32(0, 0)) != Status::UNSUCCESSFUL {
        seen = seen.or(common.starter.memory_of(number).flatten().filter(|&bytes| bytes != 0));
        assert!(Instant::now() < until, "device {device:#x} is still there");
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(seen, Some(9 << 30));
    assert!(!common.brake.is_on());
    guest.end(one);
    guest.is_at_rest();
}
