//! Pause and Continue, and the menu that Shut Down opens where a machine can be paused. The shared window has more in
//! that menu on other hosts: this one's service restarts no machine, and Force Stop is Shut Down's own second step
//! (`stopping.rs`).

use super::*;
use guesthouse_ui::PowerEntryVm;
use guesthouse_ui::areas::dialogs::PowerAsk;

/// What the menu has for `machine`. Where it's empty, Shut Down is a button that asks at once.
pub(super) fn power_menu(machine: &Machine) -> Vec<PowerEntryVm> {
    let entry = |label: &str, ask, enabled| PowerEntryVm { label: label.into(), ask, enabled };
    let first = match machine.state {
        State::Paused => entry("Continue", PowerAsk::Continue, palette::can_continue(machine)),
        State::Running if palette::is_on_own_vmm(machine) => {
            entry("Pause", PowerAsk::Pause, palette::can_pause(machine))
        }
        _ => return Vec::new(),
    };
    vec![first, entry("Shut Down", PowerAsk::ShutDown, palette::can_ask_to_stop(machine))]
}

impl Main {
    /// Does what an entry of a machine's power menu says.
    pub(super) fn power(&mut self, name: &str, ask: PowerAsk) {
        match ask {
            PowerAsk::Pause => self.pause_machine(name, true),
            PowerAsk::Continue => self.pause_machine(name, false),
            PowerAsk::ShutDown => self.stop_machine(name),
            // The menu has none of these here.
            PowerAsk::Restart | PowerAsk::ForceRestart | PowerAsk::ForceOff => {}
        }
    }

    /// Pauses a machine, or lets it go on, if that can be done now.
    pub(super) fn pause_machine(&mut self, name: &str, on: bool) {
        let can = if on { palette::can_pause } else { palette::can_continue };
        if self.machines().iter().any(|machine| machine.name == name && can(machine)) {
            self.ask_of(name.to_owned(), if on { Job::Pause } else { Job::Continue });
        }
    }
}
