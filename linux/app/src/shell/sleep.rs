//! Pauses opted-in running machines when this PC sleeps and continues them on wake, using
//! systemd-logind's `PrepareForSleep` signal and a `"delay"` sleep inhibitor lock on the system
//! bus. On systems without logind or a system bus, this sits quietly and does nothing.

use guesthouse_app_core::context::Context;
use guesthouse_app_core::pause::{continue_after_sleep, pause_for_sleep};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::OwnedFd;

const SERVICE: &str = "org.freedesktop.login1";
const PATH: &str = "/org/freedesktop/login1";
const INTERFACE: &str = "org.freedesktop.login1.Manager";

/// Holds the background listener for host sleep/wake transitions.
pub struct SleepGuard {
    stop: Arc<AtomicBool>,
}

impl SleepGuard {
    pub fn start(context: Arc<Context>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = stop.clone();
        let _ = thread::Builder::new().name("app-sleep".into()).spawn(move || {
            run_listener(context, stop_flag);
        });
        Self { stop }
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Drop for SleepGuard {
    fn drop(&mut self) {
        self.stop();
    }
}

fn acquire_delay_lock(proxy: &Proxy<'_>) -> Option<OwnedFd> {
    proxy
        .call::<_, _, OwnedFd>(
            "Inhibit",
            &("sleep", "Guesthouse", "Pause running virtual machines before sleep", "delay"),
        )
        .ok()
}

/// Tracks which machines were paused by a host sleep event so wake only continues those.
#[derive(Debug, Default)]
struct SleepState {
    held: Vec<String>,
}

impl SleepState {
    fn on_signal(
        &mut self,
        going_to_sleep: bool,
        pause: impl FnOnce() -> Vec<String>,
        resume: impl FnOnce(&[String]),
    ) {
        if going_to_sleep {
            let paused = pause();
            for id in paused {
                if !self.held.contains(&id) {
                    self.held.push(id);
                }
            }
        } else if !self.held.is_empty() {
            let ids = std::mem::take(&mut self.held);
            resume(&ids);
        }
    }
}

fn run_listener(context: Arc<Context>, stop: Arc<AtomicBool>) {
    let Ok(bus) = Connection::system() else { return };
    let Ok(proxy) = Proxy::new(&bus, SERVICE, PATH, INTERFACE) else { return };
    let Ok(signals) = proxy.receive_signal("PrepareForSleep") else { return };
    let mut lock = acquire_delay_lock(&proxy);
    let mut state = SleepState::default();

    for signal in signals {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let Ok(going_to_sleep) = signal.body().deserialize::<bool>() else { continue };
        if going_to_sleep {
            state.on_signal(true, || pause_for_sleep(&context), |_| {});
            // Release the delay inhibitor so systemd proceeds with suspend.
            lock = None;
        } else {
            // Re-arm the delay lock for the next sleep before resuming guests.
            lock = acquire_delay_lock(&proxy);
            state.on_signal(false, Vec::new, |ids| continue_after_sleep(&context, ids));
        }
    }
    drop(lock);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wake_continues_only_the_machines_paused_by_sleep() {
        let mut state = SleepState::default();
        let mut resumed = Vec::new();
        state.on_signal(false, Vec::new, |ids| resumed.extend_from_slice(ids));
        assert!(resumed.is_empty(), "wake without a prior sleep pauses nothing");

        state.on_signal(true, || vec!["w11".to_owned(), "arch".to_owned()], |_| {});
        state.on_signal(false, Vec::new, |ids| resumed.extend_from_slice(ids));
        assert_eq!(resumed, ["w11", "arch"]);

        resumed.clear();
        state.on_signal(false, Vec::new, |ids| resumed.extend_from_slice(ids));
        assert!(resumed.is_empty(), "a second wake does not resume twice");
    }
}
