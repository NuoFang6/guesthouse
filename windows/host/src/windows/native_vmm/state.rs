//! What a machine keeps for its firmware and its TPM on this VMM: made for one that never ran, and copied for a
//! snapshot. Which VMM has it is `crate::firmware_state`'s.

use super::new_id;
use crate::firmware_state::{remove_soon, variables};
use crate::machine::Guest;
use crate::native_vmm::{Firmware, Tpm, tpm_state};
use crate::record::Record;
use guesthouse_tpm::state::{self, Kind};
use guesthouse_tpm::windows::{create_secret, open_alone};
use std::fs::{self, File};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};

/// Which TPM made the state beside the machine's disk. If there is none, none is made: Windows would find a TPM
/// without its keys.
pub(super) fn tpm_of(disk: &Path) -> Result<Option<Tpm>, String> {
    let path = tpm_state(disk);
    match open_alone(&path).and_then(|file| state::kind(&file)) {
        Ok(Kind::Builtin) => Ok(Some(Tpm::BuiltIn)),
        Ok(Kind::Full) => Ok(Some(Tpm::Full)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => {
            Err(format!("The state of the machine's TPM can't be used ({}): {error}", path.display()))
        }
    }
}

/// Makes the state of a new TPM, with no keys, at `path`, where nothing may be yet.
pub(super) fn make_tpm(path: &Path) -> Result<(), String> {
    let id = new_id()?.0.to_le_bytes();
    state::make(path, Kind::Full, &id, b"", create_secret)
        .map_err(|error| format!("The machine's TPM couldn't be made ({}): {error}", path.display()))
}

/// Makes what a machine that never ran has from its first start on. The variables come last and in one step, as a
/// machine that has them has run.
#[allow(clippy::disallowed_methods)] // the host's own files beside the machine's disk
pub(super) fn make(disk: &Path, guest: Guest, firmware: &Firmware) -> Result<(), String> {
    // Even one whose TPM is off: a state that isn't there is always one that was lost. One that is there is from
    // a start that was cut short here, and no guest has seen it.
    if guest == Guest::Windows && tpm_of(disk)?.is_none() {
        make_tpm(&tpm_state(disk))?;
    }
    let path = variables(disk);
    let new = path.with_extension("new");
    let from = firmware.first_variables(guest);
    let put = || -> io::Result<()> {
        // Not by Windows' own copying, which would bring what else the installed file has, as that it's read-only.
        let mut file = File::create(&new)?;
        file.write_all(&fs::read(from)?)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&new, &path)
    };
    put().map_err(|error| {
        let _ = fs::remove_file(&new);
        format!("The machine's firmware settings couldn't be made ({}): {error}", path.display())
    })
}

/// A machine that isn't set up, while it's started. What it got for its first start goes again with this, if its
/// variables are still as they were made: the firmware writes to them before it starts anything, so no guest ran, and
/// nothing is in the TPM that anybody needs. The machine is nobody's then, and Hyper-V can still run it.
#[derive(Debug)]
pub(super) struct New {
    disk: PathBuf,
    /// The installed file that its variables are a copy of.
    from: PathBuf,
}

impl New {
    pub(super) fn of(disk: &Path, guest: Guest, firmware: &Firmware) -> Self {
        Self { disk: disk.to_owned(), from: firmware.first_variables(guest).to_owned() }
    }

    #[allow(clippy::disallowed_methods)] // the host's own files beside the machine's disk
    fn never_ran(&self) -> io::Result<bool> {
        Ok(fs::read(variables(&self.disk))? == fs::read(&self.from)?)
    }
}

impl Drop for New {
    fn drop(&mut self) {
        let Ok(record) = Record::load(&self.disk) else { return };
        if record.installed || !self.never_ran().unwrap_or(false) {
            return;
        }
        // In this order, as a machine with an identity and no variables has lost them, and one with variables and no
        // TPM has lost that.
        if record.identity.is_some() && (Record { identity: None, ..record }).save(&self.disk).is_err() {
            return;
        }
        if remove_soon(&variables(&self.disk)) {
            remove_soon(&tpm_state(&self.disk));
        }
    }
}

/// Copies a TPM's state to a new file, which the same few may open whatever its folder allows. A TPM that has the
/// state open now isn't copied.
#[allow(clippy::disallowed_methods)] // the host's own files beside the machine's disk
pub(in crate::windows) fn copy_tpm(from: &Path, to: &Path) -> io::Result<()> {
    let mut from = open_alone(from)?;
    let mut copy = create_secret(to)?;
    let copied = io::copy(&mut from, &mut copy).and_then(|_| copy.sync_all());
    drop(copy);
    copied.inspect_err(|_| {
        // Made just now, and only a part of it is there.
        let _ = fs::remove_file(to);
    })
}
