//! Pause and Continue. The VMM holds the guest's processors and its time, and writes out what the guest's disks
//! still have on the way. Here is what a pause and a wish to stop have to do with one another: a paused guest hears
//! nothing it's asked, so it goes on before it's asked to shut down, and one that was asked isn't paused any more.

use crate::events::{Sink, State};
use guesthouse_hcs::control::{Stop, VmmControl};
use std::io;
use std::sync::{Mutex, MutexGuard};

/// Whether the guest of one VMM is held. Where the machine stands is told while this is locked, so that what is told
/// last is how it is. The VMM is never asked meanwhile, as that can take half a minute.
#[derive(Default)]
pub(super) struct Hold(Mutex<Stand>);

#[derive(Default)]
struct Stand {
    guest: Guest,
    /// Whether the guest is to shut down.
    stopping: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Guest {
    /// No VMM runs, or it hasn't answered yet.
    #[default]
    Starts,
    Runs,
    Paused,
    /// The VMM is asked to change it now.
    Changes,
}

impl Hold {
    fn lock(&self) -> MutexGuard<'_, Stand> {
        self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The VMM has ended, and what it held with it.
    pub(super) fn over(&self) {
        *self.lock() = Stand::default();
    }

    /// Whether the guest is paused, or is being paused or continued, and so can't say anything.
    pub(super) fn is_silent(&self) -> bool {
        matches!(self.lock().guest, Guest::Paused | Guest::Changes)
    }

    /// The VMM answers, so its guest runs.
    pub(super) fn is_up(&self, sink: &dyn Sink) {
        let mut stand = self.lock();
        stand.guest = Guest::Runs;
        sink.state(State::Running);
        if stand.stopping {
            sink.state(State::Stopping);
        }
    }

    /// The guest is to shut down. That's told once the VMM answers.
    pub(super) fn stops(&self, sink: &dyn Sink) {
        let mut stand = self.lock();
        stand.stopping = true;
        if stand.guest != Guest::Starts {
            sink.state(State::Stopping);
        }
    }

    /// Lets a paused guest go on, so that it hears what it's asked. False while it's being paused or continued, and
    /// then this is to be asked again.
    pub(super) fn wake(&self, control: &dyn VmmControl) -> io::Result<bool> {
        {
            let mut stand = self.lock();
            match stand.guest {
                Guest::Runs => return Ok(true),
                Guest::Starts | Guest::Changes => return Ok(false),
                Guest::Paused => stand.guest = Guest::Changes,
            }
        }
        let woken = let_go(control);
        self.changed(if woken.is_ok() { Guest::Runs } else { Guest::Paused }, None);
        woken.map(|()| true).map_err(|error| io::Error::other(format!("it {error}")))
    }

    /// Pauses the guest. A second pause changes nothing. An error is what follows the machine's name, and comes too
    /// if it's paused and its disks may not have everything: whoever asked is to see that.
    pub(super) fn pause(&self, control: &dyn VmmControl, sink: &dyn Sink) -> Result<(), String> {
        if !self.may_change(Guest::Runs)? {
            return Ok(());
        }
        match hold(control) {
            Ok(unsure) => {
                self.changed(Guest::Paused, Some((sink, State::Paused)));
                let Some(error) = unsure else { return Ok(()) };
                let said = format!("is paused, but not everything may be on its disks yet: {error}");
                sink.problem(format!("It {said}"));
                Err(said)
            }
            Err(error) => {
                self.changed(Guest::Runs, None);
                Err(error)
            }
        }
    }

    /// Lets the guest go on. One that isn't paused is left as it is.
    pub(super) fn go_on(&self, control: &dyn VmmControl, sink: &dyn Sink) -> Result<(), String> {
        if !self.may_change(Guest::Paused)? {
            return Ok(());
        }
        let went = let_go(control);
        match went {
            Ok(()) => self.changed(Guest::Runs, Some((sink, State::Running))),
            Err(_) => self.changed(Guest::Paused, None),
        }
        went
    }

    /// Whether the guest is as `from` says, and is the caller's to change then.
    fn may_change(&self, from: Guest) -> Result<bool, String> {
        let mut stand = self.lock();
        match stand.guest {
            _ if stand.stopping => Err("is shutting down.".into()),
            Guest::Starts => Err("is still starting.".into()),
            Guest::Changes => Err("is being paused or continued already.".into()),
            guest if guest == from => {
                stand.guest = Guest::Changes;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// Ends a change. One that is to shut down since stands as stopping, whatever came of it.
    fn changed(&self, guest: Guest, told: Option<(&dyn Sink, State)>) {
        let mut stand = self.lock();
        // Its VMM may have ended meanwhile.
        if stand.guest != Guest::Changes {
            return;
        }
        stand.guest = guest;
        if let Some((sink, state)) = told
            && !stand.stopping
        {
            sink.state(state);
        }
    }
}

/// Holds the guest. What comes back then is why its disks may still have something to write, if they may.
fn hold(control: &dyn VmmControl) -> Result<Option<io::Error>, String> {
    let error = match control.stop() {
        Ok(Stop::Held) => return Ok(None),
        // One that says nothing now either may be held, and Continue is right for it in any case.
        Ok(Stop::Unconfirmed(error)) => match control.is_running() {
            Ok(Some(true)) => error,
            _ => return Ok(Some(error)),
        },
        Err(error) => error,
    };
    // In case it's held all the same, or is about to be. One that stays held is a paused one.
    if control.cont().is_err() && matches!(control.is_running(), Ok(Some(false))) {
        return Ok(Some(error));
    }
    Err(format!("couldn't be paused, so it runs on: {error}"))
}

fn let_go(control: &dyn VmmControl) -> Result<(), String> {
    match control.cont() {
        // Its answer may have been lost.
        Err(error) if !matches!(control.is_running(), Ok(Some(true))) => {
            Err(format!("wouldn't continue, so it's still paused: {error}"))
        }
        _ => Ok(()),
    }
}
