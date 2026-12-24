// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What the process that starts programs has seen of the card, asked for again and again. It asks Windows, which this
//! one can't once it has confined itself.

use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

use guesthouse_gpupv::resets::TooMany;
use guesthouse_gpupv::starter::{Looked, UNCOUNTED};

/// So many turns without an answer mean that none will come. The starter may be about to start a program, which takes
/// a while on a PC that has too much to do.
pub const MOST_TURNS: u32 = 40;
/// What lies between two answers counts for no more than this. Nobody has seen what was then: the PC may have slept.
const BETWEEN_LOOKS: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Found {
    Nothing,
    /// The card had to be reset too often.
    TooMany(TooMany),
    /// Nobody has counted the card's resets for too long. It's said once.
    Uncounted,
    /// The starter doesn't answer any more.
    Silence,
}

#[derive(Default)]
pub struct Looks {
    waits: Option<Receiver<Looked>>,
    /// How many there were since the last answer.
    turns: u32,
    answered: Option<Instant>,
    /// How often Windows had said its count then.
    times: u64,
    /// For how long it has said none since.
    uncounted: Duration,
}

impl Looks {
    /// Takes a turn, which never waits. `ask` asks the starter, and `saw` gets what it says.
    pub fn next(
        &mut self,
        now: Instant,
        ask: impl FnOnce() -> Option<Receiver<Looked>>,
        saw: impl FnOnce(Looked),
    ) -> Found {
        let answer = self.waits.as_ref().map(Receiver::try_recv);
        if !matches!(answer, Some(Err(TryRecvError::Empty))) {
            self.waits = ask();
        }
        match answer {
            Some(Ok(looked)) => {
                self.turns = 0;
                let found = self.note(&looked, now);
                saw(looked);
                found
            }
            _ if self.turns >= MOST_TURNS => Found::Silence,
            _ => {
                self.turns += 1;
                Found::Nothing
            }
        }
    }

    fn note(&mut self, looked: &Looked, now: Instant) -> Found {
        let last = self.answered.replace(now).unwrap_or(now);
        let passed = now.saturating_duration_since(last).min(BETWEEN_LOOKS);
        if let Some(too_many) = looked.too_many {
            return Found::TooMany(too_many);
        }
        // Before the first program nobody asks Windows.
        if looked.times == 0 || std::mem::replace(&mut self.times, looked.times) != looked.times {
            self.uncounted = Duration::ZERO;
            return Found::Nothing;
        }
        let was_late = self.uncounted >= UNCOUNTED;
        self.uncounted += passed;
        if !was_late && self.uncounted >= UNCOUNTED { Found::Uncounted } else { Found::Nothing }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;

    use super::*;

    /// Turns of a second each, at which the starter has these counts.
    fn found(looks: &mut Looks, start: Instant, from: u64, counts: &[u64]) -> Vec<Found> {
        let turn = |(second, &times): (u64, &u64)| {
            let (say, says) = channel();
            say.send(Looked { times, ..Looked::default() }).unwrap();
            looks.waits = Some(says);
            looks.next(start + Duration::from_secs(second), || None, drop)
        };
        (from..).zip(counts).map(turn).collect()
    }

    #[test]
    fn a_count_that_stands_still_is_noticed_once() {
        let (start, mut looks) = (Instant::now(), Looks::default());
        assert_eq!(found(&mut looks, start, 0, &[0; 30]), [Found::Nothing; 30], "no program is there yet");
        assert_eq!(found(&mut looks, start, 30, &[1, 1, 2, 3, 3]), [Found::Nothing; 5]);
        let late = found(&mut looks, start, 35, &[3; 20]);
        assert_eq!(late.iter().filter(|&&one| one == Found::Uncounted).count(), 1);
        assert_eq!(late.iter().position(|&one| one == Found::Uncounted), Some(8));
        // It may happen again.
        assert_eq!(found(&mut looks, start, 55, &[4; 11])[10], Found::Uncounted);
        // The PC has slept.
        assert_eq!(found(&mut looks, start, 66, &[5])[0], Found::Nothing);
        assert_eq!(found(&mut looks, start, 10_000, &[5])[0], Found::Nothing);
    }

    #[test]
    fn a_starter_that_never_answers_is_noticed() {
        let (now, mut looks) = (Instant::now(), Looks::default());
        let (_say, says) = channel();
        let mut says = Some(says);
        for _ in 0..MOST_TURNS {
            assert_eq!(looks.next(now, || says.take(), drop), Found::Nothing);
        }
        assert_eq!(looks.next(now, || None, drop), Found::Silence);
        // One that can't be asked any more, and hasn't ended.
        let mut looks = Looks::default();
        for _ in 0..MOST_TURNS {
            assert_eq!(looks.next(now, || None, drop), Found::Nothing);
        }
        assert_eq!(looks.next(now, || None, drop), Found::Silence);
    }

    #[test]
    fn what_was_seen_is_passed_on() {
        let (now, mut looks, mut seen) = (Instant::now(), Looks::default(), None);
        let (say, says) = channel();
        looks.waits = Some(says);
        let too_many = Some(TooMany::InAll);
        let looked = Looked { times: 1, too_many, memory: vec![(7, Some(9)), (8, None)] };
        say.send(looked.clone()).unwrap();
        let found = looks.next(now, || None, |looked| seen = Some(looked));
        assert_eq!((found, seen), (Found::TooMany(TooMany::InAll), Some(looked)));
    }
}
