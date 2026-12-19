// SPDX-License-Identifier: GPL-2.0-or-later
//! Safe Rust wrapper around Apple's ARM64 `Hypervisor.framework` (macOS 15–27) plus a
//! deterministic in-memory [`fake`] backend for entitlement-free VMM tests.

pub mod fake;
pub mod sys;

use core::fmt;
use core::ops::{BitAnd, BitAndAssign, BitOr, BitOrAssign};

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use core::ffi::c_void;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use core::marker::PhantomData;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use core::ptr::NonNull;

/// `ACTLR_EL1.EnTSO` (bit 1): enables Apple Silicon Total Store Ordering for the vCPU.
pub const ACTLR_EL1_ENTSO: u64 = 1 << 1;

/// Hypervisor operation result type.
pub type Result<T> = core::result::Result<T, HvError>;

/// Error returned by `Hypervisor.framework` or the [`fake`] backend.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum HvError {
    /// Generic hypervisor error (`HV_ERROR`).
    Error,
    /// Resource is currently busy (`HV_BUSY`).
    Busy,
    /// Invalid argument or unaligned address/size (`HV_BAD_ARGUMENT`).
    BadArgument,
    /// Guest register or execution state is illegal (`HV_ILLEGAL_GUEST_STATE`).
    IllegalGuestState,
    /// Out of host or hypervisor resources (`HV_NO_RESOURCES`).
    NoResources,
    /// Required hypervisor device (e.g. GIC) is absent (`HV_NO_DEVICE`).
    NoDevice,
    /// Permission denied; check `com.apple.security.hypervisor` entitlement (`HV_DENIED`).
    Denied,
    /// Object or mapping already exists (`HV_EXISTS`).
    Exists,
    /// Feature or symbol is unsupported on this macOS version or hardware (`HV_UNSUPPORTED`).
    Unsupported,
    /// Unrecognized `hv_return_t` status code.
    Unknown(sys::hv_return_t),
}

impl HvError {
    /// Convert a raw `hv_return_t` into `Ok(())` or the matching [`HvError`].
    pub const fn from_raw(code: sys::hv_return_t) -> Result<()> {
        match code {
            sys::HV_SUCCESS => Ok(()),
            sys::HV_ERROR => Err(Self::Error),
            sys::HV_BUSY => Err(Self::Busy),
            sys::HV_BAD_ARGUMENT => Err(Self::BadArgument),
            sys::HV_ILLEGAL_GUEST_STATE => Err(Self::IllegalGuestState),
            sys::HV_NO_RESOURCES => Err(Self::NoResources),
            sys::HV_NO_DEVICE => Err(Self::NoDevice),
            sys::HV_DENIED => Err(Self::Denied),
            sys::HV_EXISTS => Err(Self::Exists),
            sys::HV_UNSUPPORTED => Err(Self::Unsupported),
            other => Err(Self::Unknown(other)),
        }
    }

    /// Return the corresponding raw `hv_return_t` status code.
    pub const fn raw_code(self) -> sys::hv_return_t {
        match self {
            Self::Error => sys::HV_ERROR,
            Self::Busy => sys::HV_BUSY,
            Self::BadArgument => sys::HV_BAD_ARGUMENT,
            Self::IllegalGuestState => sys::HV_ILLEGAL_GUEST_STATE,
            Self::NoResources => sys::HV_NO_RESOURCES,
            Self::NoDevice => sys::HV_NO_DEVICE,
            Self::Denied => sys::HV_DENIED,
            Self::Exists => sys::HV_EXISTS,
            Self::Unsupported => sys::HV_UNSUPPORTED,
            Self::Unknown(code) => code,
        }
    }
}

impl fmt::Display for HvError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Error => f.write_str("HV_ERROR: generic hypervisor error"),
            Self::Busy => f.write_str("HV_BUSY: resource busy"),
            Self::BadArgument => f.write_str("HV_BAD_ARGUMENT: invalid argument"),
            Self::IllegalGuestState => f.write_str("HV_ILLEGAL_GUEST_STATE: illegal guest CPU state"),
            Self::NoResources => f.write_str("HV_NO_RESOURCES: insufficient resources"),
            Self::NoDevice => f.write_str("HV_NO_DEVICE: required device not present"),
            Self::Denied => {
                f.write_str("HV_DENIED: permission denied (missing com.apple.security.hypervisor?)")
            }
            Self::Exists => f.write_str("HV_EXISTS: object or mapping already exists"),
            Self::Unsupported => f.write_str("HV_UNSUPPORTED: unsupported operation"),
            Self::Unknown(code) => write!(f, "unknown hv_return_t(0x{:08x})", *code as u32),
        }
    }
}

impl std::error::Error for HvError {}

/// Intermediate physical address (Stage-2) translation granule (macOS 26.0+).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum IpaGranule {
    /// 4 KiB Stage-2 granule (`HV_IPA_GRANULE_4KB`).
    Kb4 = sys::HV_IPA_GRANULE_4KB,
    /// 16 KiB Stage-2 granule (`HV_IPA_GRANULE_16KB`).
    Kb16 = sys::HV_IPA_GRANULE_16KB,
}

impl IpaGranule {
    /// Granule size in bytes.
    pub const fn bytes(self) -> usize {
        match self {
            Self::Kb4 => 4 * 1024,
            Self::Kb16 => 16 * 1024,
        }
    }

    /// Convert from a raw `hv_ipa_granule_t`.
    pub const fn from_raw(raw: sys::hv_ipa_granule_t) -> Result<Self> {
        match raw {
            sys::HV_IPA_GRANULE_4KB => Ok(Self::Kb4),
            sys::HV_IPA_GRANULE_16KB => Ok(Self::Kb16),
            _ => Err(HvError::BadArgument),
        }
    }

    /// Raw `hv_ipa_granule_t` representation.
    pub const fn as_raw(self) -> sys::hv_ipa_granule_t {
        self as sys::hv_ipa_granule_t
    }
}

/// Guest physical memory mapping permission flags (`hv_memory_flags_t`).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct MemoryFlags(u64);

impl MemoryFlags {
    pub const NONE: Self = Self(0);
    pub const READ: Self = Self(sys::HV_MEMORY_READ);
    pub const WRITE: Self = Self(sys::HV_MEMORY_WRITE);
    pub const EXEC: Self = Self(sys::HV_MEMORY_EXEC);
    pub const READ_WRITE: Self = Self(sys::HV_MEMORY_READ | sys::HV_MEMORY_WRITE);
    pub const READ_EXEC: Self = Self(sys::HV_MEMORY_READ | sys::HV_MEMORY_EXEC);
    pub const READ_WRITE_EXEC: Self = Self(sys::HV_MEMORY_READ | sys::HV_MEMORY_WRITE | sys::HV_MEMORY_EXEC);

    const ALL_MASK: u64 = sys::HV_MEMORY_READ | sys::HV_MEMORY_WRITE | sys::HV_MEMORY_EXEC;

    /// Raw `hv_memory_flags_t` bitmask.
    pub const fn bits(self) -> sys::hv_memory_flags_t {
        self.0
    }

    /// Construct from raw bits, truncating unknown flags.
    pub const fn from_bits_truncate(bits: sys::hv_memory_flags_t) -> Self {
        Self(bits & Self::ALL_MASK)
    }

    /// Whether all permission bits in `other` are set in `self`.
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }
}

impl BitOr for MemoryFlags {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self::Output {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for MemoryFlags {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

impl BitAnd for MemoryFlags {
    type Output = Self;

    fn bitand(self, rhs: Self) -> Self::Output {
        Self(self.0 & rhs.0)
    }
}

impl BitAndAssign for MemoryFlags {
    fn bitand_assign(&mut self, rhs: Self) {
        self.0 &= rhs.0;
    }
}

/// Host hypervisor capabilities and optional macOS 26/27 symbol availability.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Capabilities {
    pub max_vcpu_count: u32,
    pub default_ipa_size: u32,
    pub max_ipa_size: u32,
    pub el2_supported: bool,
    pub default_ipa_granule: Option<IpaGranule>,
    pub has_ipa_granule_api: bool,
    pub has_wfi_time_api: bool,
    pub has_invalidate_tlb_api: bool,
    pub has_serror_api: bool,
}

/// Hardware/framework geometry and reserved interrupt IDs of the in-kernel GICv3.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct GicParams {
    pub distributor_size: usize,
    pub distributor_base_alignment: usize,
    pub redistributor_region_size: usize,
    pub redistributor_size: usize,
    pub redistributor_base_alignment: usize,
    pub msi_region_size: usize,
    pub msi_region_base_alignment: usize,
    pub spi_intid_base: u32,
    pub spi_intid_count: u32,
    pub intid_pmu: u32,
    pub intid_el1_virtual_timer: u32,
    pub intid_el1_physical_timer: u32,
    pub intid_maintenance: Option<u32>,
    pub intid_el2_physical_timer: Option<u32>,
}

/// Synchronous guest exception payload captured on a vCPU exit.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct VcpuExitException {
    pub syndrome: u64,
    pub virtual_address: u64,
    pub physical_address: u64,
}

impl VcpuExitException {
    /// ARM64 Exception Class (`ESR_EL2.EC`, bits `[31:26]`).
    pub const fn exception_class(self) -> u8 {
        ((self.syndrome >> 26) & 0x3f) as u8
    }

    /// Instruction length bit (`ESR_EL2.IL`, bit 25; `true` = 32-bit instruction).
    pub const fn instruction_length_32(self) -> bool {
        (self.syndrome & (1 << 25)) != 0
    }

    /// Instruction-specific syndrome (`ESR_EL2.ISS`, bits `[24:0]`).
    pub const fn iss(self) -> u32 {
        (self.syndrome & 0x01ff_ffff) as u32
    }
}

/// Safe decoded vCPU exit event returned by [`Vcpu::run`].
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum VcpuExit {
    Canceled,
    Exception(VcpuExitException),
    VtimerActivated,
    Unknown(sys::hv_exit_reason_t),
}

impl VcpuExit {
    /// Decode a raw `hv_vcpu_exit_t`.
    pub const fn from_raw(raw: sys::hv_vcpu_exit_t) -> Self {
        match raw.reason {
            sys::HV_EXIT_REASON_CANCELED => Self::Canceled,
            sys::HV_EXIT_REASON_EXCEPTION => Self::Exception(VcpuExitException {
                syndrome: raw.exception.syndrome,
                virtual_address: raw.exception.virtual_address,
                physical_address: raw.exception.physical_address,
            }),
            sys::HV_EXIT_REASON_VTIMER_ACTIVATED => Self::VtimerActivated,
            other => Self::Unknown(other),
        }
    }
}

// ---------------------------------------------------------------------------
// macOS ARM64 live Hypervisor.framework wrappers
// ---------------------------------------------------------------------------

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod darwin {
    use super::*;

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
                HvError::from_raw(sys::hv_gic_get_distributor_base_alignment(
                    &mut distributor_base_alignment,
                ))?;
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
                HvError::from_raw(sys::hv_gic_get_intid(
                    sys::HV_GIC_INT_PERFORMANCE_MONITOR,
                    &mut intid_pmu,
                ))?;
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
            HvError::from_raw(unsafe {
                sys::hv_vm_config_set_ipa_granule(self.raw.as_ptr(), granule.as_raw())
            })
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
            HvError::from_raw(unsafe {
                sys::hv_gic_state_get_data(self.raw.as_ptr(), buf.as_mut_ptr().cast())
            })?;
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
            HvError::from_raw(unsafe {
                sys::hv_vcpu_config_get_feature_reg(self.raw.as_ptr(), reg, &mut val)
            })?;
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
            HvError::from_raw(unsafe {
                sys::hv_vcpu_get_pending_interrupt(self.id, int_type, &mut pending)
            })?;
            Ok(pending)
        }

        /// Set a pending direct IRQ/FIQ (returns `HvError::Unsupported` when GIC is enabled).
        pub fn set_pending_interrupt(
            &mut self,
            int_type: sys::hv_interrupt_type_t,
            pending: bool,
        ) -> Result<()> {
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
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub use darwin::{Gic, GicConfig, GicState, Vcpu, VcpuConfig, Vm, VmAllocation, VmConfig};

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use core::mem::{align_of, offset_of, size_of};

    use super::*;
    use crate::fake::{FakeGicConfig, FakeGicEvent, FakeHypervisor};

    #[test]
    fn error_code_mapping_roundtrips_all_sdk_codes() {
        assert_eq!(HvError::from_raw(sys::HV_SUCCESS), Ok(()));

        let cases = [
            (sys::HV_ERROR, HvError::Error),
            (sys::HV_BUSY, HvError::Busy),
            (sys::HV_BAD_ARGUMENT, HvError::BadArgument),
            (sys::HV_ILLEGAL_GUEST_STATE, HvError::IllegalGuestState),
            (sys::HV_NO_RESOURCES, HvError::NoResources),
            (sys::HV_NO_DEVICE, HvError::NoDevice),
            (sys::HV_DENIED, HvError::Denied),
            (sys::HV_EXISTS, HvError::Exists),
            (sys::HV_UNSUPPORTED, HvError::Unsupported),
            (0x1234_5678, HvError::Unknown(0x1234_5678)),
        ];

        for (raw, expected) in cases {
            assert_eq!(HvError::from_raw(raw), Err(expected));
            assert_eq!(expected.raw_code(), raw);
            assert!(!expected.to_string().is_empty());
        }
    }

    #[test]
    fn architectural_and_gic_constants_match_sdk_headers() {
        assert_eq!(sys::HV_SYS_REG_ACTLR_EL1, 0xc081);
        assert_eq!(ACTLR_EL1_ENTSO, 1 << 1);
        assert_eq!(sys::HV_SYS_REG_MIDR_EL1, 0xc000);
        assert_eq!(sys::HV_SYS_REG_MPIDR_EL1, 0xc005);
        assert_eq!(sys::HV_SYS_REG_ID_AA64PFR2_EL1, 0xc022);
        assert_eq!(sys::HV_SYS_REG_ID_AA64ISAR2_EL1, 0xc032);
        assert_eq!(sys::HV_SYS_REG_ID_AA64MMFR3_EL1, 0xc03b);
        assert_eq!(sys::HV_SYS_REG_ID_AA64MMFR4_EL1, 0xc03c);

        assert_eq!(sys::HV_REG_X0, 0);
        assert_eq!(sys::HV_REG_FP, 29);
        assert_eq!(sys::HV_REG_LR, 30);
        assert_eq!(sys::HV_REG_PC, 31);
        assert_eq!(sys::HV_REG_FPCR, 32);
        assert_eq!(sys::HV_REG_FPSR, 33);
        assert_eq!(sys::HV_REG_CPSR, 34);

        assert_eq!(sys::HV_GIC_REG_GICM_TYPER, 0x0008);
        assert_eq!(sys::HV_GIC_REG_GICM_SET_SPI_NSR, 0x0040);
        assert_eq!(sys::HV_GIC_INT_PERFORMANCE_MONITOR, 23);
        assert_eq!(sys::HV_GIC_INT_MAINTENANCE, 25);
        assert_eq!(sys::HV_GIC_INT_EL2_PHYSICAL_TIMER, 26);
        assert_eq!(sys::HV_GIC_INT_EL1_VIRTUAL_TIMER, 27);
        assert_eq!(sys::HV_GIC_INT_EL1_PHYSICAL_TIMER, 30);

        assert_eq!(sys::hv_gic_distributor_reg_irouter(32), 0x6100);
        assert_eq!(sys::hv_gic_distributor_reg_irouter(256), 0x6800);
        assert_eq!(sys::hv_gic_distributor_reg_irouter(1019), 0x7fd8);

        assert_eq!(sys::HV_IPA_GRANULE_4KB, 0);
        assert_eq!(sys::HV_IPA_GRANULE_16KB, 1);
        assert_eq!(IpaGranule::Kb4.bytes(), 4096);
        assert_eq!(IpaGranule::Kb16.bytes(), 16384);
        assert_eq!(IpaGranule::from_raw(sys::HV_IPA_GRANULE_16KB), Ok(IpaGranule::Kb16));
        assert_eq!(IpaGranule::from_raw(99), Err(HvError::BadArgument));
    }

    #[test]
    fn ffi_struct_layouts_match_arm64_abi() {
        assert_eq!(size_of::<sys::hv_vcpu_exit_exception_t>(), 24);
        assert_eq!(align_of::<sys::hv_vcpu_exit_exception_t>(), 8);
        assert_eq!(offset_of!(sys::hv_vcpu_exit_exception_t, syndrome), 0);
        assert_eq!(offset_of!(sys::hv_vcpu_exit_exception_t, virtual_address), 8);
        assert_eq!(offset_of!(sys::hv_vcpu_exit_exception_t, physical_address), 16);

        assert_eq!(size_of::<sys::hv_vcpu_exit_t>(), 32);
        assert_eq!(align_of::<sys::hv_vcpu_exit_t>(), 8);
        assert_eq!(offset_of!(sys::hv_vcpu_exit_t, reason), 0);
        assert_eq!(offset_of!(sys::hv_vcpu_exit_t, exception), 8);

        assert_eq!(size_of::<sys::hv_simd_fp_uchar16_t>(), 16);
        assert_eq!(align_of::<sys::hv_simd_fp_uchar16_t>(), 16);

        let raw = sys::hv_vcpu_exit_t {
            reason: sys::HV_EXIT_REASON_EXCEPTION,
            exception: sys::hv_vcpu_exit_exception_t {
                syndrome: (0x24u64 << 26) | (1 << 25) | 0x0042,
                virtual_address: 0xffff_8000_0000_1000,
                physical_address: 0x0900_0000,
            },
        };
        let decoded = VcpuExit::from_raw(raw);
        match decoded {
            VcpuExit::Exception(exc) => {
                assert_eq!(exc.exception_class(), 0x24);
                assert!(exc.instruction_length_32());
                assert_eq!(exc.iss(), 0x0042);
                assert_eq!(exc.physical_address, 0x0900_0000);
            }
            other => panic!("unexpected exit variant: {other:?}"),
        }
    }

    #[test]
    fn memory_flags_bitops() {
        let rw = MemoryFlags::READ | MemoryFlags::WRITE;
        assert_eq!(rw, MemoryFlags::READ_WRITE);
        assert!(rw.contains(MemoryFlags::READ));
        assert!(rw.contains(MemoryFlags::WRITE));
        assert!(!rw.contains(MemoryFlags::EXEC));

        let mut rwx = rw;
        rwx |= MemoryFlags::EXEC;
        assert_eq!(rwx, MemoryFlags::READ_WRITE_EXEC);
        assert_eq!(rwx.bits(), 0b111);

        rwx &= MemoryFlags::READ_EXEC;
        assert_eq!(rwx, MemoryFlags::READ_EXEC);
        assert_eq!(MemoryFlags::from_bits_truncate(u64::MAX), MemoryFlags::READ_WRITE_EXEC);
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn dlsym_optional_symbols_match_host_macos_version() {
        let mut buf = [0u8; 64];
        let mut len = buf.len();
        let name = c"kern.osproductversion";
        // SAFETY: `name` is NUL-terminated and `buf`/`len` are valid writable buffers.
        let rc = unsafe {
            libc::sysctlbyname(name.as_ptr(), buf.as_mut_ptr().cast(), &mut len, core::ptr::null_mut(), 0)
        };
        assert_eq!(rc, 0, "sysctlbyname(kern.osproductversion) failed");
        let version_str = core::str::from_utf8(&buf[..len.saturating_sub(1)]).unwrap_or("");
        let major: u32 = version_str.split('.').next().and_then(|s| s.parse().ok()).unwrap_or(0);

        if major >= 26 {
            assert!(
                sys::has_ipa_granule_symbols(),
                "expected macOS 26+ IPA granule symbols on macOS {version_str}"
            );
        }
        if major >= 27 {
            assert!(
                sys::has_wfi_time_symbol(),
                "expected hv_vcpu_get_wait_for_interrupt_time on macOS {version_str}"
            );
            assert!(
                sys::has_invalidate_tlb_symbol(),
                "expected hv_vcpu_invalidate_tlb on macOS {version_str}"
            );
            assert!(sys::has_serror_symbols(), "expected hv_vcpu_{{get,set}}_serror on macOS {version_str}");
        }
    }

    #[test]
    fn fake_hypervisor_memory_regs_gic_and_exits() {
        let mut hv = FakeHypervisor::new().with_granule(IpaGranule::Kb16);

        // Unaligned mapping fails; aligned RWX mapping succeeds and rejects overlap.
        assert_eq!(hv.map_ram(0x4000_1000, 16 * 1024, MemoryFlags::READ_WRITE), Err(HvError::BadArgument));
        hv.map_ram(0x4000_0000, 16 * 1024, MemoryFlags::READ_WRITE_EXEC).unwrap();
        assert_eq!(hv.map_ram(0x4000_0000, 16 * 1024, MemoryFlags::READ), Err(HvError::Exists));

        hv.write_guest(0x4000_0010, b"kosm").unwrap();
        let mut out = [0u8; 4];
        hv.read_guest(0x4000_0010, &mut out).unwrap();
        assert_eq!(&out, b"kosm");

        // Protect read-only blocks subsequent guest writes.
        hv.protect(0x4000_0000, 16 * 1024, MemoryFlags::READ).unwrap();
        assert_eq!(hv.write_guest(0x4000_0010, b"nope"), Err(HvError::Denied));

        // GIC configuration before vCPU creation.
        hv.create_gic(FakeGicConfig {
            distributor_base: Some(0x0800_0000),
            redistributor_base: Some(0x080A_0000),
            msi_region_base: Some(0x0802_0000),
            msi_intid_base: 256,
            msi_intid_count: 256,
        })
        .unwrap();

        let vcpu_id = hv.create_vcpu().unwrap();
        assert_eq!(hv.redistributor_base(vcpu_id), Ok(0x080A_0000));

        // SPI in normal range logs; SPI overlapping MSI range is rejected.
        hv.set_spi(40, true).unwrap();
        assert_eq!(hv.set_spi(256, true), Err(HvError::BadArgument));

        // MSI to GICM_SET_SPI_NSR logs; wrong address or out-of-range INTID fails.
        hv.send_msi(0x0802_0040, 256).unwrap();
        assert_eq!(hv.send_msi(0x0802_0000, 256), Err(HvError::BadArgument));
        assert_eq!(hv.send_msi(0x0802_0040, 512), Err(HvError::BadArgument));

        assert_eq!(
            hv.take_gic_events(),
            vec![
                FakeGicEvent::Spi { intid: 40, level: true },
                FakeGicEvent::Msi { address: 0x0802_0040, intid: 256 },
            ]
        );

        // Save/restore GIC distributor register state.
        hv.set_distributor_reg(sys::HV_GIC_DISTRIBUTOR_REG_GICD_CTLR, 0x37).unwrap();
        let saved = hv.save_gic_state().unwrap();
        hv.reset_gic().unwrap();
        assert_eq!(hv.distributor_reg(sys::HV_GIC_DISTRIBUTOR_REG_GICD_CTLR), Ok(0));
        hv.restore_gic_state(&saved).unwrap();
        assert_eq!(hv.distributor_reg(sys::HV_GIC_DISTRIBUTOR_REG_GICD_CTLR), Ok(0x37));

        // Register file, SIMD Q register, EnTSO, and synthetic exit queue.
        let vcpu = hv.vcpu_mut(vcpu_id).unwrap();
        vcpu.set_reg(sys::HV_REG_PC, 0x4000_0000).unwrap();
        assert_eq!(vcpu.reg(sys::HV_REG_PC), Ok(0x4000_0000));
        let qval = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        vcpu.set_simd_fp_reg(sys::HV_SIMD_FP_REG_Q5, qval).unwrap();
        assert_eq!(vcpu.simd_fp_reg(sys::HV_SIMD_FP_REG_Q5), Ok(qval));
        assert_eq!(vcpu.enable_tso(), Ok(true));
        assert_eq!(vcpu.sys_reg(sys::HV_SYS_REG_ACTLR_EL1), Ok(ACTLR_EL1_ENTSO));

        let exc = VcpuExitException {
            syndrome: 0x9200_0047,
            virtual_address: 0x1000,
            physical_address: 0x0900_0000,
        };
        vcpu.push_exits([VcpuExit::Exception(exc), VcpuExit::VtimerActivated]);
        assert_eq!(vcpu.run(), Ok(VcpuExit::Exception(exc)));
        assert_eq!(vcpu.run(), Ok(VcpuExit::VtimerActivated));
        assert!(vcpu.vtimer_mask());
        assert_eq!(vcpu.run(), Ok(VcpuExit::Canceled));

        // Asynchronous cancellation prepends Canceled ahead of queued exits.
        hv.vcpu_mut(vcpu_id).unwrap().push_exit(VcpuExit::Exception(exc));
        hv.exit_vcpus(&[vcpu_id]).unwrap();
        assert_eq!(hv.vcpu_mut(vcpu_id).unwrap().run(), Ok(VcpuExit::Canceled));
        assert_eq!(hv.vcpu_mut(vcpu_id).unwrap().run(), Ok(VcpuExit::Exception(exc)));

        hv.destroy_vcpu(vcpu_id).unwrap();
        hv.unmap(0x4000_0000, 16 * 1024).unwrap();
        assert!(hv.mappings().is_empty());
    }
}
