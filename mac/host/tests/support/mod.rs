// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Stand-ins for what the agent finds on a developer's Mac, so the tests need nothing outside
//! the checkout: UEFI firmware files, the native VMM stand-in (`fake_vmm`) with its companion
//! helper binaries, and the graphics process with its Kosmodrom beside it.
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

/// A copy, not a hard link: macOS now and then kills a program as it starts (SIGKILL) while other
/// links to the same file come and go, as they do with tests side by side.
fn place_regular_exec(src: &Path, dst: &Path) {
    if dst.exists() {
        let _ = fs::remove_file(dst);
    }
    fs::copy(src, dst).unwrap();
}

/// Installs the stand-in native VMM (`fake_vmm`) as regular executable files inside `root/vmm/`
/// alongside `guesthouse-kosm-helper` (and `guesthouse-fsd` if needed). Returns `guesthouse-vmm`.
pub fn vmm_binary(root: &Path) -> PathBuf {
    let folder = root.join("vmm");
    fs::create_dir_all(&folder).unwrap();
    let src = Path::new(env!("CARGO_BIN_EXE_fake_vmm"));
    let vmm = folder.join("guesthouse-vmm");
    let helper = folder.join("guesthouse-kosm-helper");
    let fsd = folder.join("guesthouse-fsd");
    place_regular_exec(src, &vmm);
    place_regular_exec(src, &helper);
    place_regular_exec(src, &fsd);
    vmm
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
