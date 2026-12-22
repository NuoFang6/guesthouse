// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Shutdown, restart and reset, including a machine held at pause.

use super::{
    Agent, Duration, Event, Instant, POLL, QUIT_WAIT, Slot, StartAgain, StartAsk, Status, TERM_WAIT, helper,
    lock, process, state, thread,
};
use crate::snapshots::Denied;
use crate::state::Ending;
use crate::vmm;

/// A guest that only restarts is not started for ever. Windows Update restarts a few times too, but
/// boots in between, which takes far longer than this allows for.
const GUEST_RESTARTS_MOST: usize = 5;
const GUEST_RESTARTS_WINDOW: Duration = Duration::from_secs(60);

impl Agent {
    pub(super) fn shut_down(&self, id: &str, again: Option<StartAgain>) -> Result<(), String> {
        let (ticket, needs_cont) = self.ask(id, Event::ShutDown, again)?;
        self.begin_power_off(id, ticket, needs_cont);
        Ok(())
    }

    pub(super) fn begin_power_off(&self, id: &str, ticket: u64, needs_cont: bool) {
        let agent = self.clone();
        let id = id.to_string();
        thread::spawn(move || {
            if agent.prepare_shutdown(&id, ticket, needs_cont) {
                agent.power_off(&id, ticket);
            }
        });
    }

    /// Starts a machine that is to restart, now that its VMM of `run` has gone. `guest` when the
    /// guest restarts by itself, not when the user asked the agent for it.
    pub(super) fn start_again(&self, id: &str, run: u64, again: StartAgain, guest: bool) {
        let agent = self.clone();
        let id = id.to_string();
        thread::spawn(move || {
            let run = if guest {
                run
            } else {
                // A copy that deletes itself went as it stopped.
                if !agent.shared.config.machines.join(&id).exists() {
                    return;
                }
                // Said to be starting from here on, so that a wait can be called off and a failure told.
                // Refused only if somebody has started it by now.
                let Ok(run) = agent.begin(&id, Event::Start) else { return };
                run
            };
            let ask = StartAsk {
                scale: again.scale,
                refresh_hz: again.refresh_hz,
                share_program: again.share_program.as_deref(),
                again: guest,
                restart: true,
                began: None,
            };
            let (qemu, rmhost, pvg_host) =
                (again.qemu.as_deref(), again.rmhost.as_deref(), again.pvg_host.as_deref());
            if let Err(Denied { busy, why }) = agent.start(&id, qemu, rmhost, pvg_host, ask) {
                eprintln!("guesthouse-agent: {id}: starting again after the restart: {why}");
                // Still said to be starting if it did not get as far as a new run: there is none.
                let status = agent.apply(&id, Some(run), Event::Exited(Ending::new(false, why)));
                // A copy is not deleted only because another was at it. Off is what the user chose.
                if !busy || status == Status::Stopped {
                    agent.clear_throwaway(&id);
                }
            }
        });
    }

    /// Resets a running machine at once, as a reset button: nothing in the guest is asked. The VMM
    /// leaves as it does at a guest's own restart, and the machine is started again.
    pub(super) fn reset(&self, id: &str) -> Result<(), String> {
        let status = lock(&self.shared.slots).get(id).map(Slot::status).unwrap_or(Status::Stopped);
        state::can_reset(&status).map_err(|refused| refused.0)?;
        vmm::control_for_socket(&self.control_socket(id))
            .reset()
            .map_err(|error| format!("Could not reset the machine: {error}"))?;
        eprintln!("guesthouse-agent: {id}: reset");
        Ok(())
    }

    pub(super) fn force_off(&self, id: &str) -> Result<(), String> {
        let (ticket, _) = self.ask(id, Event::ForceOff, None)?;
        let agent = self.clone();
        let id = id.to_string();
        thread::spawn(move || agent.quit(&id, ticket));
        Ok(())
    }

    /// Asks the guest to power off, then waits for it; marks the shutdown stalled if it does
    /// not go in time.
    fn power_off(&self, id: &str, ticket: u64) {
        let ctrl = vmm::control_for_socket(&self.control_socket(id));
        let mut result = Err(std::io::Error::other("not tried"));
        for _ in 0..3 {
            result = ctrl.powerdown();
            if result.is_ok() {
                break;
            }
            thread::sleep(Duration::from_millis(500));
            // The machine may run again by now, and that VMM was not asked.
            if !self.may_repeat(id, ticket) {
                return;
            }
        }
        if let Err(error) = result {
            eprintln!("guesthouse-agent: {id}: system_powerdown: {error}");
            self.stall(id, ticket);
            return;
        }
        let config = &self.shared.config;
        if self.wait_while(id, ticket, config.second_press_after) {
            return;
        }
        // Exactly one more press, not a loop. It is sent only if this shutdown is still the one
        // the user asked for, and its failure is not worth more than the wait that follows.
        if self.may_repeat(id, ticket)
            && let Err(error) = ctrl.powerdown()
        {
            eprintln!("guesthouse-agent: {id}: second system_powerdown: {error}");
        }
        let left = config.shutdown_timeout.saturating_sub(config.second_press_after);
        if !self.wait_while(id, ticket, left) {
            self.stall(id, ticket);
        }
    }

    /// Force off: VMM `quit`, then SIGTERM if the process is still there.
    fn quit(&self, id: &str, ticket: u64) {
        if let Err(error) = vmm::control_for_socket(&self.control_socket(id)).quit() {
            eprintln!("guesthouse-agent: {id}: quit: {error}");
        }
        if self.wait_while(id, ticket, QUIT_WAIT) {
            return;
        }
        let pid = lock(&self.shared.slots).get(id).and_then(|slot| slot.pid.clone());
        if let Some(pid) = pid {
            eprintln!("guesthouse-agent: {id}: still there after quit, sending SIGTERM to {}", pid.pid);
            process::terminate(&pid);
        }
        if !self.wait_while(id, ticket, TERM_WAIT) {
            self.stall(id, ticket);
        }
    }

    /// Waits up to `limit` while the machine stays in the shutdown the user asked for under
    /// `ticket`. True when it left that, because it stopped or because the user asked again.
    fn wait_while(&self, id: &str, ticket: u64, limit: Duration) -> bool {
        let deadline = Instant::now() + limit;
        loop {
            {
                let slots = lock(&self.shared.slots);
                let slot = slots.get(id);
                let waiting = slot.is_some_and(|slot| {
                    slot.ticket == ticket && matches!(slot.status(), Status::ShuttingDown { .. })
                });
                if !waiting {
                    return true;
                }
            }
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(POLL);
        }
    }
}

/// Makes the end of a guest that restarts too often one that is not started again.
pub(super) fn limit_restarts(ending: &mut Ending, restarts: &mut Vec<Instant>, now: Instant) {
    if ending.restarts && !helper::may_replace(restarts, now, GUEST_RESTARTS_MOST, GUEST_RESTARTS_WINDOW) {
        let how = format!(
            "The guest restarted {} times within {} seconds",
            GUEST_RESTARTS_MOST + 1,
            GUEST_RESTARTS_WINDOW.as_secs()
        );
        *ending = Ending { log: ending.log.take(), ..Ending::new(false, how) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::pause;
    use crate::store;
    use crate::throwaway::DELETE_WHEN_STOPPED;
    use std::fs::{self, File};

    /// What is left of a copy that deletes itself once a restart, of its `guest` or the user's, has
    /// failed: whether its folder is there, and its state. `held` is what another process has locked in
    /// it, and `off` has it forced off meanwhile.
    fn after_failed_restart(guest: bool, held: Option<&str>, off: bool) -> (bool, Status) {
        let dir = tempfile::tempdir().unwrap();
        let machines = dir.path().join("Machines");
        let folder = machines.join("m");
        fs::create_dir_all(folder.join("Snapshots")).unwrap();
        fs::create_dir_all(store::run_folder(&machines, "m")).unwrap();
        for file in ["code.fd", "vars.fd", "disk.img", "Snapshots/lock", DELETE_WHEN_STOPPED] {
            fs::write(folder.join(file), b"").unwrap();
        }
        let json = r#"{"name": "m", "kind": "windows", "cores": 2, "memory_mb": 512, "throwaway": true,
            "disk": "disk.img", "firmware_code": "code.fd", "firmware_vars": "vars.fd"}"#;
        fs::write(folder.join("machine.json"), json).unwrap();
        let lock_held = held.map(|file| {
            let file = File::open(folder.join(file)).unwrap();
            file.try_lock().unwrap();
            file
        });
        let agent = Agent::new(pause::tests::config(machines));
        let before = if guest { Status::Starting } else { Status::Stopped };
        lock(&agent.shared.slots).entry("m".into()).or_default().status = Some(before);
        agent.start_again("m", 0, StartAgain::default(), guest);
        let state = || lock(&agent.shared.slots)["m"].status();
        let deadline = Instant::now() + Duration::from_secs(10);
        while state() == Status::Stopped {
            assert!(Instant::now() < deadline, "the machine is plainly off");
            thread::sleep(Duration::from_millis(5));
        }
        if off {
            agent.force_off("m").unwrap();
        }
        while state().is_alive() {
            assert!(Instant::now() < deadline, "the restart neither failed nor was called off");
            thread::sleep(Duration::from_millis(20));
        }
        thread::sleep(Duration::from_millis(500));
        drop(lock_held);
        (folder.exists(), state())
    }

    #[test]
    fn a_copy_is_not_deleted_because_another_was_at_it_when_its_guest_restarted() {
        assert!(after_failed_restart(true, Some("Snapshots/lock"), false).0);
        // It cannot start here at all, as there is no VMM; and off is what the user wants.
        assert!(!after_failed_restart(true, None, false).0);
        assert!(!after_failed_restart(true, Some("Snapshots/lock"), true).0);
    }

    #[test]
    fn a_restart_of_the_users_that_fails_says_why_and_does_not_end_as_off() {
        let (there, status) = after_failed_restart(false, Some("Snapshots/lock"), false);
        assert_eq!(status.reason(), Some("A snapshot of m is still being taken or put back."));
        assert!(there);
        assert!(after_failed_restart(false, None, false).1.reason().is_some());
        assert_eq!(after_failed_restart(false, Some("Snapshots/lock"), true).1, Status::Stopped);
    }
}
