// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Shutdown, restart and reset, including a machine held at pause.

use super::{
    Agent, Duration, Event, Instant, LOOK_AFTER, POLL, QUIT_WAIT, Slot, StartAgain, StartAsk, Status,
    TERM_WAIT, helper, lock, process, state, thread,
};
use crate::state::Ending;
use crate::{guest_channel, vmm};

/// A guest that only restarts is not started for ever. Windows Update restarts a few times too, but
/// boots in between, which takes far longer than this allows for.
const GUEST_RESTARTS_MOST: usize = 5;
const GUEST_RESTARTS_WINDOW: Duration = Duration::from_secs(60);

/// Who a guest is asked to power off by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum By {
    /// Its helper, or else the power button: the user chose Shut Down or Restart. The guest's system
    /// goes without its desktop asking about unsaved work.
    Helper,
    /// The power button alone, which leaves that question to the desktop: the machine is only shut
    /// down because a window or the app was closed.
    Button,
}

impl Agent {
    pub(super) fn shut_down(&self, id: &str, again: Option<StartAgain>) -> Result<(), String> {
        let (ticket, needs_cont) = self.ask(id, Event::ShutDown, again)?;
        self.begin_power_off(id, ticket, needs_cont, By::Helper);
        Ok(())
    }

    pub(super) fn begin_power_off(&self, id: &str, ticket: u64, needs_cont: bool, by: By) {
        let agent = self.clone();
        let id = id.to_string();
        thread::spawn(move || {
            if agent.prepare_shutdown(&id, ticket, needs_cont) {
                agent.power_off(&id, ticket, by);
                if needs_cont {
                    // One that runs on after all has the clock of when it was held.
                    agent.sync_clock(Some(&id));
                }
            }
        });
    }

    /// Starts a machine that is to restart, now that its VMM of `run` has gone. `guest` when the
    /// guest restarts by itself, not when the user asked the agent for it.
    pub(super) fn start_again(&self, id: &str, run: u64, again: StartAgain, guest: bool) {
        let agent = self.clone();
        let id = id.to_string();
        thread::spawn(move || {
            let ask = StartAsk {
                scale: again.scale,
                refresh_hz: again.refresh_hz,
                share_program: again.share_program.as_deref(),
                again: guest,
            };
            let (qemu, rmhost, pvg_host) =
                (again.qemu.as_deref(), again.rmhost.as_deref(), again.pvg_host.as_deref());
            if let Err(why) = agent.start(&id, qemu, rmhost, pvg_host, ask) {
                eprintln!("guesthouse-agent: {id}: starting again after the restart: {why}");
                // Still said to be starting if it did not get as far as a new run: there is none.
                agent.apply(&id, Some(run), Event::Exited(Ending::new(false, why)));
                agent.clear_throwaway(&id);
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

    /// Asks the guest to power off, then waits for it; marks the shutdown stalled if it does not go
    /// in time.
    fn power_off(&self, id: &str, ticket: u64, by: By) {
        let ctrl = vmm::control_for_socket(&self.control_socket(id));
        let config = &self.shared.config;
        // The machine may run again after a wait here, and that VMM and its guest were not asked.
        let still = || self.may_repeat(id, ticket);
        let began = Instant::now();
        let helper = || by == By::Helper && guest_channel::powers_off(&config.machines, id, still);
        let asked = helper();
        if !asked {
            let mut result = Err(std::io::Error::other("not tried"));
            for tried in 0..3 {
                if tried > 0 {
                    thread::sleep(Duration::from_millis(500));
                }
                if !still() {
                    return;
                }
                result = ctrl.powerdown();
                if result.is_ok() {
                    break;
                }
            }
            if let Err(error) = result {
                // A helper that took the request but could not say so leaves nobody to press it on.
                if !self.wait_while(id, ticket, QUIT_WAIT) {
                    eprintln!("guesthouse-agent: {id}: system_powerdown: {error}");
                    self.stall(id, ticket);
                }
                return;
            }
        }
        let again_at = Instant::now() + config.second_press_after;
        // A guest that goes does so within the moment, or no longer answers.
        if self.wait_while(id, ticket, LOOK_AFTER.min(config.second_press_after)) {
            return;
        }
        let machine = crate::store::find(&config.machines, id);
        let windows = !asked && machine.is_ok_and(|machine| machine.kind == crate::launch::WINDOWS);
        let locked = || guest_channel::is_behind_lock_screen(&config.machines, id, still);
        if windows && locked() {
            self.hold_up(id, ticket, Some(guest_channel::BEHIND_LOCK_SCREEN));
        }
        if self.wait_while(id, ticket, again_at.saturating_duration_since(Instant::now())) {
            return;
        }
        // Exactly one more try, not a loop, and by the helper again if it was only busy before. It
        // is made only if this shutdown is still the one the user asked for, and its failure is not
        // worth more than the wait that follows.
        if !asked && still() && helper() {
            eprintln!("guesthouse-agent: {id}: the guest's helper powers off after all");
        } else if still()
            && let Err(error) = ctrl.powerdown()
        {
            eprintln!("guesthouse-agent: {id}: second system_powerdown: {error}");
        }
        // The second press may have worked where the first only woke the display.
        if windows {
            if self.wait_while(id, ticket, config.second_press_after) {
                return;
            }
            if locked() {
                self.pass_over(id, ticket, guest_channel::BEHIND_LOCK_SCREEN);
                return;
            }
            self.hold_up(id, ticket, None);
        }
        let left = config.shutdown_timeout.saturating_sub(began.elapsed());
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
