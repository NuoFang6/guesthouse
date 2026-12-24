//! Moves a machine that Hyper-V has run to Guesthouse's own VMM, and back.
//!
//! Hyper-V's file with the firmware's variables and the TPM's state isn't read (`firmware_state`). The machine gets the
//! variables of a new machine, and Windows a new and empty TPM. These variables don't say what to start, so the
//! firmware starts `\EFI\BOOT\BOOTX64.EFI` from the machine's disk, where it looks on every disk.
//!
//! Before anything else it gets a snapshot, which has its disk and Hyper-V's file as they are. That file stays
//! beside the disk too. What makes the machine the own VMM's is one word in its record, which is written last and in
//! one step: cut off before that, it's still Hyper-V's. Going back is going back to that snapshot, so what was
//! written since goes. Once its user says that the machine works, [`keep`] takes away the snapshot and the file.
//!
//! Nothing here calls into Windows, so all of it is tested on files.

#![allow(clippy::disallowed_methods)] // the host's own files beside the machine's disk

use crate::firmware_state::{Held, held, of_hyper_v, remove_soon, variables};
use crate::machine::Guest;
use crate::native_vmm::tpm_state;
use crate::record::Record;
use crate::settings::BootSettings;
use crate::snapshots::{self, Disks, changed};
use std::fs::{self, File};
use std::io::{self, ErrorKind, Write};
use std::path::Path;

#[cfg(test)]
mod tests;

/// What the snapshot from before is called.
pub const LABEL: &str = "Before moving to Guesthouse's own VMM";
/// How a volume begins that BitLocker has encrypted, or is encrypting, behind the jump there.
const BITLOCKER: &[u8] = b"-FVE-FS-";

/// Whether a partition that begins with `start` has BitLocker, even if that is suspended.
pub fn has_bitlocker(start: &[u8]) -> bool {
    start.get(3..11) == Some(BITLOCKER)
}

/// What a machine gets on the own VMM.
pub struct New<'a> {
    /// The file with the variables that a new machine begins with.
    pub variables: Vec<u8>,
    /// Makes the state of a new TPM, where nothing is yet.
    pub make_tpm: &'a dyn Fn(&Path) -> Result<(), String>,
}

/// Why the machine with these settings has nothing to move, if it hasn't. One that starts from a drive's own partitions
/// has no disk, and each VMM keeps variables of its own for it. So its files say nothing about a move.
pub fn has_a_disk(settings: &BootSettings) -> Result<(), String> {
    if settings.drive.is_none() {
        return Ok(());
    }
    Err("This machine starts from this PC's own partitions and has no disk of its own, so there is nothing to move. \
         To run it on Guesthouse's own VMM, turn on Native Backend on its Hardware page. Its next start says if \
         something is missing there. Turn Native Backend off again, and Hyper-V runs it as before."
        .into())
}

/// The record of the machine with this disk, if it can be moved as far as its files say. Asked before its disk is
/// looked at.
pub fn may_move(disk: &Path) -> Result<Record, String> {
    let record = Record::load(disk)?;
    match held(disk, &record)? {
        Held::HyperV => {}
        Held::Own | Held::Lost => return Err("This machine is on Guesthouse's own VMM already.".into()),
        Held::Nobody => {
            return Err(
                "This machine never ran, so it needs no move. Turn on Native Backend on its Hardware page \
                        before its first start."
                    .into(),
            );
        }
        Held::Unknown => {
            return Err("Hyper-V's file with the settings of this machine's firmware isn't beside its disk, so there \
                        would be no way back."
                .into());
        }
    }
    if !record.installed {
        return Err("This machine isn't set up yet. It can be moved once Hyper-V has set it up.".into());
    }
    snapshots::count_refusal("This machine", snapshots::list(disk)?.len()).map_or(Ok(record), Err)
}

/// Moves the stopped machine, and says which snapshot is its way back. `is_ready` is its user's word that the system
/// in it starts there, which nothing here can tell. `has_bitlocker` is whether any partition of a Windows guest has.
pub fn move_over(
    disk: &Path,
    has_bitlocker: bool,
    is_ready: bool,
    new: New<'_>,
    now: u64,
    disks: &dyn Disks,
) -> Result<u64, String> {
    let record = may_move(disk)?;
    let is_windows = record.guest == Guest::Windows;
    if is_windows && has_bitlocker {
        return Err("BitLocker is on in this Windows, and its key is in the TPM that the machine has on Hyper-V. \
                    Turn BitLocker off in the guest, wait until the disk is decrypted and shut it down. Then it can \
                    be moved."
            .into());
    }
    if !is_ready {
        let what = if is_windows {
            "Windows has to have its driver for NVMe disks turned on"
        } else {
            "This Linux has to have virtio_pci and virtio_blk in its initramfs, and its boot loader at \
             \\EFI\\BOOT\\BOOTX64.EFI on its EFI partition"
        };
        return Err(format!(
            "{what}. Without that it doesn't start on Guesthouse's own VMM. Look in the guest first, and then say \
             that it's ready."
        ));
    }

    let before = snapshots::take(disk, LABEL, now, disks)?;
    let moved = (|| -> Result<(), String> {
        if is_windows {
            // One from an earlier move, which the snapshot has too.
            remove(&tpm_state(disk))?;
            (new.make_tpm)(&tpm_state(disk))?;
            changed();
        }
        put(&variables(disk), &new.variables)?;
        Record { moved: Some(before), ..record }.save(disk)?;
        changed();
        Ok(())
    })();
    // It's still Hyper-V's, and the snapshot is of no use. If it can't go, its user can delete it as any other.
    moved.inspect_err(|_| drop(snapshots::delete(disk, before, disks)))?;
    Ok(before)
}

/// The snapshot that is the way back of the machine with this disk, if it has one. Only its record says that the move
/// was finished. Without that word the machine may have gone on with Hyper-V since the snapshot, so it's an error, and
/// which disk is the right one is for its user to say.
pub fn way_back(disk: &Path) -> Result<Option<u64>, String> {
    let snapshots = snapshots::list(disk)?;
    let record = Record::load(disk);
    if let Ok(Record { moved: Some(before), .. }) = record {
        return Ok(Some(before).filter(|before| snapshots.iter().any(|snapshot| snapshot.id == *before)));
    }
    // The own VMM's variables are there from just before a move's last step until the machine has gone back.
    let is_unsure = record.is_err() || variables(disk).exists();
    if is_unsure && snapshots.iter().any(|snapshot| snapshot.label == LABEL) {
        let why = record.err().map(|error| format!(" ({error})")).unwrap_or_default();
        return Err(format!(
            "It isn't known whether this machine's move to Guesthouse's own VMM was finished{why}. It may have run on \
             Hyper-V since, and going back would lose what it wrote there. So nothing was changed, and its disk and \
             the snapshot \"{LABEL}\" are both kept. If the snapshot is the one you want, go back to it in the \
             machine's snapshots."
        ));
    }
    record.map(|_| None)
}

/// Gives the stopped machine back to Hyper-V as it was before the move. What it wrote since is gone.
pub fn go_back(disk: &Path, disks: &dyn Disks) -> Result<(), String> {
    let before = way_back(disk)?.ok_or(
        "There's no way back for this machine: it wasn't moved, or the snapshot from before is deleted.",
    )?;
    snapshots::revert(disk, before, disks)?;
    // They count for nothing now. The next move makes new ones, so it's no matter if they can't go.
    if held(disk, &Record::load(disk)?)? == Held::HyperV {
        remove_soon(&variables(disk));
        changed();
        remove_soon(&tpm_state(disk));
        changed();
    }
    Ok(())
}

/// Takes away what was kept of the stopped machine from before the move, as its user says that it works. The record
/// goes on saying that it was moved: another snapshot can still bring Hyper-V's file back.
pub fn keep(disk: &Path, disks: &dyn Disks) -> Result<(), String> {
    let record = Record::load(disk)?;
    if record.moved.is_none() || held(disk, &record)? != Held::Own {
        return Err("This machine wasn't moved to Guesthouse's own VMM.".into());
    }
    if let Some(before) = way_back(disk)? {
        snapshots::delete(disk, before, disks)?;
    }
    remove(&of_hyper_v(disk))
}

fn remove(file: &Path) -> Result<(), String> {
    match fs::remove_file(file) {
        Err(error) if error.kind() != ErrorKind::NotFound => {
            return Err(format!("{}: {error}", file.display()));
        }
        _ => changed(),
    }
    Ok(())
}

/// Puts a file in place in one step, and on the disk and not only in Windows' cache.
fn put(path: &Path, contents: &[u8]) -> Result<(), String> {
    let new = path.with_extension("new");
    let written = (|| -> io::Result<()> {
        let mut file = File::create(&new)?;
        file.write_all(contents)?;
        file.sync_all()?;
        drop(file);
        changed();
        fs::rename(&new, path)?;
        changed();
        Ok(())
    })();
    written.map_err(|error| {
        let _ = fs::remove_file(&new);
        format!("The machine's firmware settings couldn't be made ({}): {error}", path.display())
    })
}
