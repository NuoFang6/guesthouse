//! Whether what the installer put here is of one version.

use std::path::Path;

/// What the installer writes last, once every file of its version is there, and deletes before it changes one: `WHOLE`
/// in `windows/setup/src/product/host.rs`.
pub(super) const WHOLE: &str = "installed.txt";
/// Only an installed Guesthouse has it, and no build of the repo.
pub(super) const UNINSTALLER: &str = "uninstall.exe";

/// Whether all that is installed in `folder` is of one version. The VMM, the TPM's program and the firmware are made
/// for each other, and an install that was cut short can leave some of each version, while the service starts again
/// with Windows.
#[allow(clippy::disallowed_methods)] // the host's own files
pub(super) fn is_whole(folder: &Path) -> Result<(), String> {
    // An empty one was never written to the end.
    let was_ended = || folder.join(WHOLE).metadata().is_ok_and(|file| file.is_file() && file.len() > 0);
    if !folder.join(UNINSTALLER).exists() || was_ended() {
        return Ok(());
    }
    Err("Guesthouse's last install didn't get to its end, so its files can be of two versions. Install it \
         again, and the machine starts."
        .into())
}
