//! What becomes of the running machines as the service itself stops: this PC shuts down, or Guesthouse is updated.

use super::*;
use guesthouse_basics::awake::Awake;

// The whole plan of the service's stop. As this PC shuts down, Windows waits 90 seconds for the service, which
// `windows/installer/setup.ps1` asks it for, so all of it has to fit in there. A test adds it up.

/// How long the guests have to shut down, before the machines that are left are ended.
#[cfg(any(windows, test))]
pub(crate) const GRACE: Duration = Duration::from_secs(60);
/// How far into that the guests that are left are asked not to wait for their programs any more.
pub(crate) const HURRY_AFTER: Duration = Duration::from_secs(40);
/// How long the machines that are ended have after it, to take away what they had on this PC, as their port
/// forwards.
pub(crate) const UNMAKE_WAIT: Duration = Duration::from_secs(25);
/// How much of that a machine has to end by itself. Guesthouse's own VMM finishes its last writes in it: it has 17
/// seconds for that (`LAST_WRITES` in `windows/host/src/windows/native_vmm.rs`), once it was asked to end, which can
/// take two, as can what it was asked before that.
pub(crate) const LAST_WRITES: Duration = Duration::from_secs(21);

/// When the machines that are left are ended, by the time that has gone by since the stop began. They were asked to
/// end at `asked`. If that was late, it's the time to take things away that is shorter, and not that of the last
/// writes, as long as there is any.
pub(crate) fn ended_from(asked: Duration, grace: Duration) -> Duration {
    (asked + LAST_WRITES.min(grace)).min(grace + UNMAKE_WAIT)
}

/// What the service stops with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stops {
    /// This PC shuts down. Windows ends the service after its time by the clock, so all of it is counted.
    WithThisPc,
    /// Somebody stops only the service, as when Guesthouse is updated. This PC may sleep meanwhile, and the guests
    /// stand still then.
    Alone,
}

impl Stops {
    fn time(self) -> Awake {
        match self {
            Self::WithThisPc => Awake::by_the_clock(),
            Self::Alone => Awake::default(),
        }
    }
}

impl<W: Work> Service<W> {
    /// Asks every running machine's guest to shut down and waits up to `grace` for them. After [`HURRY_AFTER`], or two
    /// thirds of a shorter `grace`, those that are left are asked not to wait for their programs any more: what isn't
    /// saved is lost then, but their disks are left as they should be. The rest are asked again, which stops them as
    /// gently as that goes at once, and ended after [`LAST_WRITES`], or `grace` if that's shorter. No machine starts
    /// any more from the first ask on.
    pub fn stop_all(&self, grace: Duration, stops: Stops) {
        self.stop_all_by(grace, stops, Instant::now);
    }

    pub(crate) fn stop_all_by(&self, grace: Duration, stops: Stops, clock: impl Fn() -> Instant) {
        // `start` looks at it with the machines locked, so one that didn't see it is among those asked.
        self.closing.store(true, Ordering::SeqCst);
        let hurry_after = HURRY_AFTER.min(grace / 3 * 2);
        let mut time = stops.time();
        let mut gone = time.look(clock());
        let mut hurried = false;
        while self.ask_all_to_stop() {
            gone = time.look(clock());
            if gone >= grace {
                break;
            }
            if !hurried && gone >= hurry_after {
                hurried = true;
                for name in self.still_on() {
                    self.work.hurry(&vm_id(&name));
                }
            }
            thread::sleep(Duration::from_millis(250));
        }
        for stop in self.machines.lock().values().filter_map(|entry| entry.stop.as_ref()) {
            stop.store(true, Ordering::SeqCst);
        }
        // All of it goes by the one time, as Windows waits no longer for a stop whose first part was late.
        let end_from = ended_from(gone, grace);
        let mut ended = false;
        loop {
            let left = self.still_on();
            if left.is_empty() {
                break;
            }
            let gone = time.look(clock());
            if !ended && gone >= end_from {
                ended = true;
                self.end_all(&left);
            }
            if gone >= grace + UNMAKE_WAIT {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }

    /// Ends the machines called `names` from outside. Their boots end, and their forwards are taken away, on their own
    /// threads.
    fn end_all(&self, names: &[String]) {
        for name in names {
            // Each on its own thread, as Windows may take any time to end one, and the others are to end too.
            let (work, id) = (Arc::clone(&self.work), vm_id(name));
            if thread::Builder::new().spawn(move || work.end(&id)).is_err() {
                self.work.end(&vm_id(name));
            }
        }
    }

    fn still_on(&self) -> Vec<String> {
        let machines = self.machines.lock();
        machines.iter().filter(|(_, entry)| entry.stop.is_some()).map(|(name, _)| name.clone()).collect()
    }

    /// Asks the guest of each machine that runs to shut down, but for one that is doing so already: asked
    /// again, that would be ended at once. One that shuts down only to start again, as Windows does on Hyper-V
    /// for its card, is asked once it has. Says whether any machine still runs.
    fn ask_all_to_stop(&self) -> bool {
        let mut any = false;
        for entry in self.machines.lock().values_mut() {
            let Some(stop) = &entry.stop else { continue };
            any = true;
            let stopping = matches!(entry.state, State::Stopping | State::StoppingStalled);
            if !entry.asked_to_stop && !stopping {
                entry.asked_to_stop = true;
                stop.store(true, Ordering::SeqCst);
            }
        }
        any
    }
}
