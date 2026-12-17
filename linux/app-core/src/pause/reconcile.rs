//! What QEMU, the paused-on-purpose note and the daemon say of a running machine, brought back in line
//! by the app's look. Each can be changed by something else than a pause or a continue: a `cont` sent
//! from outside, a daemon started again, a park that was lost. A QEMU held with no note is not here: the
//! app resumes it as it always has ([`super::left_paused`]).
//!
//! - QEMU runs, and the note says the machine is paused: the note goes, and its daemon is unparked.
//! - QEMU holds the machine on purpose, and its daemon is not parked: it is parked.
//! - QEMU runs with no note, and its daemon is parked: it is unparked.

use super::{on_purpose, parks_daemon, remove_note_in};
use crate::context::Context;
use crate::machine::Machine;
use crate::tasks::{is_paused, read_task, task_alive};
use guesthouse_daemon::park::Op;
use guesthouse_daemon::slot::Slot;
use std::io;

/// What a look put right.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reconciled {
    /// Nothing was out of line, or what was is a task's to finish.
    Nothing,
    /// QEMU ran while the note said paused: the note went, and the daemon, if it has one, was unparked.
    NoteCleared,
    /// QEMU held the machine on purpose with its daemon not parked: the daemon was parked.
    Parked,
    /// The daemon was parked while QEMU ran with no note: it was unparked.
    Unparked,
}

impl Reconciled {
    /// The log's line for it.
    pub fn line(self) -> &'static str {
        match self {
            Self::Nothing => "",
            Self::NoteCleared => "it was continued from outside the app, so it no longer counts as paused",
            Self::Parked => "it is paused, but its GPU daemon was not parked, so it was parked again",
            Self::Unparked => "it runs, but its GPU daemon was parked, so it was unparked",
        }
    }
}

/// Puts right what is out of line for this machine, running in `slot`. A task of the slot that is
/// working is left to finish, as it may be between a pause's steps; so is a QEMU whose answer changed
/// while this looked. An error is the daemon's, which did not answer: what else was due is done.
pub fn reconcile(context: &Context, machine: &Machine, slot: Slot) -> io::Result<Reconciled> {
    let noted = on_purpose(context, machine, Some(slot));
    let daemon = parks_daemon(machine);
    let parked = daemon && context.daemon_parked(Some(slot));
    // Without either note nothing can be out of line, and QEMU isn't asked.
    if !noted && !parked {
        return Ok(Reconciled::Nothing);
    }
    let Some(state) = context.run_state(Some(slot)) else { return Ok(Reconciled::Nothing) };
    let held = is_paused(&state);
    let due = match (held, noted, parked) {
        (false, true, _) => Reconciled::NoteCleared,
        (true, true, false) if daemon => Reconciled::Parked,
        (false, false, true) => Reconciled::Unparked,
        _ => return Ok(Reconciled::Nothing),
    };
    let working = task_alive(context, &read_task(context, Some(slot)));
    if working || context.run_state(Some(slot)).as_deref() != Some(state.as_str()) {
        return Ok(Reconciled::Nothing);
    }
    match due {
        Reconciled::NoteCleared => {
            remove_note_in(context, Some(slot))?;
            if daemon {
                context.ask_daemon(Some(slot), Op::Unpark)?;
            }
        }
        Reconciled::Parked => {
            context.ask_daemon(Some(slot), Op::Park)?;
        }
        Reconciled::Unparked => {
            context.ask_daemon(Some(slot), Op::Unpark)?;
        }
        Reconciled::Nothing => {}
    }
    Ok(due)
}

#[cfg(test)]
mod tests;
