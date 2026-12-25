//! NVIDIA's driver.
//!
//! What is here is what the Linux host has, and the Windows host uses it too.

pub mod allocation;
mod layout;
pub mod standard;
pub mod tiling;

pub use layout::{ALLOCATION_617, AllocationLayout};
