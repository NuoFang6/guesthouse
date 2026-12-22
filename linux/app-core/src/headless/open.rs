//! `guesthouse --app`: one step from a click to a program's window. It starts the machine if it is off
//! and continues it if it is paused, waits for the helper in the guest to answer, makes sure the machine has one viewer to show its
//! windows, and starts the program there. The viewer is another process, which the caller knows how to
//! start and this does not, so it is given as a function.
//!
//! The viewer comes before the program: as its link to the helper comes up it tells Windows the scale
//! of this desktop's monitor, and the helper starts the first program of its life once it has that. A
//! program that Windows starts at another scale and that does not follow a change of it stays drawn at
//! the old one, and blurred, for as long as it runs; one that does follow changed size before the
//! user's eyes (measured: a window opened at 200 % and was at 125 % two seconds later).
//!
//! Nothing here sleeps for a set time. Each wait ends on what it waits for: the machine running, the
//! helper answering, the viewer holding its lock. A wait that has a limit says what it waited for.
//!
//! [`open_staged`] is the same step for a caller that shows it to a person: it says how far the
//! opening has come, and when it stops it says why in a way that a button can be chosen by.

use super::app::{launch_of, start_in};
use super::pick::find;
use super::windows::running_slot;
use crate::app_windows::modes::{screen_open, screen_open_text};
use crate::app_windows::open_windows::{open_in, window_count};
use crate::app_windows::opening::{Stage, Stopped, Why};
use crate::app_windows::{MachineLink, connect_side, is_on, off_text, set_on};
use crate::app_windows::{rest, viewer_lock};
use crate::context::Context;
use crate::failure::{Failure, Result};
use crate::machine::{Kind, Machine};
use crate::slots;
use crate::tasks::{State, status};
use guesthouse_daemon::slot::Slot;
use std::io::Write;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How often a wait looks again.
const LOOK: Duration = Duration::from_millis(200);
/// How long a machine that is starting, which something else started, is waited for.
const START_WAIT: Duration = Duration::from_secs(15 * 60);

/// A viewer process that was just started.
pub trait ViewerProcess {
    /// Why it has ended, if it has.
    fn ended(&mut self) -> Option<String>;
    /// Asks it to end: the program it was started for could not be started, so it has nothing to show.
    fn end(&mut self) {}
}

/// What the caller says: the program to open in the machine, and how to start a viewer for it.
pub struct Opening<'a> {
    /// A machine's id or name.
    pub machine: &'a str,
    pub program: &'a str,
    /// The program is the id of a Start menu shortcut and not a path.
    pub start_menu: bool,
}

/// Starts a viewer for the machine, as a process of its own that outlives this one.
pub type StartViewer<'a> = &'a mut dyn FnMut(&Machine) -> Result<Box<dyn ViewerProcess>>;

/// An opening that got as far as the program being asked for and a viewer being there to show it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Opened {
    slot: Slot,
    /// How many windows the machine's viewer showed before the program was asked for.
    windows_before: u32,
}

impl Opened {
    /// Waits until the viewer shows a window more than it did before the program was asked for, and
    /// says whether it came within `most`. A program that only brings its one window to the front
    /// adds none, so the limit is how long that case is waited for.
    pub fn wait_shown(&self, context: &Context, most: Duration) -> bool {
        let until = Instant::now() + most;
        loop {
            if window_count(&open_in(context, self.slot)) > self.windows_before {
                return true;
            }
            if Instant::now() >= until {
                return false;
            }
            context.clock.sleep(LOOK);
        }
    }
}

pub fn open_program(
    context: &Context,
    opening: &Opening,
    start_viewer: StartViewer,
    out: &mut dyn Write,
) -> Result<()> {
    match open_staged(context, opening, start_viewer, out, &mut |_| {}) {
        Ok(_) => Ok(()),
        Err(stopped) => Err(Failure(stopped.text)),
    }
}

/// [`open_program`] for a caller that shows the opening: `stage` is told each stage as it begins, and
/// an opening that stops says why.
pub fn open_staged(
    context: &Context,
    opening: &Opening,
    start_viewer: StartViewer,
    out: &mut dyn Write,
    stage: &mut dyn FnMut(Stage),
) -> std::result::Result<Opened, Stopped> {
    let other = |failure: Failure| Stopped::new(Why::Other, failure.0);
    let machine = find(context, opening.machine).map_err(other)?;
    let name = &machine.name;
    // Before anything is started: a machine that cannot do this is not turned on for it.
    if machine.kind != Kind::Windows {
        let text = format!("{name} is not a Windows machine, and only Windows has a helper for this.");
        return Err(Stopped::new(Why::NotWindows, text));
    }
    if !is_on(context, &machine) {
        return Err(Stopped::new(Why::Off, off_text(&machine)));
    }
    // From here on the machine is not put to rest under this opening, and a pause that is being made
    // now is waited for: the machine is then continued below.
    let found = status(context, &machine);
    let mut held = found.slot.map(slots::number).and_then(|slot| rest::hold_for_opening(context, slot));
    match status(context, &machine).state {
        State::Running => {}
        State::Paused => stage(Stage::Continuing),
        _ => stage(Stage::Starting),
    }
    let brought_up =
        bring_up(context, &machine, out).map_err(|failure| Stopped::new(Why::NotStarted, failure.0))?;
    let slot = running_slot(context, &machine, "app windows").map_err(other)?;
    held = held.or_else(|| rest::hold_for_opening(context, slot));
    if brought_up {
        let _ = rest::note(context, &machine, slot);
    }
    // The screen and the app windows each take the machine's one connection from the other, so the
    // one that is open is not fought: the app's own Open closes the screen first, and a command says so.
    if screen_open(context, slot).map_err(|error| other(error.into()))? {
        return Err(Stopped::new(Why::ScreenOpen, screen_open_text(&machine)));
    }
    stage(Stage::Reaching);
    let windows_before = window_count(&open_in(context, slot));
    let mut link = helper_when_ready(context, &machine).map_err(other)?;
    let mut viewer = ensure_viewer(context, &machine, slot, start_viewer, out).map_err(other)?;
    let launch = launch_of(opening.program, opening.start_menu);
    stage(Stage::Asking);
    let started = start_in(context, &machine, &mut link, &launch, out);
    if started.is_err()
        && let Some(viewer) = viewer.as_mut()
    {
        viewer.end();
    }
    started.map_err(other)?;
    drop(held);
    Ok(Opened { slot, windows_before })
}

/// Whether the machine of this id or name runs now. One that is not found does not.
pub fn runs(context: &Context, machine: &str) -> bool {
    find(context, machine).is_ok_and(|machine| status(context, &machine).state == State::Running)
}

/// Turns app windows on for the machine. One that runs is shut down, as the switch counts from a
/// start, and the opening that follows starts it again.
pub fn turn_on(context: &Context, machine: &str, out: &mut dyn Write) -> Result<()> {
    let machine = find(context, machine)?;
    set_on(context, &machine, true)?;
    if status(context, &machine).state == State::Running {
        super::stop(context, &machine, "stop", out)?;
    }
    Ok(())
}

/// Waits until the machine's screen is no longer open in the app, for a caller that asked the app to
/// close it. A machine that is not running has no screen open.
pub fn wait_screen_closed(context: &Context, machine: &str, most: Duration) -> Result<()> {
    let machine = find(context, machine)?;
    let Some(slot) = status(context, &machine).slot.map(slots::number) else { return Ok(()) };
    let until = Instant::now() + most;
    while screen_open(context, slot)? {
        if Instant::now() >= until {
            return Err(Failure(format!(
                "The screen of {} did not close, so the app was not opened.",
                machine.name
            )));
        }
        context.clock.sleep(LOOK);
    }
    Ok(())
}

/// Starts the machine if it is off, continues it if it is paused, and waits until it is running. A
/// machine another start is bringing up is waited for. Says whether it runs because of this.
fn bring_up(context: &Context, machine: &Machine, out: &mut dyn Write) -> Result<bool> {
    let name = &machine.name;
    let until = Instant::now() + START_WAIT;
    let mut brought_up = false;
    loop {
        match status(context, machine).state {
            State::Running => return Ok(brought_up),
            State::Paused => {
                super::pause::go_on(context, machine, out)?;
                brought_up = true;
            }
            State::Off => {
                // A start that fails because another one is under way is not a failure: that other
                // one is waited for. Anything else is.
                if let Err(failure) = super::start(context, machine, true, out) {
                    if status(context, machine).state == State::Off {
                        return Err(failure);
                    }
                } else if status(context, machine).state == State::Off {
                    return Err(Failure(format!("{name} did not start.")));
                } else {
                    brought_up = true;
                }
            }
            State::Starting => {
                if Instant::now() >= until {
                    return Err(Failure(format!(
                        "{name} was still starting after {} minutes.",
                        START_WAIT.as_secs() / 60
                    )));
                }
                context.clock.sleep(LOOK);
            }
            other => {
                let text =
                    format!("{name} is {}, so wait for it to be running.", other.name().to_lowercase());
                return Err(Failure(text));
            }
        }
    }
}

/// Waits for the helper, and gives the link that reached it. A guest that has only just started has no
/// session or no agent for a while, and that is waited out; a refusal of any other kind is not.
fn helper_when_ready(context: &Context, machine: &Machine) -> Result<MachineLink> {
    let slot = running_slot(context, machine, "app windows")?;
    let until = Instant::now() + context.app_windows.patience;
    loop {
        let mut link = connect_side(&Arc::new(context.clone()), machine, Some(slot))?;
        match link.wait_ready() {
            Ok(()) => return Ok(link),
            Err(failure) if link.start_may_pass() && Instant::now() < until => {
                drop(failure);
                drop(link);
                context.clock.sleep(LOOK);
            }
            Err(failure) => return Err(failure),
        }
    }
}

/// One viewer for the machine: none is started if one holds the lock. Gives the one it started.
fn ensure_viewer(
    context: &Context,
    machine: &Machine,
    slot: Slot,
    start_viewer: StartViewer,
    out: &mut dyn Write,
) -> Result<Option<Box<dyn ViewerProcess>>> {
    let name = &machine.name;
    let held = |context: &Context| viewer_lock::held(context, slot).map_err(Failure::from);
    if held(context)? {
        writeln!(out, "{name}'s app windows are already shown by the viewer that is open.")?;
        return Ok(None);
    }
    let mut viewer = start_viewer(machine)?;
    let until = Instant::now() + context.app_windows.patience;
    loop {
        // A viewer that lost the race ends at once, and the lock is then the other one's: that is a
        // viewer all the same.
        if held(context)? {
            writeln!(out, "Opened the app windows viewer for {name}.")?;
            return Ok(Some(viewer));
        }
        if let Some(why) = viewer.ended() {
            return Err(Failure(format!(
                "The app windows viewer for {name} ended before it showed anything: {why}. \
                 guesthouse --app-windows {} says why on its own.",
                machine.id
            )));
        }
        if Instant::now() >= until {
            return Err(Failure(format!("The app windows viewer for {name} did not start.")));
        }
        context.clock.sleep(LOOK);
    }
}
