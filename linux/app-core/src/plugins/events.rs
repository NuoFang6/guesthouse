//! What happens to a machine, for plugins that were granted `events`, read from the slots' task files,
//! the processes running, and the guest's
//! boots in this run of the VM. Nothing new is kept for it, so it holds whatever started the machine.
//!
//! A plugin that subscribes is told at once each kind that holds now, as its program may connect
//! long after the machine came up: QEMU is up, the agent answers, the start is done, someone is signed
//! in or nobody is, or the machine is stopping. After that it is told each change.

use crate::actions::{boots, waits_for_sign_in};
use crate::context::Context;
use crate::machine::{Kind, Machine};
use crate::slots;
use crate::tasks::{State, Status};
use guesthouse_plugins_core::link::{Event, EventKind};

/// The task that sets a restarted guest's desktop up, once the agent answers again.
const AFTER_RESTART: &str = "after_reboot";
const START: &str = "start";
/// What a plugin is told of a stop that left no words of its own.
const OFF: &str = "The machine is off.";

/// One look at the machine, in the words its events are made from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Look {
    pub state: State,
    /// The running task's action, while one runs.
    pub task: Option<String>,
    pub qemu: Option<u32>,
    /// How many times the guest has booted in this run of the VM, where its firmware says so.
    pub boots: usize,
    /// Windows is up and waits for someone to sign in.
    pub nobody_signed_in: bool,
    /// The machine has the guest agent, as a Windows machine with GPU-PV does.
    pub agent: bool,
    /// What went wrong last, or the note a machine runs on with.
    pub error: String,
}

impl Look {
    pub fn of(context: &Context, machine: &Machine, found: &Status) -> Self {
        let up = found.state != State::Off;
        let boots = found.slot.filter(|_| up).map_or(0, |slot| boots(context, Some(slots::number(slot))));
        Self {
            state: found.state,
            task: found.busy.then(|| found.action.clone()),
            qemu: found.qemu.map(|qemu| qemu.pid),
            boots,
            nobody_signed_in: waits_for_sign_in(&found.error),
            agent: machine.kind == Kind::Windows && machine.has_gpu(),
            error: found.error.clone(),
        }
    }

    /// The machine is off, with nothing going on for it.
    pub fn off(&self) -> bool {
        self.state == State::Off && self.task.is_none()
    }

    fn is(&self, task: &str) -> bool {
        self.task.as_deref() == Some(task)
    }

    fn signed_in_known(&self) -> bool {
        self.agent && self.state == State::Running && !self.is(START)
    }

    /// The `stopped` event, with what the machine last said, or that it is off.
    pub fn stopped(&self) -> Event {
        let reason = if self.error.is_empty() { OFF.to_owned() } else { self.error.clone() };
        Event { kind: EventKind::Stopped, reason: Some(reason) }
    }
}

fn event(kind: EventKind) -> Event {
    Event { kind, reason: None }
}

/// Each kind that holds now, in the order a start goes through them.
pub fn present(now: &Look) -> Vec<Event> {
    let mut held = Vec::new();
    if now.qemu.is_some() {
        held.push(EventKind::QemuUp);
    }
    if now.agent && now.qemu.is_some() && !now.is(AFTER_RESTART) {
        held.push(EventKind::AgentReady);
    }
    if now.state == State::Running && !now.is(START) {
        held.push(EventKind::StartFinished);
    }
    if now.signed_in_known() {
        held.push(if now.nobody_signed_in { EventKind::NobodySignedIn } else { EventKind::SignedIn });
    }
    if matches!(now.state, State::Stopping | State::StoppingStalled) {
        held.push(EventKind::Stopping);
    }
    let mut events: Vec<Event> = held.into_iter().map(event).collect();
    if now.off() {
        events.push(now.stopped());
    }
    events
}

/// What happened between two looks, oldest first.
pub fn changes(before: &Look, now: &Look) -> Vec<Event> {
    let mut said = Vec::new();
    match (before.qemu, now.qemu) {
        (None, Some(_)) => said.push(event(EventKind::QemuUp)),
        (Some(old), Some(new)) if old != new => said.push(event(EventKind::QemuReplaced)),
        _ => {}
    }
    if before.boots > 0 && now.boots > before.boots {
        said.push(event(EventKind::GuestRestarting));
    }
    if before.is(AFTER_RESTART) && !now.is(AFTER_RESTART) && now.agent && now.state == State::Running {
        said.push(event(EventKind::AgentReady));
    }
    if before.is(START) && !now.is(START) && now.state == State::Running {
        said.push(event(EventKind::StartFinished));
    }
    let signed_in = |look: &Look| look.signed_in_known().then_some(!look.nobody_signed_in);
    if let Some(now_signed_in) = signed_in(now)
        && signed_in(before) != Some(now_signed_in)
    {
        said.push(event(if now_signed_in { EventKind::SignedIn } else { EventKind::NobodySignedIn }));
    }
    let stopping = |look: &Look| matches!(look.state, State::Stopping | State::StoppingStalled);
    if stopping(now) && !stopping(before) {
        said.push(event(EventKind::Stopping));
    }
    if now.off() && !before.off() {
        said.push(now.stopped());
    }
    said
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(events: &[Event]) -> Vec<&'static str> {
        events.iter().map(|event| event.kind.word()).collect()
    }

    fn windows(state: State, task: Option<&str>, qemu: Option<u32>) -> Look {
        Look { state, task: task.map(str::to_owned), qemu, agent: true, ..Look::default() }
    }

    #[test]
    fn a_plugin_that_comes_late_is_told_what_holds_now() {
        let starting = windows(State::Starting, Some("start"), Some(10));
        assert_eq!(kinds(&present(&starting)), ["qemu-up", "agent-ready"]);
        let up = windows(State::Running, None, Some(10));
        assert_eq!(kinds(&present(&up)), ["qemu-up", "agent-ready", "start-finished", "signed-in"]);
        let waiting = Look { nobody_signed_in: true, ..up.clone() };
        assert_eq!(
            kinds(&present(&waiting)),
            ["qemu-up", "agent-ready", "start-finished", "nobody-signed-in"]
        );
        let plain = Look { agent: false, ..up };
        assert_eq!(kinds(&present(&plain)), ["qemu-up", "start-finished"]);
        let off = windows(State::Off, None, None);
        assert_eq!(present(&off), [Event { kind: EventKind::Stopped, reason: Some(OFF.into()) }]);
    }

    #[test]
    fn a_start_a_restart_and_a_stop_are_each_said_once() {
        let starting = windows(State::Starting, Some("start"), Some(10));
        let replaced = windows(State::Starting, Some("start"), Some(11));
        assert_eq!(kinds(&changes(&starting, &replaced)), ["qemu-replaced"]);
        let up = windows(State::Running, None, Some(11));
        assert_eq!(kinds(&changes(&replaced, &up)), ["start-finished", "signed-in"]);
        assert!(changes(&up, &up).is_empty());
        let booted = Look { boots: 1, ..up.clone() };
        let restarting = Look { boots: 2, task: Some("after_reboot".into()), ..up.clone() };
        assert_eq!(kinds(&changes(&booted, &restarting)), ["guest-restarting"]);
        let back = Look { boots: 2, ..up.clone() };
        assert_eq!(kinds(&changes(&restarting, &back)), ["agent-ready"]);
        let stopping = windows(State::Stopping, Some("stop"), Some(11));
        assert_eq!(kinds(&changes(&back, &stopping)), ["stopping"]);
        let off =
            Look { error: "Windows did not shut down in time.".into(), ..windows(State::Off, None, None) };
        let said = changes(&stopping, &off);
        assert_eq!(said, [Event { kind: EventKind::Stopped, reason: Some(off.error.clone()) }]);
    }

    #[test]
    fn signing_in_is_said_when_the_note_goes() {
        let up = windows(State::Running, None, Some(10));
        let waiting = Look { nobody_signed_in: true, ..up.clone() };
        assert_eq!(kinds(&changes(&waiting, &up)), ["signed-in"]);
        assert_eq!(kinds(&changes(&up, &waiting)), ["nobody-signed-in"]);
    }
}
