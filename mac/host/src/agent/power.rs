// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! System sleep is one hold across all machines. The notification thread waits for the
//! workers, never for a particular QEMU, disk or snapshot. A wake consumes the hold once,
//! whether the notification or the two clocks got there first.

use super::{Agent, Status, clock, lock};
use crate::control::Stop;
use crate::state::Event;
use crate::store;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

// IOKit/IOMessage.h: iokit_common_msg(n) = sys_iokit | n.
const CAN_SLEEP: u32 = 0xe000_0270;
const WILL_SLEEP: u32 = 0xe000_0280;
const CANCELLED: u32 = 0xe000_0290;
const DID_WAKE: u32 = 0xe000_0300;

// Room for vCPU parking (2 s) plus disk and NVRAM flush, shared by all
// machines. Still well short of IOKit's 30 s. No retry loop on this path.
const BUDGET: Duration = Duration::from_secs(5);

// IOKit/pwr_mgt/IOPMLib.h: prevent idle system sleep without forcing the display awake.
const PREVENT_USER_IDLE_SYSTEM_SLEEP: &str = "PreventUserIdleSystemSleep";
const IOPM_ASSERTION_LEVEL_ON: u32 = 255;
// CoreFoundation/CFString.h: kCFStringEncodingUTF8.
const CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;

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
    fn IOPMAssertionCreateWithName(
        assertion_type: *const c_void,
        assertion_level: u32,
        assertion_name: *const c_void,
        assertion_id: *mut u32,
    ) -> i32;
    fn IOPMAssertionRelease(assertion_id: u32) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFStringCreateWithBytes(
        alloc: *const c_void,
        bytes: *const u8,
        num_bytes: isize,
        encoding: u32,
        is_external_representation: u8,
    ) -> *const c_void;
    fn CFRelease(cf: *const c_void);
}

/// Best-effort IOKit power assertion that prevents idle system sleep while held.
#[must_use]
pub(crate) struct SleepInhibit(Option<u32>);

impl SleepInhibit {
    pub(crate) fn acquire(reason: &str) -> Self {
        let assertion_type = cf_string(PREVENT_USER_IDLE_SYSTEM_SLEEP);
        let assertion_name = cf_string(reason);
        if assertion_type.is_null() || assertion_name.is_null() {
            if !assertion_name.is_null() {
                // SAFETY: `assertion_name` was created by `CFStringCreateWithBytes`.
                unsafe { CFRelease(assertion_name) };
            }
            if !assertion_type.is_null() {
                // SAFETY: `assertion_type` was created by `CFStringCreateWithBytes`.
                unsafe { CFRelease(assertion_type) };
            }
            log_inhibit_failure_once("CFStringCreateWithBytes returned null");
            return Self(None);
        }

        let mut id: u32 = 0;
        // SAFETY: both CFStrings are valid non-null references and `id` is a valid out pointer.
        let result = unsafe {
            IOPMAssertionCreateWithName(assertion_type, IOPM_ASSERTION_LEVEL_ON, assertion_name, &mut id)
        };
        // SAFETY: both CFStrings were created by `CFStringCreateWithBytes` and are no longer needed.
        unsafe {
            CFRelease(assertion_name);
            CFRelease(assertion_type);
        }

        if result == 0 {
            Self(Some(id))
        } else {
            log_inhibit_failure_once(&format!("IOPMAssertionCreateWithName failed ({result:#x})"));
            Self(None)
        }
    }
}

impl Drop for SleepInhibit {
    fn drop(&mut self) {
        if let Some(id) = self.0.take() {
            // SAFETY: `id` was returned by a successful `IOPMAssertionCreateWithName`.
            let _ = unsafe { IOPMAssertionRelease(id) };
        }
    }
}

fn cf_string(text: &str) -> *const c_void {
    // SAFETY: `text` is valid UTF-8 for `text.len()` bytes; a null allocator uses kCFAllocatorDefault.
    unsafe {
        CFStringCreateWithBytes(
            std::ptr::null(),
            text.as_ptr(),
            text.len() as isize,
            CF_STRING_ENCODING_UTF8,
            0,
        )
    }
}

fn log_inhibit_failure_once(detail: &str) {
    static LOGGED: AtomicBool = AtomicBool::new(false);
    if !LOGGED.swap(true, Ordering::Relaxed) {
        eprintln!("guesthouse-agent: could not inhibit idle sleep: {detail}");
    }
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
        use crate::vmm::{NativeControl, VmmControl};
        let native = NativeControl::new(socket);
        if native.is_running().ok().flatten() != Some(true) {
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
        // cont on wake. Only a definite refusal rolls the pause back.
        match native.stop_once() {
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

#[cfg(test)]
mod sleep_inhibit_tests {
    use super::*;

    #[test]
    fn sleep_budget_is_five_seconds() {
        assert_eq!(BUDGET, Duration::from_secs(5));
    }

    #[test]
    fn sleep_inhibit_acquires_and_releases_on_drop() {
        let guard = SleepInhibit::acquire("Guesthouse unit test");
        assert!(guard.0.is_some());
        drop(guard);
    }
}
