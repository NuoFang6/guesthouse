//! Where a machine's firmware keeps its variables, beside the machine's disk.

use std::path::{Path, PathBuf};

/// Hyper-V's file, with the firmware's variables and the TPM's state.
pub fn of_hyper_v(disk: &Path) -> PathBuf {
    disk.with_extension("vmgs")
}

/// The firmware's variables on Guesthouse's own VMM, which has the TPM's state in another file.
pub fn variables(disk: &Path) -> PathBuf {
    disk.with_extension("vars.fd")
}
