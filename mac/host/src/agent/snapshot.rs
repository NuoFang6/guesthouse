// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! "Snapshot now", for a machine in any state the agent knows. A stopped one is cloned as it is
//! (`snapshots::take`); a running or paused one through `snapshots::take_running`, held here:
//!
//! - The guest's helper is asked to `sync` while the guest runs (not when it is paused: it could not
//!   answer). An older helper says it does not know the request, a busy port says nothing within
//!   `FLUSH_TIMEOUT`; either way the snapshot is taken without it and says so.
//! - Then, with the turn of QMP `stop` and `cont` held (`Slot::run_state`, the pause path's), QEMU is
//!   asked `query-status`: what QEMU says decides, not the listing, as a pause or continue asked a
//!   moment ago may still wait for its turn. Running: `stop`, the clones, `cont`, the clock set as
//!   after Continue. Held already: the clones only, and it stays held.
//! - A `cont` that fails three times leaves the machine paused, and the listing says so, so Continue
//!   is offered; the snapshot itself is whole and kept.
//!
//! Refused while the machine is installed, starting or shutting down. Unlike the other requests this
//! one answers when it is done: the flush may take up to `FLUSH_TIMEOUT`, the hold well under a second.

use super::{Agent, Status, lock};
use crate::control;
use crate::guest_channel;
use crate::snapshots::{self, Hold, Taken};
use crate::state::Event;
use crate::vmm;
use serde_json::json;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

/// How long the guest has to write its disks out before the snapshot goes on without it.
const FLUSH_TIMEOUT: Duration = Duration::from_secs(5);

impl Agent {
    /// Takes a snapshot called `name` of machine `id`, held for a moment if it runs.
    pub(super) fn snapshot(&self, id: &str, name: &str) -> Result<Taken, String> {
        let (status, run) = {
            let mut slots = lock(&self.shared.slots);
            if let Some(slot) = slots.get_mut(id) {
                let status = slot.status();
                if slot.install.is_running() {
                    return Err("the machine is being installed; take a snapshot once it is done".into());
                }
                if slot.snapshotting {
                    return Err("A snapshot is already in progress.".into());
                }
                if matches!(status, Status::Running | Status::Paused) {
                    // A disc change holds this lock through its settings update. A new
                    // change rechecks snapshotting after taking the lock, before sending QMP.
                    if slot.disc.try_lock().is_err() {
                        return Err("Wait for the disc change to finish before taking a snapshot.".into());
                    }
                    slot.snapshotting = true;
                    self.storage_changed(id, slot);
                }
                (status, slot.run)
            } else {
                (Status::Stopped, 0)
            }
        };
        let machines = &self.shared.config.machines;
        let now = crate::auto_snapshot::unix_now();
        match status {
            Status::Stopped | Status::Failed { .. } => {
                let _sleep_guard = super::power::SleepInhibit::acquire("Guesthouse snapshot");
                snapshots::take(machines, id, name, now).map(|id| Taken { id, running: None })
            }
            Status::Unresponsive => Err("the machine is not responding".into()),
            Status::Starting => Err("the machine is still starting; take the snapshot once it runs".into()),
            Status::ShuttingDown { .. } => Err("the machine is shutting down".into()),
            Status::Running | Status::Paused => {
                let _sleep_guard = super::power::SleepInhibit::acquire("Guesthouse snapshot");
                let run_state = self.run_state(id);
                let mut hold = AgentHold {
                    run_state: &run_state,
                    agent: self,
                    id,
                    guest_runs: status == Status::Running,
                    turn: None,
                    continued: false,
                };
                let taken = snapshots::take_running(machines, id, name, now, &mut hold);
                let continued = hold.continued;
                drop(hold);
                if let Some(slot) = lock(&self.shared.slots).get_mut(id).filter(|s| s.run == run) {
                    slot.snapshotting = false;
                    self.storage_changed(id, slot);
                }
                if continued {
                    self.sync_clock(Some(id));
                }
                taken
            }
        }
    }
}

/// The agent's way of holding a machine for its snapshot.
struct AgentHold<'a> {
    agent: &'a Agent,
    id: &'a str,
    /// The listing said running: its helper can answer.
    guest_runs: bool,
    /// The turn of QMP `stop` and `cont`, from `stop` until `cont`, or until the snapshot is done
    /// when the machine stood held: a continue asked meanwhile waits for it.
    run_state: &'a Mutex<()>,
    turn: Option<MutexGuard<'a, ()>>,
    /// QEMU went on after the clones.
    continued: bool,
}

impl Hold for AgentHold<'_> {
    fn flush(&mut self) -> bool {
        if !self.guest_runs {
            return false;
        }
        let socket = guest_channel::socket_path(&self.agent.shared.config.machines, self.id);
        // The helper may finish after we give up the port. Identify even a late error
        // so the next caller cannot mistake it for its own answer.
        static NEXT_SYNC: AtomicU64 = AtomicU64::new(1);
        let request = json!({"op": "sync", "sync_id": NEXT_SYNC.fetch_add(1, Ordering::Relaxed)});
        match guest_channel::call(&socket, &request, FLUSH_TIMEOUT) {
            Ok(_) => true,
            Err(why) => {
                eprintln!(
                    "guesthouse-agent: {}: the guest did not write its disks out before the snapshot ({why}); \
                     it is taken as a power cut would leave them",
                    self.id
                );
                false
            }
        }
    }

    fn stop(&mut self) -> Result<bool, String> {
        let turn = lock(self.run_state);
        let socket = self.agent.control_socket(self.id);
        let vmm_name = vmm::kind_for_socket(&socket).display_name();
        let ctrl = vmm::control_for_socket(&socket);
        let runs = ctrl
            .is_running()
            .map_err(|error| {
                format!("{vmm_name} did not answer, so the machine was not held for a snapshot: {error}")
            })?
            .ok_or_else(|| format!("{vmm_name} did not report whether the machine runs"))?;
        if runs {
            match self.agent.stop_guest(self.id) {
                Ok(control::Stop::Held) => {}
                Ok(control::Stop::Unconfirmed(error)) => {
                    // Nothing may be cloned until the VMM confirms that disk I/O has drained.
                    // Undo the temporary hold even if its reply was lost.
                    self.cont();
                    return Err(format!("{vmm_name} did not confirm the snapshot hold: {error}"));
                }
                Err(error) => return Err(format!("The machine could not be held for a snapshot: {error}")),
            }
        }
        self.turn = Some(turn);
        Ok(runs)
    }

    fn cont(&mut self) {
        match self.agent.continue_guest(self.id) {
            Ok(()) => self.continued = true,
            Err(error) => {
                eprintln!("guesthouse-agent: {}: cont after the snapshot: {error}; it stays paused", self.id);
                self.agent.apply(self.id, None, Event::Pause);
            }
        }
        self.turn = None;
    }
}

#[cfg(test)]
mod tests;
