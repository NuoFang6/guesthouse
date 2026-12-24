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
}
