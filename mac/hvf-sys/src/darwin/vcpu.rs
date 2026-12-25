// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Live macOS ARM64 `Hypervisor.framework` vCPU configuration and execution wrappers.

use core::marker::PhantomData;
use core::ptr::NonNull;

#[allow(unused_imports)]
use super::Vm;
use crate::{ACTLR_EL1_ENTSO, HvError, Result, VcpuExit, sys};

/// RAII wrapper around `hv_vcpu_config_t` (released with `os_release` on drop).
pub struct VcpuConfig {
    raw: NonNull<sys::hv_vcpu_config_s>,
}

// SAFETY: Darwin OS config objects are uniquely owned and safe to move across threads.
unsafe impl Send for VcpuConfig {}

impl VcpuConfig {
    /// Create a new vCPU configuration object.
    pub fn new() -> Result<Self> {
        // SAFETY: `hv_vcpu_config_create` returns a retained OS object or null.
        let ptr = unsafe { sys::hv_vcpu_config_create() };
        let raw = NonNull::new(ptr).ok_or(HvError::NoResources)?;
        Ok(Self { raw })
    }

    /// Raw pointer for interop.
    pub fn as_raw(&self) -> sys::hv_vcpu_config_t {
        self.raw.as_ptr()
    }

    /// Read an architectural ARM64 feature register from this configuration.
    pub fn feature_reg(&self, reg: sys::hv_feature_reg_t) -> Result<u64> {
        let mut val = 0u64;
        // SAFETY: `self.raw` is valid and `val` is writable.
        HvError::from_raw(unsafe { sys::hv_vcpu_config_get_feature_reg(self.raw.as_ptr(), reg, &mut val) })?;
        Ok(val)
    }

    /// Read the 8 `CCSIDR_EL1` cache geometry register values for `cache_type`.
    pub fn ccsidr_el1_values(&self, cache_type: sys::hv_cache_type_t) -> Result<[u64; 8]> {
        let mut values = [0u64; 8];
        // SAFETY: `values` holds 8 `u64` entries as required by the C API.
        HvError::from_raw(unsafe {
            sys::hv_vcpu_config_get_ccsidr_el1_sys_reg_values(
                self.raw.as_ptr(),
                cache_type,
                values.as_mut_ptr(),
            )
        })?;
        Ok(values)
    }
}

impl Drop for VcpuConfig {
    fn drop(&mut self) {
        // SAFETY: `self.raw` was created with retain count 1 by `hv_vcpu_config_create`.
        unsafe { sys::os_release(self.raw.as_ptr().cast()) };
    }
}

/// Thread-bound Hypervisor.framework vCPU instance (`!Send`, `!Sync`, destroyed on drop).
pub struct Vcpu {
    id: sys::hv_vcpu_t,
    exit: NonNull<sys::hv_vcpu_exit_t>,
    destroyed: bool,
    _not_send_sync: PhantomData<*mut ()>,
}

impl Vcpu {
    /// Create a vCPU bound to the calling OS thread.
    pub fn create(config: Option<&VcpuConfig>) -> Result<Self> {
        let mut id: sys::hv_vcpu_t = 0;
        let mut exit_ptr: *mut sys::hv_vcpu_exit_t = core::ptr::null_mut();
        let raw_cfg = config.map_or(core::ptr::null_mut(), VcpuConfig::as_raw);
        // SAFETY: `id` and `exit_ptr` are valid writable out-pointers; `raw_cfg` is NULL or valid.
        HvError::from_raw(unsafe { sys::hv_vcpu_create(&mut id, &mut exit_ptr, raw_cfg) })?;
        let exit = NonNull::new(exit_ptr).ok_or(HvError::Error)?;
        Ok(Self { id, exit, destroyed: false, _not_send_sync: PhantomData })
    }

    /// Return the thread-safe `hv_vcpu_t` handle (suitable for [`Vm::exit_vcpus`]).
    pub fn id(&self) -> sys::hv_vcpu_t {
        self.id
    }

    /// Execute the guest until the next VM exit.
    pub fn run(&mut self) -> Result<VcpuExit> {
        // SAFETY: `self` is `!Send + !Sync`, guaranteeing owning-thread execution.
        HvError::from_raw(unsafe { sys::hv_vcpu_run(self.id) })?;
        // SAFETY: `self.exit` is framework-owned memory populated by `hv_vcpu_run` and valid
        // until `hv_vcpu_destroy`.
        let raw = unsafe { self.exit.read() };
        Ok(VcpuExit::from_raw(raw))
    }

    /// Cumulative vCPU execution time in `mach_absolute_time()` ticks.
    pub fn exec_time(&self) -> Result<u64> {
        let mut ticks = 0u64;
        // SAFETY: owning thread and writable local.
        HvError::from_raw(unsafe { sys::hv_vcpu_get_exec_time(self.id, &mut ticks) })?;
        Ok(ticks)
    }

    /// Cumulative time spent blocked at `WFI` in `mach_absolute_time()` ticks (macOS 27.0+).
    pub fn wait_for_interrupt_time(&self) -> Result<u64> {
        let mut ticks = 0u64;
        // SAFETY: owning thread and writable local; returns `HV_UNSUPPORTED` on macOS < 27.
        HvError::from_raw(unsafe { sys::hv_vcpu_get_wait_for_interrupt_time(self.id, &mut ticks) })?;
        Ok(ticks)
    }

    /// Read a general-purpose or control register (`X0`–`X30`, `PC`, `FPCR`, `FPSR`, `CPSR`).
    pub fn reg(&self, reg: sys::hv_reg_t) -> Result<u64> {
        let mut val = 0u64;
        // SAFETY: owning thread and writable local.
        HvError::from_raw(unsafe { sys::hv_vcpu_get_reg(self.id, reg, &mut val) })?;
        Ok(val)
    }

    /// Write a general-purpose or control register.
    pub fn set_reg(&mut self, reg: sys::hv_reg_t, value: u64) -> Result<()> {
        // SAFETY: owning thread.
        HvError::from_raw(unsafe { sys::hv_vcpu_set_reg(self.id, reg, value) })
    }

    /// Read a 128-bit SIMD&FP register (`Q0`–`Q31`).
    pub fn simd_fp_reg(&self, reg: sys::hv_simd_fp_reg_t) -> Result<[u8; 16]> {
        let mut val = sys::hv_simd_fp_uchar16_t([0u8; 16]);
        // SAFETY: owning thread and 16-byte aligned writable local.
        HvError::from_raw(unsafe { sys::hv_vcpu_get_simd_fp_reg(self.id, reg, &mut val) })?;
        Ok(val.0)
    }

    /// Write a 128-bit SIMD&FP register (`Q0`–`Q31`).
    pub fn set_simd_fp_reg(&mut self, reg: sys::hv_simd_fp_reg_t, value: [u8; 16]) -> Result<()> {
        // SAFETY: owning thread; `sys::hv_vcpu_set_simd_fp_reg` passes `value` in `q0`.
        HvError::from_raw(unsafe {
            sys::hv_vcpu_set_simd_fp_reg(self.id, reg, sys::hv_simd_fp_uchar16_t(value))
        })
    }

    /// Read the current SME PSTATE (`PSTATE.SM` and `PSTATE.ZA`) (macOS 15.2+).
    pub fn sme_state(&self) -> Result<sys::hv_vcpu_sme_state_t> {
        let mut state = sys::hv_vcpu_sme_state_t::default();
        // SAFETY: owning thread and writable local; returns `HV_UNSUPPORTED` when unavailable.
        HvError::from_raw(unsafe { sys::hv_vcpu_get_sme_state(self.id, &mut state) })?;
        Ok(state)
    }

    /// Set the SME PSTATE (`PSTATE.SM` and `PSTATE.ZA`) (macOS 15.2+).
    pub fn set_sme_state(&mut self, state: &sys::hv_vcpu_sme_state_t) -> Result<()> {
        // SAFETY: owning thread and valid pointer; returns `HV_UNSUPPORTED` when unavailable.
        HvError::from_raw(unsafe { sys::hv_vcpu_set_sme_state(self.id, state) })
    }

    /// Read an ARM64 system register (`HV_SYS_REG_*`).
    pub fn sys_reg(&self, reg: sys::hv_sys_reg_t) -> Result<u64> {
        let mut val = 0u64;
        // SAFETY: owning thread and writable local.
        HvError::from_raw(unsafe { sys::hv_vcpu_get_sys_reg(self.id, reg, &mut val) })?;
        Ok(val)
    }

    /// Write an ARM64 system register (`HV_SYS_REG_*`).
    pub fn set_sys_reg(&mut self, reg: sys::hv_sys_reg_t, value: u64) -> Result<()> {
        // SAFETY: owning thread.
        HvError::from_raw(unsafe { sys::hv_vcpu_set_sys_reg(self.id, reg, value) })
    }

    /// Set `ACTLR_EL1.EnTSO` (bit 1) and read it back to verify TSO mode is active.
    pub fn enable_tso(&mut self) -> Result<bool> {
        let current = self.sys_reg(sys::HV_SYS_REG_ACTLR_EL1)?;
        self.set_sys_reg(sys::HV_SYS_REG_ACTLR_EL1, current | ACTLR_EL1_ENTSO)?;
        let readback = self.sys_reg(sys::HV_SYS_REG_ACTLR_EL1)?;
        Ok((readback & ACTLR_EL1_ENTSO) != 0)
    }

    /// Clear `ACTLR_EL1.EnTSO` (bit 1) and read it back (`true` if cleared).
    pub fn disable_tso(&mut self) -> Result<bool> {
        let current = self.sys_reg(sys::HV_SYS_REG_ACTLR_EL1)?;
        self.set_sys_reg(sys::HV_SYS_REG_ACTLR_EL1, current & !ACTLR_EL1_ENTSO)?;
        let readback = self.sys_reg(sys::HV_SYS_REG_ACTLR_EL1)?;
        Ok((readback & ACTLR_EL1_ENTSO) == 0)
    }

    /// Check whether `ACTLR_EL1.EnTSO` (bit 1) is currently set.
    pub fn tso_enabled(&self) -> Result<bool> {
        Ok((self.sys_reg(sys::HV_SYS_REG_ACTLR_EL1)? & ACTLR_EL1_ENTSO) != 0)
    }

    /// Query a pending direct IRQ/FIQ (returns `HvError::Unsupported` when GIC is enabled).
    pub fn pending_interrupt(&self, int_type: sys::hv_interrupt_type_t) -> Result<bool> {
        let mut pending = false;
        // SAFETY: owning thread and writable local.
        HvError::from_raw(unsafe { sys::hv_vcpu_get_pending_interrupt(self.id, int_type, &mut pending) })?;
        Ok(pending)
    }

    /// Set a pending direct IRQ/FIQ (returns `HvError::Unsupported` when GIC is enabled).
    pub fn set_pending_interrupt(&mut self, int_type: sys::hv_interrupt_type_t, pending: bool) -> Result<()> {
        // SAFETY: owning thread.
        HvError::from_raw(unsafe { sys::hv_vcpu_set_pending_interrupt(self.id, int_type, pending) })
    }

    /// Query pending SError state (macOS 27.0+).
    pub fn serror(&self) -> Result<bool> {
        let mut pending = false;
        // SAFETY: owning thread and writable local.
        HvError::from_raw(unsafe { sys::hv_vcpu_get_serror(self.id, &mut pending) })?;
        Ok(pending)
    }

    /// Set pending SError state (macOS 27.0+).
    pub fn set_serror(&mut self, pending: bool) -> Result<()> {
        // SAFETY: owning thread.
        HvError::from_raw(unsafe { sys::hv_vcpu_set_serror(self.id, pending) })
    }

    /// Query whether guest debug exceptions trap to the host.
    pub fn trap_debug_exceptions(&self) -> Result<bool> {
        let mut val = false;
        // SAFETY: owning thread and writable local.
        HvError::from_raw(unsafe { sys::hv_vcpu_get_trap_debug_exceptions(self.id, &mut val) })?;
        Ok(val)
    }

    /// Enable or disable trapping guest debug exceptions to the host.
    pub fn set_trap_debug_exceptions(&mut self, trap: bool) -> Result<()> {
        // SAFETY: owning thread.
        HvError::from_raw(unsafe { sys::hv_vcpu_set_trap_debug_exceptions(self.id, trap) })
    }

    /// Query whether guest debug register accesses trap to the host.
    pub fn trap_debug_reg_accesses(&self) -> Result<bool> {
        let mut val = false;
        // SAFETY: owning thread and writable local.
        HvError::from_raw(unsafe { sys::hv_vcpu_get_trap_debug_reg_accesses(self.id, &mut val) })?;
        Ok(val)
    }

    /// Enable or disable trapping guest debug register accesses to the host.
    pub fn set_trap_debug_reg_accesses(&mut self, trap: bool) -> Result<()> {
        // SAFETY: owning thread.
        HvError::from_raw(unsafe { sys::hv_vcpu_set_trap_debug_reg_accesses(self.id, trap) })
    }

    /// Query whether the vTimer interrupt exit is masked.
    pub fn vtimer_mask(&self) -> Result<bool> {
        let mut masked = false;
        // SAFETY: owning thread and writable local.
        HvError::from_raw(unsafe { sys::hv_vcpu_get_vtimer_mask(self.id, &mut masked) })?;
        Ok(masked)
    }

    /// Mask or unmask the vTimer exit.
    pub fn set_vtimer_mask(&mut self, masked: bool) -> Result<()> {
        // SAFETY: owning thread.
        HvError::from_raw(unsafe { sys::hv_vcpu_set_vtimer_mask(self.id, masked) })
    }

    /// Query the vTimer offset (`CNTVCT_EL0 = mach_absolute_time() - offset`).
    pub fn vtimer_offset(&self) -> Result<u64> {
        let mut offset = 0u64;
        // SAFETY: owning thread and writable local.
        HvError::from_raw(unsafe { sys::hv_vcpu_get_vtimer_offset(self.id, &mut offset) })?;
        Ok(offset)
    }

    /// Set the vTimer offset (`CNTVCT_EL0 = mach_absolute_time() - offset`).
    pub fn set_vtimer_offset(&mut self, offset: u64) -> Result<()> {
        // SAFETY: owning thread.
        HvError::from_raw(unsafe { sys::hv_vcpu_set_vtimer_offset(self.id, offset) })
    }

    /// Invalidate guest TLB entries for this vCPU (macOS 27.0+).
    pub fn invalidate_tlb(&mut self, op: sys::hv_tlbi_op_t, param: u64) -> Result<()> {
        // SAFETY: owning thread.
        HvError::from_raw(unsafe { sys::hv_vcpu_invalidate_tlb(self.id, op, param) })
    }

    /// Explicitly destroy this vCPU and return any hypervisor error.
    pub fn destroy(mut self) -> Result<()> {
        self.destroyed = true;
        // SAFETY: owning thread; vCPU has not yet been destroyed.
        HvError::from_raw(unsafe { sys::hv_vcpu_destroy(self.id) })
    }
}

impl Drop for Vcpu {
    fn drop(&mut self) {
        if !self.destroyed {
            self.destroyed = true;
            // SAFETY: owning thread; vCPU is still active.
            let _ = unsafe { sys::hv_vcpu_destroy(self.id) };
        }
    }
}
