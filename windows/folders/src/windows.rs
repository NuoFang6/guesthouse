// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The program's own part, and how it's started.

mod ends;
mod errno;
pub mod held;
pub mod opener;
pub mod serve;
pub mod start;
pub mod tree;

pub use ends::{Ends, name_ends, pair, take_ends};
