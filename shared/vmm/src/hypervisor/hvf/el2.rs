// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Apple Silicon Hypervisor.framework EL2 (nested virtualization) vCPU register reset,
//! Stage-1 EL2 MMU translation state, and EL2 synchronous DataAbort injection.

use guesthouse_hvf_sys::{HvError, Vcpu, sys};

use crate::isv0::Stage1MmuState;
use crate::vcpu::{RESET_CPSR_EL2H, RESET_SCTLR_EL2};

/// `HCR_EL2.EA` (bit 4): Route External Aborts and SError Interrupts to EL2.
const HCR_EL2_EA: u64 = 1u64 << 4;
/// `HCR_EL2.TGE` (bit 27): Trap General Exceptions from EL0 to EL2.
const HCR_EL2_TGE: u64 = 1u64 << 27;
/// `HCR_EL2.RW` (bit 31): Execution state for EL1 is AArch64.
const HCR_EL2_RW: u64 = 1u64 << 31;
/// `HCR_EL2.E2H` (bit 34): Virtualization Host Extensions (VHE) enabled.
const HCR_EL2_E2H: u64 = 1u64 << 34;
/// `CNTHCTL_EL2.EL1PCTEN | EL1PCEN` (bits [1:0]): allow EL1 physical counter/timer access.
const CNTHCTL_EL2_EL1_ACCESS: u64 = 0x3;
/// Architectural non-VHE `CPTR_EL2` reset value (RES1 bits `[13:12, 9:0]`, FP/SIMD untrapped).
const RESET_CPTR_EL2: u64 = 0x33ff;
/// `ID_AA64PFR1_EL1.SME` (bits `[27:24]`).
const ID_AA64PFR1_SME_MASK: u64 = 0xfu64 << 24;

/// Clear `ID_AA64PFR1_EL1.SME` (bits `[27:24]`): Apple HVF nested EL2 does not virtualize
/// `SMCR_EL2`/`SMPRIMAP_EL2`, so advertising SME at EL2 causes an `EC=0x00` Undefined trap loop.
pub(super) const fn mask_el2_unsupported_pfr1(pfr1: u64) -> u64 {
    pfr1 & !ID_AA64PFR1_SME_MASK
}

/// Mask CPU feature bits that Apple HVF does not virtualize when EL2 is enabled.
pub(super) fn sanitize_el2_feature_regs(vcpu: &mut Vcpu) {
    if let Ok(pfr1) = vcpu.sys_reg(sys::HV_SYS_REG_ID_AA64PFR1_EL1) {
        let masked = mask_el2_unsupported_pfr1(pfr1);
        if masked != pfr1 {
            let _ = vcpu.set_sys_reg(sys::HV_SYS_REG_ID_AA64PFR1_EL1, masked);
        }
    }
    let _ = vcpu.set_sys_reg(sys::HV_SYS_REG_ID_AA64SMFR0_EL1, 0);
}

/// Initialize architectural EL2 system registers for clean EL2h entry on boot or `PSCI CPU_ON`.
pub(super) fn reset_el2_sys_regs(vcpu: &mut Vcpu, target_mpidr: u64) -> Result<(), String> {
    let required: [(sys::hv_sys_reg_t, u64); 16] = [
        (sys::HV_SYS_REG_SCTLR_EL2, RESET_SCTLR_EL2),
        (sys::HV_SYS_REG_HCR_EL2, HCR_EL2_RW),
        (sys::HV_SYS_REG_CNTHCTL_EL2, CNTHCTL_EL2_EL1_ACCESS),
        (sys::HV_SYS_REG_VMPIDR_EL2, target_mpidr),
        (sys::HV_SYS_REG_VBAR_EL2, 0),
        (sys::HV_SYS_REG_TTBR0_EL2, 0),
        (sys::HV_SYS_REG_TCR_EL2, 0),
        (sys::HV_SYS_REG_MAIR_EL2, 0),
        (sys::HV_SYS_REG_SP_EL2, 0),
        (sys::HV_SYS_REG_ELR_EL2, 0),
        (sys::HV_SYS_REG_SPSR_EL2, 0),
        (sys::HV_SYS_REG_ESR_EL2, 0),
        (sys::HV_SYS_REG_FAR_EL2, 0),
        (sys::HV_SYS_REG_TPIDR_EL2, 0),
        (sys::HV_SYS_REG_VTCR_EL2, 0),
        (sys::HV_SYS_REG_VTTBR_EL2, 0),
    ];
    for (reg, val) in required {
        vcpu.set_sys_reg(reg, val).map_err(|e| format!("set EL2 sysreg 0x{reg:x}: {e}"))?;
    }

    if let Ok(midr) = vcpu.sys_reg(sys::HV_SYS_REG_MIDR_EL1) {
        let _ = vcpu.set_sys_reg(sys::HV_SYS_REG_VPIDR_EL2, midr);
    }
    if vcpu.set_sys_reg(sys::HV_SYS_REG_CPTR_EL2, RESET_CPTR_EL2).is_err() {
        let _ = vcpu.set_sys_reg(sys::HV_SYS_REG_CPTR_EL2, 0);
    }

    // Best-effort zeroing of optional/VHE/timer EL2 registers so macOS HVF does not fail spuriously.
    for reg in [
        sys::HV_SYS_REG_CNTVOFF_EL2,
        sys::HV_SYS_REG_MDCR_EL2,
        sys::HV_SYS_REG_TTBR1_EL2,
        sys::HV_SYS_REG_HPFAR_EL2,
        sys::HV_SYS_REG_CNTHP_CTL_EL2,
        sys::HV_SYS_REG_CNTHP_CVAL_EL2,
    ] {
        let _ = vcpu.set_sys_reg(reg, 0);
    }
    Ok(())
}

/// Convert EL2 Stage-1 translation registers into a [`Stage1MmuState`] compatible with the shared
/// ARMv8 page-table walker.
///
/// When `HCR_EL2.E2H == 1` (VHE), `TCR_EL2` shares the EL1 dual-TTBR layout (`TTBR0_EL2` +
/// `TTBR1_EL2`). When `E2H == 0` (non-VHE), only `TTBR0_EL2` is active: clear bit 7 (not `EPD0`
/// in non-VHE `TCR_EL2`) and set `EPD1 = 1` (bit 23) so upper-half VAs cleanly fail translation.
pub(super) fn mmu_state_from_el2_regs(
    sctlr_el2: u64,
    tcr_el2: u64,
    ttbr0_el2: u64,
    ttbr1_el2: u64,
    hcr_el2: u64,
) -> Stage1MmuState {
    if (hcr_el2 & HCR_EL2_E2H) != 0 {
        Stage1MmuState { sctlr_el1: sctlr_el2, tcr_el1: tcr_el2, ttbr0_el1: ttbr0_el2, ttbr1_el1: ttbr1_el2 }
    } else {
        Stage1MmuState {
            sctlr_el1: sctlr_el2,
            tcr_el1: (tcr_el2 & !(1u64 << 7)) | (1u64 << 23),
            ttbr0_el1: ttbr0_el2,
            ttbr1_el1: 0,
        }
    }
}

/// Snapshot the live EL2 Stage-1 MMU state of `vcpu` for `ISV=0` instruction fetch translation.
pub(super) fn stage1_mmu_for_el2(vcpu: &Vcpu) -> Result<Stage1MmuState, HvError> {
    let sctlr_el2 = vcpu.sys_reg(sys::HV_SYS_REG_SCTLR_EL2)?;
    let tcr_el2 = vcpu.sys_reg(sys::HV_SYS_REG_TCR_EL2)?;
    let ttbr0_el2 = vcpu.sys_reg(sys::HV_SYS_REG_TTBR0_EL2)?;
    let hcr_el2 = vcpu.sys_reg(sys::HV_SYS_REG_HCR_EL2)?;
    let ttbr1_el2 = if (hcr_el2 & HCR_EL2_E2H) != 0 {
        vcpu.sys_reg(sys::HV_SYS_REG_TTBR1_EL2)?
    } else {
        vcpu.sys_reg(sys::HV_SYS_REG_TTBR1_EL2).unwrap_or(0)
    };
    Ok(mmu_state_from_el2_regs(sctlr_el2, tcr_el2, ttbr0_el2, ttbr1_el2, hcr_el2))
}

/// Returns whether Stage-1 translation for a fault at `current_el` uses the EL2 / EL2&0 regime.
///
/// On VHE hosts (ARMv8.1+, e.g. Linux kernel at EL2 with userspace at EL0), `HCR_EL2.{E2H,TGE}`
/// are both set when running host EL0, so EL0 translates through `*_EL2` rather than `*_EL1`.
pub(super) const fn uses_el2_mmu(el2: bool, current_el: u64, hcr_el2: u64) -> bool {
    el2 && (current_el == 2
        || (current_el == 0 && (hcr_el2 & (HCR_EL2_E2H | HCR_EL2_TGE)) == (HCR_EL2_E2H | HCR_EL2_TGE)))
}

/// Returns whether a Synchronous External Data Abort at `current_el` should be injected into EL2.
pub(super) const fn routes_abort_to_el2(el2: bool, current_el: u64, hcr_el2: u64) -> bool {
    el2 && (current_el == 2
        || (current_el == 0 && (hcr_el2 & HCR_EL2_TGE) != 0)
        || (hcr_el2 & HCR_EL2_EA) != 0)
}

/// Inject a Synchronous External Data Abort (`DFSC = 0x10`, `FnV = 1`) into guest EL2.
pub(super) fn inject_data_abort_el2(vcpu: &mut Vcpu, fault_va: u64, is_write: bool) -> Result<(), HvError> {
    let pc = vcpu.reg(sys::HV_REG_PC)?;
    let cpsr = vcpu.reg(sys::HV_REG_CPSR)?;
    let vbar = vcpu.sys_reg(sys::HV_SYS_REG_VBAR_EL2)?;

    let current_el = (cpsr >> 2) & 0x3;
    let same_el = current_el == 2;
    let sp_sel = (cpsr & 1) != 0;
    let vec_offset = if !same_el {
        0x400u64
    } else if sp_sel {
        0x200u64
    } else {
        0x000u64
    };

    let ec = if same_el { 0x25u64 } else { 0x24u64 };
    let esr = (ec << 26) | (1u64 << 25) | (1u64 << 10) | (u64::from(is_write) << 6) | 0x10;

    vcpu.set_sys_reg(sys::HV_SYS_REG_ELR_EL2, pc)?;
    vcpu.set_sys_reg(sys::HV_SYS_REG_SPSR_EL2, cpsr)?;
    vcpu.set_sys_reg(sys::HV_SYS_REG_ESR_EL2, esr)?;
    vcpu.set_sys_reg(sys::HV_SYS_REG_FAR_EL2, fault_va)?;
    vcpu.set_reg(sys::HV_REG_CPSR, RESET_CPSR_EL2H)?;
    vcpu.set_reg(sys::HV_REG_PC, vbar.wrapping_add(vec_offset))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::isv0::translate_va_to_ipa;
    use crate::mem::GuestPhysReader;

    struct SparsePhys {
        qwords: BTreeMap<u64, u64>,
    }

    impl SparsePhys {
        fn new() -> Self {
            Self { qwords: BTreeMap::new() }
        }

        fn write_u64(&mut self, ipa: u64, val: u64) {
            self.qwords.insert(ipa, val);
        }
    }

    impl GuestPhysReader for SparsePhys {
        fn read_phys(&self, ipa: u64, buf: &mut [u8]) -> bool {
            if buf.len() != 8 {
                return false;
            }
            let Some(&val) = self.qwords.get(&ipa) else {
                return false;
            };
            buf.copy_from_slice(&val.to_le_bytes());
            true
        }
    }

    fn build_test_page_tables() -> SparsePhys {
        let mut phys = SparsePhys::new();
        // Lower-half (TTBR0_EL2 = 0x4000_1000), 4 KiB granule, 39-bit VA (3 levels: L1 -> L2 -> L3).
        phys.write_u64(0x4000_1000, 0x4000_2000 | 0b11);
        phys.write_u64(0x4000_2000, 0x4000_3000 | 0b11);
        phys.write_u64(0x4000_3000 + 8, 0x4001_0000 | 0b11); // L3[1] -> 0x4001_0000

        // Upper-half (TTBR1_EL2 = 0x4000_4000), 4 KiB granule, 39-bit VA (3 levels: L1 -> L2 -> L3).
        phys.write_u64(0x4000_4000, 0x4000_5000 | 0b11);
        phys.write_u64(0x4000_5000, 0x4000_6000 | 0b11);
        phys.write_u64(0x4000_6000 + 16, 0x4002_0000 | 0b11); // L3[2] -> 0x4002_0000
        phys
    }

    #[test]
    fn non_vhe_el2_mmu_translates_ttbr0_and_rejects_upper_half() {
        let phys = build_test_page_tables();
        // Non-VHE TCR_EL2: T0SZ=25 (39-bit), TG0=4 KiB, bit 7 set (not EPD0 in non-VHE), bit 23 clear.
        let tcr_el2 = 25u64 | (1u64 << 7) | (25u64 << 16) | (0b10u64 << 30);
        let mmu = mmu_state_from_el2_regs(RESET_SCTLR_EL2 | 1, tcr_el2, 0x4000_1000, 0x4000_4000, HCR_EL2_RW);

        assert_eq!(mmu.tcr_el1 & (1u64 << 7), 0, "bit 7 must be cleared so TTBR0 stays active");
        assert_ne!(mmu.tcr_el1 & (1u64 << 23), 0, "EPD1 must be set in non-VHE mode");
        assert_eq!(mmu.ttbr1_el1, 0);

        let va_lo = 0x0000_0000_0000_1234;
        let va_hi = 0xFFFF_FF80_0000_2568;
        assert_eq!(translate_va_to_ipa(&mmu, va_lo, &phys), Some(0x4001_0234));
        assert_eq!(translate_va_to_ipa(&mmu, va_hi, &phys), None);
    }

    #[test]
    fn vhe_el2_mmu_translates_both_ttbr0_and_ttbr1() {
        let phys = build_test_page_tables();
        // VHE TCR_EL2: T0SZ=25, TG0=4 KiB (0b00), T1SZ=25, TG1=4 KiB (0b10), EPD0=0, EPD1=0.
        let tcr_el2 = 25u64 | (25u64 << 16) | (0b10u64 << 30);
        let mmu = mmu_state_from_el2_regs(
            RESET_SCTLR_EL2 | 1,
            tcr_el2,
            0x4000_1000,
            0x4000_4000,
            HCR_EL2_RW | HCR_EL2_E2H,
        );

        assert_eq!(mmu.tcr_el1, tcr_el2);
        assert_eq!(mmu.ttbr0_el1, 0x4000_1000);
        assert_eq!(mmu.ttbr1_el1, 0x4000_4000);

        let va_lo = 0x0000_0000_0000_1234;
        let va_hi = 0xFFFF_FF80_0000_2568;
        assert_eq!(translate_va_to_ipa(&mmu, va_lo, &phys), Some(0x4001_0234));
        assert_eq!(translate_va_to_ipa(&mmu, va_hi, &phys), Some(0x4002_0568));
    }

    #[test]
    fn el2_mmu_disabled_returns_flat_address() {
        let phys = SparsePhys::new();
        let mmu = mmu_state_from_el2_regs(RESET_SCTLR_EL2, 0, 0, 0, HCR_EL2_RW);
        assert_eq!(translate_va_to_ipa(&mmu, 0x0000_1234, &phys), Some(0x0000_1234));
    }

    #[test]
    fn vhe_el0_regime_and_abort_routing_follow_hcr_el2() {
        let vhe_host = HCR_EL2_RW | HCR_EL2_E2H | HCR_EL2_TGE;
        let vhe_guest = HCR_EL2_RW | HCR_EL2_E2H;

        assert!(!uses_el2_mmu(false, 2, vhe_host));
        assert!(uses_el2_mmu(true, 2, HCR_EL2_RW));
        assert!(uses_el2_mmu(true, 0, vhe_host));
        assert!(!uses_el2_mmu(true, 0, vhe_guest));
        assert!(!uses_el2_mmu(true, 1, vhe_guest));

        assert!(!routes_abort_to_el2(false, 2, vhe_host));
        assert!(routes_abort_to_el2(true, 2, HCR_EL2_RW));
        assert!(routes_abort_to_el2(true, 0, HCR_EL2_RW | HCR_EL2_TGE));
        assert!(!routes_abort_to_el2(true, 0, vhe_guest));
        assert!(!routes_abort_to_el2(true, 1, vhe_guest));
        assert!(routes_abort_to_el2(true, 1, vhe_guest | HCR_EL2_EA));
    }

    #[test]
    fn el2_masks_sme_from_id_aa64pfr1() {
        assert_eq!(mask_el2_unsupported_pfr1(0x2_0200_0001), 0x2_0000_0001);
        assert_eq!(mask_el2_unsupported_pfr1(0x1), 0x1);
    }
}
