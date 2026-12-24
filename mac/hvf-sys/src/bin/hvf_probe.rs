// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Live diagnostic probe for Apple's ARM64 `Hypervisor.framework` (macOS 15–27).
//!
//! Usage:
//!   hvf-probe [--json] [--sandbox-probe]

use std::process::ExitCode;

#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
fn main() -> ExitCode {
    eprintln!("hvf-probe: requires macOS on Apple Silicon (arm64)");
    ExitCode::FAILURE
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn main() -> ExitCode {
    darwin_main::run()
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod darwin_main {
    use std::fmt::Write as _;
    use std::fs::File;
    use std::io::ErrorKind;
    use std::net::{TcpListener, TcpStream};
    use std::process::{Command, ExitCode};

    use guesthouse_hvf_sys::{
        Capabilities, GicConfig, GicParams, HvError, IpaGranule, MemoryFlags, VcpuConfig, VcpuExit, Vm,
        VmAllocation, VmConfig, sys,
    };
    use guesthouse_jail::macos as jail_macos;

    unsafe extern "C" {
        fn sys_icache_invalidate(start: *mut libc::c_void, len: usize);
    }

    const GICD_BASE: u64 = 0x0800_0000;
    const GICM_BASE: u64 = 0x0802_0000;
    const GICR_BASE: u64 = 0x080A_0000;
    const MSI_INTID_BASE: u32 = 256;
    const MSI_INTID_COUNT: u32 = 256; // SPIs 256..=511
    const MSI_DOORBELL_IPA: u64 = GICM_BASE + sys::HV_GIC_REG_GICM_SET_SPI_NSR as u64;
    const RAM_IPA: u64 = 0x4000_0000;
    const RAM2_IPA: u64 = 0x4001_0000;
    const RAM_SIZE: usize = 16 * 1024;
    /// ARM64 `hvc #0` encoding (`0xd400_0002`).
    const INSN_HVC_0: u32 = 0xd400_0002;
    /// ARM64 EL1h with DAIF masked.
    const CPSR_EL1H_DAIF: u64 = 0x3c5;
    /// `ESR_EL2.EC` for HVC instruction execution in AArch64 state.
    const EC_HVC64: u8 = 0x16;

    const FEATURE_REGS: [(&str, sys::hv_feature_reg_t); 18] = [
        ("ID_AA64DFR0_EL1", sys::HV_FEATURE_REG_ID_AA64DFR0_EL1),
        ("ID_AA64DFR1_EL1", sys::HV_FEATURE_REG_ID_AA64DFR1_EL1),
        ("ID_AA64ISAR0_EL1", sys::HV_FEATURE_REG_ID_AA64ISAR0_EL1),
        ("ID_AA64ISAR1_EL1", sys::HV_FEATURE_REG_ID_AA64ISAR1_EL1),
        ("ID_AA64MMFR0_EL1", sys::HV_FEATURE_REG_ID_AA64MMFR0_EL1),
        ("ID_AA64MMFR1_EL1", sys::HV_FEATURE_REG_ID_AA64MMFR1_EL1),
        ("ID_AA64MMFR2_EL1", sys::HV_FEATURE_REG_ID_AA64MMFR2_EL1),
        ("ID_AA64PFR0_EL1", sys::HV_FEATURE_REG_ID_AA64PFR0_EL1),
        ("ID_AA64PFR1_EL1", sys::HV_FEATURE_REG_ID_AA64PFR1_EL1),
        ("CTR_EL0", sys::HV_FEATURE_REG_CTR_EL0),
        ("CLIDR_EL1", sys::HV_FEATURE_REG_CLIDR_EL1),
        ("DCZID_EL0", sys::HV_FEATURE_REG_DCZID_EL0),
        ("ID_AA64SMFR0_EL1", sys::HV_FEATURE_REG_ID_AA64SMFR0_EL1),
        ("ID_AA64ZFR0_EL1", sys::HV_FEATURE_REG_ID_AA64ZFR0_EL1),
        ("ID_AA64ISAR2_EL1", sys::HV_FEATURE_REG_ID_AA64ISAR2_EL1),
        ("ID_AA64PFR2_EL1", sys::HV_FEATURE_REG_ID_AA64PFR2_EL1),
        ("ID_AA64MMFR3_EL1", sys::HV_FEATURE_REG_ID_AA64MMFR3_EL1),
        ("ID_AA64MMFR4_EL1", sys::HV_FEATURE_REG_ID_AA64MMFR4_EL1),
    ];

    #[derive(Default)]
    struct ProbeReport {
        ok: bool,
        error: Option<String>,
        capabilities: Option<Capabilities>,
        has_sme_api: bool,
        sme_max_svl_bytes: Option<usize>,
        feature_regs: Vec<(&'static str, Option<u64>)>,
        configured_ipa_size: Option<u32>,
        configured_ipa_granule: Option<IpaGranule>,
        gic_params: Option<GicParams>,
        gic_created: bool,
        ram_mapped: bool,
        vcpu_id: Option<u64>,
        redistributor_base: Option<u64>,
        tso_enabled: Option<bool>,
        simd_q0_roundtrip: Option<bool>,
        msi_sent: bool,
        wfi_time_ticks: Option<u64>,
        gic_state_size: Option<usize>,
        ram_unmapped: bool,
        vcpu_destroyed: bool,
        vm_destroyed: bool,
    }

    pub fn run() -> ExitCode {
        let mut json_mode = false;
        let mut sandbox_probe = false;
        for arg in std::env::args().skip(1) {
            match arg.as_str() {
                "--json" => json_mode = true,
                "--sandbox-probe" => sandbox_probe = true,
                "-h" | "--help" => {
                    println!("Usage: hvf-probe [--json] [--sandbox-probe]");
                    return ExitCode::SUCCESS;
                }
                other => {
                    eprintln!("hvf-probe: unknown option: {other}");
                    eprintln!("Usage: hvf-probe [--json] [--sandbox-probe]");
                    return ExitCode::from(2);
                }
            }
        }

        if sandbox_probe {
            return run_sandbox_probe(json_mode);
        }

        let mut report = ProbeReport::default();
        match execute_probe(&mut report) {
            Ok(()) => {
                report.ok = report.gic_created
                    && report.ram_mapped
                    && report.tso_enabled == Some(true)
                    && report.simd_q0_roundtrip == Some(true)
                    && report.msi_sent
                    && report.gic_state_size.is_some_and(|n| n > 0)
                    && report.ram_unmapped
                    && report.vcpu_destroyed
                    && report.vm_destroyed;
                if !report.ok && report.error.is_none() {
                    report.error = Some("one or more diagnostic assertions failed".to_string());
                }
            }
            Err(msg) => {
                report.ok = false;
                report.error = Some(msg);
            }
        }

        if json_mode {
            println!("{}", format_json(&report));
        } else {
            print_human(&report);
        }

        if report.ok { ExitCode::SUCCESS } else { ExitCode::FAILURE }
    }

    fn execute_probe(report: &mut ProbeReport) -> Result<(), String> {
        let caps = Capabilities::query().map_err(|e| format!("Capabilities::query: {e}"))?;
        report.capabilities = Some(caps);
        report.has_sme_api = sys::has_sme_symbols();
        report.sme_max_svl_bytes = match VmConfig::sme_max_svl_bytes() {
            Ok(bytes) => Some(bytes),
            Err(HvError::Unsupported) => None,
            Err(e) => return Err(format!("hv_sme_config_get_max_svl_bytes: {e}")),
        };

        let vcpu_cfg = VcpuConfig::new().map_err(|e| format!("VcpuConfig::new: {e}"))?;
        report.feature_regs = FEATURE_REGS
            .iter()
            .map(|&(name, reg)| {
                let val = match vcpu_cfg.feature_reg(reg) {
                    Ok(v) => Some(v),
                    Err(HvError::Unsupported | HvError::BadArgument) => None,
                    Err(_) => None,
                };
                (name, val)
            })
            .collect();

        let mut vm_cfg = VmConfig::new().map_err(|e| format!("VmConfig::new: {e}"))?;
        vm_cfg
            .set_ipa_size(caps.max_ipa_size)
            .map_err(|e| format!("set_ipa_size({}): {e}", caps.max_ipa_size))?;
        report.configured_ipa_size = Some(vm_cfg.ipa_size().map_err(|e| format!("ipa_size readback: {e}"))?);

        if caps.has_ipa_granule_api {
            match vm_cfg.set_ipa_granule(IpaGranule::Kb16) {
                Ok(()) => {
                    let granule = vm_cfg.ipa_granule().map_err(|e| format!("ipa_granule readback: {e}"))?;
                    report.configured_ipa_granule = Some(granule);
                }
                Err(HvError::Unsupported) => {
                    report.configured_ipa_granule = None;
                }
                Err(e) => return Err(format!("set_ipa_granule(16KB): {e}")),
            }
        }

        // Declare host RAM backing before `vm` so Drop always tears down `vm` before `ram`.
        let ram = VmAllocation::new(RAM_SIZE).map_err(|e| format!("hv_vm_allocate: {e}"))?;
        let vm = Vm::create(Some(&vm_cfg)).map_err(|e| format!("hv_vm_create: {e}"))?;

        let gic_params = GicParams::query().map_err(|e| format!("GicParams::query: {e}"))?;
        report.gic_params = Some(gic_params);

        let mut gic_cfg = GicConfig::new().map_err(|e| format!("hv_gic_config_create: {e}"))?;
        gic_cfg.set_distributor_base(GICD_BASE).map_err(|e| format!("set_distributor_base: {e}"))?;
        gic_cfg.set_msi_region_base(GICM_BASE).map_err(|e| format!("set_msi_region_base: {e}"))?;
        gic_cfg
            .set_msi_interrupt_range(MSI_INTID_BASE, MSI_INTID_COUNT)
            .map_err(|e| format!("set_msi_interrupt_range: {e}"))?;
        gic_cfg.set_redistributor_base(GICR_BASE).map_err(|e| format!("set_redistributor_base: {e}"))?;

        let gic = vm.create_gic(&gic_cfg).map_err(|e| format!("hv_gic_create: {e}"))?;
        report.gic_created = true;

        // SAFETY: `ram` stays allocated until after `vm.unmap` (and after `vm` drops on error).
        unsafe { vm.map(ram.as_ptr().cast(), RAM_IPA, RAM_SIZE, MemoryFlags::READ_WRITE_EXEC) }
            .map_err(|e| format!("hv_vm_map: {e}"))?;
        report.ram_mapped = true;

        let mut vcpu = vm.create_vcpu(None).map_err(|e| format!("hv_vcpu_create: {e}"))?;
        report.vcpu_id = Some(vcpu.id());

        vcpu.set_sys_reg(sys::HV_SYS_REG_MPIDR_EL1, 0).map_err(|e| format!("set MPIDR_EL1=0: {e}"))?;

        let gicr_base =
            gic.redistributor_base(&vcpu).map_err(|e| format!("hv_gic_get_redistributor_base: {e}"))?;
        report.redistributor_base = Some(gicr_base);

        let tso = vcpu.enable_tso().map_err(|e| format!("ACTLR_EL1.EnTSO: {e}"))?;
        report.tso_enabled = Some(tso);

        let pattern =
            [0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0xfe, 0xdc, 0xba, 0x98, 0x76, 0x54, 0x32, 0x10];
        vcpu.set_simd_fp_reg(sys::HV_SIMD_FP_REG_Q0, pattern)
            .map_err(|e| format!("hv_vcpu_set_simd_fp_reg(Q0): {e}"))?;
        let readback = vcpu
            .simd_fp_reg(sys::HV_SIMD_FP_REG_Q0)
            .map_err(|e| format!("hv_vcpu_get_simd_fp_reg(Q0): {e}"))?;
        report.simd_q0_roundtrip = Some(readback == pattern);

        gic.send_msi(MSI_DOORBELL_IPA, MSI_INTID_BASE)
            .map_err(|e| format!("hv_gic_send_msi(0x{MSI_DOORBELL_IPA:08x}, {MSI_INTID_BASE}): {e}"))?;
        report.msi_sent = true;

        if caps.has_wfi_time_api {
            let wfi_ticks = vcpu
                .wait_for_interrupt_time()
                .map_err(|e| format!("hv_vcpu_get_wait_for_interrupt_time: {e}"))?;
            report.wfi_time_ticks = Some(wfi_ticks);
        }

        let gic_state = gic.save_state().map_err(|e| format!("hv_gic_state_create: {e}"))?;
        let gic_state_size = gic_state.size().map_err(|e| format!("hv_gic_state_get_size: {e}"))?;
        report.gic_state_size = Some(gic_state_size);
        drop(gic_state);

        vm.unmap(RAM_IPA, RAM_SIZE).map_err(|e| format!("hv_vm_unmap: {e}"))?;
        report.ram_unmapped = true;

        vcpu.destroy().map_err(|e| format!("hv_vcpu_destroy: {e}"))?;
        report.vcpu_destroyed = true;

        vm.destroy().map_err(|e| format!("hv_vm_destroy: {e}"))?;
        report.vm_destroyed = true;
        drop(ram);

        Ok(())
    }

    fn granule_name(g: Option<IpaGranule>) -> &'static str {
        match g {
            Some(IpaGranule::Kb4) => "4KB",
            Some(IpaGranule::Kb16) => "16KB",
            None => "unavailable",
        }
    }

    fn print_human(r: &ProbeReport) {
        println!("hvf-probe: {}", if r.ok { "PASS" } else { "FAIL" });
        if let Some(err) = &r.error {
            println!("  error: {err}");
        }
        if let Some(c) = r.capabilities {
            let sme_svl = r.sme_max_svl_bytes.map_or_else(|| "unsupported".to_string(), |n| format!("{n}B"));
            println!(
                "  caps: max_vcpus={} ipa={}/{}b el2_supported={} sme_max_svl_bytes={} default_granule={}",
                c.max_vcpu_count,
                c.default_ipa_size,
                c.max_ipa_size,
                c.el2_supported,
                sme_svl,
                granule_name(c.default_ipa_granule),
            );
            println!(
                "  symbols: sme(15.2)={} ipa_granule(26)={} wfi_time(27)={} tlbi(27)={} serror(27)={}",
                r.has_sme_api,
                c.has_ipa_granule_api,
                c.has_wfi_time_api,
                c.has_invalidate_tlb_api,
                c.has_serror_api,
            );
        }
        if !r.feature_regs.is_empty() {
            println!("  feature_regs:");
            for &(name, val) in &r.feature_regs {
                match val {
                    Some(v) => println!("    {name}=0x{v:016x}"),
                    None => println!("    {name}=unsupported"),
                }
            }
        }
        if let Some(bits) = r.configured_ipa_size {
            println!("  vm: ipa={}b granule={}", bits, granule_name(r.configured_ipa_granule),);
        }
        if let Some(g) = r.gic_params {
            println!(
                "  gic_params: dist=0x{:x}(align 0x{:x}) redist=0x{:x}/0x{:x}(align 0x{:x}) msi=0x{:x}(align 0x{:x})",
                g.distributor_size,
                g.distributor_base_alignment,
                g.redistributor_size,
                g.redistributor_region_size,
                g.redistributor_base_alignment,
                g.msi_region_size,
                g.msi_region_base_alignment,
            );
            println!(
                "  gic_intids: spi={}..{} pmu={} vtimer={} ptimer={} maint={:?} el2_ptimer={:?}",
                g.spi_intid_base,
                g.spi_intid_base + g.spi_intid_count.saturating_sub(1),
                g.intid_pmu,
                g.intid_el1_virtual_timer,
                g.intid_el1_physical_timer,
                g.intid_maintenance,
                g.intid_el2_physical_timer,
            );
        }
        if r.gic_created {
            println!(
                "  gic_layout: gicd=0x{GICD_BASE:08x} gicm=0x{GICM_BASE:08x} (msi {MSI_INTID_BASE}..={}) gicr=0x{GICR_BASE:08x}",
                MSI_INTID_BASE + MSI_INTID_COUNT - 1,
            );
        }
        if let Some(vcpu_id) = r.vcpu_id {
            println!(
                "  vcpu[{vcpu_id}]: gicr_base=0x{:08x} EnTSO={:?} simd_q0_ok={:?} msi_sent={} wfi_ticks={:?} gic_state_bytes={:?}",
                r.redistributor_base.unwrap_or(0),
                r.tso_enabled,
                r.simd_q0_roundtrip,
                r.msi_sent,
                r.wfi_time_ticks,
                r.gic_state_size,
            );
        }
        println!(
            "  cleanup: unmap={} vcpu_destroy={} vm_destroy={}",
            r.ram_unmapped, r.vcpu_destroyed, r.vm_destroyed,
        );
    }

    fn json_escape(s: &str) -> String {
        let mut out = String::with_capacity(s.len() + 2);
        out.push('"');
        for ch in s.chars() {
            match ch {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                c if (c as u32) < 0x20 => {
                    let _ = write!(out, "\\u{:04x}", c as u32);
                }
                c => out.push(c),
            }
        }
        out.push('"');
        out
    }

    fn json_opt_u64(v: Option<u64>) -> String {
        v.map_or_else(|| "null".to_string(), |n| n.to_string())
    }

    fn json_opt_u32(v: Option<u32>) -> String {
        v.map_or_else(|| "null".to_string(), |n| n.to_string())
    }

    fn json_opt_usize(v: Option<usize>) -> String {
        v.map_or_else(|| "null".to_string(), |n| n.to_string())
    }

    fn json_opt_bool(v: Option<bool>) -> &'static str {
        match v {
            Some(true) => "true",
            Some(false) => "false",
            None => "null",
        }
    }

    fn json_opt_granule(v: Option<IpaGranule>) -> &'static str {
        match v {
            Some(IpaGranule::Kb4) => "\"4KB\"",
            Some(IpaGranule::Kb16) => "\"16KB\"",
            None => "null",
        }
    }

    fn format_json(r: &ProbeReport) -> String {
        let mut s = String::new();
        let _ = writeln!(s, "{{");
        let _ = writeln!(s, "  \"ok\": {},", r.ok);
        match &r.error {
            Some(e) => {
                let _ = writeln!(s, "  \"error\": {},", json_escape(e));
            }
            None => {
                let _ = writeln!(s, "  \"error\": null,");
            }
        }

        match r.capabilities {
            Some(c) => {
                let _ = writeln!(s, "  \"capabilities\": {{");
                let _ = writeln!(s, "    \"max_vcpu_count\": {},", c.max_vcpu_count);
                let _ = writeln!(s, "    \"default_ipa_size\": {},", c.default_ipa_size);
                let _ = writeln!(s, "    \"max_ipa_size\": {},", c.max_ipa_size);
                let _ = writeln!(s, "    \"el2_supported\": {},", c.el2_supported);
                let _ = writeln!(s, "    \"has_sme_api\": {},", r.has_sme_api);
                let _ = writeln!(s, "    \"sme_max_svl_bytes\": {},", json_opt_usize(r.sme_max_svl_bytes));
                let _ =
                    writeln!(s, "    \"default_ipa_granule\": {},", json_opt_granule(c.default_ipa_granule));
                let _ = writeln!(s, "    \"has_ipa_granule_api\": {},", c.has_ipa_granule_api);
                let _ = writeln!(s, "    \"has_wfi_time_api\": {},", c.has_wfi_time_api);
                let _ = writeln!(s, "    \"has_invalidate_tlb_api\": {},", c.has_invalidate_tlb_api);
                let _ = writeln!(s, "    \"has_serror_api\": {}", c.has_serror_api);
                let _ = writeln!(s, "  }},");
            }
            None => {
                let _ = writeln!(s, "  \"capabilities\": null,");
            }
        }

        let _ = writeln!(s, "  \"feature_regs\": {{");
        for (idx, &(name, val)) in r.feature_regs.iter().enumerate() {
            let comma = if idx + 1 < r.feature_regs.len() { "," } else { "" };
            match val {
                Some(v) => {
                    let _ = writeln!(s, "    \"{name}\": \"0x{v:016x}\"{comma}");
                }
                None => {
                    let _ = writeln!(s, "    \"{name}\": null{comma}");
                }
            }
        }
        let _ = writeln!(s, "  }},");

        let _ = writeln!(s, "  \"vm\": {{");
        let _ = writeln!(s, "    \"configured_ipa_size\": {},", json_opt_u32(r.configured_ipa_size));
        let _ =
            writeln!(s, "    \"configured_ipa_granule\": {},", json_opt_granule(r.configured_ipa_granule));
        let _ = writeln!(s, "    \"ram_ipa\": {RAM_IPA},");
        let _ = writeln!(s, "    \"ram_size\": {RAM_SIZE},");
        let _ = writeln!(s, "    \"ram_mapped\": {},", r.ram_mapped);
        let _ = writeln!(s, "    \"ram_unmapped\": {},", r.ram_unmapped);
        let _ = writeln!(s, "    \"vm_destroyed\": {}", r.vm_destroyed);
        let _ = writeln!(s, "  }},");

        match r.gic_params {
            Some(g) => {
                let _ = writeln!(s, "  \"gic\": {{");
                let _ = writeln!(s, "    \"created\": {},", r.gic_created);
                let _ = writeln!(s, "    \"distributor_base\": {GICD_BASE},");
                let _ = writeln!(s, "    \"distributor_size\": {},", g.distributor_size);
                let _ = writeln!(s, "    \"distributor_base_alignment\": {},", g.distributor_base_alignment);
                let _ = writeln!(s, "    \"redistributor_base\": {GICR_BASE},");
                let _ = writeln!(s, "    \"redistributor_region_size\": {},", g.redistributor_region_size);
                let _ = writeln!(s, "    \"redistributor_size\": {},", g.redistributor_size);
                let _ =
                    writeln!(s, "    \"redistributor_base_alignment\": {},", g.redistributor_base_alignment);
                let _ = writeln!(s, "    \"msi_region_base\": {GICM_BASE},");
                let _ = writeln!(s, "    \"msi_region_size\": {},", g.msi_region_size);
                let _ = writeln!(s, "    \"msi_region_base_alignment\": {},", g.msi_region_base_alignment);
                let _ = writeln!(s, "    \"msi_intid_base\": {MSI_INTID_BASE},");
                let _ = writeln!(s, "    \"msi_intid_count\": {MSI_INTID_COUNT},");
                let _ = writeln!(s, "    \"spi_intid_base\": {},", g.spi_intid_base);
                let _ = writeln!(s, "    \"spi_intid_count\": {},", g.spi_intid_count);
                let _ = writeln!(s, "    \"intid_pmu\": {},", g.intid_pmu);
                let _ = writeln!(s, "    \"intid_el1_virtual_timer\": {},", g.intid_el1_virtual_timer);
                let _ = writeln!(s, "    \"intid_el1_physical_timer\": {},", g.intid_el1_physical_timer);
                let _ = writeln!(s, "    \"intid_maintenance\": {},", json_opt_u32(g.intid_maintenance));
                let _ = writeln!(
                    s,
                    "    \"intid_el2_physical_timer\": {},",
                    json_opt_u32(g.intid_el2_physical_timer)
                );
                let _ = writeln!(s, "    \"msi_sent\": {},", r.msi_sent);
                let _ = writeln!(s, "    \"state_size\": {}", json_opt_usize(r.gic_state_size));
                let _ = writeln!(s, "  }},");
            }
            None => {
                let _ = writeln!(s, "  \"gic\": null,");
            }
        }

        let _ = writeln!(s, "  \"vcpu\": {{");
        let _ = writeln!(s, "    \"id\": {},", json_opt_u64(r.vcpu_id));
        let _ = writeln!(s, "    \"redistributor_base\": {},", json_opt_u64(r.redistributor_base));
        let _ = writeln!(s, "    \"tso_enabled\": {},", json_opt_bool(r.tso_enabled));
        let _ = writeln!(s, "    \"simd_q0_roundtrip\": {},", json_opt_bool(r.simd_q0_roundtrip));
        let _ = writeln!(s, "    \"wfi_time_ticks\": {},", json_opt_u64(r.wfi_time_ticks));
        let _ = writeln!(s, "    \"destroyed\": {}", r.vcpu_destroyed);
        let _ = writeln!(s, "  }}");
        let _ = write!(s, "}}");
        s
    }

    #[derive(Default)]
    struct SandboxProbeReport {
        ok: bool,
        error: Option<String>,
        sandbox_wanted: bool,
        sandbox_applied: bool,
        deny_etc_passwd: Option<bool>,
        deny_tcp_connect: Option<bool>,
        deny_exec_true: Option<bool>,
        vcpu_hvc_exit: bool,
        vcpu_exit_ec: Option<u8>,
        vcpu_exit_pc: Option<u64>,
        ram2_alloc_map_unmap: bool,
        msi_sent: bool,
        wfi_time_ticks: Option<u64>,
        gic_state_size: Option<usize>,
        ram1_unmapped: bool,
        vcpu_destroyed: bool,
        vm_destroyed: bool,
    }

    fn run_sandbox_probe(json_mode: bool) -> ExitCode {
        let mut report = SandboxProbeReport::default();
        match execute_sandbox_probe(&mut report) {
            Ok(()) => {
                let negative_ok = if report.sandbox_applied {
                    report.deny_etc_passwd == Some(true)
                        && report.deny_tcp_connect == Some(true)
                        && report.deny_exec_true == Some(true)
                } else {
                    true
                };
                report.ok = negative_ok
                    && report.vcpu_hvc_exit
                    && report.ram2_alloc_map_unmap
                    && report.msi_sent
                    && report.gic_state_size.is_some_and(|n| n > 0)
                    && report.ram1_unmapped
                    && report.vcpu_destroyed
                    && report.vm_destroyed;
                if !report.ok && report.error.is_none() {
                    report.error = Some("one or more sandbox probe assertions failed".to_string());
                }
            }
            Err(msg) => {
                report.ok = false;
                report.error = Some(msg);
            }
        }

        if json_mode {
            println!("{}", format_sandbox_json(&report));
        } else {
            print_sandbox_human(&report);
        }

        if report.ok { ExitCode::SUCCESS } else { ExitCode::FAILURE }
    }

    fn execute_sandbox_probe(report: &mut SandboxProbeReport) -> Result<(), String> {
        // 1. Pre-resolve weak HVF symbols before entering Seatbelt.
        let caps = Capabilities::query().map_err(|e| format!("Capabilities::query: {e}"))?;

        // Bind a real loopback listener pre-sandbox so the TCP connect probe tests Seatbelt's
        // EPERM rather than ECONNREFUSED.
        let tcp_listener =
            TcpListener::bind(("127.0.0.1", 0)).map_err(|e| format!("TcpListener::bind: {e}"))?;
        let tcp_addr = tcp_listener.local_addr().map_err(|e| format!("TcpListener::local_addr: {e}"))?;

        let mut vm_cfg = VmConfig::new().map_err(|e| format!("VmConfig::new: {e}"))?;
        vm_cfg
            .set_ipa_size(caps.max_ipa_size)
            .map_err(|e| format!("set_ipa_size({}): {e}", caps.max_ipa_size))?;
        if caps.has_ipa_granule_api {
            match vm_cfg.set_ipa_granule(IpaGranule::Kb16) {
                Ok(()) | Err(HvError::Unsupported) => {}
                Err(e) => return Err(format!("set_ipa_granule(16KB): {e}")),
            }
        }

        // Declare host RAM before `vm` so Drop always destroys `vm` before deallocating RAM.
        let ram1 = VmAllocation::new(RAM_SIZE).map_err(|e| format!("hv_vm_allocate(ram1): {e}"))?;
        let insn = INSN_HVC_0.to_le_bytes();
        // SAFETY: `ram1` is uniquely owned with `RAM_SIZE >= 4` bytes and no vCPU is running yet.
        unsafe {
            core::ptr::copy_nonoverlapping(insn.as_ptr(), ram1.as_ptr(), insn.len());
            sys_icache_invalidate(ram1.as_ptr().cast(), insn.len());
        }

        let vm = Vm::create(Some(&vm_cfg)).map_err(|e| format!("hv_vm_create: {e}"))?;

        let mut gic_cfg = GicConfig::new().map_err(|e| format!("hv_gic_config_create: {e}"))?;
        gic_cfg.set_distributor_base(GICD_BASE).map_err(|e| format!("set_distributor_base: {e}"))?;
        gic_cfg.set_msi_region_base(GICM_BASE).map_err(|e| format!("set_msi_region_base: {e}"))?;
        gic_cfg
            .set_msi_interrupt_range(MSI_INTID_BASE, MSI_INTID_COUNT)
            .map_err(|e| format!("set_msi_interrupt_range: {e}"))?;
        gic_cfg.set_redistributor_base(GICR_BASE).map_err(|e| format!("set_redistributor_base: {e}"))?;
        let gic = vm.create_gic(&gic_cfg).map_err(|e| format!("hv_gic_create: {e}"))?;

        // SAFETY: `ram1` stays live until after `vm.unmap` and `vm.destroy`.
        unsafe { vm.map(ram1.as_ptr().cast(), RAM_IPA, RAM_SIZE, MemoryFlags::READ_WRITE_EXEC) }
            .map_err(|e| format!("hv_vm_map(ram1): {e}"))?;

        let mut vcpu = vm.create_vcpu(None).map_err(|e| format!("hv_vcpu_create: {e}"))?;
        vcpu.set_sys_reg(sys::HV_SYS_REG_MPIDR_EL1, 0).map_err(|e| format!("set MPIDR_EL1=0: {e}"))?;
        vcpu.set_reg(sys::HV_REG_CPSR, CPSR_EL1H_DAIF).map_err(|e| format!("set CPSR: {e}"))?;
        vcpu.set_reg(sys::HV_REG_PC, RAM_IPA).map_err(|e| format!("set PC: {e}"))?;

        // 2. Enter tight `Plan::nothing()` Seatbelt profile (honoring `GUESTHOUSE_JAIL=off`).
        report.sandbox_wanted = jail_macos::wanted();
        if report.sandbox_wanted {
            jail_macos::apply(&jail_macos::Plan::nothing())
                .map_err(|e| format!("jail::macos::apply(Plan::nothing): {e}"))?;
            report.sandbox_applied = true;
        }

        // 3. Negative probes inside the sandbox (must fail with EPERM / PermissionDenied).
        if report.sandbox_applied {
            let passwd = File::open("/etc/passwd");
            report.deny_etc_passwd =
                Some(matches!(passwd, Err(ref e) if e.kind() == ErrorKind::PermissionDenied));
            if report.deny_etc_passwd != Some(true) {
                return Err(format!("negative probe /etc/passwd did not return EPERM: {passwd:?}"));
            }

            let tcp = TcpStream::connect(tcp_addr);
            report.deny_tcp_connect =
                Some(matches!(tcp, Err(ref e) if e.kind() == ErrorKind::PermissionDenied));
            if report.deny_tcp_connect != Some(true) {
                return Err(format!("negative probe TCP connect did not return EPERM: {tcp:?}"));
            }

            let exec = Command::new("/usr/bin/true").status();
            report.deny_exec_true =
                Some(matches!(exec, Err(ref e) if e.kind() == ErrorKind::PermissionDenied));
            if report.deny_exec_true != Some(true) {
                return Err(format!("negative probe /usr/bin/true did not return EPERM: {exec:?}"));
            }
        }
        drop(tcp_listener);

        // 4. Positive HVF operations inside the sandbox.
        let exit = vcpu.run().map_err(|e| format!("hv_vcpu_run inside sandbox: {e}"))?;
        match exit {
            VcpuExit::Exception(ex) => {
                let ec = ex.exception_class();
                let pc = vcpu.reg(sys::HV_REG_PC).map_err(|e| format!("get PC after exit: {e}"))?;
                report.vcpu_exit_ec = Some(ec);
                report.vcpu_exit_pc = Some(pc);
                if ec != EC_HVC64 || ex.iss() != 0 || pc != RAM_IPA + 4 {
                    return Err(format!(
                        "unexpected HVC exit: ec=0x{ec:02x} iss=0x{:x} pc=0x{pc:x}",
                        ex.iss()
                    ));
                }
                report.vcpu_hvc_exit = true;
            }
            other => return Err(format!("unexpected vCPU exit inside sandbox: {other:?}")),
        }

        // Allocate, map, and unmap a second guest RAM region inside the sandbox.
        let ram2 =
            VmAllocation::new(RAM_SIZE).map_err(|e| format!("hv_vm_allocate(ram2) in sandbox: {e}"))?;
        // SAFETY: `ram2` stays live until after `vm.unmap(RAM2_IPA, RAM_SIZE)`.
        unsafe { vm.map(ram2.as_ptr().cast(), RAM2_IPA, RAM_SIZE, MemoryFlags::READ_WRITE) }
            .map_err(|e| format!("hv_vm_map(ram2) in sandbox: {e}"))?;
        vm.unmap(RAM2_IPA, RAM_SIZE).map_err(|e| format!("hv_vm_unmap(ram2) in sandbox: {e}"))?;
        drop(ram2);
        report.ram2_alloc_map_unmap = true;

        // Send an MSI via the in-kernel GIC inside the sandbox.
        gic.send_msi(MSI_DOORBELL_IPA, MSI_INTID_BASE)
            .map_err(|e| format!("hv_gic_send_msi inside sandbox: {e}"))?;
        report.msi_sent = true;

        if caps.has_wfi_time_api {
            let ticks = vcpu
                .wait_for_interrupt_time()
                .map_err(|e| format!("hv_vcpu_get_wait_for_interrupt_time in sandbox: {e}"))?;
            report.wfi_time_ticks = Some(ticks);
        }

        let gic_state = gic.save_state().map_err(|e| format!("hv_gic_state_create in sandbox: {e}"))?;
        let state_size = gic_state.size().map_err(|e| format!("hv_gic_state_get_size in sandbox: {e}"))?;
        report.gic_state_size = Some(state_size);
        drop(gic_state);

        // Clean teardown inside the sandbox.
        vm.unmap(RAM_IPA, RAM_SIZE).map_err(|e| format!("hv_vm_unmap(ram1) in sandbox: {e}"))?;
        report.ram1_unmapped = true;

        vcpu.destroy().map_err(|e| format!("hv_vcpu_destroy in sandbox: {e}"))?;
        report.vcpu_destroyed = true;

        vm.destroy().map_err(|e| format!("hv_vm_destroy in sandbox: {e}"))?;
        report.vm_destroyed = true;
        drop(ram1);

        Ok(())
    }

    fn print_sandbox_human(r: &SandboxProbeReport) {
        println!("hvf-probe --sandbox-probe: {}", if r.ok { "PASS" } else { "FAIL" });
        if let Some(err) = &r.error {
            println!("  error: {err}");
        }
        println!(
            "  sandbox: wanted={} applied={} (profile=Plan::nothing)",
            r.sandbox_wanted, r.sandbox_applied
        );
        println!(
            "  negative: deny_etc_passwd={:?} deny_tcp_connect={:?} deny_exec_true={:?}",
            r.deny_etc_passwd, r.deny_tcp_connect, r.deny_exec_true
        );
        println!(
            "  positive: vcpu_hvc_exit={} (ec={:?} pc={:#x}) ram2_map_unmap={} msi_sent={} wfi_ticks={:?} gic_state_bytes={:?}",
            r.vcpu_hvc_exit,
            r.vcpu_exit_ec,
            r.vcpu_exit_pc.unwrap_or(0),
            r.ram2_alloc_map_unmap,
            r.msi_sent,
            r.wfi_time_ticks,
            r.gic_state_size
        );
        println!(
            "  cleanup: ram1_unmapped={} vcpu_destroyed={} vm_destroyed={}",
            r.ram1_unmapped, r.vcpu_destroyed, r.vm_destroyed
        );
    }

    fn format_sandbox_json(r: &SandboxProbeReport) -> String {
        let mut s = String::new();
        let _ = writeln!(s, "{{");
        let _ = writeln!(s, "  \"ok\": {},", r.ok);
        match &r.error {
            Some(e) => {
                let _ = writeln!(s, "  \"error\": {},", json_escape(e));
            }
            None => {
                let _ = writeln!(s, "  \"error\": null,");
            }
        }
        let _ = writeln!(s, "  \"sandbox\": {{");
        let _ = writeln!(s, "    \"wanted\": {},", r.sandbox_wanted);
        let _ = writeln!(s, "    \"applied\": {},", r.sandbox_applied);
        let _ = writeln!(s, "    \"profile\": \"Plan::nothing\"");
        let _ = writeln!(s, "  }},");
        let _ = writeln!(s, "  \"negative\": {{");
        let _ = writeln!(s, "    \"deny_etc_passwd\": {},", json_opt_bool(r.deny_etc_passwd));
        let _ = writeln!(s, "    \"deny_tcp_connect\": {},", json_opt_bool(r.deny_tcp_connect));
        let _ = writeln!(s, "    \"deny_exec_true\": {}", json_opt_bool(r.deny_exec_true));
        let _ = writeln!(s, "  }},");
        let _ = writeln!(s, "  \"positive\": {{");
        let _ = writeln!(s, "    \"vcpu_hvc_exit\": {},", r.vcpu_hvc_exit);
        let _ = writeln!(s, "    \"vcpu_exit_ec\": {},", json_opt_u32(r.vcpu_exit_ec.map(u32::from)));
        let _ = writeln!(s, "    \"vcpu_exit_pc\": {},", json_opt_u64(r.vcpu_exit_pc));
        let _ = writeln!(s, "    \"ram2_alloc_map_unmap\": {},", r.ram2_alloc_map_unmap);
        let _ = writeln!(s, "    \"msi_sent\": {},", r.msi_sent);
        let _ = writeln!(s, "    \"wfi_time_ticks\": {},", json_opt_u64(r.wfi_time_ticks));
        let _ = writeln!(s, "    \"gic_state_size\": {}", json_opt_usize(r.gic_state_size));
        let _ = writeln!(s, "  }},");
        let _ = writeln!(s, "  \"cleanup\": {{");
        let _ = writeln!(s, "    \"ram1_unmapped\": {},", r.ram1_unmapped);
        let _ = writeln!(s, "    \"vcpu_destroyed\": {},", r.vcpu_destroyed);
        let _ = writeln!(s, "    \"vm_destroyed\": {}", r.vm_destroyed);
        let _ = writeln!(s, "  }}");
        let _ = write!(s, "}}");
        s
    }
}
