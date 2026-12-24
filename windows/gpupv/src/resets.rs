//! When the card had to be reset too often. The VMM goes by this, and the starter does so too, for whatever may become
//! of the VMM.

use std::collections::VecDeque;
use std::fmt;
use std::time::{Duration, Instant};

/// So many failures of the card within this time are too many.
const MOST: usize = 2;
const WINDOW: Duration = Duration::from_secs(60);
/// So many are too many in all, for as long as the VMM is there. It's an estimate that leaves room for one now and
/// then.
const MOST_IN_ALL: usize = 10;

/// What was too many. It's written as it's said to the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TooMany {
    WithinAMinute,
    InAll,
}

impl TooMany {
    /// What the starter ends with for it. Nothing else ends it with this.
    pub fn code(self) -> u32 {
        match self {
            Self::WithinAMinute => 0x6755,
            Self::InAll => 0x6756,
        }
    }

    pub fn of_code(code: u32) -> Option<Self> {
        [Self::WithinAMinute, Self::InAll].into_iter().find(|one| one.code() == code)
    }
}

impl fmt::Display for TooMany {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WithinAMinute => write!(f, "{MOST} times within a minute"),
            Self::InAll => write!(f, "{MOST_IN_ALL} times in all"),
        }
    }
}

#[derive(Default)]
pub struct Failures {
    lately: VecDeque<Instant>,
    in_all: usize,
}

impl Failures {
    /// Notes so many at once, and says what was too many about that.
    pub fn note(&mut self, now: Instant, count: usize) -> Option<TooMany> {
        while self.lately.front().is_some_and(|&one| now.saturating_duration_since(one) > WINDOW) {
            self.lately.pop_front();
        }
        self.lately.extend(std::iter::repeat_n(now, count.min(MOST)));
        self.in_all = self.in_all.saturating_add(count);
        if self.lately.len() >= MOST {
            return Some(TooMany::WithinAMinute);
        }
        (self.in_all >= MOST_IN_ALL).then_some(TooMany::InAll)
    }
}

/// What Windows' count of the card's resets says over time.
#[derive(Default)]
pub struct Counted {
    /// What it was when it was last asked.
    last: Option<u32>,
    /// Since when it says no count, and whether it was said that this is too long.
    uncounted: Option<(Instant, bool)>,
    failures: Failures,
}

impl Counted {
    /// Takes the count, or why there is none. What it was at first has nothing to do with the guest. `say` is for the
    /// log.
    pub fn next(&mut self, count: Result<u32, &str>, now: Instant, say: impl Fn(&str)) -> Option<TooMany> {
        let count = match count {
            Ok(count) => count,
            Err(why) => {
                if self.uncounted.is_none() {
                    self.uncounted = Some((now, false));
                    say(&format!(
                        "resets of the graphics card can't be counted: {why}. Until they can be, no more programs of \
                         the guest get to it"
                    ));
                }
                return None;
            }
        };
        let before = self.last.replace(count);
        if self.uncounted.take().is_some() || before.is_none() {
            say(&format!("the graphics card had {count} resets so far"));
        }
        // It starts again from nothing if the card's driver does.
        let more = before.map_or(0, |before| count.checked_sub(before).unwrap_or(count));
        if more == 0 {
            return None;
        }
        say(&format!("Windows had to reset the graphics card, {count} times so far"));
        self.failures.note(now, more as usize)
    }

    /// Whether Windows has said its count, and did so when it was last asked.
    pub fn is_counting(&self) -> bool {
        self.last.is_some() && self.uncounted.is_none()
    }

    /// Whether there has been no count for so long. It's said once.
    pub fn is_too_late(&mut self, now: Instant, limit: Duration) -> bool {
        let Some((since, was_said)) = &mut self.uncounted else { return false };
        let is_late = now.saturating_duration_since(*since) >= limit;
        is_late && !std::mem::replace(was_said, is_late)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn after(start: Instant, seconds: u64) -> Instant {
        start + Duration::from_secs(seconds)
    }

    #[test]
    fn two_failures_within_a_minute_are_too_many() {
        let (start, mut failures) = (Instant::now(), Failures::default());
        assert_eq!(failures.note(start, 1), None);
        assert_eq!(failures.note(after(start, 61), 1), None, "the first is too long ago");
        assert_eq!(failures.note(after(start, 100), 1), Some(TooMany::WithinAMinute));
        assert_eq!(Failures::default().note(start, 2), Some(TooMany::WithinAMinute), "two at once");
    }

    #[test]
    fn only_what_windows_counts_from_now_on_matters() {
        let start = Instant::now();
        let next = |counted: &mut Counted, count, seconds| {
            counted.next(Ok(count), after(start, seconds), |_| {}).is_some()
        };
        let mut counted = Counted::default();
        assert!(!next(&mut counted, 7, 0) && !next(&mut counted, 7, 1) && !next(&mut counted, 8, 2));
        assert!(next(&mut counted, 9, 9));

        let mut counted = Counted::default();
        assert!(!next(&mut counted, 0, 0) && next(&mut counted, 2, 1), "two at once");

        let mut counted = Counted::default();
        assert!(!next(&mut counted, 5, 0));
        assert!(!next(&mut counted, 0, 1), "the driver was started again");
        assert!(!next(&mut counted, 1, 2));
        assert!(next(&mut counted, 2, 3));
    }

    /// Failures count, however far apart they are.
    #[test]
    fn failures_that_are_far_apart_count_in_all() {
        let (start, mut failures, mut counted) = (Instant::now(), Failures::default(), Counted::default());
        assert_eq!(counted.next(Ok(0), start, |_| {}), None);
        for count in 1..10 {
            let now = after(start, count * 61);
            assert_eq!(failures.note(now, 1), None, "after {count}");
            assert_eq!(counted.next(Ok(count as u32), now, |_| {}), None, "after {count}");
        }
        let now = after(start, 10 * 61);
        assert_eq!(failures.note(now, 1), Some(TooMany::InAll));
        assert_eq!(counted.next(Ok(10), now, |_| {}), Some(TooMany::InAll));
    }

    #[test]
    fn without_a_count_the_programs_go_on_for_a_moment_only() {
        let (start, limit) = (Instant::now(), Duration::from_secs(10));
        let mut counted = Counted::default();
        let next = |counted: &mut Counted, count, seconds| counted.next(count, after(start, seconds), |_| {});
        assert!(!counted.is_counting() && !counted.is_too_late(start, limit), "nobody has asked");
        next(&mut counted, Ok(3), 0);
        assert!(counted.is_counting());
        next(&mut counted, Err("no"), 0);
        next(&mut counted, Err("no"), 5);
        assert!(!counted.is_counting() && !counted.is_too_late(after(start, 5), limit));
        assert!(counted.is_too_late(after(start, 10), limit));
        assert!(!counted.is_too_late(after(start, 20), limit), "it was said");
        // What happened meanwhile counts, and the next time it isn't too late right away.
        assert_eq!(next(&mut counted, Ok(4), 20), None);
        assert!(counted.is_counting());
        next(&mut counted, Err("no"), 30);
        assert!(!counted.is_too_late(after(start, 30), limit));
        assert_eq!(next(&mut counted, Ok(5), 40), Some(TooMany::WithinAMinute));
    }

    #[test]
    fn what_the_starter_ends_with_says_what_was_too_many() {
        for one in [TooMany::WithinAMinute, TooMany::InAll] {
            assert_eq!(TooMany::of_code(one.code()), Some(one));
        }
        assert_eq!(TooMany::of_code(0), None);
    }
}
