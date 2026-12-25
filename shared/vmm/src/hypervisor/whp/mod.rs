// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Windows Hypervisor Platform backend.
//!
//! - [`WhpPartition`]: one VM, with the local APICs and Hyper-V's own features in the hypervisor
//! - [`WhpStage2Mapper`] (`Stage2Mapper`): guest RAM, ROM and shared BARs
//! - [`WhpIrqChip`] (`IrqChip`): message-signaled interrupts, and lines through an I/O APIC of our own
//! - [`WhpVcpu`]: one virtual processor, its exits handed to the port and memory routers
//! - [`WhpVcpuManager`]: all of them, started, paused, reset and ended together
//! - [`WhpSynic`] (`SynicBackend`): messages and events between a VMBus and the guest
//! - [`WhpClock`] (`VmClock`): the guest's time, which stands still in a pause
//! - [`WhpPit`]: the timer chip's interrupt, from a thread of ours
//!
//! The machine on it is `machine::windows_x86_64`.

#![deny(unsafe_op_in_unsafe_fn)]

mod api;
mod boot;
mod clock;
mod cpuid;
mod crash;
mod foreign;
mod ioapic;
mod irq;
mod memory;
mod msr;
mod partition;
mod pit;
mod synic;
mod vcpu;
mod vcpus;

#[cfg(test)]
pub(crate) mod tests;

pub use boot::{enter_firmware, enter_linux};
pub use clock::WhpClock;
#[cfg(test)]
pub(crate) use cpuid::host_is_amd;
pub use foreign::{LostMemory, WhpForeignMemory};
pub use irq::WhpIrqChip;
pub use memory::{WhpReservation, WhpStage2Mapper};
pub use partition::WhpPartition;
pub use pit::WhpPit;
pub use synic::WhpSynic;
pub use vcpu::{WhpExit, WhpVcpu, WhpVcpuCanceller};
pub use vcpus::{WhpResetCause, WhpVcpuManager, WhpVcpuRemote, WhpVcpuSetup};
