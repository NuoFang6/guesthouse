//! What the setup keeps beside a machine's record: the disk of a readied start, and the list of what
//! the last one changed. Both are about one system, so they go when the machine gets another.

use super::plan::KNOWS_THE_OWN_VMM;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// The setup's disk for the machine whose (absent) disk is `disk`, beside its record.
pub fn setup_disk(disk: &Path) -> PathBuf {
    disk.with_file_name("drive-setup.vhdx")
}

/// The manifest the last setup left, kept beside the machine's record for the removal's list.
pub fn kept_manifest(disk: &Path) -> PathBuf {
    disk.with_file_name("drive-setup-manifest.txt")
}

/// Keeps the list that a start with the setup's disk left. None after one that ended well means that the
/// system's changes were undone, and then the kept one is of nothing any more.
#[allow(clippy::disallowed_methods)] // the host's own files, not a guest's disk
pub fn keep_manifest(disk: &Path, manifest: Option<&str>, ended_well: bool) -> Result<(), String> {
    let kept = kept_manifest(disk);
    match manifest {
        Some(manifest) => {
            std::fs::write(&kept, manifest).map_err(|error| format!("{}: {error}", kept.display()))
        }
        None if ended_well => remove(&kept).map(|_| ()),
        None => Ok(()),
    }
}

/// Whether the system was set up by a Guesthouse whose guest mode knows Hyper-V alone. One that was never set up
/// has no list. A list that can't be read counts as an old one.
#[allow(clippy::disallowed_methods)] // the host's own files, not a guest's disk
pub fn knows_hyper_v_alone(disk: &Path) -> bool {
    match std::fs::read_to_string(kept_manifest(disk)) {
        Ok(manifest) => !manifest.lines().any(|line| line.trim_end() == KNOWS_THE_OWN_VMM),
        Err(error) => error.kind() != ErrorKind::NotFound,
    }
}

/// Takes the disk of a readied start away, and the kept list too unless the machine still starts from
/// the same system (`same`). Says whether a start was readied.
pub fn forget(disk: &Path, same: bool) -> Result<bool, String> {
    let readied = remove(&setup_disk(disk))?;
    if !same {
        remove(&kept_manifest(disk))?;
    }
    Ok(readied)
}

#[allow(clippy::disallowed_methods)] // the host's own files, not a guest's disk
fn remove(path: &Path) -> Result<bool, String> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("{} couldn't be deleted: {error}", path.display())),
    }
}
