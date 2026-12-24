// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What is Windows' own about it.

mod access;
mod start;

pub use access::{create_secret, keep_for_us, on_a_disk};
/// What [`Started`] has.
pub use guesthouse_jail::windows::Jailed;
pub use start::{Started, start};
