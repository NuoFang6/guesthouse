// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The file with a TPM's state, by its path. What is in it is [`guesthouse_tpm::state`]'s.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::Path;

use guesthouse_tpm::state::{Found, Kind, StateFile, write_new};

use crate::storage::open_own;

/// Makes the file at `path` for a new TPM with `state`. One that is there already is left alone.
pub(super) fn create(path: &Path, kind: Kind, state: &[u8]) -> io::Result<()> {
    let mut id = [0; 16];
    crate::os::get_random_bytes(&mut id)?;
    let file = crate::os::create_secret(path)?;
    let written = write_new(&file, kind, &id, state);
    drop(file);
    if written.is_err() {
        // It was made just now, by this call, and nothing has used it.
        let _ = std::fs::remove_file(path);
    }
    written
}

/// Opens the file, which nobody else can write to until it is closed.
pub(super) fn open_alone(path: &Path) -> io::Result<File> {
    let file = open_own(OpenOptions::new().read(true).write(true), path)?;
    #[cfg(windows)]
    crate::os::keep_for_us(&file, path)?;
    Ok(file)
}

/// Opens the file as [`open_alone`] does, and returns the last state in it.
pub(super) fn open(path: &Path, kind: Kind) -> io::Result<(StateFile, Found)> {
    let (file, found) = StateFile::open(open_alone(path)?, kind)?;
    if let Some(doubt) = found.doubt() {
        eprintln!("guesthouse-vmm: {doubt}");
    }
    Ok((file, found))
}

#[cfg(test)]
mod tests {
    use super::*;

    const KIND: Kind = Kind::Builtin;

    fn new_file(folder: &Path) -> std::path::PathBuf {
        let path = folder.join("tpm.state");
        create(&path, KIND, b"first").unwrap();
        path
    }

    #[test]
    fn a_file_that_is_there_is_never_made_anew() {
        let folder = tempfile::tempdir().unwrap();
        let path = new_file(folder.path());
        let error = create(&path, KIND, b"second").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(open(&path, KIND).unwrap().1.state, b"first");
        // Nor does opening one that isn't there make it.
        let missing = folder.path().join("missing");
        let error = open(&missing, KIND).err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert!(!missing.exists());
    }

    #[test]
    fn a_file_that_could_not_be_filled_does_not_stay() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("too long");
        create(&path, KIND, &vec![0; KIND.most() + 1]).unwrap_err();
        assert!(!path.exists());
    }

    #[cfg(windows)]
    #[test]
    fn two_machines_never_have_one_file() {
        let folder = tempfile::tempdir().unwrap();
        let path = new_file(folder.path());
        let first = open(&path, KIND).unwrap();
        assert_eq!(open(&path, KIND).err().unwrap().kind(), io::ErrorKind::ResourceBusy);
        drop(first);
        open(&path, KIND).unwrap();
    }

    /// As one that was copied to a folder which everybody may read.
    #[cfg(windows)]
    #[test]
    fn a_file_that_others_may_read_is_refused() {
        let folder = tempfile::tempdir().unwrap();
        let path = new_file(folder.path());
        let icacls = |rights: &str| {
            let list =
                std::process::Command::new("icacls").arg(&path).args(["/grant", rights]).output().unwrap();
            assert!(list.status.success(), "{list:?}");
        };
        icacls("*S-1-5-18:(F)");
        drop(open(&path, KIND).unwrap());
        icacls("*S-1-5-32-545:(R)");
        let error = open(&path, KIND).err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(error.to_string().contains("S-1-5-32-545"), "{error}");
    }
}
