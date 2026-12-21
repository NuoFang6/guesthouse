// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! In-kernel ARM GICv3 controller wrapper (`GICD`, `GICR`, `GICM` MSI frame) and [`IrqSink`]
//! implementations for live Hypervisor.framework and entitlement-free tests.

use std::sync::Mutex;

use guesthouse_hvf_sys::HvError;

use crate::layout::{
    GICD_BASE, GICM_BASE, GICM_DOORBELL_IPA, GICR_BASE, GICR_SIZE, MSI_INTID_BASE, MSI_INTID_COUNT,
};
use crate::traits::IrqSink;

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use guesthouse_hvf_sys::{Gic, GicConfig, GicParams, Vm};

/// Live Apple `Hypervisor.framework` GICv3 controller implementing lock-free [`IrqSink`].
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub struct GicController {
    gic: Gic,
    params: GicParams,
    msi_doorbell_ipa: u64,
    msi_intid_base: u32,
    msi_intid_count: u32,
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
impl GicController {
    /// Create the VM's in-kernel GICv3 device using the fixed 40-bit IPA layout:
    /// - `GICD` at `0x0800_0000` (64 KiB)
    /// - `GICM` at `0x0802_0000` (64 KiB, SPIs `256..511`, doorbell `0x0802_0040`)
    /// - `GICR` at `0x0A00_0000` (32 MiB)
    ///
    /// Must be invoked after [`Vm::create`] and before creating any vCPU.
    pub fn create(vm: &Vm) -> Result<Self, HvError> {
        let params = GicParams::query()?;

        if params.redistributor_region_size as u64 > GICR_SIZE {
            return Err(HvError::NoResources);
        }
        if params.distributor_base_alignment > 0
            && !GICD_BASE.is_multiple_of(params.distributor_base_alignment as u64)
        {
            return Err(HvError::BadArgument);
        }
        if params.redistributor_base_alignment > 0
            && !GICR_BASE.is_multiple_of(params.redistributor_base_alignment as u64)
        {
            return Err(HvError::BadArgument);
        }
        if params.msi_region_base_alignment > 0
            && !GICM_BASE.is_multiple_of(params.msi_region_base_alignment as u64)
        {
            return Err(HvError::BadArgument);
        }

        let mut cfg = GicConfig::new()?;
        cfg.set_distributor_base(GICD_BASE)?;
        cfg.set_redistributor_base(GICR_BASE)?;
        cfg.set_msi_region_base(GICM_BASE)?;
        cfg.set_msi_interrupt_range(MSI_INTID_BASE, MSI_INTID_COUNT)?;

        let gic = vm.create_gic(&cfg)?;
        Ok(Self {
            gic,
            params,
            msi_doorbell_ipa: GICM_DOORBELL_IPA,
            msi_intid_base: MSI_INTID_BASE,
            msi_intid_count: MSI_INTID_COUNT,
        })
    }

    /// Underlying `hv_gic` handle.
    pub fn raw(&self) -> &Gic {
        &self.gic
    }

    /// Host-reported GICv3 geometry and reserved PPI INTIDs.
    pub const fn params(&self) -> GicParams {
        self.params
    }

    /// Guest physical address of `GICM_SET_SPI_NSR` (`0x0802_0040`).
    pub const fn msi_doorbell_ipa(&self) -> u64 {
        self.msi_doorbell_ipa
    }

    /// First MSI INTID and count (`256`, `256`).
    pub const fn msi_range(&self) -> (u32, u32) {
        (self.msi_intid_base, self.msi_intid_count)
    }

    /// Reset GIC distributor, redistributors, and internal pending/active state.
    pub fn reset(&self) -> Result<(), HvError> {
        self.gic.reset()
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
impl IrqSink for GicController {
    #[inline]
    fn set_spi(&self, intid: u32, level: bool) -> Result<(), HvError> {
        self.gic.set_spi(intid, level)
    }

    #[inline]
    fn send_msi(&self, intid: u32) -> Result<(), HvError> {
        self.gic.send_msi(self.msi_doorbell_ipa, intid)
    }

    #[inline]
    fn pulse_spi(&self, intid: u32) -> Result<(), HvError> {
        self.gic.set_spi(intid, true)?;
        self.gic.set_spi(intid, false)
    }
}

// ---------------------------------------------------------------------------
// Deterministic test IrqSink (entitlement-free)
// ---------------------------------------------------------------------------

/// Recorded interrupt operation captured by [`FakeIrqSink`].
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum IrqEvent {
    Spi { intid: u32, level: bool },
    Msi { address: u64, intid: u32 },
}

/// Thread-safe, entitlement-free [`IrqSink`] validating SPI/MSI bounds identically to Apple's GIC.
#[derive(Default)]
pub struct FakeIrqSink {
    events: Mutex<Vec<IrqEvent>>,
}

impl FakeIrqSink {
    pub fn new() -> Self {
        Self::default()
    }

    /// Drain and return all recorded interrupt events.
    pub fn take_events(&self) -> Vec<IrqEvent> {
        std::mem::take(&mut *self.events.lock().unwrap())
    }
}

impl IrqSink for FakeIrqSink {
    fn set_spi(&self, intid: u32, level: bool) -> Result<(), HvError> {
        const SPI_MIN: u32 = 32;
        const SPI_MAX_EXCL: u32 = 1020;
        let msi_end = MSI_INTID_BASE + MSI_INTID_COUNT;
        if !(SPI_MIN..SPI_MAX_EXCL).contains(&intid) || (MSI_INTID_BASE..msi_end).contains(&intid) {
            return Err(HvError::BadArgument);
        }
        self.events.lock().unwrap().push(IrqEvent::Spi { intid, level });
        Ok(())
    }

    fn send_msi(&self, intid: u32) -> Result<(), HvError> {
        let msi_end = MSI_INTID_BASE + MSI_INTID_COUNT;
        if !(MSI_INTID_BASE..msi_end).contains(&intid) {
            return Err(HvError::BadArgument);
        }
        self.events.lock().unwrap().push(IrqEvent::Msi { address: GICM_DOORBELL_IPA, intid });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{INTID_GED, INTID_PL011};

    #[test]
    fn fake_irq_sink_enforces_spi_and_msi_boundaries() {
        let sink = FakeIrqSink::new();
        sink.set_spi(INTID_PL011, true).unwrap();
        sink.pulse_spi(INTID_GED).unwrap();
        sink.send_msi(MSI_INTID_BASE).unwrap();
        sink.send_msi(MSI_INTID_BASE + MSI_INTID_COUNT - 1).unwrap();

        // SPI overlapping MSI range or PPI range fails.
        assert_eq!(sink.set_spi(27, true), Err(HvError::BadArgument));
        assert_eq!(sink.set_spi(MSI_INTID_BASE, true), Err(HvError::BadArgument));
        // MSI outside [256..512) fails.
        assert_eq!(sink.send_msi(MSI_INTID_BASE - 1), Err(HvError::BadArgument));
        assert_eq!(sink.send_msi(MSI_INTID_BASE + MSI_INTID_COUNT), Err(HvError::BadArgument));

        assert_eq!(
            sink.take_events(),
            vec![
                IrqEvent::Spi { intid: INTID_PL011, level: true },
                IrqEvent::Spi { intid: INTID_GED, level: true },
                IrqEvent::Spi { intid: INTID_GED, level: false },
                IrqEvent::Msi { address: GICM_DOORBELL_IPA, intid: 256 },
                IrqEvent::Msi { address: GICM_DOORBELL_IPA, intid: 511 },
            ]
        );
    }
}
