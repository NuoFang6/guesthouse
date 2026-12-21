// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! A snapshot of a running machine: its disks as a power cut at that moment would leave them, with
//! no memory. Programs that run are not kept; going back starts the machine from that disk, its
//! file systems replay their journals, and what a program had not saved is not there.
//!
//! The order, and why:
//! 1. The guest is asked to write what it holds to its disks (its helper's `sync`), while it runs:
//!    a held guest can do nothing. Best effort: an older helper, or none that answers, leaves the
//!    snapshot crash-consistent without it, and the entry says so (`Running::flushed`).
//! 2. The machine is held (QMP `stop`). QEMU then waits for every disk request under way and flushes
//!    its block layer before it answers (`do_vm_stop`: `bdrv_drain_all`, `bdrv_flush_all`), so the
//!    files are whole and still. A machine already paused is left so: it is still already.
//! 3. The clones (`clonefile`): metadata work, the same instant for every file.
//! 4. The machine goes on (`cont`), whatever became of the clones: a failed snapshot never leaves a
//!    machine held. Its clock is set by the caller, as after Continue.
//!
//! Who holds the machine is the agent's (`agent::snapshot`), behind `Hold`, so this is tested with
//! a fake one.

use super::Running;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::Instant;

/// What a snapshot of a running machine needs of whoever runs it.
pub trait Hold {
    /// Asks the guest to write what it holds to its disks: true when it said it did.
    fn flush(&mut self) -> bool;
    /// Holds the machine: true when this held it, false when it stood held already and is to be left
    /// so. An error stops the snapshot before anything is cloned.
    fn stop(&mut self) -> Result<bool, String>;
    /// Lets the machine `stop` held go on. Called whatever became of the clones; a failure here is
    /// the holder's to show (the machine is then paused).
    fn cont(&mut self);
}

/// A snapshot just taken, as the agent answers it.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Taken {
    pub id: u64,
    /// How it was taken when the machine ran; none for a stopped machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running: Option<Running>,
}

/// Takes a snapshot of the running or paused machine `id` called `name`, at `now` in seconds since
/// 1970, holding it with `hold` while the clones are made. Refused for a machine being installed.
pub fn take_running(
    machines: &Path,
    id: &str,
    name: &str,
    now: u64,
    hold: &mut dyn Hold,
) -> Result<Taken, String> {
    super::take_with(machines, id, name, now, Some(hold))
}

/// Flush, hold, `clone`, go on: how it was taken, or why the clones were not made.
pub(super) fn held(
    hold: &mut dyn Hold,
    clone: impl FnOnce() -> Result<(), String>,
) -> Result<Running, String> {
    let flushed = hold.flush();
    let started = Instant::now();
    let stopped = hold.stop()?;
    let made = clone();
    if stopped {
        hold.cont();
    }
    let held_ms = stopped.then(|| u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
    made.map(|()| Running { flushed, held_ms })
}
