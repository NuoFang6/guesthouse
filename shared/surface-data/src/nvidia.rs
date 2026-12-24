//! NVIDIA's driver.
//!
//! What is here is what the Linux host has, where a card has seen it. On a Windows host NVIDIA doesn't work yet.

pub mod allocation;
mod layout;
pub mod standard;
pub mod tiling;

pub use layout::{ALLOCATION_617, AllocationLayout};
