// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! System sleep is one hold across all machines. The notification thread waits for the
//! workers, never for a particular QEMU, disk or snapshot. A wake consumes the hold once,
//! whether the notification or the two clocks got there first.

use super::{Agent, Status, clock, lock};
use crate::control::{Session, Stop};
use crate::state::Event;
use crate::store;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

// IOKit/IOMessage.h: iokit_common_msg(n) = sys_iokit | n.
const CAN_SLEEP: u32 = 0xe000_0270;
const WILL_SLEEP: u32 = 0xe000_0280;
const CANCELLED: u32 = 0xe000_0290;
const DID_WAKE: u32 = 0xe000_0300;

// One normal QMP handshake (2 s) plus a second to drain disks, shared by all
// machines. Well short of IOKit's 30 s. No retry loop on this path.
const BUDGET: Duration = Duration::from_secs(3);

trait PowerNotice {
    fn message(&self) -> u32;
    fn allow(self);
}

struct SystemNotice {
    message: u32,
    root: u32,
    token: isize,
}

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOAllowPowerChange(root: u32, token: isize) -> i32;
}

impl PowerNotice for SystemNotice {
    fn message(&self) -> u32 {
        self.message
    }

    fn allow(self) {
        // SAFETY: the live registration and its notification ID come from IOKit.
        let result = unsafe { IOAllowPowerChange(self.root, self.token) };
        if result != 0 {
            eprintln!("guesthouse-agent: IOAllowPowerChange failed ({result:#x})");
        }
    }
}

/// # Safety
/// A non-null agent and the root connection live for the process. The message and token are
/// the arguments of that connection's IOServiceInterestCallback.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_agent_power(agent: *const Agent, message: u32, root: u32, token: isize) {
    // SAFETY: the agent shell keeps the agent alive for the lifetime of the registration.
    let Some(agent) = (unsafe { agent.as_ref() }) else { return };
    let start = Instant::now();
    agent.power(SystemNotice { message, root, token }, BUDGET);
    match message {
        WILL_SLEEP => {
            eprintln!("guesthouse-agent: system sleep acknowledged after {} ms", start.elapsed().as_millis())
        }
        DID_WAKE => eprintln!("guesthouse-agent: system woke"),
        _ => {}
    }
}

pub(super) struct Sleep {
    deadline: Instant,
    held: Vec<(String, u64)>,
}

struct Simulated(u32);

impl PowerNotice for Simulated {
    fn message(&self) -> u32 {
        self.0
    }

    // Returning from the request is the acknowledgement.
    fn allow(self) {}
}

impl Agent {
    pub(super) fn debug_power(&self, event: &str) -> Result<(), String> {
        if !self.shared.debug_power {
            return Err("debug_power is disabled".into());
        }
        let message = match event {
            "will_sleep" => WILL_SLEEP,
            "did_wake" => DID_WAKE,
            _ => return Err("expected will_sleep or did_wake".into()),
        };
        self.power(Simulated(message), BUDGET);
        Ok(())
    }

    fn power(&self, notice: impl PowerNotice, budget: Duration) {
        match notice.message() {
            CAN_SLEEP => notice.allow(), // Just a question. Someone else may still veto.
            WILL_SLEEP => {
                self.hold_for_sleep(Instant::now() + budget);
                notice.allow();
            }
            // Resume on the first wake, including a maintenance wake. The clock
            // fallback also detects elapsed sleep without waiting for the display.
            DID_WAKE | CANCELLED => self.wake(true, clock::slept_ms()),
            _ => {} // In particular, devices are not ready at SystemWillPowerOn.
        }
    }

    fn hold_for_sleep(&self, deadline: Instant) {
        {
            let mut sleep = lock(&self.shared.sleep);
            if sleep.is_some() {
                return;
            }
            *sleep = Some(Sleep { deadline, held: Vec::new() });
        }
        let (done, all) = mpsc::channel::<()>();
        let agent = self.clone();
        // Keep even the settings reads and contention for the slots off the callback.
        let _ = thread::Builder::new().spawn(move || {
            let slots = lock(&agent.shared.slots);
            for (id, slot) in slots.iter() {
                if slot.status() != Status::Running || slot.install.is_running() {
                    continue;
                }
                let (agent, id, ticket, done) = (agent.clone(), id.clone(), slot.ticket, done.clone());
                let _ = thread::Builder::new().spawn(move || {
                    agent.sleep_one(&id, ticket, deadline);
                    drop(done);
                });
            }
        });
        // The last sender drops only after the last answer or failed attempt.
        let _ = all.recv_timeout(deadline.saturating_duration_since(Instant::now()));
    }

    fn sleep_one(&self, id: &str, ticket: u64, deadline: Instant) {
        if !store::find(&self.shared.config.machines, id).is_ok_and(|m| m.pause_on_sleep) {
            return;
        }
        let run_state = self.run_state(id);
        let _turn = lock(&run_state);
        if Instant::now() >= deadline {
            return;
        }
        // Check the VMM itself too: an external stop or an I/O error is not our hold.
        let socket = self.control_socket(id);
        if crate::vmm::kind_for_socket(&socket) == crate::vmm::VmmKind::GuesthouseVmm {
            use crate::vmm::{NativeControl, VmmControl};
            let native = NativeControl::new(socket);
            if native.is_running().ok().flatten() != Some(true) {
                return;
            }
            let ticket = {
                let mut sleep = lock(&self.shared.sleep);
                let Some(sleep) =
                    sleep.as_mut().filter(|s| s.deadline == deadline && Instant::now() < deadline)
                else {
                    return;
                };
                let Ok(Some(ticket)) = self.change(id, Event::Pause, Some(ticket)) else { return };
                sleep.held.push((id.to_owned(), ticket));
                ticket
            };
            match native.stop_once() {
                Ok(Stop::Held) => {}
                Ok(Stop::Unconfirmed(error)) => {
                    eprintln!("guesthouse-agent: {id}: no answer to stop before sleep: {error}");
                }
                Err(error) => self.finish_change(id, ticket, "stop", Err(error)),
            }
            return;
        }
        let Ok(mut qmp) = Session::open(&socket) else { return };
        if !qmp.call("query-status", None).is_ok_and(|s| s["running"] == true) {
            return;
        }
        let ticket = {
            let mut sleep = lock(&self.shared.sleep);
            let Some(sleep) = sleep.as_mut().filter(|s| s.deadline == deadline && Instant::now() < deadline)
            else {
                return;
            };
            let Ok(Some(ticket)) = self.change(id, Event::Pause, Some(ticket)) else { return };
            sleep.held.push((id.to_owned(), ticket));
            ticket
        };
        // A lost answer may mean stop took effect. Keep the ticket for a compensating
        // cont on wake. Only a definite QMP refusal rolls the pause back.
        match qmp.stop() {
            Ok(Stop::Held) => {}
            Ok(Stop::Unconfirmed(error)) => {
                eprintln!("guesthouse-agent: {id}: no answer to stop before sleep: {error}");
            }
            Err(error) => self.finish_change(id, ticket, "stop", Err(error)),
        }
    }

    pub(super) fn wake(&self, notified: bool, slept_ms: u64) {
        let mut sleep = lock(&self.shared.sleep);
        let noticed = self.shared.wake.noticed(slept_ms);
        if !(noticed || notified && sleep.is_some()) {
            return;
        }
        // Only machines already running. A held guest's clock must wait for cont.
        self.sync_clock(None);
        if let Some(sleep) = sleep.take() {
            for (id, ticket) in sleep.held {
                let _ = self.resume(&id, Some(ticket));
            }
        }
    }
}

#[cfg(test)]
mod tests;
