// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! One removable CD per machine. The installer's boot and answer discs are separate.

use super::{Agent, Status, control, lock, store};
use crate::install::state::Phase;

impl Agent {
    pub(super) fn change_disc(&self, id: &str, path: Option<&str>, force: bool) -> Result<(), String> {
        let machines = &self.shared.config.machines;
        let (run, drive) = {
            let slots = lock(&self.shared.slots);
            let slot = slots.get(id).ok_or("Start the machine before changing a live disc.")?;
            if slot.install.is_running()
                || slot
                    .install
                    .info
                    .as_ref()
                    .is_some_and(|info| matches!(info.state, Phase::Running | Phase::Failed))
            {
                return Err("Wait for installation to finish before changing the disc.".into());
            }
            if slot.snapshotting {
                return Err("Wait for the snapshot to finish before changing the disc.".into());
            }
            if slot.status() != Status::Running {
                return Err("The machine is not ready for a live disc change.".into());
            }
            (slot.run, slot.disc.clone())
        };
        let mut locked = drive.try_lock().map_err(|_| "A disc change is already in progress.")?;
        if force && (path.is_some() || !*locked) {
            return Err("Force Eject is available only after the guest locks the disc.".into());
        }
        *locked = false;
        store::check_disc(path)?;
        let machine = store::find(machines, id)?;
        let launch = machine.launch.ok_or("This machine has no disc drive.")?;
        if launch.installer.is_some() || launch.answer_disc.is_some() {
            return Err("Wait for installation to finish before changing the disc.".into());
        }
        let mut session = control::Session::open(&self.control_socket(id))
            .map_err(|error| format!("The disc drive is not ready: {error}"))?;
        // Never send an old request to a newly started QEMU on the same socket path.
        if !lock(&self.shared.slots).get(id).is_some_and(|slot| {
            slot.run == run
                && slot.status() == Status::Running
                && !slot.install.is_running()
                && !slot.snapshotting
        }) {
            return Err("The machine is no longer ready for a disc change.".into());
        }
        let changed = match session.change_disc(path, force) {
            // Ask the guest only on an explicit eject, never on a replacement or rollback.
            Err(why) if why == control::DISC_LOCKED && path.is_none() && !force => {
                session.ask_guest_to_eject()
            }
            result => result,
        };
        if let Err(why) = changed {
            *locked = why == control::DISC_LOCKED;
            return Err(why);
        }
        if let Err(why) = store::remember_disc(machines, id, path) {
            let previous = launch.disc.as_ref().and_then(|p| p.to_str());
            return match session.change_disc(previous, false) {
                Ok(()) => Err(why),
                Err(undo) => Err(format!("{why} The live drive changed and could not be restored: {undo}")),
            };
        }
        // Other windows and clients reload the same machine.json on a state notice.
        let slots = lock(&self.shared.slots);
        if let Some(slot) = slots.get(id).filter(|s| s.run == run) {
            self.storage_changed(id, slot);
        }
        Ok(())
    }
}
