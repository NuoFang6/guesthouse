// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Kosmodrom device, host-memory, and Kosm-Bus service launch tests.

use super::*;

#[test]
fn a_start_needs_the_dylib_beside_the_graphics_process() {
    let folder = std::env::temp_dir().join(format!("gh-launch-can-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    let host = folder.join("guesthouse-pvg-host");
    assert!(kosm_cannot_start(true, &host).unwrap().contains(KOSM_DYLIB));
    std::fs::write(folder.join(KOSM_DYLIB), b"").unwrap();
    assert_eq!(kosm_cannot_start(true, &host), None);
    assert!(kosm_cannot_start(false, &host).unwrap().contains("kosm-only"));
    let _ = std::fs::remove_dir_all(&folder);
}

#[test]
fn unified_ram_budget_scales_auto_hostmem_on_16gb_macs_and_flags_overcommit() {
    let compact = budget_for_launch_with_override(LINUX, true, 8192, 0, None, COMPACT_HOST_RAM_MB, None);
    assert_eq!(compact.safe_budget_mb, 12288);
    assert_eq!(compact.hostmem_bar2_mb, 1024);
    assert_eq!(compact.total_committed_mb, 9216);
    assert!(compact.hostmem_scaled);
    assert!(!compact.overcommitted);
    assert!(compact.log_line("fed").unwrap().contains("scaled_hostmem_mb=1024"));

    let tight = budget_for_launch_with_override(LINUX, true, 11776, 0, None, COMPACT_HOST_RAM_MB, None);
    assert_eq!(tight.hostmem_bar2_mb, 512);
    assert_eq!(tight.total_committed_mb, 12288);
    assert!(tight.hostmem_scaled);
    assert!(!tight.overcommitted);

    let swap_heavy =
        budget_for_launch_with_override(LINUX, true, 10240, 4096, None, COMPACT_HOST_RAM_MB, None);
    assert_eq!(swap_heavy.hostmem_bar2_mb, 1024);
    assert_eq!(swap_heavy.total_committed_mb, 15360);
    assert!(swap_heavy.hostmem_scaled);
    assert!(swap_heavy.overcommitted);
    assert!(swap_heavy.log_line("fed").unwrap().contains("warning=overcommitted"));

    let over = budget_for_launch_with_override(LINUX, true, 12288, 2048, None, COMPACT_HOST_RAM_MB, None);
    assert_eq!(over.hostmem_bar2_mb, MIN_AUTO_HOSTMEM_MB);
    assert_eq!(over.total_committed_mb, 14848);
    assert!(over.hostmem_scaled);
    assert!(over.overcommitted);
    assert!(over.log_line("fed").unwrap().contains("warning=overcommitted"));

    let forced =
        budget_for_launch_with_override(LINUX, true, 10240, 2048, None, COMPACT_HOST_RAM_MB, Some("2048"));
    assert_eq!(forced.hostmem_bar2_mb, 2048);
    assert_eq!(forced.total_committed_mb, 14336);
    assert!(!forced.hostmem_scaled);
    assert!(forced.overcommitted);

    let off = budget_for_launch_with_override(LINUX, true, 8192, 0, None, COMPACT_HOST_RAM_MB, Some("0"));
    assert_eq!(off.hostmem_bar2_mb, 0);
    assert!(!off.hostmem_scaled);
    assert_eq!(off.log_line("fed"), None);

    let large = budget_for_launch_with_override(LINUX, true, 10240, 4096, None, 32 * 1024, None);
    assert_eq!(large.hostmem_bar2_mb, DEFAULT_HOSTMEM_MB);
    assert_eq!(large.total_committed_mb, 16384);
    assert!(!large.hostmem_scaled);
    assert!(!large.overcommitted);
    assert_eq!(large.log_line("fed"), None);

    let win = budget_for_launch_with_override(WINDOWS, true, 8192, 0, None, COMPACT_HOST_RAM_MB, None);
    assert_eq!(win.hostmem_bar2_mb, 0);
    assert!(!win.hostmem_scaled);
    let unknown = budget_for_launch_with_override(LINUX, true, 8192, 0, None, 0, None);
    assert_eq!(unknown.hostmem_bar2_mb, DEFAULT_HOSTMEM_MB);
    assert!(!unknown.overcommitted);
}

#[test]
fn kosm_bus_services_override_defaults_to_input_stream_and_parses_wave2_services() {
    assert_eq!(
        kosm_bus_services_with_override(None),
        KosmBusServices { input: true, stream: true, fs: false, net: false, audio: false }
    );
    assert_eq!(
        kosm_bus_services_with_override(Some("")),
        KosmBusServices { input: true, stream: true, fs: false, net: false, audio: false }
    );
    assert_eq!(
        kosm_bus_services_with_override(Some("input+stream+fs+net+audio")),
        KosmBusServices { input: true, stream: true, fs: true, net: true, audio: true }
    );
    assert_eq!(
        kosm_bus_services_with_override(Some("fs:net|audio")),
        KosmBusServices { input: false, stream: false, fs: true, net: true, audio: true }
    );
    assert_eq!(
        kosm_bus_services_with_override(Some("unknown")),
        KosmBusServices { input: true, stream: true, fs: false, net: false, audio: false }
    );
}
