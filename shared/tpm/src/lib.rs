// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What a machine's TPM and those who start it share.
//!
//! There are two TPMs. The small one is built into the VMM and is for Linux guests and development. The full one
//! is TCG's reference TPM, for Windows guests, and on a Windows host it runs in a process of its own
//! (`windows/tpm`), since it is a lot of C that reads what a guest wrote. Both keep their [`state`] in the same
//! kind of file, and the VMM talks to the second through [`wire`].

#[cfg(any(test, feature = "testing"))]
pub mod guest;
pub mod log;
pub mod state;
#[cfg(windows)]
pub mod windows;
pub mod wire;
