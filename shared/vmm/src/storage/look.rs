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
#[cfg(test)]
use std::sync::atomic::{AtomicBool, AtomicU32};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::mem::GuestMemory;

/// Only where it was measured. On the other hosts the threads sleep at once, and the devices offer the guest nothing
/// new.
pub(crate) const LOOKS: bool = cfg!(windows);

/// Linux, reading 4 KiB after 4 KiB, took 22 µs for each at best, with everything that belongs to it.
const TIME: Duration = Duration::from_micros(50);

/// What it saves to find something. To be told is an exit of the guest, which took 31 µs, and a thread that wakes up.
const SAVED: Duration = Duration::from_micros(30);

/// So many times it goes to sleep at once, at most, after it has looked for nothing again and again.
const MOST_LEFT_OUT: u32 = 31;

/// How far the looks of a machine may get ahead of a single processor that did them all, so that several queues can
/// look at the same time for a moment.
const AHEAD: Duration = Duration::from_millis(1);

/// What the looks of all queues of one machine have cost, beyond what they have saved. However many queues there are,
/// that is one processor's time at most: when it is used up, their threads go to sleep without a look. Looks that find
/// something soon cost nothing, as the guest and its disks would need more of the PC without them.
pub(crate) struct Looks {
    since: Instant,
    /// When a single processor would have been done with all of it, in nanoseconds after `since`.
    done: AtomicU64,
    /// Whether each look goes on for a minute, how often one found something, and how often a thread went to sleep
    /// instead.
    #[cfg(test)]
    patient: AtomicBool,
    #[cfg(test)]
    pub(crate) found: AtomicU32,
    #[cfg(test)]
    pub(crate) gave_up: AtomicU32,
}

impl Default for Looks {
    fn default() -> Self {
        Self {
            since: Instant::now(),
            done: AtomicU64::new(0),
            #[cfg(test)]
            patient: AtomicBool::new(false),
            #[cfg(test)]
            found: AtomicU32::new(0),
            #[cfg(test)]
            gave_up: AtomicU32::new(0),
        }
    }
}

impl Looks {
    fn now(&self) -> Duration {
        self.since.elapsed()
    }

    /// How long one look goes on.
    fn time(&self) -> Duration {
        #[cfg(test)]
        if self.patient.load(Ordering::SeqCst) {
            return Duration::from_secs(60);
        }
        TIME
    }

    /// From now on the looks find what comes however busy the PC is.
    #[cfg(all(test, windows))]
    pub(crate) fn be_patient(&self) {
        self.patient.store(true, Ordering::SeqCst);
    }

    fn has_time(&self, now: Duration) -> bool {
        Duration::from_nanos(self.done.load(Ordering::Relaxed)) <= now + AHEAD
    }

    /// Somebody has looked for `took`, until `now`, and found something or not.
    fn add(&self, now: Duration, took: Duration, found: bool) {
        let cost = if found { took.saturating_sub(SAVED) } else { took }.as_nanos() as u64;
        let from = now.saturating_sub(took).as_nanos() as u64;
        let after = |done: u64| Some(done.max(from) + cost);
        let _ = self.done.try_update(Ordering::Relaxed, Ordering::Relaxed, after);
    }
}

/// For one thread and its queue.
#[derive(Default)]
pub(crate) struct Look {
    /// Up to where requests had been taken when it looked last.
    at: u16,
    left_out: u32,
    leave_out: u32,
}

impl Look {
    /// Looks at `index`, where the guest writes how far it is, until `there` says that this is something new, for
    /// [`TIME`] at most. Returns whether it did. `at` is up to where requests have been taken. It doesn't look twice
    /// at the same place, so a guest that says there is something when there isn't can't keep it busy, and an idle
    /// one costs nothing.
    pub(crate) fn out(
        &mut self,
        mem: &GuestMemory,
        index: u64,
        at: u16,
        there: impl Fn(u16) -> bool,
    ) -> bool {
        if !LOOKS || at == self.at {
            return false;
        }
        self.at = at;
        let found = self.finds(mem, index, there);
        #[cfg(test)]
        (if found { &mem.looks.found } else { &mem.looks.gave_up }).fetch_add(1, Ordering::SeqCst);
        found
    }

    fn finds(&mut self, mem: &GuestMemory, index: u64, there: impl Fn(u16) -> bool) -> bool {
        if self.left_out < self.leave_out {
            self.left_out += 1;
            return false;
        }
        let started = mem.looks.now();
        if !mem.looks.has_time(started) {
            return false;
        }
        let Some(index) = mem.u16_at(index) else { return false };
        let time = mem.looks.time();
        let mut took = Duration::ZERO;
        let found = loop {
            if there(u16::from_le(index.load(Ordering::Relaxed))) {
                break true;
            }
            took = mem.looks.now() - started;
            if took >= time {
                break false;
            }
            spin_loop();
        };
        // More than its time is what Windows gave the processor to somebody else for.
        mem.looks.add(started + took, took.min(time), found);
        self.left_out = 0;
        self.leave_out = leave_out(self.leave_out, found.then(|| took >= time * 4 / 5));
        found
    }
}

/// How many times to go to sleep at once, when it was `before`, after a look that found something late or not, or
/// found nothing.
fn leave_out(before: u32, found_late: Option<bool>) -> u32 {
    match found_late {
        Some(false) => 0,
        // That took about as much of a processor as being told and woken does, so not every time.
        Some(true) => (before / 2).max(1),
        // Requests that come one by one with a pause between them aren't worth it.
        None => (2 * before + 1).min(MOST_LEFT_OUT),
    }
}

#[cfg(all(test, windows))]
pub(crate) mod tests {
    use std::cell::Cell;

    use super::*;
    use crate::layout::host_page_size;

    fn ram() -> GuestMemory {
        GuestMemory::new_shm(0, host_page_size()).unwrap()
    }

    /// Whether two threads of ours run at the same time. Where the PC has no processor for the second, a guest does
    /// nothing while we look, and no look finds anything.
    pub(crate) fn two_run_at_once() -> bool {
        const TURNS: u32 = 200;
        let (turn, over) = (AtomicU32::new(0), AtomicBool::new(false));
        let wait_for = |wanted: u32| {
            while turn.load(Ordering::Acquire) != wanted && !over.load(Ordering::Acquire) {
                spin_loop();
            }
        };
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for nth in 0..TURNS {
                    wait_for(2 * nth + 1);
                    turn.fetch_add(1, Ordering::AcqRel);
                }
            });
            turn.store(1, Ordering::Release);
            // It has begun with this one.
            wait_for(2);
            let started = Instant::now();
            for nth in 1..TURNS {
                turn.fetch_add(1, Ordering::AcqRel);
                while turn.load(Ordering::Acquire) != 2 * nth + 2 {
                    if started.elapsed() > TIME * TURNS {
                        over.store(true, Ordering::Release);
                        return false;
                    }
                    spin_loop();
                }
            }
            true
        })
    }

    #[test]
    fn it_ends_soon_and_is_left_out_more_and_more_while_nothing_comes() {
        let mem = ram();
        let mut look = Look::default();
        let looked = Cell::new(0);
        let mut looks_of = |requests: std::ops::Range<u16>| {
            looked.set(0);
            for at in requests {
                let before = Cell::new(true);
                assert!(!look.out(&mem, 0, at, |_| {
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
        assert!(!Look::default().out(&mem, 0, 1, |_| false));
        assert!(started.elapsed() >= TIME);
        assert!(mem.looks.done.load(Ordering::Relaxed) >= TIME.as_nanos() as u64, "that costs something");
    }

    #[test]
    fn it_looks_every_time_while_that_finds_something_but_only_once_at_a_place() {
        let mem = ram();
        let mut look = Look::default();
        assert!(!look.out(&mem, 0, 0, |_| true), "nothing has been taken yet");
        for at in 1..100u16 {
            mem.write_bytes(0, &(at + 1).to_le_bytes()).unwrap();
            assert!(look.out(&mem, 0, at, |index| index == at + 1));
            assert!(!look.out(&mem, 0, at, |_| true));
        }
        assert!(!look.out(&mem, 0, 100, |_| false));
        assert!(!look.out(&mem, 0, 101, |_| true), "left out");
        assert!(look.out(&mem, 0, 102, |_| true));
        assert!(look.out(&mem, 0, 103, |_| true));
        assert!(!look.out(&mem, host_page_size() as u64, 104, |_| true), "there is no RAM");
    }

    #[test]
    fn a_find_after_a_long_wait_does_not_make_up_for_what_came_too_late() {
        let late = Some(true);
        assert_eq!(leave_out(MOST_LEFT_OUT, Some(false)), 0);
        assert_eq!([31, 15, 7, 3, 1, 0].map(|before| leave_out(before, late)), [15, 7, 3, 1, 1, 1]);
        assert_eq!([0, 1, 3, 15, 31].map(|before| leave_out(before, None)), [1, 3, 7, 31, 31]);

        let mem = ram();
        for _ in 0..200 {
            let (mut look, first) = (Look::default(), Cell::new(true));
            // Now and then the PC makes it too late.
            let found = look.out(&mem, 0, 1, |_| {
                let started = Instant::now();
                while first.get() && started.elapsed() < TIME * 4 / 5 {
                    spin_loop();
                }
                !first.replace(false)
            });
            assert!(!found || !look.out(&mem, 0, 2, |_| true), "left out");
        }
    }

    #[test]
    fn all_queues_together_cost_one_processor_at_most() {
        const QUEUES: u32 = 8;
        // How much of a second they looked, when each would look for `each` of every 50 µs.
        let looked = |each: Duration, found: bool| {
            let (looks, mut looked) = (Looks::default(), Duration::ZERO);
            for turn in 0..1_000_000 / 50 {
                let now = Duration::from_micros(50 * turn);
                // At the same time, so none of them knows yet of the others.
                let ready = (0..QUEUES).filter(|_| looks.has_time(now)).count() as u32;
                (0..ready).for_each(|_| looks.add(now + each, each, found));
                looked += each * ready;
            }
            looked.as_secs_f64()
        };
        let is_about = |looked: f64, wanted: f64| {
            assert!((wanted * 0.95..wanted * 1.05).contains(&looked), "{looked} instead of {wanted}");
        };
        let late = Duration::from_micros(45);
        is_about(looked(late, false), 1.0);
        // A third of these is what they cost.
        is_about(looked(late, true), 3.0);
        // What costs less than there is, and what costs nothing, is not held back.
        is_about(looked(Duration::from_micros(5), false), 0.8);
        is_about(looked(SAVED, true), 8.0 * 0.6);

        let mem = ram();
        mem.looks.add(Duration::from_secs(60), Duration::from_secs(60), false);
        assert!(!Look::default().out(&mem, 0, 1, |_| true), "the others have used up the time");
    }
}
