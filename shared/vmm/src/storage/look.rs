// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The thread of a disk's queue looks for the guest's next request for a moment before it goes to sleep. The guest
//! needn't tell it about one until then.
//!
//! What a guest tells a device leaves the guest for this process, which on Windows takes longer than a small read.
//! A guest that reads one piece after the other has the next request there a few microseconds after the last answer.
//!
//! The hypervisor could wake the thread without an exit, by an event it signals itself, but a guest that signals fast
//! can keep our process from ending that way. After 1,000 signals that nobody had taken,
//! `WHvDeleteNotificationPort` did not return, and after 100,000 rings of a doorbell the process hung in the kernel at
//! its end, and could not be killed. So nothing of a disk's is registered there.

use std::hint::spin_loop;
use std::time::{Duration, Instant};

/// Only where it was measured. On the other hosts the threads sleep at once, and the devices offer the guest nothing
/// new.
pub(crate) const LOOKS: bool = cfg!(windows);

/// Linux, reading 4 KiB after 4 KiB, took 22 µs for each at best, with everything that belongs to it.
const TIME: Duration = Duration::from_micros(50);

/// So many times it goes to sleep at once, at most, after it has looked for nothing again and again.
const MOST_LEFT_OUT: u32 = 31;

/// For one thread and its queue.
#[derive(Default)]
pub(crate) struct Look {
    /// Up to where requests had been taken when it looked last.
    at: u16,
    left_out: u32,
    leave_out: u32,
}

impl Look {
    /// Looks until `there` finds something, for [`TIME`] at most, and returns whether it did. It doesn't look twice
    /// at the same place, so a guest that says there is something when there isn't can't keep it busy, and an idle
    /// one costs nothing.
    pub(crate) fn out(&mut self, at: u16, there: impl Fn() -> bool) -> bool {
        if !LOOKS || at == self.at {
            return false;
        }
        self.at = at;
        if self.left_out < self.leave_out {
            self.left_out += 1;
            return false;
        }
        self.left_out = 0;
        let started = Instant::now();
        loop {
            if there() {
                self.leave_out = 0;
                return true;
            }
            if started.elapsed() >= TIME {
                // Requests that come one by one with a pause between them aren't worth it.
                self.leave_out = (2 * self.leave_out + 1).min(MOST_LEFT_OUT);
                return false;
            }
            spin_loop();
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use std::cell::Cell;

    use super::*;

    #[test]
    fn it_ends_soon_and_is_left_out_more_and_more_while_nothing_comes() {
        let mut look = Look::default();
        let looked = Cell::new(0);
        let mut looks_of = |requests: std::ops::Range<u16>| {
            looked.set(0);
            for at in requests {
                let before = Cell::new(true);
                assert!(!look.out(at, || {
                    looked.set(looked.get() + u32::from(before.replace(false)));
                    false
                }));
            }
            looked.get()
        };
        // Once, and then after 1, 3, 7, 15 and 31 that it has left out.
        assert_eq!(looks_of(1..64), 6);
        assert_eq!(looks_of(64..64 + 320), 10);
        let started = Instant::now();
        assert!(!Look::default().out(1, || false));
        assert!(started.elapsed() >= TIME);
    }

    #[test]
    fn it_looks_every_time_while_that_finds_something_but_only_once_at_a_place() {
        let mut look = Look::default();
        assert!(!look.out(0, || true), "nothing has been taken yet");
        for at in 1..100 {
            assert!(look.out(at, || true));
            assert!(!look.out(at, || true));
        }
        assert!(!look.out(100, || false));
        assert!(!look.out(101, || true), "left out");
        assert!(look.out(102, || true));
        assert!(look.out(103, || true));
    }
}
