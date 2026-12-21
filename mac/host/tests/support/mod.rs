// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Stand-ins for what the agent finds on a developer's Mac, so the tests need nothing outside
//! the checkout: QEMU's firmware files, and the graphics process with its Kosmodrom beside it.
//! Not every test uses every one.
#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};

/// Makes `root/firmware` with the files an install looks for. Returns its path.
pub fn firmware_dir(root: &Path) -> PathBuf {
    let firmware = root.join("firmware");
    fs::create_dir_all(&firmware).unwrap();
    for name in ["edk2-aarch64-code.fd", "edk2-aarch64-vars.fd", "kosmfb.rom"] {
        fs::write(firmware.join(name), "x").unwrap();
    }
    firmware
}

/// The stand-in graphics process (`fake_pvg_host`) as the agent wants the real one: in a folder
/// with Kosmodrom's dylib beside it, here an empty file. Makes `root/graphics` and returns the
/// program's path in it.
pub fn graphics_process(root: &Path) -> PathBuf {
    let folder = root.join("graphics");
    fs::create_dir_all(&folder).unwrap();
    let program = folder.join("guesthouse-pvg-host");
    if !program.exists() {
        std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_fake_pvg_host"), &program).unwrap();
    }
    fs::write(folder.join(guesthouse_core::launch::KOSM_DYLIB), b"").unwrap();
    program
}
