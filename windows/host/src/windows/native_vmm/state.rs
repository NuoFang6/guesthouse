//! What a machine keeps for its TPM on this VMM.

use crate::native_vmm::{Tpm, tpm_state};
use guesthouse_tpm::state::{self, Kind};
use guesthouse_tpm::windows::{create_secret, open_alone};
use std::fs;
use std::io::{self, ErrorKind};
use std::path::Path;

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
