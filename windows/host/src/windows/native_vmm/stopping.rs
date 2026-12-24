//! What a machine is wished to do, and asking its guest for it, from the wish until the guest has gone.
//!
//! The VMM asks by Hyper-V's shutdown service, which Windows has, and presses the power button of a guest that has
//! none, refuses or doesn't answer. It says which in the machine's log. So here a guest is only asked to go, and
//! asked a second time.

use super::Vmm;
use crate::events::{Sink, State};
use guesthouse_hcs::control::VmmControl;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// How long a guest may take before the person is told that it's still there.
pub(super) const LATE_AFTER: Duration = Duration::from_secs(60);
const SETS_UP_FIRST: &str = "Windows is still being set up, so it's asked to shut down once that's done. Asking \
                             again stops it at once.";

/// How far a machine is with its stop.
pub(super) struct Stopping {
    second_ask_after: Duration,
    late_after: Duration,
    /// Whether the guest is to shut down.
    wished: bool,
    /// Whether it was said that Windows is being set up first.
    told_to_wait: bool,
    /// When the VMM took the first ask.
    asked: Option<Instant>,
    asked_again: bool,
    failed: bool,
    told_late: bool,
}

impl Stopping {
    pub(super) fn new(second_ask_after: Duration, late_after: Duration) -> Self {
        Self {
            second_ask_after,
            late_after,
            wished: false,
            told_to_wait: false,
            asked: None,
            asked_again: false,
            failed: false,
            told_late: false,
        }
    }

    pub(super) fn wished(&self) -> bool {
        self.wished
    }

    /// The guest is to shut down. `up` is whether the VMM answers yet.
    pub(super) fn wish(&mut self, up: bool, vmm: &Vmm, sink: &dyn Sink) {
        self.wished = true;
        if !up {
            sink.note("The guest is asked to shut down once it has started. Asking again stops it at once.");
            return;
        }
        sink.state(State::Stopping);
        self.told_to_wait = vmm.sets_windows_up.load(Ordering::SeqCst);
        sink.note(if self.told_to_wait {
            SETS_UP_FIRST
        } else {
            "Asking the guest to shut down. Asking again stops it at once."
        });
    }

    /// Does what is due now, and is called again and again while the VMM answers.
    pub(super) fn go_on(&mut self, now: Instant, vmm: &Vmm, control: &dyn VmmControl, sink: &dyn Sink) {
        if !self.wished {
            return;
        }
        if vmm.hurries.swap(false, Ordering::SeqCst) {
            sink.note(
                "There is no more time, so the guest is asked to shut down without waiting for its programs.",
            );
            if let Err(error) = control.powerdown_by_force() {
                sink.note(format!("The guest couldn't be asked to hurry: {error}"));
            }
            // Nothing is left to ask it.
            (self.asked, self.asked_again) = (self.asked.or(Some(now)), true);
        }
        let Some(asked) = self.asked else { return self.ask(now, vmm, control, sink) };
        let since = now.saturating_duration_since(asked);
        if !self.asked_again && since >= self.second_ask_after {
            // One try, whatever comes of it: a VMM that didn't answer may still have done it, and one that is ending
            // doesn't any more.
            self.asked_again = true;
            if let Err(error) = control.powerdown() {
                sink.note(format!("The guest couldn't be asked to shut down a second time: {error}"));
            }
        }
        if !self.told_late && since >= self.late_after {
            self.told_late = true;
            sink.state(State::StoppingStalled);
            sink.note(
                "The guest is still shutting down. It may be installing updates, or a program in it may wait for \
                 somebody to save their work. Stopping it at once loses what isn't saved.",
            );
        }
    }

    fn ask(&mut self, now: Instant, vmm: &Vmm, control: &dyn VmmControl, sink: &dyn Sink) {
        // Windows would shut down in the middle of it.
        if vmm.sets_windows_up.load(Ordering::SeqCst) {
            if !self.told_to_wait {
                self.told_to_wait = true;
                sink.note(SETS_UP_FIRST);
            }
            return;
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
