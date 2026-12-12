// SPDX-License-Identifier: GPL-2.0-or-later
//! A stopped machine's snapshots. One is a folder of APFS clones of the two files that hold what the
//! machine is, its disk and its firmware variables (the boot entries and Secure Boot keys, which Windows
//! changes as it updates), in `Snapshots/<id>/` inside the machine's folder, with an index beside them;
//! the rules that take plain values are the shared crate's `mac_host`.
//!
//! The rest of the folder stays out. `machine.json` holds what the person chose (the name, processors,
//! memory, graphics, sharing), which going back should no more undo than the Linux host's does; the
//! firmware code and an option ROM are never written; the install's files are gone by the time a
//! snapshot can be taken; and the screen's last size is the window's, not the guest's. A machine here
//! has one disk, so there are no others to keep.
//!
//! One thing more goes with a Linux machine's disk: the driver version its guest last reported, since
//! a disk from before a driver went in has the older driver. A snapshot keeps the version beside its
//! clones and going back puts it back; one taken before this kept none, and going back to it leaves
//! the version unknown.
//!
//! Going back clones the snapshot's files beside the machine's, writes in the index that it is going
//! back, renames them over the machine's and clears the mark. A crash before the mark leaves the
//! machine as it was, and the clones beside it are removed; one after it is finished by the next
//! snapshot call or start, as the clones were whole before the mark was written. Like the Linux host,
//! going back takes no snapshot of its own first: the app says what is lost and asks.

mod clone;

use crate::agent::PID_FILE;
use crate::driver_version;
use crate::install::state::{self as install_state, Phase};
use crate::process;
use crate::store::{self, Machine};
pub use clone::private_bytes;
use guesthouse_basics::json_file::{with_suffix, write_json};
use guesthouse_snapshot_core::mac_host::{
    self, DISK, FIRMWARE_VARS, FOLDER, GOING_BACK_SUFFIX, INDEX, Index, LOCK, TAKING_SUFFIX,
};
pub use guesthouse_snapshot_core::mac_host::{MAX_SNAPSHOT_NAME, MOST};
use serde::Serialize;
use std::fs::{self, File};
use std::io::ErrorKind;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

/// Said of a snapshot the index no longer has, as the Linux host says it.
const GONE: &str = "That snapshot is gone.";

/// A snapshot as the app is told of it.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct Shown {
    pub id: u64,
    pub name: String,
    /// Seconds since 1970 in UTC.
    pub taken: u64,
    /// What its clones hold that nothing else shares, which deleting it frees; `None` where the
    /// volume doesn't say.
    pub own_bytes: Option<u64>,
}

/// Where a machine's state and its snapshots are.
struct Place {
    name: String,
    disk: PathBuf,
    vars: PathBuf,
    snapshots: PathBuf,
    /// A Linux machine's folder, where its guest's reported driver version is kept.
    driver_of: Option<PathBuf>,
}

impl Place {
    fn of(machine: &Machine) -> Result<Place, String> {
        let launch = machine.launch.as_ref().ok_or_else(|| {
            format!("{} has no firmware files in machine.json, so it has no snapshots here.", machine.name)
        })?;
        Ok(Place {
            name: machine.name.clone(),
            disk: launch.disk.clone(),
            vars: launch.firmware_vars.clone(),
            snapshots: Path::new(&machine.folder).join(FOLDER),
            driver_of: (machine.kind == crate::launch::LINUX).then(|| PathBuf::from(&machine.folder)),
        })
    }

    fn snapshot(&self, id: u64) -> PathBuf {
        self.snapshots.join(mac_host::folder_name(id))
    }

    /// Each of the machine's files with the name its clone has in a snapshot.
    fn files(&self) -> [(&Path, &str); 2] {
        [(&self.disk, DISK), (&self.vars, FIRMWARE_VARS)]
    }
}

/// The machine's snapshots, oldest first.
pub fn list(machines: &Path, id: &str) -> Result<Vec<Shown>, String> {
    let place = Place::of(&store::find(machines, id)?)?;
    let index = read_index(&place.snapshots)?;
    let own = |folder: &Path| -> Option<u64> {
        [DISK, FIRMWARE_VARS].iter().map(|file| private_bytes(&folder.join(file))).sum()
    };
    Ok(mac_host::shown(&index)
        .into_iter()
        .map(|entry| Shown {
            own_bytes: own(&place.snapshot(entry.id)),
            id: entry.id,
            name: entry.name,
            taken: entry.taken,
        })
        .collect())
}

/// Takes a snapshot of the stopped machine `id` called `name`, at `now` in seconds since 1970, and
/// says its ID. The clones are made in a folder of their own that becomes the snapshot's only once
/// all of them are there, and the snapshot counts once the index names it.
pub fn take(machines: &Path, id: &str, name: &str, now: u64) -> Result<u64, String> {
    let machine = store::find(machines, id)?;
    let place = Place::of(&machine)?;
    let _held = lock(&place.snapshots)?;
    refuse_unless_stopped(machines, &machine)?;
    finish_going_back_in(&place)?;
    let mut index = read_index(&place.snapshots)?;
    remove_leftovers(&place.snapshots, &index);
    let snapshot = mac_host::add(&mut index, &place.name, name, now)?;
    let taking = with_suffix(&place.snapshot(snapshot), TAKING_SUFFIX);
    fs::create_dir_all(&taking).map_err(|e| format!("Cannot make {}: {e}", taking.display()))?;
    let made = clone_files(&place, &taking)
        .map(|()| place.driver_of.iter().for_each(|machine| driver_version::carry_reported(machine, &taking)))
        .and_then(|()| rename(&taking, &place.snapshot(snapshot)))
        .and_then(|()| write_index(&place.snapshots, &index));
    if let Err(problem) = made {
        let _ = fs::remove_dir_all(&taking);
        let _ = fs::remove_dir_all(place.snapshot(snapshot));
        return Err(problem);
    }
    Ok(snapshot)
}

fn clone_files(place: &Place, into: &Path) -> Result<(), String> {
    for (file, kept_as) in place.files() {
        if !file.is_file() {
            return Err(format!("{} is not there: {}", what(place, kept_as), file.display()));
        }
        clone::clone_file(file, &into.join(kept_as), &what(place, kept_as))?;
    }
    Ok(())
}

/// "Windows 11's disk", for a sentence about the file kept as `kept_as`.
fn what(place: &Place, kept_as: &str) -> String {
    let file = if kept_as == DISK { "disk" } else { "firmware settings" };
    format!("{}'s {file}", place.name)
}

/// Puts the stopped machine `id` back as the snapshot `snapshot` has it, disk and firmware settings.
/// The snapshot stays, as do the others. What the machine holds now is gone: the app asks first.
pub fn go_back(machines: &Path, id: &str, snapshot: u64) -> Result<(), String> {
    let machine = store::find(machines, id)?;
    let place = Place::of(&machine)?;
    let _held = lock(&place.snapshots)?;
    refuse_unless_stopped(machines, &machine)?;
    finish_going_back_in(&place)?;
    let mut index = read_index(&place.snapshots)?;
    if !index.snapshots.iter().any(|entry| entry.id == snapshot) {
        return Err(GONE.into());
    }
    let from = place.snapshot(snapshot);
    for (file, kept_as) in place.files() {
        let back = with_suffix(file, GOING_BACK_SUFFIX);
        let _ = fs::remove_file(&back);
        let cloned = if from.join(kept_as).is_file() {
            clone::clone_file(&from.join(kept_as), &back, &what(&place, kept_as))
        } else {
            Err("The snapshot's files are gone, so the machine stays as it is.".to_owned())
        };
        if let Err(problem) = cloned {
            remove_going_back_clones(&place);
            return Err(problem);
        }
    }
    // Unknown while the disk changes, which is the safe side, then the snapshot's.
    if let Some(machine) = &place.driver_of {
        driver_version::forget_reported(machine)?;
    }
    index.going_back = Some(snapshot);
    if let Err(problem) = write_index(&place.snapshots, &index) {
        remove_going_back_clones(&place);
        return Err(problem);
    }
    finish_going_back_in(&place)?;
    place.driver_of.iter().for_each(|machine| driver_version::carry_reported(&from, machine));
    Ok(())
}

/// Deletes the snapshot `snapshot` of machine `id`. Its clones are files of their own, so this is
/// safe while the machine runs, unlike the Linux host's, whose snapshots are inside the disk in use.
/// Out of the index first: a crash before its folder is gone leaves a leftover the next snapshot
/// clears, never a snapshot without its files.
pub fn delete(machines: &Path, id: &str, snapshot: u64) -> Result<(), String> {
    let place = Place::of(&store::find(machines, id)?)?;
    let _held = lock(&place.snapshots)?;
    let mut index = read_index(&place.snapshots)?;
    mac_host::remove(&mut index, snapshot).ok_or(GONE)?;
    write_index(&place.snapshots, &index)?;
    let folder = place.snapshot(snapshot);
    fs::remove_dir_all(&folder).map_err(|e| format!("Cannot remove {}: {e}", folder.display()))
}

/// Finishes a going back that a crash cut short, before machine `machine` starts: a start on its
/// disk from one time and its firmware settings from another could leave Windows unable to boot.
/// Nothing for a machine with no snapshots, as one with no firmware files never has any.
pub fn finish_going_back(machine: &Machine) -> Result<(), String> {
    let Ok(place) = Place::of(machine) else { return Ok(()) };
    if !place.snapshots.is_dir() {
        return Ok(());
    }
    let _held = lock(&place.snapshots)?;
    finish_going_back_in(&place)
}

/// With the lock held: a going back the index marks has its clones renamed over the machine's files,
/// those not yet renamed, and the mark cleared; with no mark, clones a cut-short going back left are
/// removed, as the machine's files are still whole.
fn finish_going_back_in(place: &Place) -> Result<(), String> {
    let mut index = read_index(&place.snapshots)?;
    if index.going_back.is_none() {
        remove_going_back_clones(place);
        return Ok(());
    }
    for (file, _) in place.files() {
        let back = with_suffix(file, GOING_BACK_SUFFIX);
        if back.exists() {
            rename(&back, file)?;
        }
    }
    index.going_back = None;
    write_index(&place.snapshots, &index)
}

fn remove_going_back_clones(place: &Place) {
    for (file, _) in place.files() {
        let _ = fs::remove_file(with_suffix(file, GOING_BACK_SUFFIX));
    }
}

/// Refuses a machine that runs, by the agent's pid file for its QEMU (the store always says off), or
/// whose install hasn't finished: a disk being written can't be cloned whole, and one put back from
/// under a running guest would be wrecked.
pub(crate) fn refuse_unless_stopped(machines: &Path, machine: &Machine) -> Result<(), String> {
    let pid_file = store::run_folder(machines, &machine.id).join(PID_FILE);
    if process::read_file(&pid_file).is_some_and(|pid| process::is_running(&pid)) {
        return Err(format!("Shut {} down first.", machine.name));
    }
    let installer = machine.launch.as_ref().is_some_and(|launch| launch.installer.is_some());
    let install = install_state::load(Path::new(&machine.folder)).map(|info| info.state);
    if installer || matches!(install, Some(Phase::Running | Phase::Failed)) {
        return Err(format!("{} has not finished installing.", machine.name));
    }
    Ok(())
}

/// Holds the machine's snapshot lock until what is returned is dropped.
fn lock(snapshots: &Path) -> Result<File, String> {
    fs::create_dir_all(snapshots).map_err(|e| format!("Cannot make {}: {e}", snapshots.display()))?;
    let path = snapshots.join(LOCK);
    let file = File::options()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("Cannot open {}: {e}", path.display()))?;
    // SAFETY: flock has no memory effects; the descriptor is open for the call.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(format!("Cannot lock {}: {}", path.display(), std::io::Error::last_os_error()));
    }
    Ok(file)
}

/// The index, or an empty one when there is none yet.
fn read_index(snapshots: &Path) -> Result<Index, String> {
    match fs::read_to_string(snapshots.join(INDEX)) {
        Ok(text) => mac_host::read_index(&text).map_err(|e| format!("The snapshot index can't be read: {e}")),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(Index::default()),
        Err(error) => Err(format!("Cannot read the snapshot index: {error}")),
    }
}

/// Writes the index through a file beside it renamed over it, so a crash leaves the old or the new.
fn write_index(snapshots: &Path, index: &Index) -> Result<(), String> {
    write_json(&snapshots.join(INDEX), index).map_err(|e| format!("Cannot write the snapshot index: {e}"))
}

/// Removes what a crash left in the snapshots folder; with the lock held.
fn remove_leftovers(snapshots: &Path, index: &Index) {
    let Ok(entries) = fs::read_dir(snapshots) else { return };
    let names: Vec<String> =
        entries.flatten().map(|entry| entry.file_name().to_string_lossy().into()).collect();
    for name in mac_host::leftovers(index, names.iter().map(String::as_str)) {
        let _ = fs::remove_dir_all(snapshots.join(name));
    }
}

fn rename(from: &Path, to: &Path) -> Result<(), String> {
    fs::rename(from, to).map_err(|e| format!("Cannot move {} to {}: {e}", from.display(), to.display()))
}

#[cfg(test)]
mod tests;
