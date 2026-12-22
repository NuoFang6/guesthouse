// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Live macOS ARM64 `Hypervisor.framework` in-kernel GICv3 wrappers.

use core::ptr::NonNull;

use super::Vcpu;
#[allow(unused_imports)]
use super::Vm;
use crate::{GicParams, HvError, Result, sys};

impl GicParams {
    /// Query GICv3 region sizes, base alignments, SPI range, and reserved PPI INTIDs.
    ///
    /// Must be called after creating the VM.
    pub fn query() -> Result<Self> {
        let mut distributor_size = 0usize;
        let mut distributor_base_alignment = 0usize;
        let mut redistributor_region_size = 0usize;
        let mut redistributor_size = 0usize;
        let mut redistributor_base_alignment = 0usize;
        let mut msi_region_size = 0usize;
        let mut msi_region_base_alignment = 0usize;
        let mut spi_intid_base = 0u32;
        let mut spi_intid_count = 0u32;
        let mut intid_pmu = 0u32;
        let mut intid_el1_virtual_timer = 0u32;
        let mut intid_el1_physical_timer = 0u32;

        // SAFETY: all out-pointers are valid writable locals.
        unsafe {
            HvError::from_raw(sys::hv_gic_get_distributor_size(&mut distributor_size))?;
            HvError::from_raw(sys::hv_gic_get_distributor_base_alignment(&mut distributor_base_alignment))?;
            HvError::from_raw(sys::hv_gic_get_redistributor_region_size(&mut redistributor_region_size))?;
            HvError::from_raw(sys::hv_gic_get_redistributor_size(&mut redistributor_size))?;
            HvError::from_raw(sys::hv_gic_get_redistributor_base_alignment(
                &mut redistributor_base_alignment,
            ))?;
            HvError::from_raw(sys::hv_gic_get_msi_region_size(&mut msi_region_size))?;
            HvError::from_raw(sys::hv_gic_get_msi_region_base_alignment(&mut msi_region_base_alignment))?;
            HvError::from_raw(sys::hv_gic_get_spi_interrupt_range(
                &mut spi_intid_base,
                &mut spi_intid_count,
            ))?;
            HvError::from_raw(sys::hv_gic_get_intid(sys::HV_GIC_INT_PERFORMANCE_MONITOR, &mut intid_pmu))?;
            HvError::from_raw(sys::hv_gic_get_intid(
                sys::HV_GIC_INT_EL1_VIRTUAL_TIMER,
                &mut intid_el1_virtual_timer,
            ))?;
            HvError::from_raw(sys::hv_gic_get_intid(
                sys::HV_GIC_INT_EL1_PHYSICAL_TIMER,
                &mut intid_el1_physical_timer,
            ))?;
        }

        let mut maint = 0u32;
        // SAFETY: `maint` is a valid writable local; optional when EL2 is disabled.
        let intid_maintenance =
            HvError::from_raw(unsafe { sys::hv_gic_get_intid(sys::HV_GIC_INT_MAINTENANCE, &mut maint) })
                .ok()
                .map(|()| maint);

        let mut el2_ptimer = 0u32;
        // SAFETY: `el2_ptimer` is a valid writable local; optional when EL2 is disabled.
        let intid_el2_physical_timer = HvError::from_raw(unsafe {
            sys::hv_gic_get_intid(sys::HV_GIC_INT_EL2_PHYSICAL_TIMER, &mut el2_ptimer)
        })
        .ok()
        .map(|()| el2_ptimer);

        Ok(Self {
            distributor_size,
            distributor_base_alignment,
            redistributor_region_size,
            redistributor_size,
            redistributor_base_alignment,
            msi_region_size,
            msi_region_base_alignment,
            spi_intid_base,
            spi_intid_count,
            intid_pmu,
            intid_el1_virtual_timer,
            intid_el1_physical_timer,
            intid_maintenance,
            intid_el2_physical_timer,
        })
    }
}

/// RAII wrapper around `hv_gic_config_t` (released with `os_release` on drop).
pub struct GicConfig {
    raw: NonNull<sys::hv_gic_config_s>,
}

// SAFETY: Darwin OS config objects are uniquely owned and safe to move across threads.
unsafe impl Send for GicConfig {}

impl GicConfig {
    /// Create a new GICv3 configuration object (call after `Vm::create`).
    pub fn new() -> Result<Self> {
        // SAFETY: `hv_gic_config_create` returns a retained OS object or null.
        let ptr = unsafe { sys::hv_gic_config_create() };
        let raw = NonNull::new(ptr).ok_or(HvError::NoResources)?;
        Ok(Self { raw })
    }

    /// Raw pointer for interop.
    pub fn as_raw(&self) -> sys::hv_gic_config_t {
        self.raw.as_ptr()
    }

    /// Set GIC distributor (`GICD`) base IPA.
    pub fn set_distributor_base(&mut self, ipa: sys::hv_ipa_t) -> Result<()> {
        // SAFETY: `self.raw` is a valid retained GIC config object.
        HvError::from_raw(unsafe { sys::hv_gic_config_set_distributor_base(self.raw.as_ptr(), ipa) })
    }

    /// Set GIC redistributor region (`GICR`) base IPA.
    pub fn set_redistributor_base(&mut self, ipa: sys::hv_ipa_t) -> Result<()> {
        // SAFETY: `self.raw` is valid.
        HvError::from_raw(unsafe { sys::hv_gic_config_set_redistributor_base(self.raw.as_ptr(), ipa) })
    }

    /// Set GIC MSI frame (`GICM`) base IPA.
    pub fn set_msi_region_base(&mut self, ipa: sys::hv_ipa_t) -> Result<()> {
        // SAFETY: `self.raw` is valid.
        HvError::from_raw(unsafe { sys::hv_gic_config_set_msi_region_base(self.raw.as_ptr(), ipa) })
    }

    /// Configure the SPI interrupt range reserved for MSIs (`[base, base + count)`).
    pub fn set_msi_interrupt_range(&mut self, base: u32, count: u32) -> Result<()> {
        // SAFETY: `self.raw` is valid.
        HvError::from_raw(unsafe {
            sys::hv_gic_config_set_msi_interrupt_range(self.raw.as_ptr(), base, count)
        })
    }
}

impl Drop for GicConfig {
    fn drop(&mut self) {
        // SAFETY: `self.raw` was created with retain count 1 by `hv_gic_config_create`.
        unsafe { sys::os_release(self.raw.as_ptr().cast()) };
    }
}

/// Handle to the VM's in-kernel GICv3 device (macOS 15.0+).
///
/// The GIC lives for the lifetime of the owning [`Vm`] and is torn down automatically
/// by `hv_vm_destroy`.
pub struct Gic {
    _private: (),
}

impl Gic {
    /// Create the VM's single GICv3 device (must run after `Vm::create` and before any vCPU).
    pub fn create(config: &GicConfig) -> Result<Self> {
        // SAFETY: `config.as_raw()` is a valid GIC configuration object.
        HvError::from_raw(unsafe { sys::hv_gic_create(config.as_raw()) })?;
        Ok(Self { _private: () })
    }

    /// Reset distributor, redistributors, and internal GIC state.
    pub fn reset(&self) -> Result<()> {
        // SAFETY: GIC is active for the current VM.
        HvError::from_raw(unsafe { sys::hv_gic_reset() })
    }

    /// Assert or deassert an SPI interrupt line.
    pub fn set_spi(&self, intid: u32, level: bool) -> Result<()> {
        // SAFETY: GIC is active for the current VM.
        HvError::from_raw(unsafe { sys::hv_gic_set_spi(intid, level) })
    }

    /// Deliver a message-signaled interrupt to `GICM_SET_SPI_NSR` (`msi_base + 0x40`).
    pub fn send_msi(&self, address: sys::hv_ipa_t, intid: u32) -> Result<()> {
        // SAFETY: GIC is active for the current VM.
        HvError::from_raw(unsafe { sys::hv_gic_send_msi(address, intid) })
    }

    /// Query the redistributor base IPA assigned to `vcpu` (after setting `MPIDR_EL1`).
    pub fn redistributor_base(&self, vcpu: &Vcpu) -> Result<sys::hv_ipa_t> {
        self.redistributor_base_for_id(vcpu.id())
    }

    /// Query the redistributor base IPA assigned to a vCPU handle ID.
    pub fn redistributor_base_for_id(&self, vcpu_id: sys::hv_vcpu_t) -> Result<sys::hv_ipa_t> {
        let mut base = 0u64;
        // SAFETY: `base` is a valid writable local.
        HvError::from_raw(unsafe { sys::hv_gic_get_redistributor_base(vcpu_id, &mut base) })?;
        Ok(base)
    }

    /// Read a GIC distributor register (`GICD_*`).
    pub fn distributor_reg(&self, reg: sys::hv_gic_distributor_reg_t) -> Result<u64> {
        let mut val = 0u64;
        // SAFETY: `val` is a valid writable local.
        HvError::from_raw(unsafe { sys::hv_gic_get_distributor_reg(reg, &mut val) })?;
        Ok(val)
    }

    /// Write a GIC distributor register (`GICD_*`).
    pub fn set_distributor_reg(&self, reg: sys::hv_gic_distributor_reg_t, value: u64) -> Result<()> {
        // SAFETY: GIC is active.
        HvError::from_raw(unsafe { sys::hv_gic_set_distributor_reg(reg, value) })
    }

    /// Read a per-vCPU redistributor register (`GICR_*`); `&Vcpu` enforces owning thread.
    pub fn redistributor_reg(&self, vcpu: &Vcpu, reg: sys::hv_gic_redistributor_reg_t) -> Result<u64> {
        let mut val = 0u64;
        // SAFETY: `Vcpu` is `!Send + !Sync`, guaranteeing owning-thread access.
        HvError::from_raw(unsafe { sys::hv_gic_get_redistributor_reg(vcpu.id(), reg, &mut val) })?;
        Ok(val)
    }

    /// Write a per-vCPU redistributor register (`GICR_*`); `&Vcpu` enforces owning thread.
    pub fn set_redistributor_reg(
        &self,
        vcpu: &Vcpu,
        reg: sys::hv_gic_redistributor_reg_t,
        value: u64,
    ) -> Result<()> {
        // SAFETY: `Vcpu` is `!Send + !Sync`, guaranteeing owning-thread access.
        HvError::from_raw(unsafe { sys::hv_gic_set_redistributor_reg(vcpu.id(), reg, value) })
    }

    /// Read a per-vCPU `ICC_*` CPU interface system register.
    pub fn icc_reg(&self, vcpu: &Vcpu, reg: sys::hv_gic_icc_reg_t) -> Result<u64> {
        let mut val = 0u64;
        // SAFETY: `Vcpu` guarantees owning-thread access.
        HvError::from_raw(unsafe { sys::hv_gic_get_icc_reg(vcpu.id(), reg, &mut val) })?;
        Ok(val)
    }

    /// Write a per-vCPU `ICC_*` CPU interface system register.
    pub fn set_icc_reg(&self, vcpu: &Vcpu, reg: sys::hv_gic_icc_reg_t, value: u64) -> Result<()> {
        // SAFETY: `Vcpu` guarantees owning-thread access.
        HvError::from_raw(unsafe { sys::hv_gic_set_icc_reg(vcpu.id(), reg, value) })
    }

    /// Read a per-vCPU `ICH_*` virtualization control register (EL2 only).
    pub fn ich_reg(&self, vcpu: &Vcpu, reg: sys::hv_gic_ich_reg_t) -> Result<u64> {
        let mut val = 0u64;
        // SAFETY: `Vcpu` guarantees owning-thread access.
        HvError::from_raw(unsafe { sys::hv_gic_get_ich_reg(vcpu.id(), reg, &mut val) })?;
        Ok(val)
    }

    /// Write a per-vCPU `ICH_*` virtualization control register (EL2 only).
    pub fn set_ich_reg(&self, vcpu: &Vcpu, reg: sys::hv_gic_ich_reg_t, value: u64) -> Result<()> {
        // SAFETY: `Vcpu` guarantees owning-thread access.
        HvError::from_raw(unsafe { sys::hv_gic_set_ich_reg(vcpu.id(), reg, value) })
    }

    /// Read a per-vCPU `ICV_*` virtual CPU interface register (EL2 only).
    pub fn icv_reg(&self, vcpu: &Vcpu, reg: sys::hv_gic_icv_reg_t) -> Result<u64> {
        let mut val = 0u64;
        // SAFETY: `Vcpu` guarantees owning-thread access.
        HvError::from_raw(unsafe { sys::hv_gic_get_icv_reg(vcpu.id(), reg, &mut val) })?;
        Ok(val)
    }

    /// Write a per-vCPU `ICV_*` virtual CPU interface register (EL2 only).
    pub fn set_icv_reg(&self, vcpu: &Vcpu, reg: sys::hv_gic_icv_reg_t, value: u64) -> Result<()> {
        // SAFETY: `Vcpu` guarantees owning-thread access.
        HvError::from_raw(unsafe { sys::hv_gic_set_icv_reg(vcpu.id(), reg, value) })
    }

    /// Read a GIC distributor MSI frame register (`GICM_*`).
    pub fn msi_reg(&self, reg: sys::hv_gic_msi_reg_t) -> Result<u64> {
        let mut val = 0u64;
        // SAFETY: `val` is a valid writable local.
        HvError::from_raw(unsafe { sys::hv_gic_get_msi_reg(reg, &mut val) })?;
        Ok(val)
    }

    /// Write a GIC distributor MSI frame register (`GICM_*`).
    pub fn set_msi_reg(&self, reg: sys::hv_gic_msi_reg_t, value: u64) -> Result<()> {
        // SAFETY: GIC is active.
        HvError::from_raw(unsafe { sys::hv_gic_set_msi_reg(reg, value) })
    }

    /// Snapshot the current GIC device state (VM must be stopped).
    pub fn save_state(&self) -> Result<GicState> {
        GicState::create()
    }

    /// Restore a serialized GIC device state buffer (after vCPU creation, before running).
    pub fn restore_state(&self, data: &[u8]) -> Result<()> {
        // SAFETY: `data` is a valid readable slice for the duration of the call.
        HvError::from_raw(unsafe { sys::hv_gic_set_state(data.as_ptr().cast(), data.len()) })
    }
}

/// RAII wrapper around `hv_gic_state_t` (released with `os_release` on drop).
pub struct GicState {
    raw: NonNull<sys::hv_gic_state_s>,
}

// SAFETY: Serialized GIC state OS objects are immutable snapshots safe to move across threads.
unsafe impl Send for GicState {}

impl GicState {
    /// Snapshot the current GIC state into an opaque OS object.
    pub fn create() -> Result<Self> {
        // SAFETY: `hv_gic_state_create` returns a retained OS object or null on failure.
        let ptr = unsafe { sys::hv_gic_state_create() };
        let raw = NonNull::new(ptr).ok_or(HvError::NoDevice)?;
        Ok(Self { raw })
    }

    /// Required buffer length in bytes to serialize this GIC state.
    pub fn size(&self) -> Result<usize> {
        let mut size = 0usize;
        // SAFETY: `self.raw` is valid and `size` is writable.
        HvError::from_raw(unsafe { sys::hv_gic_state_get_size(self.raw.as_ptr(), &mut size) })?;
        Ok(size)
    }

    /// Copy serialized GIC state bytes into `buf`, returning the byte count written.
    pub fn copy_into(&self, buf: &mut [u8]) -> Result<usize> {
        let needed = self.size()?;
        if buf.len() < needed {
            return Err(HvError::BadArgument);
        }
        // SAFETY: `buf` is at least `needed` writable bytes as required by `hv_gic_state_get_data`.
        HvError::from_raw(unsafe { sys::hv_gic_state_get_data(self.raw.as_ptr(), buf.as_mut_ptr().cast()) })?;
        Ok(needed)
    }

    /// Allocate and return the complete serialized GIC state bytes.
    pub fn data(&self) -> Result<Vec<u8>> {
        let needed = self.size()?;
        let mut buf = vec![0u8; needed];
        self.copy_into(&mut buf)?;
        Ok(buf)
    }
}

impl Drop for GicState {
    fn drop(&mut self) {
        // SAFETY: `self.raw` was created with retain count 1 by `hv_gic_state_create`.
        unsafe { sys::os_release(self.raw.as_ptr().cast()) };
    }
}
