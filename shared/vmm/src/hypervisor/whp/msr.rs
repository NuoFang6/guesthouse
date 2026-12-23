// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Model-specific registers that Windows doesn't carry out itself.
//!
//! It answers those with a fault. Some of AMD's are read or written by systems that take them for granted
//! on such a processor, so these are there and do nothing, as on KVM. The fault stays for all others.
//!
//! Windows as a guest reads EX_CFG while it starts the processor on some of them, and stops with a blue
//! screen at a fault there. OpenVMM found that, and has the same list.

use std::collections::BTreeSet;
use std::sync::Mutex;

/// Say which register a guest got a fault for, once for each. It is the first thing to know about a system
/// that doesn't start.
pub(super) fn report_missing(msr: u32) {
    const ENOUGH: usize = 64;
    static SEEN: Mutex<BTreeSet<u32>> = Mutex::new(BTreeSet::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if seen.len() < ENOUGH && seen.insert(msr) {
        eprintln!("guesthouse-vmm: the guest asked for MSR 0x{msr:x}, which it doesn't have");
    }
}

/// What an unchanged register reads as, or `None` where there is no such register.
pub(super) fn read(msr: u32, amd: bool) -> Option<u64> {
    /// The TSC counts at the speed of P-state 0, which it does here.
    const TSC_FREQ_SEL: u64 = 1 << 24;
    match msr {
        _ if !amd => None,
        0xc001_0015 => Some(TSC_FREQ_SEL), // HWCR
        0xc001_0000..=0xc001_0007 // Performance counters, which never count
        | 0xc001_0010 // SYSCFG
        | 0xc001_001f // NB_CFG
        | 0xc001_0055 // Interrupt pending message
        | 0xc001_0058 // PCI configuration space in memory, off
        | 0xc001_0112 | 0xc001_0113 // SMRAM's address and mask, none
        | 0xc001_0115 // IGNNE
        | 0xc001_0140 | 0xc001_0141 // Errata that a system has to work around, none told
        | 0xc001_1020..=0xc001_102c // LS_CFG to EX_CFG, how each part of the processor is set up
        => Some(0),
        _ => None,
    }
}

/// Whether a write to `msr` is taken, and forgotten.
pub(super) fn ignores_write(msr: u32, amd: bool) -> bool {
    read(msr, amd).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amds_registers_are_there_on_amd_only() {
        assert_eq!(read(0xc001_0015, true), Some(1 << 24));
        assert_eq!(read(0xc001_001f, true), Some(0));
        assert!(ignores_write(0xc001_001f, true));
        assert_eq!(read(0xc001_0015, false), None);
        assert_eq!(read(0x1234, true), None);
        assert!(!ignores_write(0x1234, true));
    }
}
