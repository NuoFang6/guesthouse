//! A plugin's folder as one SHA-256, and its copy into the user's plugins. The SHA-256 is what a
//! machine keeps when the user says yes to a plugin, so a plugin whose files changed since asks again
//! before it runs: it covers every file under the folder, by its path there, its size, whether it may
//! be run, and its bytes.
//!
//! A plugin's folder holds plain files and folders only. A link could point anywhere, and would make
//! what the user said yes to something other than what runs, so a folder with one is refused, as is a
//! name that isn't text. The folder's size, its number of files and its depth are held to limits no
//! plugin needs to pass, so a stray folder can't keep Guesthouse reading.

use crate::failure::{Failure, Result};
use sha2::{Digest, Sha256};
use std::fs::{self, Metadata};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

pub const FOLDER_FILES_MOST: usize = 4096;
pub const FOLDER_BYTES_MOST: u64 = 512 << 20;
const DEPTH_MOST: usize = 16;
const CHUNK: usize = 64 * 1024;

/// One file of a plugin's folder.
struct File {
    /// Its path inside the folder, its parts joined by forward slashes on every system.
    inside: String,
    path: PathBuf,
    size: u64,
    runs: bool,
}

#[cfg(unix)]
fn runs(found: &Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    found.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn runs(_found: &Metadata) -> bool {
    false
}

/// Every file under `folder`, in the order of their paths, once each part of it has passed.
fn files(folder: &Path) -> Result<Vec<File>> {
    let mut found = Vec::new();
    let mut bytes = 0;
    walk(folder, "", 0, &mut found, &mut bytes)?;
    found.sort_by(|one, other| one.inside.cmp(&other.inside));
    Ok(found)
}

fn walk(folder: &Path, inside: &str, depth: usize, found: &mut Vec<File>, bytes: &mut u64) -> Result<()> {
    if depth > DEPTH_MOST {
        return Err(Failure(format!("The plugin's folder goes more than {DEPTH_MOST} folders deep.")));
    }
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            return Err(Failure::new("The plugin's folder has a file whose name isn't text."));
        };
        let path = entry.path();
        let here = if inside.is_empty() { name } else { format!("{inside}/{name}") };
        // Never followed: the entry itself is looked at.
        let kind = fs::symlink_metadata(&path)?;
        if kind.is_dir() {
            walk(&path, &here, depth + 1, found, bytes)?;
        } else if kind.is_file() {
            *bytes = bytes.saturating_add(kind.len());
            if found.len() == FOLDER_FILES_MOST || *bytes > FOLDER_BYTES_MOST {
                return Err(Failure(format!(
                    "The plugin's folder is bigger than a plugin can be: {FOLDER_FILES_MOST} files and {} MiB \
                     at most.",
                    FOLDER_BYTES_MOST >> 20
                )));
            }
            found.push(File { inside: here, path, size: kind.len(), runs: runs(&kind) });
        } else {
            let what = if kind.file_type().is_symlink() { "a link" } else { "neither a file nor a folder" };
            return Err(Failure(format!(
                "{} in the plugin's folder is {what}, which a plugin can't hold.",
                crate::shape::shown(&here)
            )));
        }
    }
    Ok(())
}

/// The SHA-256 of everything in the folder, in lowercase hex.
pub fn folder_sha256(folder: &Path) -> Result<String> {
    hash_files(files(folder)?)
}

/// The signature covers all package files except the detached signature envelope.
/// The normal folder hash still includes every file, as before.
pub fn publisher_digest(folder: &Path) -> Result<String> {
    let mut found = files(folder)?;
    found.retain(|f| f.inside != "publisher.ed25519");
    hash_files(found)
}

fn hash_files(found: Vec<File>) -> Result<String> {
    let mut hash = Sha256::new();
    let mut buffer = vec![0; CHUNK];
    for file in found {
        hash.update(file.inside.as_bytes());
        hash.update([0, u8::from(file.runs)]);
        hash.update(file.size.to_le_bytes());
        let mut opened = fs::File::open(&file.path)?.take(file.size + 1);
        let mut read = 0;
        loop {
            let got = match opened.read(&mut buffer) {
                Ok(0) => break,
                Ok(got) => got,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error.into()),
            };
            hash.update(&buffer[..got]);
            read += got as u64;
        }
        if read != file.size {
            return Err(Failure::new("A file in the plugin's folder changed while it was read."));
        }
    }
    Ok(hash.finalize().iter().map(|byte| format!("{byte:02x}")).collect())
}

/// The SHA-256 of one file, in lowercase hex.
pub(crate) fn file_sha256(path: &Path) -> Result<String> {
    let mut hash = Sha256::new();
    let mut opened = fs::File::open(path)?;
    let mut buffer = vec![0; CHUNK];
    loop {
        match opened.read(&mut buffer) {
            Ok(0) => break,
            Ok(got) => hash.update(&buffer[..got]),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(hash.finalize().iter().map(|byte| format!("{byte:02x}")).collect())
}

/// Copies the folder's files to `to`, which must not be there yet, keeping which may be run. A folder
/// that doesn't pass is refused before anything is made.
pub fn copy_folder(from: &Path, to: &Path) -> Result<()> {
    let found = files(from)?;
    fs::create_dir(to)?;
    for file in found {
        let target = file.inside.split('/').fold(to.to_path_buf(), |path, part| path.join(part));
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(&file.path, &target)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changing_length_after_listing_in_either_direction_fails() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");
        for new in ["a", "abc"] {
            fs::write(&path, "ab").unwrap();
            let listed = files(dir.path()).unwrap();
            fs::write(&path, new).unwrap();
            assert!(hash_files(listed).unwrap_err().0.contains("changed"));
        }
    }

    #[test]
    fn a_size_overflow_is_over_budget() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("file"), "ab").unwrap();
        let mut bytes = u64::MAX - 1;
        assert!(walk(dir.path(), "", 0, &mut vec![], &mut bytes).is_err());
        assert_eq!(bytes, u64::MAX);
    }
}
