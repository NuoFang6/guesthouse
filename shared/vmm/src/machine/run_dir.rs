// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The folder of one run: its sockets, logs and shared memory.

#[cfg(unix)]
use std::fs::{self, DirBuilder, Metadata};
#[cfg(unix)]
use std::io;
use std::path::Path;

#[cfg(windows)]
mod windows;

/// Validate an existing `run_dir` (refusing symlinks, foreign owners, or group/other access)
/// or create it with owner-only `0700` permissions.
#[cfg(unix)]
pub fn validate_or_create_run_dir(run_dir: &Path) -> Result<(), String> {
    if run_dir.as_os_str().is_empty() {
        return Ok(());
    }
    let meta = match fs::symlink_metadata(run_dir) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            create(run_dir)?;
            fs::symlink_metadata(run_dir).map_err(|e| format!("stat run_dir {}: {e}", run_dir.display()))?
        }
        Err(err) => return Err(format!("stat run_dir {}: {err}", run_dir.display())),
    };

    if meta.file_type().is_symlink() {
        return Err(format!("run_dir {} must not be a symlink", run_dir.display()));
    }
    if !meta.is_dir() {
        return Err(format!("run_dir {} is not a directory", run_dir.display()));
    }
    check_access(run_dir, &meta)
}

/// Check an existing `run_dir` (no link or junction, and only the user, Windows and its administrators may
/// change what is in it), or create it for just those three. Others may be able to read in one that was
/// there, which is up to whoever made it.
#[cfg(windows)]
pub fn validate_or_create_run_dir(run_dir: &Path) -> Result<(), String> {
    if run_dir.as_os_str().is_empty() { Ok(()) } else { windows::validate_or_create(run_dir) }
}

#[cfg(unix)]
fn create(run_dir: &Path) -> Result<(), String> {
    let mut builder = DirBuilder::new();
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
        .recursive(true)
        .create(run_dir)
        .map_err(|e| format!("create run_dir {}: {e}", run_dir.display()))?;
    fs::set_permissions(run_dir, std::os::unix::fs::PermissionsExt::from_mode(0o700))
        .map_err(|e| format!("chmod 0700 run_dir {}: {e}", run_dir.display()))?;
    Ok(())
}

#[cfg(unix)]
fn check_access(run_dir: &Path, meta: &Metadata) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;

    // SAFETY: `geteuid` has no preconditions and never fails.
    let expected_uid = unsafe { libc::geteuid() };
    if meta.uid() != expected_uid {
        return Err(format!(
            "run_dir {} is owned by uid {}, expected {expected_uid}",
            run_dir.display(),
            meta.uid()
        ));
    }

    let perms = meta.mode() & 0o777;
    if (perms & 0o077) != 0 {
        return Err(format!(
            "run_dir {} has insecure permissions {:04o} (group/other access forbidden; expected 0700)",
            run_dir.display(),
            perms
        ));
    }
    if (perms & 0o700) != 0o700 {
        return Err(format!(
            "run_dir {} has insufficient owner permissions {:04o} (expected 0700)",
            run_dir.display(),
            perms
        ));
    }
    Ok(())
}
