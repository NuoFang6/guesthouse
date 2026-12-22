// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What a Mac helper shares with QEMU and with the process that takes its place.

// The graphics device's wire tests use the message size on every host.
pub mod link;
pub mod modes;

#[cfg(target_os = "macos")]
pub mod environment;
#[cfg(target_os = "macos")]
mod guest_memory;
#[cfg(target_os = "macos")]
mod guest_ram;
#[cfg(target_os = "macos")]
pub mod jail;
#[cfg(target_os = "macos")]
pub mod keep;
#[cfg(target_os = "macos")]
mod memory;
/// The guest's memory, from the files QEMU sends to the words a device reads and writes.
#[cfg(target_os = "macos")]
pub mod ram {
    #[cfg(any(test, feature = "test-memory"))]
    pub use crate::guest_memory::for_test;
    pub use crate::guest_memory::{GuestMemory, PAGE_BYTES, Range};
    pub use crate::guest_ram::{HostMem, Shared, map, receive};
    pub use crate::memory::{Window, host_pointer};
}
#[cfg(target_os = "macos")]
pub mod socket;
