//! The golden files the tests hold the crate to, in `tests/golden`.
//! `GUESTHOUSE_WRITE_GOLDEN=1 cargo test -p guesthouse-plugins-core` writes them afresh, after
//! something they hold was changed on purpose.

#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};

const WRITE: &str = "GUESTHOUSE_WRITE_GOLDEN";
pub const MANIFESTS: [&str; 4] = ["echo", "external", "full", "payload-only"];

pub fn path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden").join(name)
}

pub fn read(name: &str) -> String {
    let path = path(name);
    fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// Fails unless `made` is the golden file's text, byte for byte.
pub fn holds(name: &str, made: &str) {
    let path = path(name);
    if std::env::var_os(WRITE).is_some() {
        fs::write(&path, made).unwrap();
        return;
    }
    let kept = fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    assert!(
        kept == made,
        "{name} is not what the crate makes:\n{made}\nIf that changed on purpose, run {WRITE}=1 cargo test \
         -p guesthouse-plugins-core"
    );
}

/// A folder of the test's own, empty.
pub fn folder(name: &str) -> PathBuf {
    let folder = std::env::temp_dir().join(format!("guesthouse-plugins-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    folder
}
