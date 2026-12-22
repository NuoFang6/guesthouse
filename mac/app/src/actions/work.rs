// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Core calls that can take long run on a thread of their own, never on the app's loop thread:
//! a disk copied to another volume, a snapshot's or disk's blocks freed (about a second for a
//! used disk), `system_profiler` and QMP for USB. While one runs, its machine (or the New Machine
//! sheet) is marked: the view shows what it is doing, and a second action on the same machine is
//! refused until the result comes back as `AppMsg::Work`. The window does not close while work
//! that writes is running.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use crate::app::App;
use crate::app::message::AppMsg;

/// What a piece of work is for: a machine, or the New Machine sheet, which has none yet.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Key {
    Machine(String),
    NewMachine,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    LookAtUsb,
    AttachUsb,
    DetachUsb,
    InsertDisc,
    EjectDisc,
    GrowDisk,
    RemoveDisk,
    DiskController,
    LargeMtu,
    PauseOnSleep,
    OnClose,
    TakeSnapshot,
    GoBack,
    DeleteSnapshot,
    Duplicate,
    Export,
    Create,
    CheckStart,
    CheckInstaller,
    MacShortcut,
}

impl Kind {
    /// What the view says while it runs.
    pub fn doing(self) -> &'static str {
        match self {
            Self::LookAtUsb => "Looking for USB devices…",
            Self::AttachUsb => "Attaching the USB device…",
            Self::DetachUsb => "Detaching the USB device…",
            Self::InsertDisc => "Inserting the disc…",
            Self::EjectDisc => "Ejecting the disc…",
            Self::GrowDisk => "Growing the disk…",
            Self::DiskController => "Changing the disk controller…",
            Self::LargeMtu => "Saving the network MTU…",
            Self::OnClose => "Saving the close setting…",
            Self::PauseOnSleep => "Saving the sleep setting…",
            Self::RemoveDisk => "Removing the extra disk…",
            Self::TakeSnapshot => "Taking a snapshot…",
            Self::GoBack => "Reverting to the snapshot…",
            Self::DeleteSnapshot => "Deleting the snapshot…",
            Self::Duplicate => "Copying for the duplicate…",
            Self::Export => "Exporting…",
            Self::Create => "Creating…",
            Self::CheckInstaller => "Checking the Windows ISO…",
            Self::MacShortcut => "Updating Mac Applications…",
            Self::CheckStart => "Checking memory and disk…",
        }
    }

    /// Work that writes holds the window open: cut short, it leaves half a copy behind. USB work
    /// only asks QEMU and the Mac, and the checks before a start only read, so quitting may cut it.
    fn holds_close(self) -> bool {
        !matches!(
            self,
            Self::LookAtUsb | Self::AttachUsb | Self::DetachUsb | Self::CheckStart | Self::CheckInstaller
        )
    }
}

/// What a finished piece of work does on the loop thread.
pub struct Done {
    key: Key,
    finish: Box<dyn FnOnce(&mut App) + Send>,
}

pub enum Msg {
    Done(Done),
    /// The window was asked to close while work that writes was running.
    CloseHeld,
}

#[derive(Default)]
pub struct WorkState {
    running: HashMap<Key, Kind>,
    holding: Arc<AtomicUsize>,
    /// Tests: each job waits for one message here before it calls the core.
    #[cfg(test)]
    pub(crate) gate: Option<Arc<std::sync::Mutex<std::sync::mpsc::Receiver<()>>>>,
}

impl WorkState {
    // A job already on the agent worker stays marked until its reply or disconnection.
    pub(super) fn mark(&mut self, key: Key, kind: Kind) {
        if kind.holds_close() {
            self.holding.fetch_add(1, Ordering::Relaxed);
        }
        self.running.insert(key, kind);
    }

    pub(super) fn clear(&mut self, key: &Key) {
        if self.running.remove(key).is_some_and(Kind::holds_close) {
            self.holding.fetch_sub(1, Ordering::Relaxed);
        }
    }

    /// How many pieces of work that hold the window open are running, for the window's close guard.
    pub fn holding(&self) -> Arc<AtomicUsize> {
        Arc::clone(&self.holding)
    }
}

/// What machine `id` is busy with, if anything.
pub fn of(app: &App, id: &str) -> Option<Kind> {
    app.areas.work.running.get(&Key::Machine(id.to_owned())).copied().or_else(|| {
        // Another client can take a snapshot, too. Its final state notice refreshes the list.
        (app.agent_connected && app.agent_states.get(id).is_some_and(|s| s.snapshotting))
            .then_some(Kind::TakeSnapshot)
    })
}

/// Refuses an action on machine `id` while work on it runs, and says why.
pub fn refuse(app: &mut App, id: &str) -> bool {
    let Some(kind) = of(app, id) else { return false };
    app.set_toast(format!("Wait until this has finished: {}", kind.doing()), false);
    true
}

/// Runs `job` on a thread of its own and `finish` with its result on the loop thread, with `key`
/// marked as busy with `kind` meanwhile. Refused (and `false`) while `key` is busy already.
pub fn run<T: Send + 'static>(
    app: &mut App,
    key: Key,
    kind: Kind,
    job: impl FnOnce() -> T + Send + 'static,
    finish: impl FnOnce(&mut App, T) + Send + 'static,
) -> bool {
    if let Some(busy) = app.areas.work.running.get(&key) {
        app.set_toast(format!("Wait until this has finished: {}", busy.doing()), false);
        return false;
    }
    let tx = app.tx.clone();
    #[cfg(test)]
    let gate = app.areas.work.gate.clone();
    let done_key = key.clone();
    let spawned = thread::Builder::new().name(format!("work-{kind:?}")).spawn(move || {
        #[cfg(test)]
        if let Some(gate) = gate {
            let _ = gate.lock().unwrap().recv_timeout(std::time::Duration::from_secs(20));
        }
        let out = job();
        let finish = Box::new(move |app: &mut App| finish(app, out));
        let _ = tx.send(AppMsg::Work(Msg::Done(Done { key: done_key, finish })));
    });
    if let Err(e) = spawned {
        app.set_toast(format!("Could not start: {e}"), true);
        return false;
    }
    app.areas.work.mark(key, kind);
    true
}

/// Handles `AppMsg::Work` on the loop thread.
pub fn handle(app: &mut App, msg: Msg) {
    match msg {
        Msg::Done(Done { key, finish }) => {
            app.areas.work.clear(&key);
            finish(app);
        }
        Msg::CloseHeld => {
            if let Some(kind) = app.areas.work.running.values().find(|kind| kind.holds_close()) {
                let doing = kind.doing();
                app.set_toast(format!("Wait until this has finished before quitting: {doing}"), false);
            }
        }
    }
}

/// Whether the window must stay open for work that writes; says so when it must.
pub fn hold_close(app: &mut App) -> bool {
    if app.areas.work.holding.load(Ordering::Relaxed) == 0 {
        return false;
    }
    handle(app, Msg::CloseHeld);
    true
}

/// Shows a result as `AppMsg::JobFinished` did: logged, a toast, the machine list read again.
pub fn report(app: &mut App, label: &str, result: Result<Option<String>, String>) {
    match result {
        Ok(Some(msg)) => {
            app.push_log(format!("{label}: {msg}"));
            app.set_toast(msg, false);
        }
        Ok(None) => app.push_log(format!("{label}: completed")),
        Err(err) => {
            app.push_log(format!("{label} failed: {err}"));
            app.set_toast(err, true);
        }
    }
    app.reload_machines();
}
