// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What build.rs links, and what it doesn't.

#[path = "../recipe.rs"]
mod recipe;

use std::fs;
use std::path::Path;

/// As build.ps1 writes it.
fn library(folder: &Path, here: &Path) {
    let about = format!("MSVC for x64\nBuilt by: {}\nChanged: nothing\n", recipe::hash(here).unwrap());
    fs::write(folder.join("built-from.txt"), about).unwrap();
}

#[test]
fn a_library_that_was_built_otherwise_is_not_linked() {
    let folder = tempfile::tempdir().unwrap();
    let (built, here) = (folder.path().join("built"), folder.path().join("windows/tpm"));
    fs::create_dir_all(here.join("patches")).unwrap();
    fs::create_dir(&built).unwrap();
    let real = Path::new(env!("CARGO_MANIFEST_DIR"));
    for (name, path) in recipe::files(real).unwrap() {
        fs::copy(path, here.join(name)).unwrap();
    }
    assert!(recipe::check(&built, &here).unwrap_err().contains("built-from.txt"));
    library(&built, &here);
    recipe::check(&built, &here).unwrap();

    // Each of them has a say, and the ends of their lines have none.
    for (name, path) in recipe::files(&here).unwrap() {
        let before = fs::read_to_string(&path).unwrap().replace('\r', "");
        fs::write(&path, before.replace('\n', "\r\n")).unwrap();
        recipe::check(&built, &here).unwrap();
        fs::write(&path, before.clone() + "x").unwrap();
        assert!(recipe::check(&built, &here).unwrap_err().contains("Build it again"), "{name}");
        fs::write(&path, before).unwrap();
    }
    fs::write(here.join("patches/2-another.patch"), "").unwrap();
    recipe::check(&built, &here).unwrap_err();
    // One from before this was looked at says nothing of it.
    fs::remove_file(here.join("patches/2-another.patch")).unwrap();
    fs::write(built.join("built-from.txt"), "MSVC for x64\n").unwrap();
    recipe::check(&built, &here).unwrap_err();
}
