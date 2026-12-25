// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Unit tests for `guesthouse-hvf-sys` types, ABI layouts, symbol probes, and fake backend.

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
    assert_eq!(sys::HV_SYS_REG_SMPRI_EL1, 0xc094);
    assert_eq!(sys::HV_SYS_REG_SMCR_EL1, 0xc096);
    assert_eq!(sys::HV_SYS_REG_APIAKEYLO_EL1, 0xc108);
    assert_eq!(sys::HV_SYS_REG_APGAKEYHI_EL1, 0xc119);
    assert_eq!(sys::HV_SYS_REG_SCXTNUM_EL1, 0xc687);
    assert_eq!(sys::HV_SYS_REG_TPIDR2_EL0, 0xde85);
    assert_eq!(sys::HV_SYS_REG_SCXTNUM_EL0, 0xde87);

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

    assert_eq!(size_of::<sys::hv_vcpu_sme_state_t>(), 2);
    assert_eq!(align_of::<sys::hv_vcpu_sme_state_t>(), 1);
    assert_eq!(offset_of!(sys::hv_vcpu_sme_state_t, streaming_sve_mode_enabled), 0);
    assert_eq!(offset_of!(sys::hv_vcpu_sme_state_t, za_storage_enabled), 1);
    let default_sme = sys::hv_vcpu_sme_state_t::default();
    assert!(!default_sme.streaming_sve_mode_enabled);
    assert!(!default_sme.za_storage_enabled);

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
    let mut parts = version_str.split('.');
    let major: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let minor: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);

    sys::pre_resolve_optional_symbols();

    if (major, minor) >= (15, 2) {
        assert!(sys::has_sme_symbols(), "expected macOS 15.2+ SME symbols on macOS {version_str}");
        assert!(sys::has_sme_max_svl_symbol());
        assert!(sys::has_sme_state_symbols());
    }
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
        assert!(sys::has_invalidate_tlb_symbol(), "expected hv_vcpu_invalidate_tlb on macOS {version_str}");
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
    let sme = sys::hv_vcpu_sme_state_t { streaming_sve_mode_enabled: true, za_storage_enabled: true };
    vcpu.set_sme_state(&sme).unwrap();
    assert_eq!(vcpu.sme_state(), Ok(sme));
    assert_eq!(vcpu.enable_tso(), Ok(true));
    assert_eq!(vcpu.sys_reg(sys::HV_SYS_REG_ACTLR_EL1), Ok(ACTLR_EL1_ENTSO));

    let exc =
        VcpuExitException { syndrome: 0x9200_0047, virtual_address: 0x1000, physical_address: 0x0900_0000 };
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
