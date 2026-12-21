// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Hand-audited C ABI declarations for Apple's ARM64 `Hypervisor.framework` (macOS 15–27).
//!
//! Direct `extern "C"` linkage is restricted to symbols available since macOS 11–15.0 so
//! binaries launch cleanly on macOS 15, 26, and 27. Symbols introduced in macOS 26.0 and
//! macOS 27.0 are resolved lazily via `dlsym(RTLD_DEFAULT, ...)` and cached in `OnceLock`.

#![allow(non_camel_case_types)]

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use core::ffi::{CStr, c_void};
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use std::sync::OnceLock;

// ---------------------------------------------------------------------------
// Return codes (usr/include/arm64/hv/hv_kern_types.h)
// ---------------------------------------------------------------------------

/// Hypervisor return status (`mach_error_t` / `kern_return_t` = `int`).
pub type hv_return_t = i32;

/// Operation succeeded.
pub const HV_SUCCESS: hv_return_t = 0;
/// Generic hypervisor error (`0xfae94001`).
pub const HV_ERROR: hv_return_t = 0xfae9_4001u32 as hv_return_t;
/// Resource is busy (`0xfae94002`).
pub const HV_BUSY: hv_return_t = 0xfae9_4002u32 as hv_return_t;
/// Invalid argument (`0xfae94003`).
pub const HV_BAD_ARGUMENT: hv_return_t = 0xfae9_4003u32 as hv_return_t;
/// Guest state is not legal for execution (`0xfae94004`).
pub const HV_ILLEGAL_GUEST_STATE: hv_return_t = 0xfae9_4004u32 as hv_return_t;
/// Out of host or hypervisor resources (`0xfae94005`).
pub const HV_NO_RESOURCES: hv_return_t = 0xfae9_4005u32 as hv_return_t;
/// Required hypervisor device is unavailable (`0xfae94006`).
pub const HV_NO_DEVICE: hv_return_t = 0xfae9_4006u32 as hv_return_t;
/// Missing `com.apple.security.hypervisor` entitlement or permission denied (`0xfae94007`).
pub const HV_DENIED: hv_return_t = 0xfae9_4007u32 as hv_return_t;
/// Target object or mapping already exists (`0xfae94008`).
pub const HV_EXISTS: hv_return_t = 0xfae9_4008u32 as hv_return_t;
/// Operation is unsupported on this host or configuration (`0xfae9400f`).
pub const HV_UNSUPPORTED: hv_return_t = 0xfae9_400fu32 as hv_return_t;

// ---------------------------------------------------------------------------
// Fundamental scalar and opaque handle types
// ---------------------------------------------------------------------------

/// Intermediate Physical Address (guest physical address).
pub type hv_ipa_t = u64;
/// Stage-2 guest memory permission flags.
pub type hv_memory_flags_t = u64;
/// Flags for `hv_vm_allocate`.
pub type hv_allocate_flags_t = u64;
/// vCPU instance identifier.
pub type hv_vcpu_t = u64;
/// Exception syndrome (`ESR_ELx`).
pub type hv_exception_syndrome_t = u64;
/// Exception virtual address (`FAR_ELx`).
pub type hv_exception_address_t = u64;

/// Guest physical memory read permission.
pub const HV_MEMORY_READ: hv_memory_flags_t = 1 << 0;
/// Guest physical memory write permission.
pub const HV_MEMORY_WRITE: hv_memory_flags_t = 1 << 1;
/// Guest physical memory execute permission.
pub const HV_MEMORY_EXEC: hv_memory_flags_t = 1 << 2;

/// Default flags for `hv_vm_allocate`.
pub const HV_ALLOCATE_DEFAULT: hv_allocate_flags_t = 0;

/// Opaque VM configuration OS object (`os_release` when done).
#[repr(C)]
pub struct hv_vm_config_s {
    _private: [u8; 0],
}
pub type hv_vm_config_t = *mut hv_vm_config_s;

/// Opaque vCPU configuration OS object (`os_release` when done).
#[repr(C)]
pub struct hv_vcpu_config_s {
    _private: [u8; 0],
}
pub type hv_vcpu_config_t = *mut hv_vcpu_config_s;

/// Opaque GICv3 configuration OS object (`os_release` when done).
#[repr(C)]
pub struct hv_gic_config_s {
    _private: [u8; 0],
}
pub type hv_gic_config_t = *mut hv_gic_config_s;

/// Opaque serialized GICv3 state OS object (`os_release` when done).
#[repr(C)]
pub struct hv_gic_state_s {
    _private: [u8; 0],
}
pub type hv_gic_state_t = *mut hv_gic_state_s;

// ---------------------------------------------------------------------------
// VM configuration enums (hv_vm_config.h)
// ---------------------------------------------------------------------------

/// Supported IPA granule sizes (macOS 26.0+).
pub type hv_ipa_granule_t = u32;
pub const HV_IPA_GRANULE_4KB: hv_ipa_granule_t = 0;
pub const HV_IPA_GRANULE_16KB: hv_ipa_granule_t = 1;

// ---------------------------------------------------------------------------
// vCPU exit, register, feature, and TLBI types (hv_vcpu_types.h, hv_vcpu_config.h)
// ---------------------------------------------------------------------------

/// Reason a vCPU exited back to the host VMM.
pub type hv_exit_reason_t = u32;
pub const HV_EXIT_REASON_CANCELED: hv_exit_reason_t = 0;
pub const HV_EXIT_REASON_EXCEPTION: hv_exit_reason_t = 1;
pub const HV_EXIT_REASON_VTIMER_ACTIVATED: hv_exit_reason_t = 2;
pub const HV_EXIT_REASON_UNKNOWN: hv_exit_reason_t = 3;

/// Details of a synchronous guest exception exit.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct hv_vcpu_exit_exception_t {
    pub syndrome: hv_exception_syndrome_t,
    pub virtual_address: hv_exception_address_t,
    pub physical_address: hv_ipa_t,
}

/// Framework-owned exit structure populated by `hv_vcpu_run`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct hv_vcpu_exit_t {
    pub reason: hv_exit_reason_t,
    pub exception: hv_vcpu_exit_exception_t,
}

/// 128-bit ARM SIMD&FP vector register value (`ext_vector_type(16) uint8_t`).
#[repr(C, align(16))]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct hv_simd_fp_uchar16_t(pub [u8; 16]);

/// ARM64 general-purpose and control register identifiers.
pub type hv_reg_t = u32;
pub const HV_REG_X0: hv_reg_t = 0;
pub const HV_REG_X1: hv_reg_t = 1;
pub const HV_REG_X2: hv_reg_t = 2;
pub const HV_REG_X3: hv_reg_t = 3;
pub const HV_REG_X4: hv_reg_t = 4;
pub const HV_REG_X5: hv_reg_t = 5;
pub const HV_REG_X6: hv_reg_t = 6;
pub const HV_REG_X7: hv_reg_t = 7;
pub const HV_REG_X8: hv_reg_t = 8;
pub const HV_REG_X9: hv_reg_t = 9;
pub const HV_REG_X10: hv_reg_t = 10;
pub const HV_REG_X11: hv_reg_t = 11;
pub const HV_REG_X12: hv_reg_t = 12;
pub const HV_REG_X13: hv_reg_t = 13;
pub const HV_REG_X14: hv_reg_t = 14;
pub const HV_REG_X15: hv_reg_t = 15;
pub const HV_REG_X16: hv_reg_t = 16;
pub const HV_REG_X17: hv_reg_t = 17;
pub const HV_REG_X18: hv_reg_t = 18;
pub const HV_REG_X19: hv_reg_t = 19;
pub const HV_REG_X20: hv_reg_t = 20;
pub const HV_REG_X21: hv_reg_t = 21;
pub const HV_REG_X22: hv_reg_t = 22;
pub const HV_REG_X23: hv_reg_t = 23;
pub const HV_REG_X24: hv_reg_t = 24;
pub const HV_REG_X25: hv_reg_t = 25;
pub const HV_REG_X26: hv_reg_t = 26;
pub const HV_REG_X27: hv_reg_t = 27;
pub const HV_REG_X28: hv_reg_t = 28;
pub const HV_REG_X29: hv_reg_t = 29;
pub const HV_REG_FP: hv_reg_t = HV_REG_X29;
pub const HV_REG_X30: hv_reg_t = 30;
pub const HV_REG_LR: hv_reg_t = HV_REG_X30;
pub const HV_REG_PC: hv_reg_t = 31;
pub const HV_REG_FPCR: hv_reg_t = 32;
pub const HV_REG_FPSR: hv_reg_t = 33;
pub const HV_REG_CPSR: hv_reg_t = 34;

/// ARM64 SIMD&FP register identifiers (Q0–Q31).
pub type hv_simd_fp_reg_t = u32;
pub const HV_SIMD_FP_REG_Q0: hv_simd_fp_reg_t = 0;
pub const HV_SIMD_FP_REG_Q1: hv_simd_fp_reg_t = 1;
pub const HV_SIMD_FP_REG_Q2: hv_simd_fp_reg_t = 2;
pub const HV_SIMD_FP_REG_Q3: hv_simd_fp_reg_t = 3;
pub const HV_SIMD_FP_REG_Q4: hv_simd_fp_reg_t = 4;
pub const HV_SIMD_FP_REG_Q5: hv_simd_fp_reg_t = 5;
pub const HV_SIMD_FP_REG_Q6: hv_simd_fp_reg_t = 6;
pub const HV_SIMD_FP_REG_Q7: hv_simd_fp_reg_t = 7;
pub const HV_SIMD_FP_REG_Q8: hv_simd_fp_reg_t = 8;
pub const HV_SIMD_FP_REG_Q9: hv_simd_fp_reg_t = 9;
pub const HV_SIMD_FP_REG_Q10: hv_simd_fp_reg_t = 10;
pub const HV_SIMD_FP_REG_Q11: hv_simd_fp_reg_t = 11;
pub const HV_SIMD_FP_REG_Q12: hv_simd_fp_reg_t = 12;
pub const HV_SIMD_FP_REG_Q13: hv_simd_fp_reg_t = 13;
pub const HV_SIMD_FP_REG_Q14: hv_simd_fp_reg_t = 14;
pub const HV_SIMD_FP_REG_Q15: hv_simd_fp_reg_t = 15;
pub const HV_SIMD_FP_REG_Q16: hv_simd_fp_reg_t = 16;
pub const HV_SIMD_FP_REG_Q17: hv_simd_fp_reg_t = 17;
pub const HV_SIMD_FP_REG_Q18: hv_simd_fp_reg_t = 18;
pub const HV_SIMD_FP_REG_Q19: hv_simd_fp_reg_t = 19;
pub const HV_SIMD_FP_REG_Q20: hv_simd_fp_reg_t = 20;
pub const HV_SIMD_FP_REG_Q21: hv_simd_fp_reg_t = 21;
pub const HV_SIMD_FP_REG_Q22: hv_simd_fp_reg_t = 22;
pub const HV_SIMD_FP_REG_Q23: hv_simd_fp_reg_t = 23;
pub const HV_SIMD_FP_REG_Q24: hv_simd_fp_reg_t = 24;
pub const HV_SIMD_FP_REG_Q25: hv_simd_fp_reg_t = 25;
pub const HV_SIMD_FP_REG_Q26: hv_simd_fp_reg_t = 26;
pub const HV_SIMD_FP_REG_Q27: hv_simd_fp_reg_t = 27;
pub const HV_SIMD_FP_REG_Q28: hv_simd_fp_reg_t = 28;
pub const HV_SIMD_FP_REG_Q29: hv_simd_fp_reg_t = 29;
pub const HV_SIMD_FP_REG_Q30: hv_simd_fp_reg_t = 30;
pub const HV_SIMD_FP_REG_Q31: hv_simd_fp_reg_t = 31;

/// ARM64 feature register identifiers for `hv_vcpu_config_get_feature_reg`.
pub type hv_feature_reg_t = u32;
pub const HV_FEATURE_REG_ID_AA64DFR0_EL1: hv_feature_reg_t = 0;
pub const HV_FEATURE_REG_ID_AA64DFR1_EL1: hv_feature_reg_t = 1;
pub const HV_FEATURE_REG_ID_AA64ISAR0_EL1: hv_feature_reg_t = 2;
pub const HV_FEATURE_REG_ID_AA64ISAR1_EL1: hv_feature_reg_t = 3;
pub const HV_FEATURE_REG_ID_AA64MMFR0_EL1: hv_feature_reg_t = 4;
pub const HV_FEATURE_REG_ID_AA64MMFR1_EL1: hv_feature_reg_t = 5;
pub const HV_FEATURE_REG_ID_AA64MMFR2_EL1: hv_feature_reg_t = 6;
pub const HV_FEATURE_REG_ID_AA64PFR0_EL1: hv_feature_reg_t = 7;
pub const HV_FEATURE_REG_ID_AA64PFR1_EL1: hv_feature_reg_t = 8;
pub const HV_FEATURE_REG_CTR_EL0: hv_feature_reg_t = 9;
pub const HV_FEATURE_REG_CLIDR_EL1: hv_feature_reg_t = 10;
pub const HV_FEATURE_REG_DCZID_EL0: hv_feature_reg_t = 11;
/// Available on macOS 15.2+.
pub const HV_FEATURE_REG_ID_AA64SMFR0_EL1: hv_feature_reg_t = 12;
/// Available on macOS 15.2+.
pub const HV_FEATURE_REG_ID_AA64ZFR0_EL1: hv_feature_reg_t = 13;
/// Available on macOS 27.0+.
pub const HV_FEATURE_REG_ID_AA64ISAR2_EL1: hv_feature_reg_t = 14;
/// Available on macOS 27.0+.
pub const HV_FEATURE_REG_ID_AA64PFR2_EL1: hv_feature_reg_t = 15;
/// Available on macOS 27.0+.
pub const HV_FEATURE_REG_ID_AA64MMFR3_EL1: hv_feature_reg_t = 16;
/// Available on macOS 27.0+.
pub const HV_FEATURE_REG_ID_AA64MMFR4_EL1: hv_feature_reg_t = 17;

/// ARM64 system register identifiers (encoded `(op0, op1, CRn, CRm, op2)`).
pub type hv_sys_reg_t = u16;
pub const HV_SYS_REG_DBGBVR0_EL1: hv_sys_reg_t = 0x8004;
pub const HV_SYS_REG_DBGBCR0_EL1: hv_sys_reg_t = 0x8005;
pub const HV_SYS_REG_DBGWVR0_EL1: hv_sys_reg_t = 0x8006;
pub const HV_SYS_REG_DBGWCR0_EL1: hv_sys_reg_t = 0x8007;
pub const HV_SYS_REG_DBGBVR1_EL1: hv_sys_reg_t = 0x800c;
pub const HV_SYS_REG_DBGBCR1_EL1: hv_sys_reg_t = 0x800d;
pub const HV_SYS_REG_DBGWVR1_EL1: hv_sys_reg_t = 0x800e;
pub const HV_SYS_REG_DBGWCR1_EL1: hv_sys_reg_t = 0x800f;
pub const HV_SYS_REG_MDCCINT_EL1: hv_sys_reg_t = 0x8010;
pub const HV_SYS_REG_MDSCR_EL1: hv_sys_reg_t = 0x8012;
pub const HV_SYS_REG_DBGBVR2_EL1: hv_sys_reg_t = 0x8014;
pub const HV_SYS_REG_DBGBCR2_EL1: hv_sys_reg_t = 0x8015;
pub const HV_SYS_REG_DBGWVR2_EL1: hv_sys_reg_t = 0x8016;
pub const HV_SYS_REG_DBGWCR2_EL1: hv_sys_reg_t = 0x8017;
pub const HV_SYS_REG_DBGBVR3_EL1: hv_sys_reg_t = 0x801c;
pub const HV_SYS_REG_DBGBCR3_EL1: hv_sys_reg_t = 0x801d;
pub const HV_SYS_REG_DBGWVR3_EL1: hv_sys_reg_t = 0x801e;
pub const HV_SYS_REG_DBGWCR3_EL1: hv_sys_reg_t = 0x801f;
pub const HV_SYS_REG_DBGBVR4_EL1: hv_sys_reg_t = 0x8024;
pub const HV_SYS_REG_DBGBCR4_EL1: hv_sys_reg_t = 0x8025;
pub const HV_SYS_REG_DBGWVR4_EL1: hv_sys_reg_t = 0x8026;
pub const HV_SYS_REG_DBGWCR4_EL1: hv_sys_reg_t = 0x8027;
pub const HV_SYS_REG_DBGBVR5_EL1: hv_sys_reg_t = 0x802c;
pub const HV_SYS_REG_DBGBCR5_EL1: hv_sys_reg_t = 0x802d;
pub const HV_SYS_REG_DBGWVR5_EL1: hv_sys_reg_t = 0x802e;
pub const HV_SYS_REG_DBGWCR5_EL1: hv_sys_reg_t = 0x802f;
pub const HV_SYS_REG_DBGBVR6_EL1: hv_sys_reg_t = 0x8034;
pub const HV_SYS_REG_DBGBCR6_EL1: hv_sys_reg_t = 0x8035;
pub const HV_SYS_REG_DBGWVR6_EL1: hv_sys_reg_t = 0x8036;
pub const HV_SYS_REG_DBGWCR6_EL1: hv_sys_reg_t = 0x8037;
pub const HV_SYS_REG_DBGBVR7_EL1: hv_sys_reg_t = 0x803c;
pub const HV_SYS_REG_DBGBCR7_EL1: hv_sys_reg_t = 0x803d;
pub const HV_SYS_REG_DBGWVR7_EL1: hv_sys_reg_t = 0x803e;
pub const HV_SYS_REG_DBGWCR7_EL1: hv_sys_reg_t = 0x803f;
pub const HV_SYS_REG_DBGBVR8_EL1: hv_sys_reg_t = 0x8044;
pub const HV_SYS_REG_DBGBCR8_EL1: hv_sys_reg_t = 0x8045;
pub const HV_SYS_REG_DBGWVR8_EL1: hv_sys_reg_t = 0x8046;
pub const HV_SYS_REG_DBGWCR8_EL1: hv_sys_reg_t = 0x8047;
pub const HV_SYS_REG_DBGBVR9_EL1: hv_sys_reg_t = 0x804c;
pub const HV_SYS_REG_DBGBCR9_EL1: hv_sys_reg_t = 0x804d;
pub const HV_SYS_REG_DBGWVR9_EL1: hv_sys_reg_t = 0x804e;
pub const HV_SYS_REG_DBGWCR9_EL1: hv_sys_reg_t = 0x804f;
pub const HV_SYS_REG_DBGBVR10_EL1: hv_sys_reg_t = 0x8054;
pub const HV_SYS_REG_DBGBCR10_EL1: hv_sys_reg_t = 0x8055;
pub const HV_SYS_REG_DBGWVR10_EL1: hv_sys_reg_t = 0x8056;
pub const HV_SYS_REG_DBGWCR10_EL1: hv_sys_reg_t = 0x8057;
pub const HV_SYS_REG_DBGBVR11_EL1: hv_sys_reg_t = 0x805c;
pub const HV_SYS_REG_DBGBCR11_EL1: hv_sys_reg_t = 0x805d;
pub const HV_SYS_REG_DBGWVR11_EL1: hv_sys_reg_t = 0x805e;
pub const HV_SYS_REG_DBGWCR11_EL1: hv_sys_reg_t = 0x805f;
pub const HV_SYS_REG_DBGBVR12_EL1: hv_sys_reg_t = 0x8064;
pub const HV_SYS_REG_DBGBCR12_EL1: hv_sys_reg_t = 0x8065;
pub const HV_SYS_REG_DBGWVR12_EL1: hv_sys_reg_t = 0x8066;
pub const HV_SYS_REG_DBGWCR12_EL1: hv_sys_reg_t = 0x8067;
pub const HV_SYS_REG_DBGBVR13_EL1: hv_sys_reg_t = 0x806c;
pub const HV_SYS_REG_DBGBCR13_EL1: hv_sys_reg_t = 0x806d;
pub const HV_SYS_REG_DBGWVR13_EL1: hv_sys_reg_t = 0x806e;
pub const HV_SYS_REG_DBGWCR13_EL1: hv_sys_reg_t = 0x806f;
pub const HV_SYS_REG_DBGBVR14_EL1: hv_sys_reg_t = 0x8074;
pub const HV_SYS_REG_DBGBCR14_EL1: hv_sys_reg_t = 0x8075;
pub const HV_SYS_REG_DBGWVR14_EL1: hv_sys_reg_t = 0x8076;
pub const HV_SYS_REG_DBGWCR14_EL1: hv_sys_reg_t = 0x8077;
pub const HV_SYS_REG_DBGBVR15_EL1: hv_sys_reg_t = 0x807c;
pub const HV_SYS_REG_DBGBCR15_EL1: hv_sys_reg_t = 0x807d;
pub const HV_SYS_REG_DBGWVR15_EL1: hv_sys_reg_t = 0x807e;
pub const HV_SYS_REG_DBGWCR15_EL1: hv_sys_reg_t = 0x807f;

pub const HV_SYS_REG_MIDR_EL1: hv_sys_reg_t = 0xc000;
pub const HV_SYS_REG_MPIDR_EL1: hv_sys_reg_t = 0xc005;
pub const HV_SYS_REG_ID_AA64PFR0_EL1: hv_sys_reg_t = 0xc020;
pub const HV_SYS_REG_ID_AA64PFR1_EL1: hv_sys_reg_t = 0xc021;
/// Available on macOS 27.0+.
pub const HV_SYS_REG_ID_AA64PFR2_EL1: hv_sys_reg_t = 0xc022;
/// Available on macOS 15.2+.
pub const HV_SYS_REG_ID_AA64ZFR0_EL1: hv_sys_reg_t = 0xc024;
/// Available on macOS 15.2+.
pub const HV_SYS_REG_ID_AA64SMFR0_EL1: hv_sys_reg_t = 0xc025;
pub const HV_SYS_REG_ID_AA64DFR0_EL1: hv_sys_reg_t = 0xc028;
pub const HV_SYS_REG_ID_AA64DFR1_EL1: hv_sys_reg_t = 0xc029;
pub const HV_SYS_REG_ID_AA64ISAR0_EL1: hv_sys_reg_t = 0xc030;
pub const HV_SYS_REG_ID_AA64ISAR1_EL1: hv_sys_reg_t = 0xc031;
/// Available on macOS 27.0+.
pub const HV_SYS_REG_ID_AA64ISAR2_EL1: hv_sys_reg_t = 0xc032;
pub const HV_SYS_REG_ID_AA64MMFR0_EL1: hv_sys_reg_t = 0xc038;
pub const HV_SYS_REG_ID_AA64MMFR1_EL1: hv_sys_reg_t = 0xc039;
pub const HV_SYS_REG_ID_AA64MMFR2_EL1: hv_sys_reg_t = 0xc03a;
/// Available on macOS 27.0+.
pub const HV_SYS_REG_ID_AA64MMFR3_EL1: hv_sys_reg_t = 0xc03b;
/// Available on macOS 27.0+.
pub const HV_SYS_REG_ID_AA64MMFR4_EL1: hv_sys_reg_t = 0xc03c;

pub const HV_SYS_REG_SCTLR_EL1: hv_sys_reg_t = 0xc080;
/// `ACTLR_EL1` (macOS 15.0+); exposes `ACTLR_EL1.EnTSO` (bit 1).
pub const HV_SYS_REG_ACTLR_EL1: hv_sys_reg_t = 0xc081;
pub const HV_SYS_REG_CPACR_EL1: hv_sys_reg_t = 0xc082;
/// Available on macOS 15.2+.
pub const HV_SYS_REG_SMPRI_EL1: hv_sys_reg_t = 0xc094;
/// Available on macOS 15.2+.
pub const HV_SYS_REG_SMCR_EL1: hv_sys_reg_t = 0xc096;
pub const HV_SYS_REG_TTBR0_EL1: hv_sys_reg_t = 0xc100;
pub const HV_SYS_REG_TTBR1_EL1: hv_sys_reg_t = 0xc101;
pub const HV_SYS_REG_TCR_EL1: hv_sys_reg_t = 0xc102;
pub const HV_SYS_REG_APIAKEYLO_EL1: hv_sys_reg_t = 0xc108;
pub const HV_SYS_REG_APIAKEYHI_EL1: hv_sys_reg_t = 0xc109;
pub const HV_SYS_REG_APIBKEYLO_EL1: hv_sys_reg_t = 0xc10a;
pub const HV_SYS_REG_APIBKEYHI_EL1: hv_sys_reg_t = 0xc10b;
pub const HV_SYS_REG_APDAKEYLO_EL1: hv_sys_reg_t = 0xc110;
pub const HV_SYS_REG_APDAKEYHI_EL1: hv_sys_reg_t = 0xc111;
pub const HV_SYS_REG_APDBKEYLO_EL1: hv_sys_reg_t = 0xc112;
pub const HV_SYS_REG_APDBKEYHI_EL1: hv_sys_reg_t = 0xc113;
pub const HV_SYS_REG_APGAKEYLO_EL1: hv_sys_reg_t = 0xc118;
pub const HV_SYS_REG_APGAKEYHI_EL1: hv_sys_reg_t = 0xc119;
pub const HV_SYS_REG_SPSR_EL1: hv_sys_reg_t = 0xc200;
pub const HV_SYS_REG_ELR_EL1: hv_sys_reg_t = 0xc201;
pub const HV_SYS_REG_SP_EL0: hv_sys_reg_t = 0xc208;
pub const HV_SYS_REG_AFSR0_EL1: hv_sys_reg_t = 0xc288;
pub const HV_SYS_REG_AFSR1_EL1: hv_sys_reg_t = 0xc289;
pub const HV_SYS_REG_ESR_EL1: hv_sys_reg_t = 0xc290;
pub const HV_SYS_REG_FAR_EL1: hv_sys_reg_t = 0xc300;
pub const HV_SYS_REG_PAR_EL1: hv_sys_reg_t = 0xc3a0;
pub const HV_SYS_REG_MAIR_EL1: hv_sys_reg_t = 0xc510;
pub const HV_SYS_REG_AMAIR_EL1: hv_sys_reg_t = 0xc518;
pub const HV_SYS_REG_VBAR_EL1: hv_sys_reg_t = 0xc600;
pub const HV_SYS_REG_CONTEXTIDR_EL1: hv_sys_reg_t = 0xc681;
pub const HV_SYS_REG_TPIDR_EL1: hv_sys_reg_t = 0xc684;
/// Available on macOS 15.2+.
pub const HV_SYS_REG_SCXTNUM_EL1: hv_sys_reg_t = 0xc687;
pub const HV_SYS_REG_CNTKCTL_EL1: hv_sys_reg_t = 0xc708;
pub const HV_SYS_REG_CSSELR_EL1: hv_sys_reg_t = 0xd000;
pub const HV_SYS_REG_TPIDR_EL0: hv_sys_reg_t = 0xde82;
pub const HV_SYS_REG_TPIDRRO_EL0: hv_sys_reg_t = 0xde83;
/// Available on macOS 15.2+.
pub const HV_SYS_REG_TPIDR2_EL0: hv_sys_reg_t = 0xde85;
/// Available on macOS 15.2+.
pub const HV_SYS_REG_SCXTNUM_EL0: hv_sys_reg_t = 0xde87;
pub const HV_SYS_REG_CNTV_CTL_EL0: hv_sys_reg_t = 0xdf19;
pub const HV_SYS_REG_CNTV_CVAL_EL0: hv_sys_reg_t = 0xdf1a;
pub const HV_SYS_REG_SP_EL1: hv_sys_reg_t = 0xe208;

/// Physical timer registers (macOS 15.0+, requires `hv_gic_create`).
pub const HV_SYS_REG_CNTP_TVAL_EL0: hv_sys_reg_t = 0xdf10;
pub const HV_SYS_REG_CNTP_CTL_EL0: hv_sys_reg_t = 0xdf11;
pub const HV_SYS_REG_CNTP_CVAL_EL0: hv_sys_reg_t = 0xdf12;

/// Exception Level 2 registers (macOS 15.0+, requires EL2 enabled).
pub const HV_SYS_REG_CNTHCTL_EL2: hv_sys_reg_t = 0xe708;
pub const HV_SYS_REG_CNTHP_CTL_EL2: hv_sys_reg_t = 0xe711;
pub const HV_SYS_REG_CNTHP_CVAL_EL2: hv_sys_reg_t = 0xe712;
pub const HV_SYS_REG_CNTHP_TVAL_EL2: hv_sys_reg_t = 0xe710;
pub const HV_SYS_REG_CNTVOFF_EL2: hv_sys_reg_t = 0xe703;
pub const HV_SYS_REG_CPTR_EL2: hv_sys_reg_t = 0xe08a;
pub const HV_SYS_REG_ELR_EL2: hv_sys_reg_t = 0xe201;
pub const HV_SYS_REG_ESR_EL2: hv_sys_reg_t = 0xe290;
pub const HV_SYS_REG_FAR_EL2: hv_sys_reg_t = 0xe300;
pub const HV_SYS_REG_HCR_EL2: hv_sys_reg_t = 0xe088;
pub const HV_SYS_REG_HPFAR_EL2: hv_sys_reg_t = 0xe304;
pub const HV_SYS_REG_MAIR_EL2: hv_sys_reg_t = 0xe510;
pub const HV_SYS_REG_MDCR_EL2: hv_sys_reg_t = 0xe089;
pub const HV_SYS_REG_SCTLR_EL2: hv_sys_reg_t = 0xe080;
pub const HV_SYS_REG_SPSR_EL2: hv_sys_reg_t = 0xe200;
pub const HV_SYS_REG_SP_EL2: hv_sys_reg_t = 0xf208;
pub const HV_SYS_REG_TCR_EL2: hv_sys_reg_t = 0xe102;
pub const HV_SYS_REG_TPIDR_EL2: hv_sys_reg_t = 0xe682;
pub const HV_SYS_REG_TTBR0_EL2: hv_sys_reg_t = 0xe100;
pub const HV_SYS_REG_TTBR1_EL2: hv_sys_reg_t = 0xe101;
pub const HV_SYS_REG_VBAR_EL2: hv_sys_reg_t = 0xe600;
pub const HV_SYS_REG_VMPIDR_EL2: hv_sys_reg_t = 0xe005;
pub const HV_SYS_REG_VPIDR_EL2: hv_sys_reg_t = 0xe000;
pub const HV_SYS_REG_VTCR_EL2: hv_sys_reg_t = 0xe10a;
pub const HV_SYS_REG_VTTBR_EL2: hv_sys_reg_t = 0xe108;

/// Injected virtual interrupt type (only when GIC is not created).
pub type hv_interrupt_type_t = u32;
pub const HV_INTERRUPT_TYPE_IRQ: hv_interrupt_type_t = 0;
pub const HV_INTERRUPT_TYPE_FIQ: hv_interrupt_type_t = 1;

/// Cache type for `hv_vcpu_config_get_ccsidr_el1_sys_reg_values`.
pub type hv_cache_type_t = u32;
pub const HV_CACHE_TYPE_DATA: hv_cache_type_t = 0;
pub const HV_CACHE_TYPE_INSTRUCTION: hv_cache_type_t = 1;

/// TLB invalidation operations for `hv_vcpu_invalidate_tlb` (macOS 27.0+).
pub type hv_tlbi_op_t = u16;
pub const HV_TLBI_OP_RVAE1IS: hv_tlbi_op_t = 0x11;
pub const HV_TLBI_OP_RVAAE1IS: hv_tlbi_op_t = 0x13;
pub const HV_TLBI_OP_RVALE1IS: hv_tlbi_op_t = 0x15;
pub const HV_TLBI_OP_RVAALE1IS: hv_tlbi_op_t = 0x17;
pub const HV_TLBI_OP_VMALLE1IS: hv_tlbi_op_t = 0x18;
pub const HV_TLBI_OP_VAE1IS: hv_tlbi_op_t = 0x19;
pub const HV_TLBI_OP_ASIDE1IS: hv_tlbi_op_t = 0x1a;
pub const HV_TLBI_OP_VAAE1IS: hv_tlbi_op_t = 0x1b;
pub const HV_TLBI_OP_VALE1IS: hv_tlbi_op_t = 0x1d;
pub const HV_TLBI_OP_VAALE1IS: hv_tlbi_op_t = 0x1f;

// ---------------------------------------------------------------------------
// GICv3 types and register offsets (hv_gic_types.h, macOS 15.0+)
// ---------------------------------------------------------------------------

/// Reserved GICv3 interrupt identifiers for `hv_gic_get_intid`.
pub type hv_gic_intid_t = u16;
pub const HV_GIC_INT_PERFORMANCE_MONITOR: hv_gic_intid_t = 23;
pub const HV_GIC_INT_MAINTENANCE: hv_gic_intid_t = 25;
pub const HV_GIC_INT_EL2_PHYSICAL_TIMER: hv_gic_intid_t = 26;
pub const HV_GIC_INT_EL1_VIRTUAL_TIMER: hv_gic_intid_t = 27;
pub const HV_GIC_INT_EL1_PHYSICAL_TIMER: hv_gic_intid_t = 30;

/// GICv3 distributor register offset (`hv_gic_distributor_reg_t`).
///
/// Values match the architectural GICD register offsets in the ARM GICv3 specification;
/// arrayed registers (`IGROUPR`, `ISENABLER`, `IPRIORITYR`, `ICFGR`, `IROUTER`) can be
/// addressed via the helper functions below.
pub type hv_gic_distributor_reg_t = u16;
pub const HV_GIC_DISTRIBUTOR_REG_GICD_CTLR: hv_gic_distributor_reg_t = 0x0000;
pub const HV_GIC_DISTRIBUTOR_REG_GICD_TYPER: hv_gic_distributor_reg_t = 0x0004;
pub const HV_GIC_DISTRIBUTOR_REG_GICD_IGROUPR0: hv_gic_distributor_reg_t = 0x0080;
pub const HV_GIC_DISTRIBUTOR_REG_GICD_ISENABLER0: hv_gic_distributor_reg_t = 0x0100;
pub const HV_GIC_DISTRIBUTOR_REG_GICD_ICENABLER0: hv_gic_distributor_reg_t = 0x0180;
pub const HV_GIC_DISTRIBUTOR_REG_GICD_ISPENDR0: hv_gic_distributor_reg_t = 0x0200;
pub const HV_GIC_DISTRIBUTOR_REG_GICD_ICPENDR0: hv_gic_distributor_reg_t = 0x0280;
pub const HV_GIC_DISTRIBUTOR_REG_GICD_ISACTIVER0: hv_gic_distributor_reg_t = 0x0300;
pub const HV_GIC_DISTRIBUTOR_REG_GICD_ICACTIVER0: hv_gic_distributor_reg_t = 0x0380;
pub const HV_GIC_DISTRIBUTOR_REG_GICD_IPRIORITYR0: hv_gic_distributor_reg_t = 0x0400;
pub const HV_GIC_DISTRIBUTOR_REG_GICD_ICFGR0: hv_gic_distributor_reg_t = 0x0c00;
pub const HV_GIC_DISTRIBUTOR_REG_GICD_IROUTER32: hv_gic_distributor_reg_t = 0x6100;
pub const HV_GIC_DISTRIBUTOR_REG_GICD_PIDR2: hv_gic_distributor_reg_t = 0xffe8;

/// Offset of `GICD_IGROUPR<n>` (`n` in `0..=31`).
pub const fn hv_gic_distributor_reg_igroupr(n: u16) -> hv_gic_distributor_reg_t {
    HV_GIC_DISTRIBUTOR_REG_GICD_IGROUPR0 + n * 4
}

/// Offset of `GICD_ISENABLER<n>` (`n` in `0..=31`).
pub const fn hv_gic_distributor_reg_isenabler(n: u16) -> hv_gic_distributor_reg_t {
    HV_GIC_DISTRIBUTOR_REG_GICD_ISENABLER0 + n * 4
}

/// Offset of `GICD_ICENABLER<n>` (`n` in `0..=31`).
pub const fn hv_gic_distributor_reg_icenabler(n: u16) -> hv_gic_distributor_reg_t {
    HV_GIC_DISTRIBUTOR_REG_GICD_ICENABLER0 + n * 4
}

/// Offset of `GICD_ISPENDR<n>` (`n` in `0..=31`).
pub const fn hv_gic_distributor_reg_ispendr(n: u16) -> hv_gic_distributor_reg_t {
    HV_GIC_DISTRIBUTOR_REG_GICD_ISPENDR0 + n * 4
}

/// Offset of `GICD_ICPENDR<n>` (`n` in `0..=31`).
pub const fn hv_gic_distributor_reg_icpendr(n: u16) -> hv_gic_distributor_reg_t {
    HV_GIC_DISTRIBUTOR_REG_GICD_ICPENDR0 + n * 4
}

/// Offset of `GICD_ISACTIVER<n>` (`n` in `0..=31`).
pub const fn hv_gic_distributor_reg_isactiver(n: u16) -> hv_gic_distributor_reg_t {
    HV_GIC_DISTRIBUTOR_REG_GICD_ISACTIVER0 + n * 4
}

/// Offset of `GICD_ICACTIVER<n>` (`n` in `0..=31`).
pub const fn hv_gic_distributor_reg_icactiver(n: u16) -> hv_gic_distributor_reg_t {
    HV_GIC_DISTRIBUTOR_REG_GICD_ICACTIVER0 + n * 4
}

/// Offset of `GICD_IPRIORITYR<n>` (`n` in `0..=254`).
pub const fn hv_gic_distributor_reg_ipriorityr(n: u16) -> hv_gic_distributor_reg_t {
    HV_GIC_DISTRIBUTOR_REG_GICD_IPRIORITYR0 + n * 4
}

/// Offset of `GICD_ICFGR<n>` (`n` in `0..=63`).
pub const fn hv_gic_distributor_reg_icfgr(n: u16) -> hv_gic_distributor_reg_t {
    HV_GIC_DISTRIBUTOR_REG_GICD_ICFGR0 + n * 4
}

/// Offset of `GICD_IROUTER<intid>` (`intid` in `32..=1019`).
pub const fn hv_gic_distributor_reg_irouter(intid: u16) -> hv_gic_distributor_reg_t {
    HV_GIC_DISTRIBUTOR_REG_GICD_IROUTER32 + (intid - 32) * 8
}

/// GICv3 redistributor register offset (`hv_gic_redistributor_reg_t`).
pub type hv_gic_redistributor_reg_t = u32;
pub const HV_GIC_REDISTRIBUTOR_REG_GICR_TYPER: hv_gic_redistributor_reg_t = 0x0008;
pub const HV_GIC_REDISTRIBUTOR_REG_GICR_PIDR2: hv_gic_redistributor_reg_t = 0xffe8;
pub const HV_GIC_REDISTRIBUTOR_REG_GICR_IGROUPR0: hv_gic_redistributor_reg_t = 0x10080;
pub const HV_GIC_REDISTRIBUTOR_REG_GICR_ISENABLER0: hv_gic_redistributor_reg_t = 0x10100;
pub const HV_GIC_REDISTRIBUTOR_REG_GICR_ICENABLER0: hv_gic_redistributor_reg_t = 0x10180;
pub const HV_GIC_REDISTRIBUTOR_REG_GICR_ISPENDR0: hv_gic_redistributor_reg_t = 0x10200;
pub const HV_GIC_REDISTRIBUTOR_REG_GICR_ICPENDR0: hv_gic_redistributor_reg_t = 0x10280;
pub const HV_GIC_REDISTRIBUTOR_REG_GICR_ISACTIVER0: hv_gic_redistributor_reg_t = 0x10300;
pub const HV_GIC_REDISTRIBUTOR_REG_GICR_ICACTIVER0: hv_gic_redistributor_reg_t = 0x10380;
pub const HV_GIC_REDISTRIBUTOR_REG_GICR_IPRIORITYR0: hv_gic_redistributor_reg_t = 0x10400;
pub const HV_GIC_REDISTRIBUTOR_REG_GICR_IPRIORITYR1: hv_gic_redistributor_reg_t = 0x10404;
pub const HV_GIC_REDISTRIBUTOR_REG_GICR_IPRIORITYR2: hv_gic_redistributor_reg_t = 0x10408;
pub const HV_GIC_REDISTRIBUTOR_REG_GICR_IPRIORITYR3: hv_gic_redistributor_reg_t = 0x1040c;
pub const HV_GIC_REDISTRIBUTOR_REG_GICR_IPRIORITYR4: hv_gic_redistributor_reg_t = 0x10410;
pub const HV_GIC_REDISTRIBUTOR_REG_GICR_IPRIORITYR5: hv_gic_redistributor_reg_t = 0x10414;
pub const HV_GIC_REDISTRIBUTOR_REG_GICR_IPRIORITYR6: hv_gic_redistributor_reg_t = 0x10418;
pub const HV_GIC_REDISTRIBUTOR_REG_GICR_IPRIORITYR7: hv_gic_redistributor_reg_t = 0x1041c;
pub const HV_GIC_REDISTRIBUTOR_REG_GICR_ICFGR0: hv_gic_redistributor_reg_t = 0x10c00;
pub const HV_GIC_REDISTRIBUTOR_REG_GICR_ICFGR1: hv_gic_redistributor_reg_t = 0x10c04;

/// GICv3 CPU interface (`ICC_*`) system register identifiers.
pub type hv_gic_icc_reg_t = u16;
pub const HV_GIC_ICC_REG_PMR_EL1: hv_gic_icc_reg_t = 0xc230;
pub const HV_GIC_ICC_REG_BPR0_EL1: hv_gic_icc_reg_t = 0xc643;
pub const HV_GIC_ICC_REG_AP0R0_EL1: hv_gic_icc_reg_t = 0xc644;
pub const HV_GIC_ICC_REG_AP1R0_EL1: hv_gic_icc_reg_t = 0xc648;
pub const HV_GIC_ICC_REG_RPR_EL1: hv_gic_icc_reg_t = 0xc65b;
pub const HV_GIC_ICC_REG_BPR1_EL1: hv_gic_icc_reg_t = 0xc663;
pub const HV_GIC_ICC_REG_CTLR_EL1: hv_gic_icc_reg_t = 0xc664;
pub const HV_GIC_ICC_REG_SRE_EL1: hv_gic_icc_reg_t = 0xc665;
pub const HV_GIC_ICC_REG_IGRPEN0_EL1: hv_gic_icc_reg_t = 0xc666;
pub const HV_GIC_ICC_REG_IGRPEN1_EL1: hv_gic_icc_reg_t = 0xc667;
pub const HV_GIC_ICC_REG_SRE_EL2: hv_gic_icc_reg_t = 0xe64d;

/// GICv3 virtualization control (`ICH_*`) system register identifiers (EL2).
pub type hv_gic_ich_reg_t = u16;
pub const HV_GIC_ICH_REG_AP0R0_EL2: hv_gic_ich_reg_t = 0xe640;
pub const HV_GIC_ICH_REG_AP1R0_EL2: hv_gic_ich_reg_t = 0xe648;
pub const HV_GIC_ICH_REG_HCR_EL2: hv_gic_ich_reg_t = 0xe658;
pub const HV_GIC_ICH_REG_VTR_EL2: hv_gic_ich_reg_t = 0xe659;
pub const HV_GIC_ICH_REG_MISR_EL2: hv_gic_ich_reg_t = 0xe65a;
pub const HV_GIC_ICH_REG_EISR_EL2: hv_gic_ich_reg_t = 0xe65b;
pub const HV_GIC_ICH_REG_ELRSR_EL2: hv_gic_ich_reg_t = 0xe65d;
pub const HV_GIC_ICH_REG_VMCR_EL2: hv_gic_ich_reg_t = 0xe65f;
pub const HV_GIC_ICH_REG_LR0_EL2: hv_gic_ich_reg_t = 0xe660;
pub const HV_GIC_ICH_REG_LR1_EL2: hv_gic_ich_reg_t = 0xe661;
pub const HV_GIC_ICH_REG_LR2_EL2: hv_gic_ich_reg_t = 0xe662;
pub const HV_GIC_ICH_REG_LR3_EL2: hv_gic_ich_reg_t = 0xe663;
pub const HV_GIC_ICH_REG_LR4_EL2: hv_gic_ich_reg_t = 0xe664;
pub const HV_GIC_ICH_REG_LR5_EL2: hv_gic_ich_reg_t = 0xe665;
pub const HV_GIC_ICH_REG_LR6_EL2: hv_gic_ich_reg_t = 0xe666;
pub const HV_GIC_ICH_REG_LR7_EL2: hv_gic_ich_reg_t = 0xe667;
pub const HV_GIC_ICH_REG_LR8_EL2: hv_gic_ich_reg_t = 0xe668;
pub const HV_GIC_ICH_REG_LR9_EL2: hv_gic_ich_reg_t = 0xe669;
pub const HV_GIC_ICH_REG_LR10_EL2: hv_gic_ich_reg_t = 0xe66a;
pub const HV_GIC_ICH_REG_LR11_EL2: hv_gic_ich_reg_t = 0xe66b;
pub const HV_GIC_ICH_REG_LR12_EL2: hv_gic_ich_reg_t = 0xe66c;
pub const HV_GIC_ICH_REG_LR13_EL2: hv_gic_ich_reg_t = 0xe66d;
pub const HV_GIC_ICH_REG_LR14_EL2: hv_gic_ich_reg_t = 0xe66e;
pub const HV_GIC_ICH_REG_LR15_EL2: hv_gic_ich_reg_t = 0xe66f;

/// GICv3 virtual CPU interface (`ICV_*`) system register identifiers (EL2).
pub type hv_gic_icv_reg_t = u16;
pub const HV_GIC_ICV_REG_PMR_EL1: hv_gic_icv_reg_t = 0xc230;
pub const HV_GIC_ICV_REG_BPR0_EL1: hv_gic_icv_reg_t = 0xc643;
pub const HV_GIC_ICV_REG_AP0R0_EL1: hv_gic_icv_reg_t = 0xc644;
pub const HV_GIC_ICV_REG_AP1R0_EL1: hv_gic_icv_reg_t = 0xc648;
pub const HV_GIC_ICV_REG_RPR_EL1: hv_gic_icv_reg_t = 0xc65b;
pub const HV_GIC_ICV_REG_BPR1_EL1: hv_gic_icv_reg_t = 0xc663;
pub const HV_GIC_ICV_REG_CTLR_EL1: hv_gic_icv_reg_t = 0xc664;
pub const HV_GIC_ICV_REG_SRE_EL1: hv_gic_icv_reg_t = 0xc665;
pub const HV_GIC_ICV_REG_IGRPEN0_EL1: hv_gic_icv_reg_t = 0xc666;
pub const HV_GIC_ICV_REG_IGRPEN1_EL1: hv_gic_icv_reg_t = 0xc667;

/// GICv3 distributor MSI frame register offsets (`GICv2m` / `GICM`).
pub type hv_gic_msi_reg_t = u16;
pub const HV_GIC_REG_GICM_TYPER: hv_gic_msi_reg_t = 0x0008;
pub const HV_GIC_REG_GICM_SET_SPI_NSR: hv_gic_msi_reg_t = 0x0040;

// ---------------------------------------------------------------------------
// Direct-linked symbols (macOS 11–15.0)
// ---------------------------------------------------------------------------

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
unsafe extern "C" {
    /// Increment the reference count of a Darwin OS object (`libSystem`).
    pub fn os_retain(object: *mut c_void) -> *mut c_void;
    /// Decrement the reference count of a Darwin OS object (`libSystem`).
    pub fn os_release(object: *mut c_void);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[link(name = "Hypervisor", kind = "framework")]
unsafe extern "C" {
    // --- VM management & memory mapping (hv_vm.h, hv_vm_allocate.h, hv_vm_config.h) ---
    pub fn hv_vm_get_max_vcpu_count(max_vcpu_count: *mut u32) -> hv_return_t;
    pub fn hv_vm_create(config: hv_vm_config_t) -> hv_return_t;
    pub fn hv_vm_destroy() -> hv_return_t;
    pub fn hv_vm_map(addr: *mut c_void, ipa: hv_ipa_t, size: usize, flags: hv_memory_flags_t) -> hv_return_t;
    pub fn hv_vm_unmap(ipa: hv_ipa_t, size: usize) -> hv_return_t;
    pub fn hv_vm_protect(ipa: hv_ipa_t, size: usize, flags: hv_memory_flags_t) -> hv_return_t;
    pub fn hv_vm_allocate(uvap: *mut *mut c_void, size: usize, flags: hv_allocate_flags_t) -> hv_return_t;
    pub fn hv_vm_deallocate(uva: *mut c_void, size: usize) -> hv_return_t;

    pub fn hv_vm_config_create() -> hv_vm_config_t;
    pub fn hv_vm_config_get_max_ipa_size(ipa_bit_length: *mut u32) -> hv_return_t;
    pub fn hv_vm_config_get_default_ipa_size(ipa_bit_length: *mut u32) -> hv_return_t;
    pub fn hv_vm_config_get_ipa_size(config: hv_vm_config_t, ipa_bit_length: *mut u32) -> hv_return_t;
    pub fn hv_vm_config_set_ipa_size(config: hv_vm_config_t, ipa_bit_length: u32) -> hv_return_t;
    pub fn hv_vm_config_get_el2_supported(el2_supported: *mut bool) -> hv_return_t;
    pub fn hv_vm_config_get_el2_enabled(config: hv_vm_config_t, el2_enabled: *mut bool) -> hv_return_t;
    pub fn hv_vm_config_set_el2_enabled(config: hv_vm_config_t, el2_enabled: bool) -> hv_return_t;

    // --- vCPU configuration and execution (hv_vcpu_config.h, hv_vcpu.h) ---
    pub fn hv_vcpu_config_create() -> hv_vcpu_config_t;
    pub fn hv_vcpu_config_get_feature_reg(
        config: hv_vcpu_config_t,
        feature_reg: hv_feature_reg_t,
        value: *mut u64,
    ) -> hv_return_t;
    pub fn hv_vcpu_config_get_ccsidr_el1_sys_reg_values(
        config: hv_vcpu_config_t,
        cache_type: hv_cache_type_t,
        values: *mut u64,
    ) -> hv_return_t;

    pub fn hv_vcpu_create(
        vcpu: *mut hv_vcpu_t,
        exit: *mut *mut hv_vcpu_exit_t,
        config: hv_vcpu_config_t,
    ) -> hv_return_t;
    pub fn hv_vcpu_destroy(vcpu: hv_vcpu_t) -> hv_return_t;
    pub fn hv_vcpu_run(vcpu: hv_vcpu_t) -> hv_return_t;
    pub fn hv_vcpus_exit(vcpus: *mut hv_vcpu_t, vcpu_count: u32) -> hv_return_t;
    pub fn hv_vcpu_get_exec_time(vcpu: hv_vcpu_t, time: *mut u64) -> hv_return_t;

    pub fn hv_vcpu_get_reg(vcpu: hv_vcpu_t, reg: hv_reg_t, value: *mut u64) -> hv_return_t;
    pub fn hv_vcpu_set_reg(vcpu: hv_vcpu_t, reg: hv_reg_t, value: u64) -> hv_return_t;
    pub fn hv_vcpu_get_simd_fp_reg(
        vcpu: hv_vcpu_t,
        reg: hv_simd_fp_reg_t,
        value: *mut hv_simd_fp_uchar16_t,
    ) -> hv_return_t;
    // Linked here as a bare symbol and invoked via `hv_vcpu_set_simd_fp_reg` below, because
    // AAPCS64 passes `ext_vector_type(16) uint8_t` by value in `q0` (SIMD register `v0`),
    // whereas stable Rust cannot declare a 128-bit SIMD vector parameter in `extern "C"`.
    #[link_name = "hv_vcpu_set_simd_fp_reg"]
    fn hv_vcpu_set_simd_fp_reg_sym();

    pub fn hv_vcpu_get_sys_reg(vcpu: hv_vcpu_t, reg: hv_sys_reg_t, value: *mut u64) -> hv_return_t;
    pub fn hv_vcpu_set_sys_reg(vcpu: hv_vcpu_t, reg: hv_sys_reg_t, value: u64) -> hv_return_t;

    pub fn hv_vcpu_get_pending_interrupt(
        vcpu: hv_vcpu_t,
        int_type: hv_interrupt_type_t,
        pending: *mut bool,
    ) -> hv_return_t;
    pub fn hv_vcpu_set_pending_interrupt(
        vcpu: hv_vcpu_t,
        int_type: hv_interrupt_type_t,
        pending: bool,
    ) -> hv_return_t;

    pub fn hv_vcpu_get_trap_debug_exceptions(vcpu: hv_vcpu_t, value: *mut bool) -> hv_return_t;
    pub fn hv_vcpu_set_trap_debug_exceptions(vcpu: hv_vcpu_t, value: bool) -> hv_return_t;
    pub fn hv_vcpu_get_trap_debug_reg_accesses(vcpu: hv_vcpu_t, value: *mut bool) -> hv_return_t;
    pub fn hv_vcpu_set_trap_debug_reg_accesses(vcpu: hv_vcpu_t, value: bool) -> hv_return_t;

    pub fn hv_vcpu_get_vtimer_mask(vcpu: hv_vcpu_t, vtimer_is_masked: *mut bool) -> hv_return_t;
    pub fn hv_vcpu_set_vtimer_mask(vcpu: hv_vcpu_t, vtimer_is_masked: bool) -> hv_return_t;
    pub fn hv_vcpu_get_vtimer_offset(vcpu: hv_vcpu_t, vtimer_offset: *mut u64) -> hv_return_t;
    pub fn hv_vcpu_set_vtimer_offset(vcpu: hv_vcpu_t, vtimer_offset: u64) -> hv_return_t;

    // --- In-kernel GICv3 (hv_gic*.h, macOS 15.0+) ---
    pub fn hv_gic_config_create() -> hv_gic_config_t;
    pub fn hv_gic_config_set_distributor_base(
        config: hv_gic_config_t,
        distributor_base_address: hv_ipa_t,
    ) -> hv_return_t;
    pub fn hv_gic_config_set_redistributor_base(
        config: hv_gic_config_t,
        redistributor_base_address: hv_ipa_t,
    ) -> hv_return_t;
    pub fn hv_gic_config_set_msi_region_base(
        config: hv_gic_config_t,
        msi_region_base_address: hv_ipa_t,
    ) -> hv_return_t;
    pub fn hv_gic_config_set_msi_interrupt_range(
        config: hv_gic_config_t,
        msi_intid_base: u32,
        msi_intid_count: u32,
    ) -> hv_return_t;

    pub fn hv_gic_create(gic_config: hv_gic_config_t) -> hv_return_t;
    pub fn hv_gic_reset() -> hv_return_t;
    pub fn hv_gic_set_spi(intid: u32, level: bool) -> hv_return_t;
    pub fn hv_gic_send_msi(address: hv_ipa_t, intid: u32) -> hv_return_t;

    pub fn hv_gic_get_distributor_size(distributor_size: *mut usize) -> hv_return_t;
    pub fn hv_gic_get_distributor_base_alignment(distributor_base_alignment: *mut usize) -> hv_return_t;
    pub fn hv_gic_get_redistributor_region_size(redistributor_region_size: *mut usize) -> hv_return_t;
    pub fn hv_gic_get_redistributor_size(redistributor_size: *mut usize) -> hv_return_t;
    pub fn hv_gic_get_redistributor_base_alignment(redistributor_base_alignment: *mut usize) -> hv_return_t;
    pub fn hv_gic_get_msi_region_size(msi_region_size: *mut usize) -> hv_return_t;
    pub fn hv_gic_get_msi_region_base_alignment(msi_region_base_alignment: *mut usize) -> hv_return_t;
    pub fn hv_gic_get_spi_interrupt_range(spi_intid_base: *mut u32, spi_intid_count: *mut u32)
    -> hv_return_t;
    pub fn hv_gic_get_intid(interrupt: hv_gic_intid_t, intid: *mut u32) -> hv_return_t;
    pub fn hv_gic_get_redistributor_base(
        vcpu: hv_vcpu_t,
        redistributor_base_address: *mut hv_ipa_t,
    ) -> hv_return_t;

    pub fn hv_gic_get_distributor_reg(reg: hv_gic_distributor_reg_t, value: *mut u64) -> hv_return_t;
    pub fn hv_gic_set_distributor_reg(reg: hv_gic_distributor_reg_t, value: u64) -> hv_return_t;
    pub fn hv_gic_get_redistributor_reg(
        vcpu: hv_vcpu_t,
        reg: hv_gic_redistributor_reg_t,
        value: *mut u64,
    ) -> hv_return_t;
    pub fn hv_gic_set_redistributor_reg(
        vcpu: hv_vcpu_t,
        reg: hv_gic_redistributor_reg_t,
        value: u64,
    ) -> hv_return_t;
    pub fn hv_gic_get_icc_reg(vcpu: hv_vcpu_t, reg: hv_gic_icc_reg_t, value: *mut u64) -> hv_return_t;
    pub fn hv_gic_set_icc_reg(vcpu: hv_vcpu_t, reg: hv_gic_icc_reg_t, value: u64) -> hv_return_t;
    pub fn hv_gic_get_ich_reg(vcpu: hv_vcpu_t, reg: hv_gic_ich_reg_t, value: *mut u64) -> hv_return_t;
    pub fn hv_gic_set_ich_reg(vcpu: hv_vcpu_t, reg: hv_gic_ich_reg_t, value: u64) -> hv_return_t;
    pub fn hv_gic_get_icv_reg(vcpu: hv_vcpu_t, reg: hv_gic_icv_reg_t, value: *mut u64) -> hv_return_t;
    pub fn hv_gic_set_icv_reg(vcpu: hv_vcpu_t, reg: hv_gic_icv_reg_t, value: u64) -> hv_return_t;
    pub fn hv_gic_get_msi_reg(reg: hv_gic_msi_reg_t, value: *mut u64) -> hv_return_t;
    pub fn hv_gic_set_msi_reg(reg: hv_gic_msi_reg_t, value: u64) -> hv_return_t;

    pub fn hv_gic_state_create() -> hv_gic_state_t;
    pub fn hv_gic_state_get_size(state: hv_gic_state_t, gic_state_size: *mut usize) -> hv_return_t;
    pub fn hv_gic_state_get_data(state: hv_gic_state_t, gic_state_data: *mut c_void) -> hv_return_t;
    pub fn hv_gic_set_state(gic_state_data: *const c_void, gic_state_size: usize) -> hv_return_t;
}

/// Set a 128-bit ARM64 SIMD&FP register (`Q0`–`Q31`), passing `value` in `q0` per AAPCS64.
///
/// # Safety
/// Must be called on the thread that owns `vcpu`.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub unsafe fn hv_vcpu_set_simd_fp_reg(
    vcpu: hv_vcpu_t,
    reg: hv_simd_fp_reg_t,
    value: hv_simd_fp_uchar16_t,
) -> hv_return_t {
    let raw_ret: u64;
    // SAFETY: AAPCS64 places `vcpu` in x0, `reg` in w1, and the 16-byte `ext_vector_type(16)`
    // `value` in q0, returning `hv_return_t` in w0. `&raw const value` is 16-byte aligned and
    // stays live on the stack across the `ldr q0`. `clobber_abi("C")` preserves caller state.
    unsafe {
        core::arch::asm!(
            "ldr q0, [{val_ptr}]",
            "bl {func}",
            val_ptr = in(reg) (&raw const value),
            func = sym hv_vcpu_set_simd_fp_reg_sym,
            inout("x0") vcpu => raw_ret,
            in("w1") reg,
            clobber_abi("C"),
        );
    }
    raw_ret as hv_return_t
}

// ---------------------------------------------------------------------------
// Runtime weak-linked symbols via dlsym (macOS 26.0 / 27.0)
// ---------------------------------------------------------------------------

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn lookup_symbol(name: &'static CStr) -> *mut c_void {
    // SAFETY: `name` is a static NUL-terminated C string.
    let ptr = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
    if !ptr.is_null() {
        return ptr;
    }

    // Fallback: if a test binary dead-stripped the Hypervisor framework load command because it
    // only queries optional symbols, explicitly open the framework from the dyld shared cache.
    static FW_HANDLE: OnceLock<usize> = OnceLock::new();
    let handle = *FW_HANDLE.get_or_init(|| {
        let path = c"/System/Library/Frameworks/Hypervisor.framework/Hypervisor";
        // SAFETY: `path` is a static NUL-terminated C string.
        unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) as usize }
    }) as *mut c_void;
    if handle.is_null() {
        return core::ptr::null_mut();
    }
    // SAFETY: `handle` is a valid dlopen handle and `name` is NUL-terminated.
    unsafe { libc::dlsym(handle, name.as_ptr()) }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
macro_rules! weak_hv_fn {
    (
        $resolver:ident,
        $sym_name:literal,
        $fn_ty:ty
    ) => {
        fn $resolver() -> Option<$fn_ty> {
            static CELL: OnceLock<Option<$fn_ty>> = OnceLock::new();
            *CELL.get_or_init(|| {
                let ptr = lookup_symbol($sym_name);
                if ptr.is_null() {
                    None
                } else {
                    // SAFETY: `ptr` was resolved from Hypervisor.framework with the exact C ABI
                    // signature audited from the macOS 27.2 SDK headers.
                    Some(unsafe { core::mem::transmute::<*mut c_void, $fn_ty>(ptr) })
                }
            })
        }
    };
}

// macOS 26.0 IPA granule configuration symbols
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
type FnGetDefaultIpaGranule = unsafe extern "C" fn(*mut hv_ipa_granule_t) -> hv_return_t;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
type FnGetIpaGranule = unsafe extern "C" fn(hv_vm_config_t, *mut hv_ipa_granule_t) -> hv_return_t;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
type FnSetIpaGranule = unsafe extern "C" fn(hv_vm_config_t, hv_ipa_granule_t) -> hv_return_t;

// macOS 27.0 vCPU symbols
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
type FnGetWfiTime = unsafe extern "C" fn(hv_vcpu_t, *mut u64) -> hv_return_t;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
type FnInvalidateTlb = unsafe extern "C" fn(hv_vcpu_t, hv_tlbi_op_t, u64) -> hv_return_t;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
type FnGetSerror = unsafe extern "C" fn(hv_vcpu_t, *mut bool) -> hv_return_t;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
type FnSetSerror = unsafe extern "C" fn(hv_vcpu_t, bool) -> hv_return_t;

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
weak_hv_fn!(sym_get_default_ipa_granule, c"hv_vm_config_get_default_ipa_granule", FnGetDefaultIpaGranule);
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
weak_hv_fn!(sym_get_ipa_granule, c"hv_vm_config_get_ipa_granule", FnGetIpaGranule);
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
weak_hv_fn!(sym_set_ipa_granule, c"hv_vm_config_set_ipa_granule", FnSetIpaGranule);
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
weak_hv_fn!(sym_get_wfi_time, c"hv_vcpu_get_wait_for_interrupt_time", FnGetWfiTime);
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
weak_hv_fn!(sym_invalidate_tlb, c"hv_vcpu_invalidate_tlb", FnInvalidateTlb);
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
weak_hv_fn!(sym_get_serror, c"hv_vcpu_get_serror", FnGetSerror);
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
weak_hv_fn!(sym_set_serror, c"hv_vcpu_set_serror", FnSetSerror);

/// Whether all macOS 26.0 IPA granule configuration symbols are present at runtime.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub fn has_ipa_granule_symbols() -> bool {
    sym_get_default_ipa_granule().is_some()
        && sym_get_ipa_granule().is_some()
        && sym_set_ipa_granule().is_some()
}

/// Whether macOS 27.0 `hv_vcpu_get_wait_for_interrupt_time` is present at runtime.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub fn has_wfi_time_symbol() -> bool {
    sym_get_wfi_time().is_some()
}

/// Whether macOS 27.0 `hv_vcpu_invalidate_tlb` is present at runtime.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub fn has_invalidate_tlb_symbol() -> bool {
    sym_invalidate_tlb().is_some()
}

/// Whether macOS 27.0 `hv_vcpu_{get,set}_serror` symbols are present at runtime.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub fn has_serror_symbols() -> bool {
    sym_get_serror().is_some() && sym_set_serror().is_some()
}

/// Weak-linked `hv_vm_config_get_default_ipa_granule` (macOS 26.0+).
///
/// # Safety
/// `granule` must be a valid writable pointer.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub unsafe fn hv_vm_config_get_default_ipa_granule(granule: *mut hv_ipa_granule_t) -> hv_return_t {
    match sym_get_default_ipa_granule() {
        // SAFETY: caller upholds pointer validity.
        Some(f) => unsafe { f(granule) },
        None => HV_UNSUPPORTED,
    }
}

/// Weak-linked `hv_vm_config_get_ipa_granule` (macOS 26.0+).
///
/// # Safety
/// `config` must be a valid `hv_vm_config_t` and `granule` must be writable.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub unsafe fn hv_vm_config_get_ipa_granule(
    config: hv_vm_config_t,
    granule: *mut hv_ipa_granule_t,
) -> hv_return_t {
    match sym_get_ipa_granule() {
        // SAFETY: caller upholds handle and pointer validity.
        Some(f) => unsafe { f(config, granule) },
        None => HV_UNSUPPORTED,
    }
}

/// Weak-linked `hv_vm_config_set_ipa_granule` (macOS 26.0+).
///
/// # Safety
/// `config` must be a valid `hv_vm_config_t`.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub unsafe fn hv_vm_config_set_ipa_granule(config: hv_vm_config_t, granule: hv_ipa_granule_t) -> hv_return_t {
    match sym_set_ipa_granule() {
        // SAFETY: caller upholds handle validity.
        Some(f) => unsafe { f(config, granule) },
        None => HV_UNSUPPORTED,
    }
}

/// Weak-linked `hv_vcpu_get_wait_for_interrupt_time` (macOS 27.0+).
///
/// # Safety
/// Must be called on the thread owning `vcpu`; `time` must be writable.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub unsafe fn hv_vcpu_get_wait_for_interrupt_time(vcpu: hv_vcpu_t, time: *mut u64) -> hv_return_t {
    match sym_get_wfi_time() {
        // SAFETY: caller upholds thread ownership and pointer validity.
        Some(f) => unsafe { f(vcpu, time) },
        None => HV_UNSUPPORTED,
    }
}

/// Weak-linked `hv_vcpu_invalidate_tlb` (macOS 27.0+).
///
/// # Safety
/// Must be called on the thread owning `vcpu`.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub unsafe fn hv_vcpu_invalidate_tlb(vcpu: hv_vcpu_t, op: hv_tlbi_op_t, param: u64) -> hv_return_t {
    match sym_invalidate_tlb() {
        // SAFETY: caller upholds thread ownership.
        Some(f) => unsafe { f(vcpu, op, param) },
        None => HV_UNSUPPORTED,
    }
}

/// Weak-linked `hv_vcpu_get_serror` (macOS 27.0+).
///
/// # Safety
/// Must be called on the thread owning `vcpu`; `pending` must be writable.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub unsafe fn hv_vcpu_get_serror(vcpu: hv_vcpu_t, pending: *mut bool) -> hv_return_t {
    match sym_get_serror() {
        // SAFETY: caller upholds thread ownership and pointer validity.
        Some(f) => unsafe { f(vcpu, pending) },
        None => HV_UNSUPPORTED,
    }
}

/// Weak-linked `hv_vcpu_set_serror` (macOS 27.0+).
///
/// # Safety
/// Must be called on the thread owning `vcpu`.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub unsafe fn hv_vcpu_set_serror(vcpu: hv_vcpu_t, pending: bool) -> hv_return_t {
    match sym_set_serror() {
        // SAFETY: caller upholds thread ownership.
        Some(f) => unsafe { f(vcpu, pending) },
        None => HV_UNSUPPORTED,
    }
}
