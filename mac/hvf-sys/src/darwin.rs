// SPDX-License-Identifier: GPL-2.0-or-later
//! Live macOS ARM64 `Hypervisor.framework` wrappers (VM lifecycle, host memory, GICv3, and vCPU).

mod gic;
mod vcpu;

use core::ffi::c_void;
use core::ptr::NonNull;

use crate::{Capabilities, HvError, IpaGranule, MemoryFlags, Result, sys};

pub use gic::{Gic, GicConfig, GicState};
pub use vcpu::{Vcpu, VcpuConfig};

impl Capabilities {
    /// Query host hypervisor limits, EL2 support, and macOS 26/27 optional API presence.
    pub fn query() -> Result<Self> {
        let max_vcpu_count = Vm::max_vcpu_count()?;
        let default_ipa_size = VmConfig::default_ipa_size()?;
        let max_ipa_size = VmConfig::max_ipa_size()?;
        let el2_supported = VmConfig::el2_supported()?;
        let has_ipa_granule_api = sys::has_ipa_granule_symbols();
        let default_ipa_granule = if has_ipa_granule_api {
            match VmConfig::default_ipa_granule() {
                Ok(g) => Some(g),
                Err(HvError::Unsupported) => None,
                Err(e) => return Err(e),
            }
        } else {
            None
        };
        Ok(Self {
            max_vcpu_count,
            default_ipa_size,
            max_ipa_size,
            el2_supported,
            default_ipa_granule,
            has_ipa_granule_api,
            has_wfi_time_api: sys::has_wfi_time_symbol(),
            has_invalidate_tlb_api: sys::has_invalidate_tlb_symbol(),
            has_serror_api: sys::has_serror_symbols(),
        })
    }
}

/// RAII wrapper around `hv_vm_config_t` (released with `os_release` on drop).
pub struct VmConfig {
    raw: NonNull<sys::hv_vm_config_s>,
}

// SAFETY: Darwin OS config objects are uniquely owned and safe to move across threads.
unsafe impl Send for VmConfig {}

impl VmConfig {
    /// Allocate a new VM configuration object with framework defaults.
    pub fn new() -> Result<Self> {
        // SAFETY: `hv_vm_config_create` returns a retained OS object or null.
        let ptr = unsafe { sys::hv_vm_config_create() };
        let raw = NonNull::new(ptr).ok_or(HvError::NoResources)?;
        Ok(Self { raw })
    }

    /// Raw pointer for interop.
    pub fn as_raw(&self) -> sys::hv_vm_config_t {
        self.raw.as_ptr()
    }

    /// Query the maximum supported IPA bit length on this host.
    pub fn max_ipa_size() -> Result<u32> {
        let mut bits = 0u32;
        // SAFETY: `bits` is a valid writable local.
        HvError::from_raw(unsafe { sys::hv_vm_config_get_max_ipa_size(&mut bits) })?;
        Ok(bits)
    }

    /// Query the default IPA bit length on this host.
    pub fn default_ipa_size() -> Result<u32> {
        let mut bits = 0u32;
        // SAFETY: `bits` is a valid writable local.
        HvError::from_raw(unsafe { sys::hv_vm_config_get_default_ipa_size(&mut bits) })?;
        Ok(bits)
    }

    /// Read the IPA bit length currently set on this configuration.
    pub fn ipa_size(&self) -> Result<u32> {
        let mut bits = 0u32;
        // SAFETY: `self.raw` is a valid retained config object and `bits` is writable.
        HvError::from_raw(unsafe { sys::hv_vm_config_get_ipa_size(self.raw.as_ptr(), &mut bits) })?;
        Ok(bits)
    }

    /// Set the IPA bit length on this configuration.
    pub fn set_ipa_size(&mut self, ipa_bit_length: u32) -> Result<()> {
        // SAFETY: `self.raw` is a valid retained config object.
        HvError::from_raw(unsafe { sys::hv_vm_config_set_ipa_size(self.raw.as_ptr(), ipa_bit_length) })
    }

    /// Query whether nested virtualization (EL2) is supported on this host.
    pub fn el2_supported() -> Result<bool> {
        let mut supported = false;
        // SAFETY: `supported` is a valid writable local.
        HvError::from_raw(unsafe { sys::hv_vm_config_get_el2_supported(&mut supported) })?;
        Ok(supported)
    }

    /// Query whether EL2 is enabled on this configuration.
    pub fn el2_enabled(&self) -> Result<bool> {
        let mut enabled = false;
        // SAFETY: `self.raw` is valid and `enabled` is writable.
        HvError::from_raw(unsafe { sys::hv_vm_config_get_el2_enabled(self.raw.as_ptr(), &mut enabled) })?;
        Ok(enabled)
    }

    /// Enable or disable EL2 on this configuration.
    pub fn set_el2_enabled(&mut self, enabled: bool) -> Result<()> {
        // SAFETY: `self.raw` is valid.
        HvError::from_raw(unsafe { sys::hv_vm_config_set_el2_enabled(self.raw.as_ptr(), enabled) })
    }

    /// Query the host default IPA granule (macOS 26.0+; returns `HvError::Unsupported` earlier).
    pub fn default_ipa_granule() -> Result<IpaGranule> {
        let mut raw = 0u32;
        // SAFETY: `raw` is a valid writable local.
        HvError::from_raw(unsafe { sys::hv_vm_config_get_default_ipa_granule(&mut raw) })?;
        IpaGranule::from_raw(raw)
    }

    /// Query the IPA granule configured on this object (macOS 26.0+).
    pub fn ipa_granule(&self) -> Result<IpaGranule> {
        let mut raw = 0u32;
        // SAFETY: `self.raw` is valid and `raw` is writable.
        HvError::from_raw(unsafe { sys::hv_vm_config_get_ipa_granule(self.raw.as_ptr(), &mut raw) })?;
        IpaGranule::from_raw(raw)
    }

    /// Set the IPA granule on this object (macOS 26.0+; returns `HvError::Unsupported` earlier).
    pub fn set_ipa_granule(&mut self, granule: IpaGranule) -> Result<()> {
        // SAFETY: `self.raw` is valid.
        HvError::from_raw(unsafe { sys::hv_vm_config_set_ipa_granule(self.raw.as_ptr(), granule.as_raw()) })
    }
}

impl Drop for VmConfig {
    fn drop(&mut self) {
        // SAFETY: `self.raw` was created with retain count 1 by `hv_vm_config_create`.
        unsafe { sys::os_release(self.raw.as_ptr().cast()) };
    }
}

/// Anonymous page-aligned host RAM allocated via `hv_vm_allocate` (`hv_vm_deallocate` on drop).
pub struct VmAllocation {
    ptr: NonNull<u8>,
    size: usize,
}

// SAFETY: `VmAllocation` uniquely owns its anonymous host virtual memory region.
unsafe impl Send for VmAllocation {}
// SAFETY: Shared references only allow immutable access, matching `Box<[u8]>`.
unsafe impl Sync for VmAllocation {}

impl VmAllocation {
    /// Allocate `size` bytes (must be a non-zero multiple of host page size) via `hv_vm_allocate`.
    pub fn new(size: usize) -> Result<Self> {
        if size == 0 {
            return Err(HvError::BadArgument);
        }
        let mut uva: *mut c_void = core::ptr::null_mut();
        // SAFETY: `uva` is a valid writable out-pointer.
        HvError::from_raw(unsafe { sys::hv_vm_allocate(&mut uva, size, sys::HV_ALLOCATE_DEFAULT) })?;
        let ptr = NonNull::new(uva.cast::<u8>()).ok_or(HvError::NoResources)?;
        Ok(Self { ptr, size })
    }

    /// Host virtual address pointer suitable for [`Vm::map`].
    pub fn as_ptr(&self) -> *mut u8 {
        self.ptr.as_ptr()
    }

    /// Allocation length in bytes.
    pub fn len(&self) -> usize {
        self.size
    }

    /// Whether the allocation is empty (always `false` for valid allocations).
    pub fn is_empty(&self) -> bool {
        self.size == 0
    }

    /// Immutable view of the host RAM buffer.
    pub fn as_slice(&self) -> &[u8] {
        // SAFETY: `self.ptr` is valid for `self.size` zero-initialized readable bytes.
        unsafe { core::slice::from_raw_parts(self.ptr.as_ptr(), self.size) }
    }

    /// Mutable view of the host RAM buffer.
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: `self.ptr` is uniquely owned and valid for `self.size` writable bytes.
        unsafe { core::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.size) }
    }
}

impl Drop for VmAllocation {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` and `self.size` came from `hv_vm_allocate`.
        let _ = unsafe { sys::hv_vm_deallocate(self.ptr.as_ptr().cast(), self.size) };
    }
}

/// Process-wide Hypervisor.framework VM instance (destroyed via `hv_vm_destroy` on drop).
///
/// All [`Vcpu`] instances must be destroyed before dropping or destroying [`Vm`].
pub struct Vm {
    destroyed: bool,
}

impl Vm {
    /// Query the maximum number of vCPUs supported by this host.
    pub fn max_vcpu_count() -> Result<u32> {
        let mut count = 0u32;
        // SAFETY: `count` is a valid writable local.
        HvError::from_raw(unsafe { sys::hv_vm_get_max_vcpu_count(&mut count) })?;
        Ok(count)
    }

    /// Create the process's VM instance with an optional [`VmConfig`].
    pub fn create(config: Option<&VmConfig>) -> Result<Self> {
        let raw = config.map_or(core::ptr::null_mut(), VmConfig::as_raw);
        // SAFETY: `raw` is either NULL (default config) or a valid `hv_vm_config_t`.
        HvError::from_raw(unsafe { sys::hv_vm_create(raw) })?;
        Ok(Self { destroyed: false })
    }

    /// Map host virtual memory `[host_addr, host_addr + size)` at guest `ipa`.
    ///
    /// # Safety
    /// `host_addr` must point to a valid page-aligned host allocation of at least `size`
    /// bytes that remains valid and allocated until [`Vm::unmap`] or [`Vm`] destruction.
    pub unsafe fn map(
        &self,
        host_addr: *mut c_void,
        ipa: sys::hv_ipa_t,
        size: usize,
        flags: MemoryFlags,
    ) -> Result<()> {
        // SAFETY: caller guarantees backing host memory lifetime and alignment.
        HvError::from_raw(unsafe { sys::hv_vm_map(host_addr, ipa, size, flags.bits()) })
    }

    /// Unmap `[ipa, ipa + size)` from the guest physical address space.
    pub fn unmap(&self, ipa: sys::hv_ipa_t, size: usize) -> Result<()> {
        // SAFETY: unmapping an IPA range requires no host pointer lifetime invariants.
        HvError::from_raw(unsafe { sys::hv_vm_unmap(ipa, size) })
    }

    /// Update Stage-2 permissions on `[ipa, ipa + size)`.
    pub fn protect(&self, ipa: sys::hv_ipa_t, size: usize, flags: MemoryFlags) -> Result<()> {
        // SAFETY: modifying Stage-2 permissions requires an active VM (`&self`).
        HvError::from_raw(unsafe { sys::hv_vm_protect(ipa, size, flags.bits()) })
    }

    /// Create the VM's in-kernel GICv3 device (must be called before creating any vCPU).
    pub fn create_gic(&self, config: &GicConfig) -> Result<Gic> {
        Gic::create(config)
    }

    /// Create a vCPU bound to the current OS thread.
    pub fn create_vcpu(&self, config: Option<&VcpuConfig>) -> Result<Vcpu> {
        Vcpu::create(config)
    }

    /// Force immediate exit of the given vCPU IDs (safe to invoke from any thread).
    pub fn exit_vcpus(vcpu_ids: &[sys::hv_vcpu_t]) -> Result<()> {
        if vcpu_ids.is_empty() {
            return Ok(());
        }
        let count = u32::try_from(vcpu_ids.len()).map_err(|_| HvError::BadArgument)?;
        let mut ids = vcpu_ids.to_vec();
        // SAFETY: `ids` is a valid contiguous buffer of `count` vCPU IDs.
        HvError::from_raw(unsafe { sys::hv_vcpus_exit(ids.as_mut_ptr(), count) })
    }

    /// Explicitly destroy the VM and return any hypervisor error.
    pub fn destroy(mut self) -> Result<()> {
        self.destroyed = true;
        // SAFETY: VM was created by `Vm::create` and has not yet been destroyed.
        HvError::from_raw(unsafe { sys::hv_vm_destroy() })
    }
}

impl Drop for Vm {
    fn drop(&mut self) {
        if !self.destroyed {
            self.destroyed = true;
            // SAFETY: VM is active and has not been destroyed yet.
            let _ = unsafe { sys::hv_vm_destroy() };
        }
    }
}
