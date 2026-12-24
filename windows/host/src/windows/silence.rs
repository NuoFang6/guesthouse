//! For how long an installer has said nothing.
//!
//! The clock goes on while the PC sleeps, and the guest doesn't. So whoever waits looks here again and again, and after
//! a gap between two looks the time begins anew.

use std::time::{Duration, Instant};

/// Longer than one look takes, also at a machine that is slow to answer.
const GAP: Duration = Duration::from_secs(10);

pub(super) struct Silence {
    since: Instant,
    looked: Instant,
}

impl Silence {
    pub(super) fn from(start: Instant) -> Self {
        Self { since: start, looked: start }
    }

    /// How long it has lasted at `now`, which is this look.
    pub(super) fn lasts(&mut self, now: Instant) -> Duration {
        if now.duration_since(self.looked) > GAP {
            self.since = now;
        }
        self.looked = now;
        now.duration_since(self.since)
    }

    /// Something that long before the last look has the time begin anew. If it was before the PC slept, that has
    /// already done so.
    pub(super) fn was_broken(&mut self, ago: Duration) {
        if let Some(at) = self.looked.checked_sub(ago) {
            self.since = self.since.max(at);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_time_that_the_pc_slept_does_not_count() {
        let second = Duration::from_secs(1);
        let mut now = Instant::now();
        let mut silence = Silence::from(now);
        for looks in 1..=290 {
            now += second;
            assert_eq!(silence.lasts(now), second * looks);
        }
        // A look that took long is no sleep.
        now += GAP;
        assert_eq!(silence.lasts(now), second * 300);
        now += Duration::from_secs(3600);
        assert_eq!(silence.lasts(now), Duration::ZERO);
        now += second;
        assert_eq!(silence.lasts(now), second);
    }

    #[test]
    fn it_begins_anew_at_the_last_key_but_not_at_one_from_before_a_sleep() {
        let second = Duration::from_secs(1);
        let start = Instant::now();
        let mut silence = Silence::from(start);
        assert_eq!(silence.lasts(start + second * 9), second * 9);
        silence.was_broken(second * 4);
        assert_eq!(silence.lasts(start + second * 10), second * 5);
        // Then the PC sleeps for an hour.
        let woke = start + second * 3610;
        assert_eq!(silence.lasts(woke), Duration::ZERO);
        assert_eq!(silence.lasts(woke + second * 5), second * 5);
        silence.was_broken(second * 3610);
        assert_eq!(silence.lasts(woke + second * 6), second * 6);
    }
}
