//! What a machine is wished to do, and asking its guest for it, from the wish until the guest has gone.
//!
//! The VMM asks Windows by Hyper-V's shutdown service, and presses the power button of a guest that has none, refuses
//! or doesn't answer. For Linux the button comes first, and the service only by force. It says which in the machine's
//! log. So here a guest is only asked to go, asked a second time, and by force in the end.

use super::keeper::Child;
use super::{POLL, Vmm};
use crate::events::{Event, Sink, State};
use guesthouse_basics::awake::{Awake, Patience};
use guesthouse_hcs::control::VmmControl;
use std::io::{self, ErrorKind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

/// How long a guest may take before the person is told that it's still there.
pub(super) const LATE_AFTER: Duration = Duration::from_secs(60);
/// How long after that a guest that hears its power button first is asked by Hyper-V's service, without waiting for
/// its programs. GNOME's question at the power button goes away by itself after a minute, and then it shuts down.
pub(super) const BY_SERVICE_AFTER: Duration = Duration::from_secs(60);
/// How long a Windows that is being set up is waited for. One whose setup failed never says that it's done.
pub(super) const SETS_UP_WITHIN: Duration = Duration::from_secs(30 * 60);
const SETS_UP_FIRST: &str = "Windows is still being set up, so it's asked to shut down once that's done, or in half \
                             an hour. Asking again stops it at once.";

/// How long the VMM may take to end by itself when it's to stop at once. It gives the last writes of its disks 15
/// seconds, and says then what is missing. The service's own stop leaves time for all of this, for the answer, and for
/// one question that is on the way before: `LAST_WRITES` in `windows/service/src/requests/stop_all.rs`.
pub const LAST_WRITES: Duration = Duration::from_secs(17);

/// What the VMM is asked while somebody may want the machine to end at once. Once `ended` says so it's asked nothing
/// more this way: each question can take two seconds, and together they would take the time of the last writes.
pub(super) struct Unless<'a> {
    pub(super) control: &'a dyn VmmControl,
    pub(super) ended: &'a AtomicBool,
}

impl Unless<'_> {
    fn ask<T>(&self, question: impl FnOnce(&dyn VmmControl) -> io::Result<T>) -> io::Result<T> {
        if self.ended.load(Ordering::SeqCst) {
            return Err(io::Error::other("the machine is to end at once"));
        }
        question(self.control)
    }
}

/// Those that the machine's own thread asks.
impl VmmControl for Unless<'_> {
    fn is_running(&self) -> io::Result<Option<bool>> {
        self.ask(|control| control.is_running())
    }

    fn cont(&self) -> io::Result<()> {
        self.ask(|control| control.cont())
    }

    fn powerdown(&self) -> io::Result<()> {
        self.ask(|control| control.powerdown())
    }

    fn powerdown_by_force(&self) -> io::Result<()> {
        self.ask(|control| control.powerdown_by_force())
    }

    fn last_key(&self) -> io::Result<Option<Duration>> {
        self.ask(|control| control.last_key())
    }

    fn system_said(&self) -> io::Result<Option<bool>> {
        self.ask(|control| control.system_said())
    }
}

/// The machine's log, for what is said while its guest is asked to shut down. Once the machine is to end at once,
/// nobody needs to know what the guest couldn't be asked any more.
pub(super) struct SaidUnless<'a> {
    pub(super) sink: &'a dyn Sink,
    pub(super) ended: &'a AtomicBool,
}

impl Sink for SaidUnless<'_> {
    fn event(&self, event: Event) {
        if !self.ended.load(Ordering::SeqCst) {
            self.sink.event(event);
        }
    }
}

/// Asks the VMM to end, which lets it finish what it's writing, and ends it if it doesn't. A sleep of this PC takes
/// none of its time.
pub(super) fn stop_at_once(
    child: &Child,
    vmm: &Vmm,
    control: &dyn VmmControl,
    clock: impl Fn() -> Instant,
) -> Result<(), String> {
    // One that hasn't answered in time may have heard it all the same, and be writing.
    if control.quit().is_err_and(|error| error.kind() != ErrorKind::TimedOut) {
        return vmm.end();
    }
    let ended = Patience::by(clock, LAST_WRITES).wait_for(|_| {
        let ended = child.try_wait().transpose();
        if ended.is_none() {
            thread::sleep(POLL);
        }
        ended
    });
    match ended {
        Some(ended) => ended.map(drop).map_err(|error| error.to_string()),
        None => vmm.end(),
    }
}

/// How far a machine is with its stop.
pub(super) struct Stopping {
    second_ask_after: Duration,
    late_after: Duration,
    /// The guest's time, which all of these are in.
    awake: Awake,
    /// Whether the guest is to shut down.
    wished: bool,
    /// Whether it was said that Windows is being set up first.
    told_to_wait: bool,
    /// Since when that is waited for.
    waits: Option<Duration>,
    /// When the VMM took the first ask.
    asked: Option<Duration>,
    asked_again: bool,
    failed: bool,
    /// Whether it was said that the guest is paused and won't go on.
    told_paused: bool,
    /// Whether it was said why the guest is asked by force, and whether it has been.
    told_to_hurry: bool,
    by_force: bool,
    /// When it was said that the guest is still there.
    told_late: Option<Duration>,
}

impl Stopping {
    pub(super) fn new(second_ask_after: Duration, late_after: Duration) -> Self {
        Self {
            second_ask_after,
            late_after,
            awake: Awake::default(),
            wished: false,
            told_to_wait: false,
            waits: None,
            asked: None,
            asked_again: false,
            failed: false,
            told_paused: false,
            told_to_hurry: false,
            by_force: false,
            told_late: None,
        }
    }

    pub(super) fn wished(&self) -> bool {
        self.wished
    }

    /// The guest is to shut down. `up` is whether the VMM answers yet.
    pub(super) fn wish(&mut self, up: bool, vmm: &Vmm, sink: &dyn Sink) {
        self.wished = true;
        vmm.hold.stops(sink);
        if !up {
            sink.note("The guest is asked to shut down once it has started. Asking again stops it at once.");
            return;
        }
        self.told_to_wait = vmm.sets_windows_up.load(Ordering::SeqCst);
        sink.note(if self.told_to_wait {
            SETS_UP_FIRST
        } else {
            "Asking the guest to shut down. Asking again stops it at once."
        });
    }

    /// The machine is ended without its guest, which isn't asked for anything any more. It isn't started again.
    pub(super) fn is_ended(&mut self, now: Instant) {
        let now = self.awake.look(now);
        (self.wished, self.asked, self.asked_again, self.by_force) = (true, Some(now), true, true);
    }

    /// Does what is due now, and is called again and again while the VMM answers.
    pub(super) fn go_on(&mut self, now: Instant, vmm: &Vmm, control: &dyn VmmControl, sink: &dyn Sink) {
        if !self.wished {
            return;
        }
        // A paused one goes on first, as it would hear nothing. Until it does, all that is wished stays so, and its
        // time to go by itself doesn't begin.
        match vmm.hold.wake(control) {
            Ok(true) => {}
            Ok(false) => return,
            Err(error) => {
                if !std::mem::replace(&mut self.told_paused, true) {
                    sink.problem(format!("The guest couldn't be asked to shut down yet: {error}"));
                }
                return;
            }
        }
        let now = self.awake.look(now);
        let button_first = vmm.button_first.load(Ordering::SeqCst);
        let had_its_time = self.told_late.is_some_and(|told| now - told >= BY_SERVICE_AFTER);
        if vmm.hurries.load(Ordering::SeqCst) || (button_first && had_its_time && !self.by_force) {
            self.hurry(now, vmm, control, sink);
        }
        let Some(asked) = self.asked else { return self.ask(now, vmm, control, sink) };
        let since = now - asked;
        if !self.asked_again && since >= self.second_ask_after {
            // One try, whatever comes of it: a VMM that didn't answer may still have done it, and one that is ending
            // doesn't any more.
            self.asked_again = true;
            if let Err(error) = control.powerdown() {
                sink.note(format!("The guest couldn't be asked to shut down a second time: {error}"));
            }
        }
        if self.told_late.is_none() && since >= self.late_after {
            self.told_late = Some(now);
            sink.state(State::StoppingStalled);
            sink.note(
                "The guest is still shutting down. It may be installing updates, or a program in it may wait for \
                 somebody to save their work. Stopping it at once loses what isn't saved.",
            );
            if button_first && !self.by_force {
                sink.note("In another minute it's asked to shut down without waiting for its programs.");
            }
        }
    }

    /// Asks by force. The wish for it is kept until the VMM has taken it, or may have.
    fn hurry(&mut self, now: Duration, vmm: &Vmm, control: &dyn VmmControl, sink: &dyn Sink) {
        let first = !std::mem::replace(&mut self.told_to_hurry, true);
        if first {
            sink.note(if vmm.hurries.load(Ordering::SeqCst) {
                "There is no more time, so the guest is asked to shut down without waiting for its programs."
            } else {
                "The guest is still there, so it's asked to shut down without waiting for its programs."
            });
        }
        let answer = control.powerdown_by_force();
        let taken = answer.as_ref().err().is_none_or(|error| error.kind() == ErrorKind::TimedOut);
        if let Err(error) = answer
            && (first || taken)
        {
            sink.note(format!("The guest couldn't be asked to hurry: {error}"));
        }
        if taken {
            vmm.hurries.store(false, Ordering::SeqCst);
            // Nothing is left to ask it.
            (self.asked, self.asked_again) = (self.asked.or(Some(now)), true);
            self.by_force = true;
        }
    }

    fn ask(&mut self, now: Duration, vmm: &Vmm, control: &dyn VmmControl, sink: &dyn Sink) {
        // Windows would shut down in the middle of it.
        if vmm.sets_windows_up.load(Ordering::SeqCst) {
            if !self.told_to_wait {
                self.told_to_wait = true;
                sink.note(SETS_UP_FIRST);
            }
            if now - *self.waits.get_or_insert(now) < SETS_UP_WITHIN {
                return;
            }
        }
        match control.powerdown() {
            Ok(()) => self.asked = Some(now),
            // Tried again until the VMM takes it, and said once.
            Err(error) if !self.failed => {
                self.failed = true;
                sink.problem(format!("The guest couldn't be asked to shut down yet: {error}"));
            }
            Err(_) => {}
        }
    }
}
