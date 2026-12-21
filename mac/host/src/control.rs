// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Shared runtime control types for `VmmControl` (`Stop` and `DISC_LOCKED`).

use std::io;

#[derive(Debug)]
pub enum Stop {
    Held,
    /// The command reached the socket but we could not establish whether the VMM stopped.
    Unconfirmed(io::Error),
}

/// A distinct refusal the app can offer to override on a second click.
pub const DISC_LOCKED: &str = "The guest has locked the disc. Unmount it in the guest or choose Force Eject.";
