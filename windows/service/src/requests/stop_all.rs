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
/// How long the machines that are ended have after it: for their VMMs' last writes, and to take away what they had
/// on this PC, as their port forwards.
pub(crate) const UNMAKE_WAIT: Duration = Duration::from_secs(25);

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
    /// saved is lost then, but their disks are left as they should be. The rest are stopped at once.
    pub fn stop_all(&self, grace: Duration, stops: Stops) {
        self.stop_all_by(grace, stops, Instant::now);
    }

    pub(crate) fn stop_all_by(&self, grace: Duration, stops: Stops, clock: impl Fn() -> Instant) {
        let hurry_after = HURRY_AFTER.min(grace / 3 * 2);
        let mut time = stops.time();
        time.look(clock());
        let mut hurried = false;
        while self.ask_all_to_stop() {
            let gone = time.look(clock());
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
        for name in self.still_on() {
            // Each on its own thread, as Windows may take any time to end one, and the others are to end too.
            let (work, id) = (Arc::clone(&self.work), vm_id(&name));
            if thread::Builder::new().spawn(move || work.end(&id)).is_err() {
                self.work.end(&vm_id(&name));
            }
        }
        // An ended machine's boot ends, and its forwards are taken away, on their own threads. What the guests were
        // late is taken from this, as Windows waits no longer for it.
        while time.look(clock()) < grace + UNMAKE_WAIT && !self.still_on().is_empty() {
            thread::sleep(Duration::from_millis(50));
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
