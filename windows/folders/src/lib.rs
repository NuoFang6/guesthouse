// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Folders of a Windows PC for a guest of Guesthouse's own VMM.
//!
//! The VMM is in a jail and opens no file of the user's. So a program of its own serves the folders, with the
//! rights of the user who shares them and never as the system ([`windows::start`]). It has no way to the guest but
//! through the VMM: a pair of pipes for each connection that the guest may have open at once, with the frames of
//! [`link`] in them. In the frames is 9P2000.L, as Hyper-V's own Plan 9 server speaks it, so that a guest mounts a
//! folder in the same way on both.
//!
//! What comes through the pipes is the guest's. [`names`] says which names it may use, and `windows::tree` how a
//! folder is held on to so that no name leads out of it.

pub mod link;
pub mod names;
#[cfg(windows)]
pub mod windows;
