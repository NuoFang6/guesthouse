// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A trackpad's scrolling, for a helper that takes turns of less than a notch. The guest's own mouse
//! only has whole notches, three lines each, and pages jump.
use super::*;
use guesthouse_core::scroll::{Gesture, POINTS_PER_NOTCH};

/// Whether the helper of the running session takes them.
static FINE: AtomicBool = AtomicBool::new(false);
/// Turns that can still be refused. More than a moment's worth of them is not kept.
const REMEMBERED: usize = 128;
const PARTS_PER_POINT: f64 = cells::WHEEL_NOTCH as f64 / POINTS_PER_NOTCH;

/// What is left of a movement short of one part, on each axis.
#[derive(Default)]
pub(crate) struct FineWheel {
    up: f64,
    left: f64,
}

impl FineWheel {
    /// Points of a trackpad as whole parts of a notch, up and left.
    pub(crate) fn add(&mut self, dx: f64, dy: f64, gesture: Gesture) -> (i32, i32) {
        if gesture == Gesture::Start {
            *self = Self::default();
        }
        let take = |rest: &mut f64, points: f64| {
            if points.is_finite() {
                *rest += points * PARTS_PER_POINT;
            }
            let whole = rest.trunc();
            *rest -= whole;
            whole as i32
        };
        (take(&mut self.up, dy), take(&mut self.left, dx))
    }

    /// Points again, for the notches of the guest's mouse: left and up.
    pub(crate) fn points(up: i32, left: i32) -> (f64, f64) {
        (f64::from(left) / PARTS_PER_POINT, f64::from(up) / PARTS_PER_POINT)
    }
}

pub(crate) fn fine_wheel() -> bool {
    FINE.load(Ordering::Relaxed)
}

/// Hands a turn to the controller. False when it has no room.
pub(crate) fn turn_wheel(up: i32, left: i32) -> bool {
    EVENTS.get().is_some_and(|tx| tx.try_send(Event::Wheel(up, left)).is_ok())
}

/// The turns asked for in one session.
#[derive(Default)]
pub(super) struct Wheels {
    probe: Option<u64>,
    sent: VecDeque<(u64, i32, i32)>,
}

impl Wheels {
    pub(super) fn new() -> Self {
        FINE.store(false, Ordering::Relaxed);
        Self::default()
    }

    pub(super) fn probed(&mut self, n: u64) {
        self.probe = Some(n);
    }

    pub(super) fn sent(&mut self, n: u64, up: i32, left: i32) {
        if self.sent.len() == REMEMBERED {
            self.sent.pop_front();
        }
        self.sent.push_back((n, up, left));
    }

    /// Some when the answer is to one of these, with the turn that was refused, if one was.
    pub(super) fn answer(&mut self, re: u64, ok: bool) -> Option<Option<(i32, i32)>> {
        if self.probe == Some(re) {
            self.probe = None;
            FINE.store(ok, Ordering::Relaxed);
            return Some(None);
        }
        let at = self.sent.iter().position(|&(n, ..)| n == re)?;
        // No answer to the ones before it: they were taken.
        let (_, up, left) = self.sent.drain(..=at).next_back()?;
        Some((!ok).then_some((up, left)))
    }
}

impl Drop for Wheels {
    fn drop(&mut self) {
        FINE.store(false, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slow_trackpad_moves_the_page_by_every_event() {
        let mut fine = FineWheel::default();
        let turns: Vec<_> = (0..4).map(|_| fine.add(0.0, -0.5, Gesture::During).0).collect();
        assert_eq!(turns, [-2, -2, -2, -2]);
        // As far as the notches go for the same movement.
        let far: i32 = (0..300).map(|_| fine.add(0.0, 0.1, Gesture::During).0).sum();
        assert!((far - cells::WHEEL_NOTCH).abs() <= 1, "{far}");
        fine.add(0.2, 0.2, Gesture::During);
        assert_eq!(fine.add(0.1, 0.1, Gesture::Start), (0, 0), "a new gesture starts at nothing");
        assert_eq!(fine.add(f64::NAN, 1.0, Gesture::Start), (4, 0));
        assert_eq!(FineWheel::points(120, -60), (-15.0, 30.0));
    }

    #[test]
    fn a_refused_turn_comes_back_once_and_an_old_helper_gets_none() {
        let mut wheels = Wheels::new();
        wheels.probed(3);
        assert_eq!(wheels.answer(3, true), Some(None));
        assert!(fine_wheel());
        wheels.sent(5, -8, 0);
        wheels.sent(6, -9, 1);
        wheels.sent(7, -10, 0);
        assert_eq!(wheels.answer(4, false), None, "another request's");
        assert_eq!(wheels.answer(6, false), Some(Some((-9, 1))));
        assert_eq!(wheels.answer(6, false), None);
        assert_eq!(wheels.answer(7, false), Some(Some((-10, 0))));
        wheels.probed(9);
        assert_eq!(wheels.answer(9, false), Some(None));
        assert!(!fine_wheel());
    }
}
