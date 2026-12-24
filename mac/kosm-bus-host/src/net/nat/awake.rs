// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The clock of all that the NAT keeps for the guest, on Windows: its connections, flows, lookups and pings.
//! `Instant` goes on there while the PC sleeps, and the first look after two minutes of that would find every
//! guest silent for too long. The guest slept as well, so a sleep counts as nothing. A peer that has gone
//! meanwhile is found out as at any other time, once the PC is awake. On the other systems `Instant` stands
//! still too.

use std::ops::{Add, AddAssign, SubAssign};
use std::time::Duration;
use windows_sys::Win32::System::WindowsProgramming::QueryUnbiasedInterruptTimePrecise;

const TICKS_PER_SECOND: u64 = 10_000_000;

#[cfg(test)]
thread_local! {
    static AHEAD: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Lets this clock go on, and no other one, for the rest of a test.
#[cfg(test)]
pub(super) fn go_on(by: Duration) {
    AHEAD.set(AHEAD.get() + (by.as_nanos() / 100) as u64);
}

/// A time, in Windows' ticks of 100 ns that this PC was awake.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Instant(i64);

impl Instant {
    pub(super) fn now() -> Self {
        let mut ticks = 0;
        // SAFETY: `ticks` is writable.
        unsafe { QueryUnbiasedInterruptTimePrecise(&raw mut ticks) };
        #[cfg(test)]
        let ticks = ticks + AHEAD.get();
        Self(ticks as i64)
    }

    pub(super) fn elapsed(&self) -> Duration {
        Self::now().duration_since(*self)
    }

    pub(super) fn duration_since(&self, earlier: Self) -> Duration {
        self.saturating_duration_since(earlier)
    }

    pub(super) fn saturating_duration_since(&self, earlier: Self) -> Duration {
        let ticks = u64::try_from(self.0 - earlier.0).unwrap_or(0);
        Duration::new(ticks / TICKS_PER_SECOND, (ticks % TICKS_PER_SECOND) as u32 * 100)
    }
}

impl AddAssign<Duration> for Instant {
    fn add_assign(&mut self, by: Duration) {
        self.0 += (by.as_nanos() / 100) as i64;
    }
}

#[cfg(test)]
impl Instant {
    /// It may be before the PC's start, unlike with the other clock.
    pub(super) fn checked_sub(mut self, by: Duration) -> Option<Self> {
        self -= by;
        Some(self)
    }
}

impl Add<Duration> for Instant {
    type Output = Self;

    fn add(self, by: Duration) -> Self {
        Self(self.0 + (by.as_nanos() / 100) as i64)
    }
}

/// It may be before the PC's start.
impl SubAssign<Duration> for Instant {
    fn sub_assign(&mut self, by: Duration) {
        self.0 -= (by.as_nanos() / 100) as i64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn while_the_pc_is_awake_it_goes_like_any_other() {
        let (mut ours, theirs) = (Instant::now(), std::time::Instant::now());
        std::thread::sleep(Duration::from_millis(300));
        let (ours_went, theirs_went) = (ours.elapsed(), theirs.elapsed());
        // The limit is for a busy PC, which may stop this thread between the two.
        assert!(
            ours_went.abs_diff(theirs_went) < Duration::from_millis(200),
            "{ours_went:?}, {theirs_went:?}"
        );
        ours -= Duration::from_secs(100_000_000);
        assert!(ours.elapsed() >= Duration::from_secs(100_000_000));
    }
}
