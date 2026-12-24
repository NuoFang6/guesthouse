// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Whether a library of the reference TPM is the one that build.ps1 makes here. An older one could lack a fix of
//! TCG's or OpenSSL's, or a patch of ours, and nothing else would show that. build.rs asks this, and a test does.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// In built-from.txt, before the hash of what the library was built by.
const LINE: &str = "Built by: ";

/// All that has a say in what the library is, by the names that go into the hash. `here` is windows/tpm. The sources
/// have their own hash in build.ps1.
pub fn files(here: &Path) -> io::Result<Vec<(String, PathBuf)>> {
    let mut files: Vec<_> =
        ["../edk2.ps1", "build.ps1", "layout.c"].map(|name| (name.to_owned(), here.join(name))).into();
    for patch in fs::read_dir(here.join("patches"))? {
        let patch = patch?;
        files.push((format!("patches/{}", patch.file_name().to_string_lossy()), patch.path()));
    }
    files.sort();
    Ok(files)
}

/// As `Get-RecipeHash` in build.ps1 has it: each file's hash and name, and the hash of that list. Git may have changed
/// the ends of the lines, so they don't count.
pub fn hash(here: &Path) -> io::Result<String> {
    let mut list = Vec::new();
    for (name, path) in files(here)? {
        let mut text = fs::read(path)?;
        text.retain(|&byte| byte != b'\r');
        list.push(format!("{}  {name}", hex(&text)));
    }
    Ok(hex(list.join("\n").as_bytes()))
}

fn hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Why the library in `folder` isn't to be linked.
pub fn check(folder: &Path, here: &Path) -> Result<(), String> {
    let about = folder.join("built-from.txt");
    let text = fs::read_to_string(&about).map_err(|error| format!("{}: {error}", about.display()))?;
    let hash = hash(here).map_err(|error| format!("{}: {error}", here.display()))?;
    match text.lines().find_map(|line| line.strip_prefix(LINE)) {
        Some(by) if by == hash => Ok(()),
        _ => Err(format!(
            "the library in {} is not what windows/tpm/build.ps1 makes now. Build it again, into a new folder",
            folder.display()
        )),
    }
}
