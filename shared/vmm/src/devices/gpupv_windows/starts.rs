// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The line in which the guest's programs wait for the start of their processes. Windows does a part of that for one
//! at a time anyway, and a program that waited there could not be told that nobody wants it any more. Here it leaves
//! at once, so whoever ends all programs waits for one start at most, however many there were to come.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

/// Those that may wait at a time, with the one that is started. No PC has so many programs that begin to use the card
/// in the same few seconds, and the guest may have only twice as many in all.
pub const MOST_WAITING: usize = 128;

#[derive(Default)]
pub struct Starts(Mutex<Line>);

#[derive(Default)]
struct Line {
    /// Places that somebody has, in the line or on the way to it.
    taken: usize,
    /// One is being started.
    is_busy: bool,
    /// How many ever were.
    #[cfg(test)]
    begun: usize,
    waiting: VecDeque<Arc<Condvar>>,
}

impl Line {
    fn call_next(&self) {
        if let Some(next) = self.waiting.front().filter(|_| !self.is_busy) {
            next.notify_all();
        }
    }
}

impl Starts {
    fn line(&self) -> MutexGuard<'_, Line> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A place for one more, if there is one.
    pub fn place(self: &Arc<Self>) -> Option<Place> {
        let mut line = self.line();
        if line.taken >= MOST_WAITING {
            return None;
        }
        line.taken += 1;
        Some(Place(Caller { starts: Arc::clone(self), called: Arc::default() }))
    }

    #[cfg(test)]
    pub fn taken(&self) -> usize {
        self.line().taken
    }

    #[cfg(test)]
    pub fn begun(&self) -> usize {
        self.line().begun
    }
}

/// Has the one in a place look whether it's still wanted.
#[derive(Clone)]
pub struct Caller {
    starts: Arc<Starts>,
    called: Arc<Condvar>,
}

impl Caller {
    pub fn look_again(&self) {
        // Locked, so that it doesn't come between its last look and its wait.
        let _line = self.starts.line();
        self.called.notify_all();
    }
}

/// It's free again when this is dropped.
pub struct Place(Caller);

impl Place {
    pub fn caller(&self) -> Caller {
        self.0.clone()
    }

    /// Waits behind all that came before. It's `None` once nobody wants it any more.
    pub fn turn(self, is_wanted: impl Fn() -> bool) -> Option<Turn> {
        let Caller { starts, called } = self.caller();
        let is_it = |one: &Arc<Condvar>| Arc::ptr_eq(one, &called);
        let mut line = starts.line();
        line.waiting.push_back(Arc::clone(&called));
        loop {
            if !is_wanted() {
                line.waiting.retain(|one| !is_it(one));
                line.call_next();
                return None;
            }
            if !line.is_busy && line.waiting.front().is_some_and(is_it) {
                line.waiting.pop_front();
                line.is_busy = true;
                #[cfg(test)]
                {
                    line.begun += 1;
                }
                return Some(Turn(self));
            }
            line = called.wait(line).unwrap_or_else(|e| e.into_inner());
        }
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.0.starts.line().taken -= 1;
    }
}

/// While this is there, no other is started. Nothing is locked meanwhile, so the others can still leave.
pub struct Turn(Place);

impl Drop for Turn {
    fn drop(&mut self) {
        let mut line = self.0.0.starts.line();
        line.is_busy = false;
        line.call_next();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::channel;
    use std::thread;
    use std::time::{Duration, Instant};

    use super::*;

    const PATIENCE: Duration = Duration::from_secs(30);

    fn wait_for(starts: &Starts, what: impl Fn(&Line) -> bool) {
        let until = Instant::now() + PATIENCE;
        while !what(&starts.line()) {
            assert!(Instant::now() < until, "it never comes to that");
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn they_go_one_after_the_other_and_without_those_that_nobody_wants() {
        const COUNT: usize = 8;
        let starts = Arc::new(Starts::default());
        let first = starts.place().unwrap().turn(|| true).unwrap();
        let wanted: Arc<[AtomicBool; COUNT]> = Arc::new([const { AtomicBool::new(true) }; COUNT]);
        let (tell, told) = channel();
        let mut callers = Vec::new();
        let threads: Vec<_> = (0..COUNT)
            .map(|at| {
                let (place, wanted, tell) = (starts.place().unwrap(), Arc::clone(&wanted), tell.clone());
                callers.push(place.caller());
                let waits = thread::spawn(move || {
                    let turn = place.turn(|| wanted[at].load(Ordering::Relaxed));
                    tell.send((at, turn.is_some())).unwrap();
                });
                wait_for(&starts, |line| line.waiting.len() == at + 1);
                waits
            })
            .collect();
        // The first of the line, one in it and the last, while nobody else moves.
        for gone in [0, 4, 7] {
            wanted[gone].store(false, Ordering::Relaxed);
            callers[gone].look_again();
            assert_eq!(told.recv_timeout(PATIENCE), Ok((gone, false)));
        }
        wait_for(&starts, |line| line.taken == COUNT + 1 - 3);
        drop(first);
        let rest: Vec<_> = (0..COUNT - 3).map(|_| told.recv_timeout(PATIENCE).unwrap()).collect();
        assert_eq!(rest, [1, 2, 3, 5, 6].map(|at| (at, true)));
        threads.into_iter().for_each(|one| one.join().unwrap());
        assert_eq!(starts.taken(), 0);
    }

    #[test]
    fn only_so_many_have_a_place() {
        let starts = Arc::new(Starts::default());
        let mut places: Vec<_> = std::iter::from_fn(|| starts.place()).take(MOST_WAITING + 1).collect();
        assert_eq!(places.len(), MOST_WAITING);
        // One that is started has its place until that is done.
        let turn = places.pop().unwrap().turn(|| true).unwrap();
        assert!(starts.place().is_none());
        drop(turn);
        assert!(starts.place().is_some());
    }
}
