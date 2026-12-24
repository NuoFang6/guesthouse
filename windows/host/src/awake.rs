//! Time as a guest has it. Windows' clock goes on while this PC sleeps, and a guest stands still then, so a time that
//! a guest is given for something can't be read from the clock alone.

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

#[cfg(test)]
mod tests {
    use super::*;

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
