//! The end of a jailed reader, which has only so long for it.

use guesthouse_jail::windows::Jailed;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

/// How long a reader has for what is left once its machine is over, or once it says nothing more. It needs
/// moments.
pub const GRACE: Duration = Duration::from_secs(10);
/// How often it's looked at.
const POLL: Duration = Duration::from_millis(50);

/// Runs `read`, which reads what `reader` writes until that ends, and waits for `reader` to end. One that is
/// still there `grace` after `over` is set, or after `read` is done, is ended, and with it what `read` reads.
pub fn read_to_the_end(reader: &Jailed, over: &AtomicBool, grace: Duration, read: impl FnOnce()) {
    let done = AtomicBool::new(false);
    thread::scope(|scope| {
        scope.spawn(|| {
            let mut since = None;
            // One that can't be asked counts as still there.
            while !matches!(reader.try_wait(), Ok(Some(_))) {
                let is_over = over.load(Ordering::SeqCst) || done.load(Ordering::SeqCst);
                if is_over && since.get_or_insert_with(Instant::now).elapsed() >= grace {
                    let _ = reader.kill();
                    return;
                }
                thread::sleep(POLL);
            }
        });
        read();
        done.store(true, Ordering::SeqCst);
    });
}
