//! How the tests wait for what happens on another thread.

use std::fmt::Debug;
use std::thread;
use std::time::{Duration, Instant};

/// When a wait gives up. Nothing takes nearly as long, even on a PC that is busy with other work, so a wait that
/// comes to its end has found a fault. It says nothing of how soon something has to happen: a test of that measures
/// it itself.
pub const LIMIT: Duration = Duration::from_secs(120);
const LOOK_EVERY: Duration = Duration::from_millis(5);

/// Looks until there is something, and gives it. If it never comes, the test fails with `what` was waited for and
/// what there was `instead`.
#[track_caller]
pub fn wait<T, I: Debug>(what: &str, instead: impl Fn() -> I, mut look: impl FnMut() -> Option<T>) -> T {
    let started = Instant::now();
    loop {
        if let Some(found) = look() {
            return found;
        }
        assert!(started.elapsed() < LIMIT, "{} s went by without {what}: {:?}", LIMIT.as_secs(), instead());
        thread::sleep(LOOK_EVERY);
    }
}

/// [`wait`] for something to be so.
#[track_caller]
pub fn wait_until<I: Debug>(what: &str, instead: impl Fn() -> I, is_so: impl Fn() -> bool) {
    wait(what, instead, || is_so().then_some(()));
}
