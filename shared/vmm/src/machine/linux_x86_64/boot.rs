// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What an x86_64 vCPU starts from, at power-on and again after every warm reset: CPUID, MSRs,
//! registers and LAPIC.

use std::sync::{Arc, OnceLock};

use kvm_bindings::{KVM_MP_STATE_RUNNABLE, KVM_MP_STATE_UNINITIALIZED, Msrs, kvm_mp_state, kvm_msr_entry};
use kvm_ioctls::VcpuFd;

use crate::arch::x86_64::{
    CpuidEntry, HypervConfig, cpuid_to_kvm, default_boot_msrs, filter_cpuid_entries,
    linux_long_mode_vcpu_state, merge_hyperv_cpuid, ovmf_reset_vcpu_state,
};
use crate::error::VmmError;
use crate::hypervisor::kvm::reset::VcpuBaseline;
use crate::hypervisor::kvm::{KvmHypervCaps, KvmSynicBackend, KvmVcpuInit, KvmVmClock, kvm_err};
use crate::machine::q35::boot::X86Boot;

/// LAPIC LVT0 (`ExtINT`) and LVT1 (`NMI`) register offsets inside `kvm_lapic_state.regs`.
const APIC_LVT0_OFFSET: usize = 0x350;
const APIC_LVT1_OFFSET: usize = 0x360;
const APIC_MODE_EXTINT: u32 = 0x700;
const APIC_MODE_NMI: u32 = 0x400;

pub(super) struct X86KvmVcpuInit {
    base_cpuid: Vec<CpuidEntry>,
    boot: Arc<X86Boot>,
    hyperv_cfg: HypervConfig,
    hv_caps: KvmHypervCaps,
    vm_clock: Arc<KvmVmClock>,
    reset_msrs: Vec<u32>,
    /// One per vCPU, filled in by its own thread.
    baselines: Vec<OnceLock<VcpuBaseline>>,
}

fn configure_vcpu_lapic(vcpu_idx: u32, vcpu: &mut VcpuFd) -> Result<(), VmmError> {
    let mut lapic = vcpu.get_lapic().map_err(kvm_err)?;
    let write_reg = |regs: &mut [i8; 1024], off: usize, val: u32| {
        let bytes = val.to_le_bytes();
        for (i, &b) in bytes.iter().enumerate() {
            regs[off + i] = b as i8;
        }
    };
    let read_reg = |regs: &[i8; 1024], off: usize| -> u32 {
        u32::from_le_bytes([regs[off] as u8, regs[off + 1] as u8, regs[off + 2] as u8, regs[off + 3] as u8])
    };
    // Configure LINT0 = ExtINT (unmasked on BSP) and LINT1 = NMI (matching MADT).
    let lvt0 = (read_reg(&lapic.regs, APIC_LVT0_OFFSET) & !0x700) | APIC_MODE_EXTINT;
    let lvt0 = if vcpu_idx == 0 { lvt0 & !(1 << 16) } else { lvt0 | (1 << 16) };
    write_reg(&mut lapic.regs, APIC_LVT0_OFFSET, lvt0);

    let lvt1 = (read_reg(&lapic.regs, APIC_LVT1_OFFSET) & !0x700) | APIC_MODE_NMI;
    write_reg(&mut lapic.regs, APIC_LVT1_OFFSET, lvt1);

    vcpu.set_lapic(&lapic).map_err(kvm_err)
}

impl X86KvmVcpuInit {
    pub(super) fn new(
        num_vcpus: u32,
        base_cpuid: Vec<CpuidEntry>,
        boot: Arc<X86Boot>,
        hyperv_cfg: HypervConfig,
        hv_caps: KvmHypervCaps,
        reset_msrs: Vec<u32>,
        vm_clock: Arc<KvmVmClock>,
    ) -> Self {
        let baselines = (0..num_vcpus).map(|_| OnceLock::new()).collect();
        Self { base_cpuid, boot, hyperv_cfg, hv_caps, vm_clock, reset_msrs, baselines }
    }

    /// Load boot MSRs, segment and control registers, then general registers. MSRs come before
    /// `set_sregs` so EFER stays intact.
    fn load_boot_registers(&self, vcpu_idx: u32, vcpu: &VcpuFd) -> Result<(), VmmError> {
        let msr_entries: Vec<kvm_msr_entry> = default_boot_msrs(vcpu_idx)
            .iter()
            .map(|&(index, data)| kvm_msr_entry { index, data, ..Default::default() })
            .collect();
        let msrs = Msrs::from_entries(&msr_entries)
            .map_err(|e| VmmError::hypervisor(format!("allocate KVM MSR list: {e}")))?;
        let written = vcpu.set_msrs(&msrs).map_err(kvm_err)?;
        if written != msr_entries.len() {
            return Err(VmmError::hypervisor(format!(
                "vCPU {vcpu_idx} KVM_SET_MSRS wrote {written}/{} entries",
                msr_entries.len()
            )));
        }

        let (regs, sregs) = match (self.boot.as_ref(), vcpu_idx) {
            (X86Boot::Direct { info, .. }, 0) => {
                let boot = *info.lock().unwrap();
                linux_long_mode_vcpu_state(
                    boot.entry_rip,
                    boot.boot_params_gpa,
                    boot.page_table_gpa,
                    boot.gdt_gpa,
                )
            }
            _ => ovmf_reset_vcpu_state(vcpu_idx),
        };
        vcpu.set_sregs(&sregs).map_err(kvm_err)?;
        vcpu.set_regs(&regs).map_err(kvm_err)
    }
}

/// The boot processor runs. The others wait for INIT/SIPI.
fn set_boot_mp_state(vcpu_idx: u32, vcpu: &VcpuFd) -> Result<(), VmmError> {
    let mp_state = if vcpu_idx == 0 { KVM_MP_STATE_RUNNABLE } else { KVM_MP_STATE_UNINITIALIZED };
    vcpu.set_mp_state(kvm_mp_state { mp_state }).map_err(kvm_err)
}

impl KvmVcpuInit for X86KvmVcpuInit {
    fn init_vcpu(&self, vcpu_idx: u32, vcpu: &mut VcpuFd) -> Result<(), VmmError> {
        // CPUID filtering (`KVM_SET_CPUID2`) + optional Hyper-V SynIC & enlightenments. Both are
        // fixed for the life of the vCPU.
        let mut entries = self.base_cpuid.clone();
        let tsc_khz = vcpu.get_tsc_khz().ok();
        filter_cpuid_entries(&mut entries, vcpu_idx, self.baselines.len() as u32, tsc_khz);
        if self.hyperv_cfg.enabled {
            KvmSynicBackend::enable_vcpu_synic(vcpu, vcpu_idx, self.hv_caps)?;
            let hv_supported = KvmSynicBackend::get_supported_hv_cpuid(vcpu)?;
            entries = merge_hyperv_cpuid(&entries, &self.hyperv_cfg, &hv_supported);
        }
        let kvm_cpuid = cpuid_to_kvm(&entries).map_err(VmmError::hypervisor)?;
        vcpu.set_cpuid2(&kvm_cpuid).map_err(kvm_err)?;

        self.load_boot_registers(vcpu_idx, vcpu)?;
        configure_vcpu_lapic(vcpu_idx, vcpu)?;
        set_boot_mp_state(vcpu_idx, vcpu)?;
        let _ = self.baselines[vcpu_idx as usize].set(VcpuBaseline::capture(vcpu, &self.reset_msrs)?);
        // Let `stop`/`cont` freeze this vCPU's TSC together with kvmclock. A reset leaves the TSC
        // and this registration alone, also between `stop` and `cont`.
        self.vm_clock.register_vcpu(vcpu)
    }

    fn reset_vcpu(&self, vcpu_idx: u32, vcpu: &mut VcpuFd) -> Result<(), VmmError> {
        let baseline = self.baselines[vcpu_idx as usize]
            .get()
            .ok_or_else(|| VmmError::hypervisor(format!("vCPU {vcpu_idx} was never initialized")))?;
        baseline.restore_before_regs(vcpu_idx, vcpu)?;
        self.load_boot_registers(vcpu_idx, vcpu)?;
        baseline.restore_lapic(vcpu)?;
        set_boot_mp_state(vcpu_idx, vcpu)
    }
}
