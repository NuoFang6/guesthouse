// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A program whose graphics driver gives its devices up again and again.
//!
//! The card did nothing wrong then, so the guest keeps it. But something doesn't work for that program, and each new
//! start costs the PC time.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// So many within this time are too many. One that can't draw at all starts over about once a second.
pub const MOST: usize = 8;
const WINDOW: Duration = Duration::from_secs(60);

#[derive(Default)]
pub struct GaveUp(VecDeque<Instant>);

impl GaveUp {
    /// Notes one, and says whether it's the one that is too many.
    pub fn note(&mut self, now: Instant) -> bool {
        while self.0.front().is_some_and(|&one| now.saturating_duration_since(one) > WINDOW) {
            self.0.pop_front();
        }
        self.0.push_back(now);
        self.0.len() == MOST
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_many_within_a_minute_are_too_many() {
        let start = Instant::now();
        let mut slow = GaveUp::default();
        assert!((0..100).all(|one| !slow.note(start + Duration::from_secs(10 * one))));
        let mut quick = GaveUp::default();
        let noted: Vec<_> =
            (0..MOST as u64).map(|one| quick.note(start + Duration::from_secs(one))).collect();
        assert_eq!(noted.iter().position(|&too_many| too_many), Some(MOST - 1));
    }
}
