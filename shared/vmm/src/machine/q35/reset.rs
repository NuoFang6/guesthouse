// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Resetting the machine's devices inside the running process.

use std::fmt::Display;
use std::time::{Duration, Instant};

use super::Q35Board;
use crate::error::VmmError;
use crate::mem::GuestMemory;
use crate::psci::ExitReason;

/// Longer than any device handler may keep a vCPU busy (`swtpm` alone gets 15 s for some commands).
pub(crate) const RESET_PHASE_TIMEOUT: Duration = Duration::from_secs(30);
/// How long all devices, and on Linux the GPU daemon, get together to let go of guest RAM.
pub(crate) const QUIET_TIMEOUT: Duration = Duration::from_secs(10);
/// A guest can reset in a loop. After this many lines only every power of two is logged.
const LOGGED_RESETS: u64 = 32;

impl Q35Board {
    /// Return every device to power-on state. Requires all vCPUs parked. Every interrupt line is
    /// low afterwards, and no device starts anything new. What a disc drive had under way can still
    /// land in guest RAM until [`Self::wait_devices_quiet`] has returned.
    pub(crate) fn reset_devices(&self) -> Result<(), VmmError> {
        // Unmaps all BARs with their memory slots and ioeventfds, then resets each function.
        // NVMe and virtio wait for their I/O there, the AHCI doesn't. The host bridge reopens SMRAM, wiping what was closed.
        self.pci_bus.reset_all();
        if let Some(smm) = &self.smm
            && !smm.is_power_on_layout()
        {
            return Err(VmmError::hypervisor("SMRAM could not be reopened"));
        }
        if let Some(ramfb) = &self.ramfb {
            ramfb.reset();
        }
        // Port devices: fw_cfg, COM1, RTC, PM and SMI registers, PCI address latch, port B.
        self.pio.reset_all();
        // Fixed MMIO devices: TPM, GED, and the variable flash, which is also written back.
        self.mmio.reset_all();
        Ok(())
    }

    /// After [`Self::reset_devices`], wait until nothing the last guest started can still reach guest RAM. An error
    /// says that this is not certain, and the next guest must not start in this RAM then.
    pub(crate) fn wait_devices_quiet(&self) -> Result<(), VmmError> {
        self.pci_bus.wait_quiet(QUIET_TIMEOUT).map_err(VmmError::hypervisor)
    }

    /// Clear guest RAM if the OS asked for that through the TPM's memory clear interface. Call
    /// after [`Self::wait_devices_quiet`] and before anything is loaded into RAM.
    ///
    /// This is guest RAM only. Not cleared are the card's memory, which the GPU daemon or worker has
    /// given back to the host's driver by now, and the shared memory of the Kosm bus, which belongs
    /// to its hubs on the host and which the next guest finds in the BARs as the last one left it.
    pub(crate) fn clear_memory_if_requested(&self, mem: &GuestMemory) {
        if self.tpm_ppi.as_ref().is_some_and(|ppi| ppi.memory_clear_requested()) {
            let started = Instant::now();
            let mib = mem.zero_all() >> 20;
            eprintln!(
                "guesthouse-vmm: cleared {mib} MiB of guest RAM in {} ms, as the guest asked",
                started.elapsed().as_millis()
            );
        }
    }
}

pub(crate) fn log_reset(count: u64, cause: &impl Display, took: Duration) {
    if count <= LOGGED_RESETS || count.is_power_of_two() {
        eprintln!("guesthouse-vmm: VM restarted in place, #{count} after {} ms ({cause})", took.as_millis());
    }
}

/// One line on why the process ends. The exit status alone cannot tell a guest that powered off
/// from a `quit`.
pub(crate) fn log_exit(reason: &ExitReason) {
    let why = match reason {
        ExitReason::PowerOff => "guest power off",
        ExitReason::Reset => "guest reset, to be started again",
        ExitReason::Quit => "quit requested",
        ExitReason::Fatal(msg) => msg,
    };
    eprintln!("guesthouse-vmm: VM stopped ({why})");
}
