// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The clock of the connections with the guest, on Windows. `Instant` goes on there while the PC sleeps, and
//! the first look after two minutes of that would find every guest silent for too long and cut all its
//! connections. The guest slept as well. On the other systems `Instant` stands still too.

use std::ops::{AddAssign, SubAssign};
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
#[derive(Clone, Copy, Debug)]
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
        let ticks = u64::try_from(Self::now().0 - self.0).unwrap_or(0);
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
