// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Shutdown, restart and reset, including a machine held at pause.

use super::{
    Agent, Duration, Event, Instant, POLL, QUIT_WAIT, Slot, StartAgain, StartAsk, Status, TERM_WAIT, control,
    lock, process, state, thread,
};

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

    /// Starts a machine whose restart was asked for, now that it has stopped.
    pub(super) fn start_again(&self, id: &str, again: StartAgain) {
        let agent = self.clone();
        let id = id.to_string();
        thread::spawn(move || {
            let ask = StartAsk {
                scale: again.scale,
                refresh_hz: again.refresh_hz,
                share_program: again.share_program.as_deref(),
            };
            let (qemu, rmhost, pvg_host) =
                (again.qemu.as_deref(), again.rmhost.as_deref(), again.pvg_host.as_deref());
            if let Err(why) = agent.start(&id, qemu, rmhost, pvg_host, ask) {
                eprintln!("guesthouse-agent: {id}: starting again after the restart's shutdown: {why}");
            }
        });
    }

    /// Resets a running machine at once over QMP (`system_reset`), as a reset button: nothing in
    /// the guest is asked. QEMU resets its devices, our graphics device too, which tells the
    /// graphics process as it does at a guest's own reboot; the machine stays running.
    pub(super) fn reset(&self, id: &str) -> Result<(), String> {
        let status = lock(&self.shared.slots).get(id).map(Slot::status).unwrap_or(Status::Stopped);
        state::can_reset(&status).map_err(|refused| refused.0)?;
        control::talk(&self.control_socket(id), Some("system_reset"))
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
        let socket = self.control_socket(id);
        let mut result = Err(std::io::Error::other("not tried"));
        for _ in 0..3 {
            result = control::talk(&socket, Some("system_powerdown"));
            if result.is_ok() {
                break;
            }
            thread::sleep(Duration::from_millis(500));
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
        if let Err(error) = control::talk(&socket, Some("system_powerdown")) {
            eprintln!("guesthouse-agent: {id}: second system_powerdown: {error}");
        }
        let left = config.shutdown_timeout.saturating_sub(config.second_press_after);
        if !self.wait_while(id, ticket, left) {
            self.stall(id, ticket);
        }
    }

    /// Force off: QMP `quit`, then SIGTERM if the process is still there.
    fn quit(&self, id: &str, ticket: u64) {
        if let Err(error) = control::talk(&self.control_socket(id), Some("quit")) {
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
