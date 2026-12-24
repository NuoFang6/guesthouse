//! Time without a sleep of this PC. Windows' clock goes on while the PC sleeps, and guests and programs stand still
//! then, so a time that they are given for something can't be read from the clock alone.
//!
//! [`Awake`] is for who looks at several things in turn, and [`Patience`] for who waits for one.

use std::sync::{Condvar, MutexGuard};
use std::time::{Duration, Instant};

/// How much one gap between two looks counts at most. Whoever waits for a guest looks a few times a second, so a
/// longer gap is a sleep of this PC, or a PC so busy that the guest gets little done either.
const LONGEST_GAP: Duration = Duration::from_secs(1);

/// Adds up the time between looks.
pub struct Awake {
    looked: Option<Instant>,
    so_far: Duration,
    longest_gap: Duration,
}

impl Default for Awake {
    fn default() -> Self {
        Self { looked: None, so_far: Duration::ZERO, longest_gap: LONGEST_GAP }
    }
}

impl Awake {
    /// Counts each gap whole, for what has to be done by a time of the clock whatever the guest got done.
    pub fn by_the_clock() -> Self {
        Self { longest_gap: Duration::MAX, ..Self::default() }
    }

    /// How much time has gone by since the first look. `now` is this one.
    pub fn look(&mut self, now: Instant) -> Duration {
        let gap = self.looked.replace(now).map_or(Duration::ZERO, |last| now.saturating_duration_since(last));
        self.so_far += gap.min(self.longest_gap);
        self.so_far
    }
}

/// The longest that [`Patience`] waits without a look at the clock. No wait counts for more than it was to take.
const LOOK: Duration = Duration::from_millis(250);

/// The time that something is waited for at most, over one wait or several.
pub struct Patience<C = fn() -> Instant> {
    left: Duration,
    clock: C,
}

impl Patience {
    pub fn new(time: Duration) -> Self {
        Self::by(Instant::now, time)
    }
}

impl<C: Fn() -> Instant> Patience<C> {
    /// By a clock of a test's own.
    pub fn by(clock: C, time: Duration) -> Self {
        Self { left: time, clock }
    }

    pub fn left(&self) -> Duration {
        self.left
    }

    /// Has `wait` wait until it gives something, each time for as long as it's told at most. `None` once the time is
    /// up. It's called once in any case.
    pub fn wait_for<T>(&mut self, mut wait: impl FnMut(Duration) -> Option<T>) -> Option<T> {
        loop {
            let (look, began) = (LOOK.min(self.left), (self.clock)());
            let found = wait(look);
            self.count(look, began);
            if found.is_some() || self.left.is_zero() {
                return found;
            }
        }
    }

    /// Waits on `changed` while `open` holds. It may still hold once the time is up.
    pub fn wait_on<'a, T>(
        &mut self,
        changed: &Condvar,
        mut state: MutexGuard<'a, T>,
        open: impl Fn(&T) -> bool,
    ) -> MutexGuard<'a, T> {
        while open(&state) && !self.left.is_zero() {
            let (look, began) = (LOOK.min(self.left), (self.clock)());
            state = changed.wait_timeout(state, look).unwrap_or_else(|poisoned| poisoned.into_inner()).0;
            self.count(look, began);
        }
        state
    }

    fn count(&mut self, look: Duration, began: Instant) {
        self.left -= (self.clock)().saturating_duration_since(began).min(look);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::sync::Mutex;

    const HOUR: Duration = Duration::from_secs(3600);

    /// The PC sleeps for an hour between any two looks at it.
    fn sleepy() -> impl Fn() -> Instant {
        let (started, looks) = (Instant::now(), Cell::new(0));
        move || {
            looks.set(looks.get() + 1);
            started + HOUR * looks.get()
        }
    }

    #[test]
    fn a_sleep_takes_no_more_from_a_wait_than_the_wait_was_to_take() {
        let mut patience = Patience::by(sleepy(), LOOK * 5 / 2);
        let mut waits = Vec::new();
        let found = patience.wait_for(|look| {
            waits.push(look);
            None::<()>
        });
        assert_eq!((found, waits), (None, vec![LOOK, LOOK, LOOK / 2]));

        let mut patience = Patience::by(sleepy(), LOOK * 10);
        let mut tries = 0;
        let mut third = || {
            tries += 1;
            (tries % 3 == 0).then_some(tries)
        };
        // Both are of the same time.
        assert_eq!(patience.wait_for(|_| third()), Some(3));
        assert_eq!(patience.wait_for(|_| third()), Some(6));
        assert_eq!(patience.left, LOOK * 4);
    }

    #[test]
    fn a_state_is_waited_for_until_it_changes_or_the_time_is_up() {
        let (state, changed) = (Mutex::new(0), Condvar::new());
        let mut patience = Patience::by(sleepy(), LOOK * 2);
        let still = patience.wait_on(&changed, state.lock().unwrap(), |state| *state == 0);
        assert_eq!((*still, patience.left), (0, Duration::ZERO));
        drop(still);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(LOOK * 2);
                *state.lock().unwrap() = 1;
                changed.notify_all();
            });
            let mut patience = Patience::by(sleepy(), HOUR);
            assert_eq!(*patience.wait_on(&changed, state.lock().unwrap(), |state| *state == 0), 1);
            assert!(patience.left > HOUR / 2);
        });
    }

    #[test]
    fn without_any_time_there_is_still_one_try() {
        assert_eq!(Patience::new(Duration::ZERO).wait_for(Some), Some(Duration::ZERO));
        assert_eq!(Patience::new(Duration::ZERO).wait_for(|_| None::<()>), None);
    }

    #[test]
    fn a_long_gap_counts_as_a_second() {
        let (mut awake, mut clock, started) = (Awake::default(), Awake::by_the_clock(), Instant::now());
        let at = |millis| started + Duration::from_millis(millis);
        for (now, so_far) in [(0, 0), (200, 200), (1200, 1200), (3_600_000, 2200), (3_600_200, 2400)] {
            assert_eq!(awake.look(at(now)), Duration::from_millis(so_far), "at {now} ms");
            assert_eq!(clock.look(at(now)), Duration::from_millis(now), "by the clock");
        }
    }
}
