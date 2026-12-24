//! `pause` and `continue`, by the same tasks as the app's Pause and Continue: see [`crate::pause`].

use super::{follow_up, run_task};
use crate::actions::{CONTINUE_TASK, PAUSE_TASK};
use crate::context::Context;
use crate::failure::{Failure, Result};
use crate::machine::Machine;
use crate::pause::Reconciled;
use crate::slots;
use crate::tasks::{State, status};
use std::io::Write;

/// Brings QEMU, the paused note and the daemon back in line for `machine` when no task is active,
/// matching what the open app does on its refresh pass.
pub(super) fn reconcile_machine(context: &Context, machine: &Machine) {
    let found = status(context, machine);
    if found.busy {
        return;
    }
    let Some(slot) = found.slot.map(slots::number) else { return };
    match crate::pause::reconcile(context, machine, slot) {
        Ok(Reconciled::Nothing) => {}
        Ok(action) => {
            let _ = crate::log::write_log(context, &format!("{}: {}", machine.name, action.line()));
        }
        Err(error) => {
            let _ = crate::log::write_log(
                context,
                &format!("{}: its GPU daemon did not answer: {error}", machine.name),
            );
        }
    }
}

pub(super) fn pause(context: &Context, machine: &Machine, out: &mut dyn Write) -> Result<()> {
    reconcile_machine(context, machine);
    let name = &machine.name;
    match status(context, machine).state {
        State::Paused => return Ok(writeln!(out, "{name} is already paused.")?),
        State::Running => {}
        other => {
            let state = other.name().to_lowercase();
            return Err(Failure(format!("{name} is {state}. Only a running machine can be paused.")));
        }
    }
    let found = run_task(context, machine, PAUSE_TASK, true, out)?.unwrap_or_default();
    if found.state != State::Paused {
        return Err(follow_up(&found, format!("{name} was not paused.")));
    }
    if !found.error.is_empty() {
        writeln!(out, "Note: {}", found.error)?;
    }
    Ok(writeln!(out, "{name} is paused. continue lets it go on.")?)
}

pub(super) fn go_on(context: &Context, machine: &Machine, out: &mut dyn Write) -> Result<()> {
    reconcile_machine(context, machine);
    let name = &machine.name;
    match status(context, machine).state {
        State::Running => return Ok(writeln!(out, "{name} is already running.")?),
        State::Paused => {}
        other => return Err(Failure(format!("{name} is {}, not paused.", other.name().to_lowercase()))),
    }
    let found = run_task(context, machine, CONTINUE_TASK, true, out)?.unwrap_or_default();
    if found.state != State::Running {
        return Err(follow_up(&found, format!("{name} is still paused.")));
    }
    if !found.error.is_empty() {
        writeln!(out, "Note: {}", found.error)?;
    }
    Ok(writeln!(out, "{name} is running.")?)
}
