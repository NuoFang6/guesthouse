// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Safe Rust wrapper around Apple's ARM64 `Hypervisor.framework` (macOS 15–27) plus a
//! deterministic in-memory [`fake`] backend for entitlement-free VMM tests.

pub mod fake;
pub mod sys;

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod darwin;

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub use darwin::{Gic, GicConfig, GicState, Vcpu, VcpuConfig, Vm, VmAllocation, VmConfig};

#[cfg(test)]
mod tests;

use core::fmt;
use core::ops::{BitAnd, BitAndAssign, BitOr, BitOrAssign};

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
