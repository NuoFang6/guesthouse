//! Direct3D as a thread that copies has it: from its first copy until a rest, and again a while after the
//! card was lost. What went wrong with the card is known to all of a process' copies ([`Trouble`]).

use std::mem;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::super::Gpu;
use super::super::events::{Event, wait_for_any};
use super::Direct3D;

/// Without a copy for this long Direct3D goes, with all that it has open.
pub const REST: Duration = Duration::from_secs(5);
/// Where it doesn't start it isn't tried again before this.
const AFTER_A_REFUSAL: Duration = Duration::from_secs(5);
/// How long there is none after the first, the second and each further loss of the card in a row, so that the
/// card has time to recover.
const AFTER_A_LOSS: [Duration; 3] = [Duration::from_secs(1), Duration::from_secs(30), IN_A_ROW];
/// Losses that are further apart than this have nothing to do with each other.
const IN_A_ROW: Duration = Duration::from_secs(600);

/// How long the card may take for a picture and its copy together. The screen's copy has as long again to itself.
pub const PATIENCE: Duration = Duration::from_secs(2);

/// What went wrong with the card so far, for all the copies of a process.
#[derive(Default)]
pub struct Trouble {
    /// It was lost at one of Direct3D's copies, or didn't get to its end in time. The screen gets no more.
    card_failed: AtomicBool,
    /// That was one of the screen's. Nobody gets any more.
    is_spent: AtomicBool,
}

impl Trouble {
    pub fn refuses(&self, is_screen: bool) -> bool {
        self.is_spent.load(Ordering::SeqCst) || (is_screen && self.card_failed.load(Ordering::SeqCst))
    }

    pub fn card_failed(&self) {
        self.card_failed.store(true, Ordering::SeqCst);
    }

    pub fn is_spent(&self) {
        self.is_spent.store(true, Ordering::SeqCst);
    }
}

/// How a try at a copy went.
pub enum Tried<T = ()> {
    Done(T),
    /// The program is over, and the card isn't through with it.
    Left,
    /// It isn't under way, for this reason, which the next one needn't have.
    NotNow(String),
    /// It isn't under way, for this reason.
    Refused(String),
}

/// Until the copy that is under way is over, or until then, or else however long that takes. Says no if the time is
/// up or the program is `over` first.
pub fn is_through(over: &Event, end: &Event, until: Option<Instant>) -> bool {
    // Waiting fails for no reason but that the events are none, and then this is no worse off.
    while !end.is_signaled() {
        if over.is_signaled()
            || until.is_some_and(|until| until <= Instant::now())
            || wait_for_any([over, end].into_iter(), until).is_err()
        {
            return end.is_signaled();
        }
    }
    true
}

#[derive(Default)]
struct Losses {
    in_a_row: usize,
    last: Option<Instant>,
}

impl Losses {
    /// Counts one more, and says how long there is to be no copy after it.
    fn add(&mut self, now: Instant) -> Duration {
        let is_next = self.last.replace(now).is_some_and(|last| now - last < IN_A_ROW);
        self.in_a_row = if is_next { self.in_a_row + 1 } else { 0 };
        AFTER_A_LOSS[self.in_a_row.min(AFTER_A_LOSS.len() - 1)]
    }
}

pub struct Keeper {
    gpu: Arc<dyn Gpu>,
    trouble: Arc<Trouble>,
    direct3d: Option<Direct3D>,
    losses: Losses,
    not_before: Option<Instant>,
}

impl Keeper {
    pub fn new(gpu: Arc<dyn Gpu>, trouble: Arc<Trouble>) -> Self {
        Self { gpu, trouble, direct3d: None, losses: Losses::default(), not_before: None }
    }

    pub fn is_open(&self) -> bool {
        self.direct3d.is_some()
    }

    pub fn close(&mut self) {
        self.direct3d = None;
    }

    /// The one that it has, or a new one. Whoever has it says when it's to be kept again.
    pub fn take(&mut self) -> Result<Direct3D, String> {
        self.direct3d.take().map_or_else(|| self.open(), Ok)
    }

    pub fn keep(&mut self, direct3d: Direct3D) {
        self.direct3d = Some(direct3d);
    }

    fn open(&mut self) -> Result<Direct3D, String> {
        if self.not_before.is_some_and(|at| Instant::now() < at) {
            return Err("there is none for a while".into());
        }
        Direct3D::on(self.gpu.luid()).map_err(|e| {
            self.not_before = Some(Instant::now() + AFTER_A_REFUSAL);
            format!("it doesn't start in this process: {e}")
        })
    }

    /// Has a copy made, which `start` begins, and waits for its end or until the program is `over`. Not one of the
    /// screen's to the guest's pages, which has other limits.
    pub fn copy<T>(
        &mut self,
        over: &Event,
        start: impl FnOnce(&mut Direct3D, &dyn Gpu, &Event) -> Result<T, String>,
    ) -> Tried<T> {
        if self.trouble.refuses(false) {
            return Tried::NotNow("the card gets no more copies from this process".into());
        }
        let mut direct3d = match self.take() {
            Ok(direct3d) => direct3d,
            Err(why) => return Tried::NotNow(why),
        };
        let begun = Event::new().map_err(|e| e.to_string());
        let begun = begun.and_then(|end| Ok((start(&mut direct3d, &*self.gpu, &end)?, end)));
        if let Ok((_, end)) = &begun
            && !is_through(over, end, Some(Instant::now() + PATIENCE))
        {
            self.trouble.card_failed();
            if !is_through(over, end, None) {
                // The card may still read and write what this has open, so nothing may give that back.
                mem::forget(direct3d);
                return Tried::Left;
            }
        }
        if direct3d.is_lost() {
            self.trouble.card_failed();
            self.not_before = Some(Instant::now() + self.losses.add(Instant::now()));
            return Tried::NotNow("the card was lost".into());
        }
        self.keep(direct3d);
        begun.map_or_else(Tried::Refused, |(what, _)| Tried::Done(what))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_card_that_is_lost_again_and_again_is_left_alone_for_longer() {
        let mut losses = Losses::default();
        let first = Instant::now();
        let after = |losses: &mut Losses, seconds| losses.add(first + Duration::from_secs(seconds)).as_secs();
        assert_eq!([0, 2, 40, 700].map(|at| after(&mut losses, at)), [1, 30, 600, 1]);
        assert_eq!(after(&mut losses, 1299), 30);
        assert_eq!(after(&mut losses, 1900), 1);
    }
}
