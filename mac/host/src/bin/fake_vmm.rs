// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! A stand-in for `guesthouse-vmm` and `guesthouse-kosm-helper`, for testing the agent with no guest.
//! The program is for macOS; on any other system it does nothing, so the workspace builds everywhere.

#[cfg(target_os = "macos")]
#[path = "fake_vmm/real.rs"]
mod real;

#[cfg(target_os = "macos")]
fn main() {
    real::main()
}

#[cfg(not(target_os = "macos"))]
fn main() {}
