//! A running VM asked through QEMU's monitor, by the trait every host asks its own through
//! ([`VmmControl`]).
//!
//! It has no `quit`: a QEMU that has to go is sent a signal ([`crate::vm_host`]), which works when its
//! monitor doesn't.

use crate::context::Context;
use crate::monitor::{Command as Qmp, WATCH_SOCKET};
use crate::tasks::is_paused;
use guesthouse_daemon::slot::Slot;
use guesthouse_vm_control_core::unsupported;
pub use guesthouse_vm_control_core::{Stop, VmmControl};
use serde_json::{Value, json};
use std::io;

/// The VM in one slot, or in this process's own.
pub struct QmpControl<'a> {
    context: &'a Context,
    slot: Option<Slot>,
}

impl<'a> QmpControl<'a> {
    pub fn new(context: &'a Context, slot: Option<Slot>) -> Self {
        Self { context, slot }
    }

    fn ask(&self, command: &Qmp) -> io::Result<Value> {
        accepted(self.context.ask_monitor(self.slot, command))
    }
}

/// QEMU's answer. A refusal and no answer at all are told apart, as a busy monitor refuses nothing.
fn accepted(answer: Option<Value>) -> io::Result<Value> {
    let answer = answer.ok_or_else(silent)?;
    match answer.get("error") {
        Some(error) => Err(io::Error::other(error["desc"].as_str().unwrap_or("QEMU refused.").to_owned())),
        None => Ok(answer),
    }
}

/// The monitor is busy, or there is no VM.
fn silent() -> io::Error {
    io::Error::new(io::ErrorKind::NotConnected, "QEMU's monitor did not answer.")
}

impl VmmControl for QmpControl<'_> {
    fn is_running(&self) -> io::Result<Option<bool>> {
        let answer = self.ask(&Qmp::bare("query-status"))?;
        Ok(answer["return"]["status"].as_str().map(|state| state == "running"))
    }

    /// Asks QEMU where the guest stands after. A monitor that took the command and is then too busy to
    /// say is taken at its word, as a stop that went through and is then rolled back would leave a
    /// held guest with nothing offering Continue.
    fn stop(&self) -> io::Result<Stop> {
        let asked = self.ask(&Qmp::bare("stop"));
        match self.context.run_state(self.slot) {
            Some(state) if is_paused(&state) => Ok(Stop::Held),
            None => asked.map(|_| Stop::Unconfirmed(silent())),
            Some(state) => {
                Err(asked.err().unwrap_or_else(|| io::Error::other(format!("QEMU says {state}."))))
            }
        }
    }

    fn cont(&self) -> io::Result<()> {
        self.ask(&Qmp::bare("cont")).map(drop)
    }

    fn powerdown(&self) -> io::Result<()> {
        self.ask(&Qmp::bare("system_powerdown")).map(drop)
    }

    fn reset(&self) -> io::Result<()> {
        self.ask(&Qmp::bare("system_reset")).map(drop)
    }

    /// On the watch monitor, which leaves the main one free.
    fn send_key(&self, qcode: &str) -> io::Result<()> {
        let key = Qmp::new("send-key", json!({"keys": [{"type": "qcode", "data": qcode}]}));
        let socket = self.context.run_folder(self.slot).join(WATCH_SOCKET);
        accepted(self.context.monitor.ask(&socket, &key)).map(drop)
    }

    /// Only takes the disc out: a running VM is given no other here.
    fn change_disc(&self, path: Option<&str>, force: bool) -> Result<(), String> {
        if path.is_some() {
            return Err(unsupported("put a disc in a running VM").to_string());
        }
        let eject = Qmp::new("eject", json!({"device": "cd0", "force": force}));
        self.ask(&eject).map(drop).map_err(|error| error.to_string())
    }
}
