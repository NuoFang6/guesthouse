// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! How often a guest can have its TPM's state written to the host's disk.
//!
//! Each change a guest makes in its TPM is written and flushed before it is answered, and a guest can make
//! thousands of them a second, day and night. The host's SSD would be worn out in months. A TPM in a chip has
//! the same worry about its own memory, and slows down or answers `TPM_RC_NV_RATE`. Not every guest tries again
//! after that answer, so here a save waits instead, and only once a guest has used up what it has in hand.

use std::time::{Duration, Instant};

/// Saves that don't wait. Starting a guest takes a handful, and setting up BitLocker or Windows Hello a few
/// dozen.
const IN_HAND: u32 = 512;
pub(super) struct Pace {
    /// One more is in hand after this long. It is also the longest that a command of the guest's takes longer. What
    /// comes together in a day has to be so little that an SSD bears it for many years.
    each: Duration,
    in_hand: u32,
    /// Up to when what came in was counted. It is in the future while a save waits.
    counted: Instant,
}

impl Pace {
    pub(super) fn new(now: Instant, each: Duration) -> Self {
        Self { each, in_hand: IN_HAND, counted: now }
    }

    /// How long the next save has to wait.
    pub(super) fn next(&mut self, now: Instant) -> Duration {
        let came = now.saturating_duration_since(self.counted).as_millis() / self.each.as_millis();
        let missing = IN_HAND - self.in_hand;
        if came >= u128::from(missing) {
            (self.in_hand, self.counted) = (IN_HAND, now);
        } else {
            // Fewer than are missing, so it fits.
            self.in_hand += came as u32;
            self.counted += self.each * came as u32;
        }
        if self.in_hand > 0 {
            self.in_hand -= 1;
            return Duration::ZERO;
        }
        self.counted += self.each;
        self.counted.saturating_duration_since(now)
    }

    /// As after a guest that has saved a lot.
    #[cfg(any(test, feature = "test-disk"))]
    pub(super) fn use_up(&mut self) {
        (self.in_hand, self.counted) = (0, Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EACH: Duration = Duration::from_millis(250);

    #[test]
    fn a_guest_that_saves_all_day_is_held_to_a_few_a_second() {
        let start = Instant::now();
        let (mut now, mut pace) = (start, Pace::new(start, EACH));
        let day = Duration::from_secs(24 * 3600);
        let mut saves = 0u32;
        while now < start + day {
            let wait = pace.next(now);
            assert!(wait <= EACH, "{wait:?}");
            // The save itself takes a moment too.
            now += wait + Duration::from_micros(300);
            saves += 1;
        }
        let most = IN_HAND + (day.as_millis() / EACH.as_millis()) as u32 + 1;
        assert!((most - 10..=most).contains(&saves), "{saves}, not about {most}");
    }

    #[test]
    fn what_a_guest_does_in_earnest_never_waits() {
        let start = Instant::now();
        let mut pace = Pace::new(start, EACH);
        // All at once, then a rest that brings half of it back, and no more than there was at first.
        for _ in 0..IN_HAND {
            assert_eq!(pace.next(start), Duration::ZERO);
        }
        assert_eq!(pace.next(start), EACH);
        let later = start + EACH * (IN_HAND / 2 + 1);
        for _ in 0..IN_HAND / 2 {
            assert_eq!(pace.next(later), Duration::ZERO);
        }
        assert!(pace.next(later) > Duration::ZERO);
        let much_later = later + EACH * (10 * IN_HAND);
        for _ in 0..IN_HAND {
            assert_eq!(pace.next(much_later), Duration::ZERO);
        }
        assert_eq!(pace.next(much_later), EACH);
    }
}
