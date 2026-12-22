//! Waking when the backend says work on the card has ended, through the descriptor it offers: see
//! [`guesthouse_backend::Backend::wake_descriptor`].
//!
//! The descriptor goes into the loop's wait beside the guest's channels. One that has broken, as a
//! lost card's can, reports so at every wait and would have the loop spin. That one is left out,
//! and as the backend still counts on being woken, its work is looked at at a steady pace instead.

use std::os::fd::RawFd;
use std::time::{Duration, Instant};

/// An eventfd has ordinary data. A driver's device file may report its events as priority data.
const READY: libc::c_short = libc::POLLIN | libc::POLLPRI;
const BROKEN: libc::c_short = libc::POLLERR | libc::POLLHUP | libc::POLLNVAL;
const NO_DESCRIPTOR: RawFd = -1;
/// How often to look at the work when its descriptor can't say anything.
const LOOK_EVERY: Duration = Duration::from_millis(1);
/// How long a broken descriptor is left out before one wait tries it again. A backend may have
/// closed it and opened another, and the new one can have the old one's number.
const TRY_AGAIN_AFTER: Duration = Duration::from_secs(1);

/// What the loop knows of the backend's descriptor. It is asked for before every wait, as a backend
/// may make it late, change it or take it back.
#[derive(Debug, Default)]
pub(crate) struct CardWake {
    broken: Option<BrokenDescriptor>,
}

#[derive(Debug)]
struct BrokenDescriptor {
    descriptor: RawFd,
    tried_at: Instant,
    looked_at: Option<Instant>,
}

impl CardWake {
    /// The place the offered descriptor has in the next wait. A wait skips an empty one.
    pub fn place(&mut self, offered: Option<RawFd>, now: Instant) -> libc::pollfd {
        if self.broken.as_ref().is_some_and(|broken| offered != Some(broken.descriptor)) {
            self.broken = None;
        }
        if let Some(descriptor) = offered.filter(|&descriptor| descriptor < 0) {
            self.has_broken(descriptor, now, "isn't a descriptor");
        }
        let left_out = self
            .broken
            .as_ref()
            .is_some_and(|broken| now.saturating_duration_since(broken.tried_at) < TRY_AGAIN_AFTER);
        let fd = offered.filter(|_| !left_out).unwrap_or(NO_DESCRIPTOR);
        libc::pollfd { fd, events: READY, revents: 0 }
    }

    /// Whether the backend should look at its work, after a wait that had `place` in it.
    pub fn look_after(&mut self, place: &libc::pollfd, now: Instant) -> bool {
        if place.revents & BROKEN != 0 {
            self.has_broken(place.fd, now, "reports an error or a hang-up");
        } else if place.fd >= 0 && self.broken.take().is_some() {
            log::info!("the backend's wake descriptor works again");
        }
        let woken = place.revents != 0;
        let Some(broken) = &mut self.broken else { return woken };
        let due = broken.looked_at.is_none_or(|at| now.saturating_duration_since(at) >= LOOK_EVERY);
        if woken || due {
            broken.looked_at = Some(now);
        }
        woken || due
    }

    /// How long the loop may sleep before the work needs a look, if no descriptor can wake it.
    pub fn due_in(&self, now: Instant) -> Option<Duration> {
        let broken = self.broken.as_ref()?;
        let since = broken.looked_at.map(|at| now.saturating_duration_since(at));
        Some(since.map_or(Duration::ZERO, |since| LOOK_EVERY.saturating_sub(since)))
    }

    fn has_broken(&mut self, descriptor: RawFd, now: Instant, how: &str) {
        match &mut self.broken {
            Some(broken) => broken.tried_at = now,
            None => {
                log::warn!(
                    "the backend's wake descriptor {descriptor} {how}, so its work is looked at every \
                     {LOOK_EVERY:?} instead"
                );
                self.broken = Some(BrokenDescriptor { descriptor, tried_at: now, looked_at: None });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FD: RawFd = 7;

    fn after(wake: &mut CardWake, revents: libc::c_short, now: Instant) -> bool {
        let mut place = wake.place(Some(FD), now);
        if place.fd >= 0 {
            place.revents = revents;
        }
        wake.look_after(&place, now)
    }

    #[test]
    fn ordinary_and_priority_readiness_both_wake_and_neither_breaks_it() {
        let (mut wake, now) = (CardWake::default(), Instant::now());
        for ready in [libc::POLLIN, libc::POLLPRI, libc::POLLIN | libc::POLLPRI] {
            assert_eq!(wake.place(Some(FD), now).events & ready, ready);
            assert!(after(&mut wake, ready, now));
            assert_eq!(wake.due_in(now), None);
        }
        assert!(!after(&mut wake, 0, now), "nothing ended");
    }

    #[test]
    fn a_broken_one_is_left_out_and_the_work_looked_at_every_millisecond() {
        for broken in [libc::POLLERR, libc::POLLNVAL, libc::POLLHUP, libc::POLLHUP | libc::POLLIN] {
            let (mut wake, start) = (CardWake::default(), Instant::now());
            assert!(after(&mut wake, broken, start), "what it had to say is looked at");
            assert_eq!(wake.place(Some(FD), start).fd, NO_DESCRIPTOR);
            assert_eq!(wake.due_in(start), Some(LOOK_EVERY));
            assert!(!after(&mut wake, 0, start + LOOK_EVERY / 2));
            assert!(after(&mut wake, 0, start + LOOK_EVERY));
            assert_eq!(wake.due_in(start + LOOK_EVERY), Some(LOOK_EVERY));
        }
    }

    #[test]
    fn a_broken_one_is_tried_again_after_a_second_as_its_number_may_be_a_new_ones() {
        let (mut wake, start) = (CardWake::default(), Instant::now());
        after(&mut wake, libc::POLLERR, start);
        let again = start + TRY_AGAIN_AFTER;
        assert_eq!(wake.place(Some(FD), again).fd, FD);
        after(&mut wake, libc::POLLERR, again);
        assert_eq!(wake.place(Some(FD), again).fd, NO_DESCRIPTOR, "still broken, so out for another second");
        assert!(!after(&mut wake, 0, again + TRY_AGAIN_AFTER));
        assert_eq!(wake.due_in(again + TRY_AGAIN_AFTER), None, "it works again");
    }

    #[test]
    fn a_new_descriptor_or_none_ends_the_looking() {
        for offered in [Some(FD + 1), None] {
            let (mut wake, now) = (CardWake::default(), Instant::now());
            after(&mut wake, libc::POLLHUP, now);
            assert_eq!(wake.place(offered, now).fd, offered.unwrap_or(NO_DESCRIPTOR));
            assert_eq!(wake.due_in(now), None);
        }
    }

    #[test]
    fn a_number_that_cant_be_a_descriptor_counts_as_broken() {
        let (mut wake, now) = (CardWake::default(), Instant::now());
        let place = wake.place(Some(-9), now);
        assert!(place.fd < 0);
        assert!(wake.look_after(&place, now));
        assert_eq!(wake.due_in(now), Some(LOOK_EVERY));
    }
}
