//! What a machine keeps for its firmware and its TPM, and which VMM has it.
//!
//! Hyper-V keeps both in one file beside the machine's disk, which only Hyper-V reads. Guesthouse's own VMM keeps
//! the firmware's variables in one file there and the TPM's state in another, and Hyper-V reads neither. So a
//! machine belongs to the VMM that ran it first. The other would start it with new ones, and then the firmware
//! wouldn't know what it starts and Windows would find a TPM without its keys. It's refused there instead, and
//! new ones are only made for a machine that never ran, and for one that its user moves (`moving_over`).

use crate::machine::Guest;
use crate::native_vmm::tpm_state;
use crate::record::Record;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

#[cfg(test)]
mod tests;

/// Hyper-V's file, with the firmware's variables and the TPM's state.
pub fn of_hyper_v(disk: &Path) -> PathBuf {
    disk.with_extension("vmgs")
}

/// The firmware's variables on Guesthouse's own VMM. They are made last of all that a new machine gets, so one
/// that has them has the rest too.
pub fn variables(disk: &Path) -> PathBuf {
    disk.with_extension("vars.fd")
}

/// Who has what a machine keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Held {
    /// The machine never ran, and has nothing yet.
    Nobody,
    HyperV,
    /// Guesthouse's own VMM.
    Own,
    /// Guesthouse's own VMM had it, and the variables have gone.
    Lost,
    /// Nobody has it, and nothing says that the machine never ran.
    Unknown,
}

/// Whether the file is there. One that can't be asked about isn't taken for one that isn't.
#[allow(clippy::disallowed_methods)] // the host's own files beside the machine's disk
fn there(file: PathBuf) -> Result<bool, String> {
    file.try_exists().map_err(|error| format!("{}: {error}", file.display()))
}

/// Who has what the machine with this disk keeps. `record` is as it was before this start.
pub fn held(disk: &Path, record: &Record) -> Result<Held, String> {
    let has_moved = record.moved.is_some();
    // Hyper-V's file stays where it is after a move, and doesn't count then.
    Ok(if !has_moved && there(of_hyper_v(disk))? {
        Held::HyperV
    } else if there(variables(disk))? {
        Held::Own
    } else if has_moved || record.identity.is_some() {
        // It got an identity when the own VMM first ran it.
        Held::Lost
    } else if record.installed || !there(Record::path(disk))? {
        Held::Unknown
    } else {
        Held::Nobody
    })
}

/// The same for a machine that starts from a drive's own partitions. How its system starts is on them too, where both
/// VMMs find it, so each keeps variables of its own for it and nothing is lost with the other's.
pub fn held_beside_a_drive(disk: &Path) -> Result<Held, String> {
    Ok(if there(variables(disk))? { Held::Own } else { Held::Nobody })
}

/// Hyper-V's file while a machine that had none is started on it. The file goes again if the machine doesn't get to
/// run, as it's still nobody's then.
pub struct NewOnHyperV(Option<PathBuf>);

impl NewOnHyperV {
    /// Asked before the file is made.
    pub fn before(disk: &Path) -> Result<Self, String> {
        let file = of_hyper_v(disk);
        Ok(Self((!there(file.clone())?).then_some(file)))
    }

    pub fn runs(mut self) {
        self.0 = None;
    }
}

impl Drop for NewOnHyperV {
    fn drop(&mut self) {
        if let Some(file) = &self.0 {
            remove_soon(file);
        }
    }
}

/// Removes a file that whoever had it may only just be letting go of. Says whether it's gone.
#[allow(clippy::disallowed_methods)] // the host's own files beside the machine's disk
pub fn remove_soon(file: &Path) -> bool {
    for _ in 0..40 {
        match fs::remove_file(file) {
            Err(error) if error.kind() != ErrorKind::NotFound => thread::sleep(Duration::from_millis(50)),
            _ => return true,
        }
    }
    false
}

/// Linux has no TPM on either.
fn kept(guest: Guest) -> &'static str {
    match guest {
        Guest::Windows => "its firmware's settings and its TPM's keys",
        Guest::Linux => "its firmware's settings",
    }
}

/// Why the machine with this disk isn't to be put on Guesthouse's own VMM, if it isn't. What else keeps it from
/// starting there can change, and is said at its start.
pub fn refusal_on_the_own(disk: &Path) -> Result<(), String> {
    let record = Record::load(disk)?;
    if held(disk, &record)? != Held::HyperV {
        return Ok(());
    }
    let kept = kept(record.guest);
    Err(format!(
        "This machine has run on Hyper-V, which keeps {kept} in a file that only Hyper-V reads. Guesthouse's own \
         VMM would start it without them, so it stays on Hyper-V. A new machine can be put on it before its first \
         start."
    ))
}

/// Why Hyper-V isn't to start the machine with this disk, if it isn't.
pub fn refusal_on_hyper_v(disk: &Path) -> Result<(), String> {
    let record = Record::load(disk)?;
    let is_whole = match held(disk, &record)? {
        Held::Nobody | Held::HyperV | Held::Unknown => return Ok(()),
        // Windows got a TPM there, whether it's to have one or not.
        Held::Own => record.guest == Guest::Linux || there(tpm_state(disk))?,
        Held::Lost => false,
    };
    // The own VMM refuses one that isn't, so nobody is sent there with it.
    let what_helps = if is_whole {
        "Turn on Native Backend on its Hardware page to run it."
    } else {
        "They aren't all beside its disk any more. Going back to a snapshot from after its first start there brings \
         them back, or putting them beside the disk again."
    };
    let kept = kept(record.guest);
    let new = match record.guest {
        Guest::Windows => "without them, and Windows would find an empty TPM",
        Guest::Linux => "without them",
    };
    Err(format!(
        "This machine has run on Guesthouse's own VMM, which keeps {kept} in files that Hyper-V can't read. \
         Hyper-V would start it {new}, so it isn't started there. {what_helps}"
    ))
}
