// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Takes the card from a guest whose work hangs it.
//!
//! A guest may bring about only a few resets of the card, within a minute and in all. After that it gets the card back
//! only with a new VMM, and not by a restart of its own.
//!
//! It's counted in two ways. Windows has a number for the card's resets, which counts those that the PC's own programs
//! bring about too. The process that starts programs looks at that, and is asked about it from here. While Windows
//! doesn't say its number, it starts none. And each program's process says when Windows stopped its work. That is
//! counted here.
//!
//! The guest sees memory of its programs' processes, and that is there for as long as they are. So it's taken out of the
//! guest first, and then they end.
//!
//! The guest loses the card too when the PC is nearly out of memory, whoever has it, so that the PC goes on.

use std::io;
use std::sync::{Condvar, Mutex, MutexGuard, Weak};
use std::thread;
use std::time::{Duration, Instant};

use guesthouse_gpupv::resets::{Failures, TooMany};

use super::looks::{Found, Looks};
use super::programs::Programs;

/// How often the starter is asked what it has seen, and it's looked how much memory the PC has left.
pub const LOOK_EVERY: Duration = Duration::from_millis(500);
/// How often it's tried again to take their memory out of the guest, when Windows refuses that.
const HIDE_AGAIN: Duration = Duration::from_secs(1);
/// With less left for all programs of the PC, it's nearly out of memory. It's an estimate: enough for the others to
/// go on until the guest's programs have ended, and so little that a PC in use hardly ever gets there. A paging file
/// that may grow does so long before.
const LEAST_LEFT: u64 = 512 << 20;
/// So many looks one after the other have to find that.
const LOOKS_SHORT: u32 = 4;

#[derive(Default)]
struct State {
    failures: Failures,
    /// How many looks one after the other found the PC nearly out of memory.
    short: u32,
    /// Nobody could say how much is left, and the log has that.
    is_unknown: bool,
    on: bool,
}

#[derive(Default)]
pub struct Brake {
    state: Mutex<State>,
    put_on: Condvar,
}

impl Brake {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The guest has lost the card.
    pub fn is_on(&self) -> bool {
        self.state().on
    }

    /// Windows stopped a program's work.
    pub fn work_failed(&self, now: Instant) {
        let too_many = self.state().failures.note(now, 1);
        if let Some(how_many) = too_many {
            self.put_on(&failed(how_many));
        }
    }

    /// The process that starts programs has ended with this code, and all programs with it.
    fn starter_ended(&self, code: u32) {
        self.put_on(&TooMany::of_code(code).map_or_else(
            || format!("the process that starts programs for the graphics card ended with {code:#x}"),
            failed,
        ));
    }

    /// How much memory Windows can still give to all programs of the PC, in bytes, or why nobody knows.
    fn memory_left(&self, left: io::Result<u64>) {
        let mut state = self.state();
        let left = match left {
            Ok(left) => left,
            Err(why) => {
                state.short = 0;
                if !std::mem::replace(&mut state.is_unknown, true) {
                    eprintln!("guesthouse-vmm: Windows doesn't say how much memory the PC has left: {why}");
                }
                return;
            }
        };
        state.short = if left < LEAST_LEFT { state.short + 1 } else { 0 };
        let is_short = state.short >= LOOKS_SHORT;
        drop(state);
        if is_short {
            let left = left >> 20;
            self.put_on(&format!(
                "the PC had only {left} MiB of memory left while the guest used the graphics card"
            ));
        }
    }

    fn put_on(&self, why: &str) {
        let was_on = std::mem::replace(&mut self.state().on, true);
        if !was_on {
            // The app knows this line by how it ends, and shows the user what is before that. Where it finds "of
            // memory left" there, it also says what helps.
            eprintln!("guesthouse-vmm: {why}. The guest has lost it, until its VMM is started again");
            self.put_on.notify_all();
        }
    }

    /// Waits for the guest to lose the card, and says whether it has.
    fn wait(&self, limit: Duration) -> bool {
        let waited = self.put_on.wait_timeout_while(self.state(), limit, |state| !state.on);
        waited.unwrap_or_else(|e| e.into_inner()).0.on
    }
}

fn failed(how_many: TooMany) -> String {
    format!("the graphics card failed {how_many} while the guest used it")
}

/// Ends all programs once the card is lost.
pub fn watch(programs: &Weak<Programs>, brake: &Brake) {
    let mut looks = Looks::default();
    while !brake.wait(LOOK_EVERY) {
        let Some(programs) = programs.upgrade() else { return };
        let common = programs.common();
        let starter = &common.starter;
        if let Some(code) = starter.code() {
            brake.starter_ended(code);
            continue;
        }
        match looks.next(Instant::now(), || starter.look(), |looked| starter.saw(looked)) {
            Found::TooMany(how_many) => brake.put_on(&failed(how_many)),
            Found::Silence => {
                brake
                    .put_on("the process that starts programs for the graphics card doesn't answer any more");
            }
            // The next ones may start once there is a count.
            Found::Uncounted if programs.has_any() => {
                eprintln!(
                    "guesthouse-vmm: the guest's programs on the graphics card are ended, as nobody counts its resets"
                );
                programs.end_all();
            }
            Found::Uncounted | Found::Nothing => {}
        }
        // While nobody uses the card, ending the guest's part of it gives nothing back.
        if programs.has_any() || common.shares.count() > 0 {
            brake.memory_left(common.pc.left());
        }
    }
    while let Some(programs) = programs.upgrade() {
        let is_out = programs.common().window.close();
        programs.end_with_names();
        if is_out {
            // Whatever they are at. It has nothing to do any more either.
            programs.common().starter.end();
            return;
        }
        drop(programs);
        thread::sleep(HIDE_AGAIN);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_second_failure_within_a_minute_takes_the_card_for_good() {
        let (start, brake) = (Instant::now(), Brake::default());
        brake.work_failed(start);
        assert!(!brake.is_on());
        brake.work_failed(start + Duration::from_secs(20));
        assert!(brake.is_on());
        brake.work_failed(start + Duration::from_secs(10_000));
        assert!(brake.is_on() && brake.wait(Duration::ZERO));
    }

    /// Failures count, however far apart they are.
    #[test]
    fn failures_that_are_far_apart_count_in_all() {
        let (start, brake) = (Instant::now(), Brake::default());
        for count in 1..10 {
            brake.work_failed(start + Duration::from_secs(count * 61));
            assert!(!brake.is_on(), "after {count}");
        }
        brake.work_failed(start + Duration::from_secs(10 * 61));
        assert!(brake.is_on());
    }

    #[test]
    fn a_pc_that_is_nearly_out_of_memory_takes_it() {
        let brake = Brake::default();
        let look = |left| {
            brake.memory_left(left);
            brake.is_on()
        };
        let short = || Ok(LEAST_LEFT - 1);
        assert!(
            ![short(), short(), short(), Ok(LEAST_LEFT)].map(look).contains(&true),
            "it was short for a moment"
        );
        let unknown = Err(io::Error::other("a test wants that"));
        assert!(![short(), short(), short(), unknown].map(look).contains(&true));
        assert_eq!(
            [short(), short(), short(), short(), Ok(u64::MAX)].map(look),
            [false, false, false, true, true]
        );
    }

    #[test]
    fn without_a_starter_there_is_no_card() {
        for code in [0, 1, TooMany::WithinAMinute.code(), TooMany::InAll.code()] {
            let brake = Brake::default();
            brake.starter_ended(code);
            assert!(brake.is_on());
        }
    }
}
