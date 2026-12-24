//! Pause and Continue. A paused machine still counts as running: nothing is done to it that needs one that is off, and
//! the service has it shut down with the others as it stops itself.

use super::{Card, Record, Service, VmmBackend, Work, no_machine, vm_id};
use guesthouse_control::Answer;

impl<W: Work> Service<W> {
    /// Pauses a machine, or has it go on.
    pub(super) fn pause(&self, asked: &str, on: bool) -> Answer {
        let Some(name) = self.machines.find(asked) else { return no_machine(asked) };
        let (running, backend, card) = {
            let entries = self.machines.lock();
            let Some(entry) = entries.get(&name) else { return no_machine(asked) };
            (entry.stop.is_some(), entry.settings.vmm_backend, entry.settings.card.clone())
        };
        let set_up = || Record::load(&self.machines.store.disk(&name)).is_ok_and(|record| record.installed);
        let why_not = if !running {
            Some(format!("{name} isn't running."))
        } else if backend != VmmBackend::Native {
            Some(format!(
                "{name} runs on Hyper-V, where Guesthouse can't pause a machine. It can on its own VMM."
            ))
        } else if on && !set_up() {
            Some(format!("{name} is being set up, so it can't be paused."))
        } else if on && card != Card::None {
            Some(format!("{name} has a graphics card, and pausing hasn't been tried with one yet."))
        } else {
            None
        };
        if let Some(reason) = why_not {
            return Answer::Refused { reason };
        }
        // It tells the machine's windows itself, so nothing of the machines may be held here.
        match self.work.pause(&vm_id(&name), on, self.machines.sink(&name).as_ref()) {
            Ok(()) => Answer::Ok,
            Err(error) => Answer::Refused { reason: format!("{name} {error}") },
        }
    }
}
