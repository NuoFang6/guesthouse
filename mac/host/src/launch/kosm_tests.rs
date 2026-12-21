// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Kosmodrom device, host-memory, host-swap, disc, app-window, Phase 12, and Kosm-Bus launch tests.

use super::*;

/// Through the store, as a start reads it: a Linux and a Windows machine both get Kosmodrom's
/// device, whatever keys of an older version their files still have, and the graphics process is
/// started with no word about it. Linux is told `kosm`.
#[test]
fn every_machine_starts_on_kosmodroms_device() {
    use crate::store::{MACHINE_FILE, find};
    let machines = std::env::temp_dir().join(format!("gh-launch-kosm-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&machines);
    let old_keys = r#", "graphics": "qemu", "graphics_device": "pvg", "default_graphics_device": "pvg",
        "guest_graphics": "pvg", "option_rom": "pvgfb.rom""#;
    for (id, kind) in [("lin", LINUX), ("win", WINDOWS)] {
        let text = format!(
            r#"{{"name": "{id}", "kind": "{kind}", "cores": 1, "memory_mb": 1, "disk": "d",
            "firmware_code": "c", "firmware_vars": "v"{old_keys}}}"#
        );
        std::fs::create_dir_all(machines.join(id)).unwrap();
        std::fs::write(machines.join(id).join(MACHINE_FILE), text).unwrap();
    }
    for id in ["lin", "win"] {
        let launch = find(&machines, id).unwrap().launch.unwrap();
        let args = qemu_args(&launch);
        let device = args.iter().find(|arg| arg.starts_with("pvg-fwd")).unwrap();
        assert!(device.ends_with(",kosm-only=on"), "{id}: {device}");
        assert!(!args.iter().any(|arg| arg.contains("pvgfb.rom")), "{id}");
        assert!(!host_args(&launch).iter().any(|arg| arg == "--kosm-only"), "{id}");
        let told = args.contains(&"name=opt/com.ruxn.guesthouse/graphics,string=kosm".to_string());
        assert_eq!(told, id == "lin", "{id}");
    }
    let _ = std::fs::remove_dir_all(&machines);
}

/// The graphics process needs a QEMU whose `pvg-fwd` knows `kosm-only` and its Kosmodrom beside
/// it; without either the start is refused.
#[test]
fn a_start_needs_a_qemu_that_knows_and_the_dylib_beside_the_graphics_process() {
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
fn a_saved_disc_has_one_usb_cd_and_does_not_take_boot_priority() {
    for kind in [LINUX, WINDOWS] {
        let mut machine = Launch { kind: kind.into(), ..launch() };
        let bare = qemu_args(&machine);
        assert!(!bare.iter().any(|arg| arg.contains("disc-usb")));
        machine.disc = Some("/m/a,b.iso".into());
        let args = qemu_args(&machine);
        assert_eq!(args.len(), bare.len() + 6);
        assert!(args.contains(&"if=none,id=iso,format=raw,media=cdrom,readonly=on,file=/m/a,,b.iso".into()));
        assert!(args.contains(&"scsi-cd,id=disc,bus=disc-usb.0,lun=0,drive=iso".into()));
        assert!(!args.iter().any(|arg| arg.contains("bootindex=0") || arg.contains("cd-sata")));
    }
}

#[test]
fn app_windows_port_is_local_and_opt_in_for_windows_only() {
    let mut vm = launch();
    assert!(!qemu_args(&vm).iter().any(|a| a.contains("chardev=apps")));
    vm.app_windows_socket = Some("/s/Run/win/apps.sock".into());
    let args = qemu_args(&vm);
    assert!(args.contains(&"socket,id=apps,path=/s/Run/win/apps.sock,server=on,wait=off".into()));
    assert!(args.contains(&"virtserialport,chardev=apps,name=com.ruxn.guesthouse.apps".into()));
    vm.kind = LINUX.into();
    assert!(!qemu_args(&vm).iter().any(|a| a.contains("chardev=apps")));
}

#[test]
fn linux_hostmem_emits_property_without_moving_pci_slots_and_windows_never_does() {
    let linux_plain = Launch { kind: LINUX.into(), hostmem_mb: 0, ..launch() };
    let linux_hostmem = Launch { hostmem_mb: DEFAULT_HOSTMEM_MB, ..linux_plain.clone() };
    let plain_args = qemu_args(&linux_plain);
    let hm_args = qemu_args(&linux_hostmem);

    // Same argument count and identical order — only pvg-fwd's own property list changes, so every
    // PCI device keeps its exact slot.
    assert_eq!(plain_args.len(), hm_args.len());
    let pvg_idx = plain_args.iter().position(|a| a.starts_with("pvg-fwd")).unwrap();
    assert_eq!(plain_args[..pvg_idx], hm_args[..pvg_idx]);
    assert_eq!(plain_args[pvg_idx + 1..], hm_args[pvg_idx + 1..]);
    assert!(!plain_args[pvg_idx].contains("hostmem-size="));
    assert_eq!(hm_args[pvg_idx], format!("{},hostmem-size={}M", plain_args[pvg_idx], DEFAULT_HOSTMEM_MB));

    // Windows and non-Linux kinds never emit hostmem-size=, even when hostmem_mb is non-zero.
    for kind in [WINDOWS, "Linux", "other"] {
        let vm = Launch { kind: kind.into(), hostmem_mb: DEFAULT_HOSTMEM_MB, ..launch() };
        assert!(!qemu_args(&vm).iter().any(|a| a.contains("hostmem-size=")), "{kind}");
    }

    // Resolution helper defaults to 2048 MiB for Linux when supported, honors valid overrides, and
    // is always 0 for Windows or unsupported QEMU.
    assert_eq!(hostmem_mb_with_override(LINUX, true, None), DEFAULT_HOSTMEM_MB);
    assert_eq!(hostmem_mb_with_override(LINUX, true, Some("0")), 0);
    assert_eq!(hostmem_mb_with_override(LINUX, true, Some("512")), 512);
    assert_eq!(hostmem_mb_with_override(LINUX, true, Some("4096")), 4096);
    assert_eq!(hostmem_mb_with_override(LINUX, true, Some("300")), DEFAULT_HOSTMEM_MB);
    assert_eq!(hostmem_mb_with_override(LINUX, false, Some("2048")), 0);
    assert_eq!(hostmem_mb_with_override(WINDOWS, true, Some("2048")), 0);
}

#[test]
fn host_swap_appends_after_balloon_and_preserves_pci_slots_for_linux_only() {
    let linux = Launch {
        kind: LINUX.into(),
        cores: 8,
        tso: true,
        memory_give_back: true,
        tpm_socket: Some("/s/Run/win/tpm.sock".into()),
        extra_disks: vec![ExtraDiskLaunch {
            path: "/m/win/extra.img".into(),
            read_only: false,
            controller: DiskController::Nvme,
        }],
        ..launch()
    };
    let without = qemu_args(&linux);
    assert!(!without.iter().any(|a| a.contains("ram-swap") || a.contains("hswap")));

    let with_swap = qemu_args(&Launch { host_swap_mb: 2048, ..linux.clone() });
    let mut want = without.clone();
    want.extend(
        [
            "-object",
            "iothread,id=hswap-io,poll-max-ns=0",
            "-blockdev",
            "driver=ram-swap,node-name=hswap,size=2147483648,discard=unmap",
            "-device",
            "virtio-blk-pci,id=hswap-blk,drive=hswap,serial=guesthouse-swap,num-queues=4,iothread=hswap-io,logical_block_size=4096,physical_block_size=16384,discard_granularity=4096,write-cache=off",
        ]
        .map(String::from),
    );
    assert_eq!(with_swap, want);

    // Every existing device (including BALLOON_DEVICE) stays in its exact position before hswap.
    let balloon_pos = with_swap.iter().position(|a| a == BALLOON_DEVICE).unwrap();
    let hswap_pos = with_swap.iter().position(|a| a.contains("id=hswap-blk")).unwrap();
    assert!(hswap_pos > balloon_pos);

    // Single-core machine clamps num-queues to 1; 0 cores also clamps to 1.
    let one_core = qemu_args(&Launch { cores: 1, host_swap_mb: 512, ..linux.clone() });
    assert!(one_core.contains(&"driver=ram-swap,node-name=hswap,size=536870912,discard=unmap".into()));
    assert!(one_core.iter().any(|a| a.contains("serial=guesthouse-swap,num-queues=1,iothread=hswap-io")));

    // Non-Linux kinds never receive the host-swap device even if host_swap_mb > 0.
    for kind in [WINDOWS, "Linux", "other"] {
        let other = Launch { kind: kind.into(), host_swap_mb: 2048, ..launch() };
        assert!(!qemu_args(&other).iter().any(|a| a.contains("ram-swap") || a.contains("hswap")), "{kind}");
    }
}

#[test]
fn hostmem_and_host_swap_work_together_on_linux_without_moving_existing_slots() {
    let linux = Launch {
        kind: LINUX.into(),
        cores: 4,
        memory_give_back: true,
        hostmem_mb: DEFAULT_HOSTMEM_MB,
        host_swap_mb: 4096,
        ..launch()
    };
    let args = qemu_args(&linux);
    assert!(args.iter().any(|a| a.starts_with("pvg-fwd") && a.contains("hostmem-size=2048M")));
    assert!(args.contains(&"driver=ram-swap,node-name=hswap,size=4294967296,discard=unmap".into()));
    let balloon_pos = args.iter().position(|a| a == BALLOON_DEVICE).unwrap();
    let hswap_pos = args.iter().position(|a| a.contains("id=hswap-blk")).unwrap();
    assert!(hswap_pos > balloon_pos);
}

#[test]
fn system_disk_virtio_switches_linux_boot_disk_to_virtio_blk_with_iothread() {
    let base = Launch { kind: LINUX.into(), cores: 4, ..launch() };
    let nvme_args = qemu_args(&base);
    let hd_pos = nvme_args.iter().position(|a| a.contains("if=none,id=hd,")).unwrap();
    assert_eq!(nvme_args[hd_pos + 1], "-device");
    assert_eq!(nvme_args[hd_pos + 2], "nvme,drive=hd,serial=win0,bootindex=1");
    assert!(!nvme_args.iter().any(|a| a.contains("sys-io") || a.contains("sys-blk")));

    for (cores, expected_queues) in [(0, 1), (1, 1), (2, 2), (4, 4), (8, 4)] {
        let vm = Launch { cores, system_disk_virtio: true, ..base.clone() };
        let args = qemu_args(&vm);
        let pos = args.iter().position(|a| a.contains("if=none,id=hd,")).unwrap();
        assert_eq!(args[pos + 1], "-object");
        assert_eq!(args[pos + 2], "iothread,id=sys-io,poll-max-ns=0");
        assert_eq!(args[pos + 3], "-device");
        assert_eq!(
            args[pos + 4],
            format!(
                "virtio-blk-pci,id=sys-blk,drive=hd,serial=win0,bootindex=1,num-queues={expected_queues},iothread=sys-io"
            )
        );
        assert!(!args.iter().any(|a| a == "nvme,drive=hd,serial=win0,bootindex=1"));
        // Remaining arguments after the boot disk device stay identical in order.
        let base_for_cores = qemu_args(&Launch { cores, ..base.clone() });
        let base_hd = base_for_cores.iter().position(|a| a.contains("if=none,id=hd,")).unwrap();
        assert_eq!(&args[..=pos], &base_for_cores[..=base_hd]);
        assert_eq!(&args[pos + 5..], &base_for_cores[base_hd + 3..]);
    }

    // Disk flush option is preserved on the drive backend with system_disk_virtio.
    let full_flush =
        qemu_args(&Launch { system_disk_virtio: true, disk_flush: DiskFlush::Full, ..base.clone() });
    assert!(
        full_flush.iter().any(|a| a.contains("id=hd,") && a.ends_with(",discard=unmap,file.full-fsync=on"))
    );

    // Non-Linux machines ignore system_disk_virtio and stay on NVMe.
    for kind in [WINDOWS, "Linux", "other"] {
        let other = Launch { kind: kind.into(), system_disk_virtio: true, ..launch() };
        let args = qemu_args(&other);
        assert!(args.contains(&"nvme,drive=hd,serial=win0,bootindex=1".into()), "{kind}");
        assert!(!args.iter().any(|a| a.contains("sys-io") || a.contains("sys-blk")), "{kind}");
    }
}

#[test]
fn unified_ram_budget_scales_auto_hostmem_on_16gb_macs_and_flags_overcommit() {
    // 16 GiB Mac (safe budget = 12288 MiB): 8 GiB guest caps auto BAR 2 to 1024 MiB.
    let compact = budget_for_launch_with_override(LINUX, true, 8192, 0, None, COMPACT_HOST_RAM_MB, None);
    assert_eq!(compact.safe_budget_mb, 12288);
    assert_eq!(compact.hostmem_bar2_mb, 1024);
    assert_eq!(compact.total_committed_mb, 9216);
    assert!(compact.hostmem_scaled);
    assert!(!compact.overcommitted);
    assert!(compact.log_line("fed").unwrap().contains("scaled_hostmem_mb=1024"));

    // Tight guest RAM headroom (11.5 GiB guest => 512 MiB left) scales BAR 2 to 512 MiB.
    let tight = budget_for_launch_with_override(LINUX, true, 11776, 0, None, COMPACT_HOST_RAM_MB, None);
    assert_eq!(tight.hostmem_bar2_mb, 512);
    assert_eq!(tight.total_committed_mb, 12288);
    assert!(tight.hostmem_scaled);
    assert!(!tight.overcommitted);

    // 10 GiB guest + 4 GiB lazy host swap keeps BAR 2 active at 1024 MiB while warning on overcommit.
    let swap_heavy =
        budget_for_launch_with_override(LINUX, true, 10240, 4096, None, COMPACT_HOST_RAM_MB, None);
    assert_eq!(swap_heavy.hostmem_bar2_mb, 1024);
    assert_eq!(swap_heavy.total_committed_mb, 15360);
    assert!(swap_heavy.hostmem_scaled);
    assert!(swap_heavy.overcommitted);
    assert!(swap_heavy.log_line("fed").unwrap().contains("warning=overcommitted"));

    // Zero guest headroom floors automatic BAR 2 at MIN_AUTO_HOSTMEM_MB (512 MiB) and warns.
    let over = budget_for_launch_with_override(LINUX, true, 12288, 2048, None, COMPACT_HOST_RAM_MB, None);
    assert_eq!(over.hostmem_bar2_mb, MIN_AUTO_HOSTMEM_MB);
    assert_eq!(over.total_committed_mb, 14848);
    assert!(over.hostmem_scaled);
    assert!(over.overcommitted);
    assert!(over.log_line("fed").unwrap().contains("warning=overcommitted"));

    // Explicit GUESTHOUSE_HOSTMEM_MB is always respected even on a 16 GiB Mac, while still warning.
    let forced =
        budget_for_launch_with_override(LINUX, true, 10240, 2048, None, COMPACT_HOST_RAM_MB, Some("2048"));
    assert_eq!(forced.hostmem_bar2_mb, 2048);
    assert_eq!(forced.total_committed_mb, 14336);
    assert!(!forced.hostmem_scaled);
    assert!(forced.overcommitted);

    // Explicit 0 disables BAR 2 without marking scaled.
    let off = budget_for_launch_with_override(LINUX, true, 8192, 0, None, COMPACT_HOST_RAM_MB, Some("0"));
    assert_eq!(off.hostmem_bar2_mb, 0);
    assert!(!off.hostmem_scaled);
    assert_eq!(off.log_line("fed"), None);

    // 32 GiB Mac keeps full 2048 MiB default when plenty of headroom exists.
    let large = budget_for_launch_with_override(LINUX, true, 10240, 4096, None, 32 * 1024, None);
    assert_eq!(large.hostmem_bar2_mb, DEFAULT_HOSTMEM_MB);
    assert_eq!(large.total_committed_mb, 16384);
    assert!(!large.hostmem_scaled);
    assert!(!large.overcommitted);
    assert_eq!(large.log_line("fed"), None);

    // Windows never gets BAR 2 hostmem; unknown host RAM (0) falls back to DEFAULT_HOSTMEM_MB.
    let win = budget_for_launch_with_override(WINDOWS, true, 8192, 0, None, COMPACT_HOST_RAM_MB, None);
    assert_eq!(win.hostmem_bar2_mb, 0);
    assert!(!win.hostmem_scaled);
    let unknown = budget_for_launch_with_override(LINUX, true, 8192, 0, None, 0, None);
    assert_eq!(unknown.hostmem_bar2_mb, DEFAULT_HOSTMEM_MB);
    assert!(!unknown.overcommitted);
}

#[test]
fn kosm_input_attaches_virtio_input_and_ring_for_linux_without_moving_pci_slots() {
    assert!(kosm_input_with_override(LINUX, true, None));
    assert!(kosm_input_with_override(LINUX, true, Some("1")));
    assert!(!kosm_input_with_override(LINUX, true, Some("0")));
    assert!(!kosm_input_with_override(LINUX, true, Some("false")));
    assert!(!kosm_input_with_override(LINUX, true, Some("off")));
    assert!(!kosm_input_with_override(LINUX, false, None));
    assert!(!kosm_input_with_override(WINDOWS, true, None));
    assert!(!kosm_input_with_override("other", true, None));

    let linux = Launch { kind: LINUX.into(), memory_give_back: true, host_swap_mb: 2048, ..launch() };
    let without = qemu_args(&linux);
    let with_kosm = qemu_args(&Launch { kosm_input: true, ..linux.clone() });

    // UEFI usb-kbd and QMP input.sock fallback stay present; usb-tablet and usb-mouse are omitted.
    assert!(with_kosm.contains(&"usb-kbd".into()));
    assert!(!with_kosm.contains(&"usb-tablet".into()));
    assert!(!with_kosm.contains(&RELATIVE_MOUSE.into()));
    assert!(with_kosm.iter().any(|a| a == "unix:/s/Run/win/input.sock,server,nowait"));

    // VirtIO input devices and guesthouse-input-ring are appended after hswap so no PCI slot shifts.
    let hswap_pos = with_kosm.iter().position(|a| a.contains("id=hswap-blk")).unwrap();
    let kbd_pos = with_kosm.iter().position(|a| a == VIRTIO_KEYBOARD).unwrap();
    let mouse_pos = with_kosm.iter().position(|a| a == VIRTIO_MOUSE).unwrap();
    let tablet_pos = with_kosm.iter().position(|a| a == VIRTIO_TABLET).unwrap();
    let ring_pos = with_kosm
        .iter()
        .position(|a| a == "guesthouse-input-ring,id=kosm-input,path=/s/Run/win/input.ring")
        .unwrap();
    assert!(kbd_pos > hswap_pos && mouse_pos > kbd_pos && tablet_pos > mouse_pos && ring_pos > tablet_pos);

    // Every existing PCI device keeps its exact relative ordering before kosm-input.
    let pci_before = |args: &[String]| -> Vec<String> {
        args.windows(2)
            .filter(|w| {
                w[0] == "-device"
                    && !w[1].starts_with("usb-")
                    && !w[1].starts_with("virtio-keyboard")
                    && !w[1].starts_with("virtio-mouse")
                    && !w[1].starts_with("virtio-tablet")
            })
            .map(|w| w[1].clone())
            .collect()
    };
    assert_eq!(pci_before(&without), pci_before(&with_kosm));

    // Windows never gets kosm-input even if the flag is set.
    let win = qemu_args(&Launch { kind: WINDOWS.into(), kosm_input: true, ..launch() });
    assert!(win.contains(&"usb-tablet".into()));
    assert!(win.contains(&RELATIVE_MOUSE.into()));
    assert!(!win.iter().any(|a| a.contains("guesthouse-input-ring") || a.contains("virtio-mouse")));
}

#[test]
fn kosm_bus_profil_b_attaches_multifunction_slot_10_and_omits_conflicting_devices() {
    assert!(kosm_bus_with_override(LINUX, true, None));
    assert!(kosm_bus_with_override(LINUX, true, Some("1")));
    assert!(!kosm_bus_with_override(LINUX, true, Some("0")));
    assert!(!kosm_bus_with_override(LINUX, true, Some("false")));
    assert!(!kosm_bus_with_override(LINUX, true, Some("off")));
    assert!(!kosm_bus_with_override(LINUX, true, Some("no")));
    assert!(!kosm_bus_with_override(LINUX, false, None));
    assert!(!kosm_bus_with_override(WINDOWS, true, None));
    assert!(!kosm_bus_with_override("other", true, None));

    let linux_bus = Launch {
        kind: LINUX.into(),
        hostmem_mb: DEFAULT_HOSTMEM_MB,
        kosm_input: true,
        kosm_bus: true,
        run_dir: "/s/Run/vm,1".into(),
        ..launch()
    };
    let args = qemu_args(&linux_bus);

    // Profil B: pvg-fwd gets addr=0x10.0,multifunction=on and is immediately paired with
    // kosm-bus-pci at addr=0x10.1 with escaped run-dir and services=input+stream.
    let pvg_idx = args.iter().position(|a| a.starts_with("pvg-fwd,")).unwrap();
    assert_eq!(args[pvg_idx - 1], "-device");
    assert!(
        args[pvg_idx].ends_with(",hostmem-size=2048M,addr=0x10.0,multifunction=on"),
        "unexpected pvg-fwd: {}",
        args[pvg_idx]
    );
    assert_eq!(args[pvg_idx + 1], "-device");
    assert_eq!(
        args[pvg_idx + 2],
        "kosm-bus-pci,id=kosm-bus,addr=0x10.1,run-dir=/s/Run/vm,,1,services=input+stream"
    );

    // Keep qemu-xhci + usb-kbd for UEFI boot menu, omit USB pointers and legacy virtio-input.
    assert!(args.contains(&"qemu-xhci,id=xhci".into()));
    assert!(args.contains(&"usb-kbd".into()));
    assert!(!args.contains(&"usb-tablet".into()));
    assert!(!args.contains(&RELATIVE_MOUSE.into()));
    assert!(!args.iter().any(|a| a.contains("virtio-keyboard")
        || a.contains("virtio-mouse")
        || a.contains("virtio-tablet")
        || a.contains("guesthouse-input-ring")));

    // Omit conflicting virtio-serial-pci & clipboard/agent/vdec ports (owned by kosm-bus-pci).
    assert!(!args.iter().any(|a| a.contains("virtio-serial-pci")
        || a.contains("virtserialport")
        || a.contains("com.ruxn.guesthouse.clipboard")
        || a.contains("com.ruxn.guesthouse.agent")
        || a.contains("com.ruxn.guesthouse.vdec")));

    // Preserve virtio-net-pci as the first PCI device (slot 1).
    let first_device = args.windows(2).find(|w| w[0] == "-device").map(|w| w[1].as_str());
    assert_eq!(first_device, Some(NETWORK_DEVICE));

    // Windows never activates kosm-bus even when kosm_bus == true.
    let win_plain = qemu_args(&Launch { kind: WINDOWS.into(), kosm_bus: false, ..launch() });
    let win_bus = qemu_args(&Launch { kind: WINDOWS.into(), kosm_bus: true, ..launch() });
    assert_eq!(win_plain, win_bus);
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

#[test]
fn kosm_bus_all_wave2_services_replace_fs_net_and_audio_devices() {
    use crate::network::{NetworkMode, NetworkSettings, PortForward, Protocol};

    let all_services = kosm_bus_services_with_override(Some("input+stream+fs+net+audio"));
    let linux_all = Launch {
        kind: LINUX.into(),
        sound: true,
        sound_on: true,
        kosm_bus: true,
        kosm_bus_services: all_services,
        kosm_fs_bin: Some("/helpers/guesthouse-fsd".into()),
        run_dir: "/s/Run/vm,1".into(),
        shared_folder: Some(SharedFolder {
            path: PathBuf::from("/Users/alex/Work,Share"),
            read_only: false,
            quarantine: true,
            way: ShareWay::VirtioFs { project_files: true, cache_ms: 1000, iothread: true },
        }),
        network: NetworkSettings {
            mode: NetworkMode::Nat,
            mac: Some("52:54:00:ab:cd:ef".into()),
            forwards: vec![
                PortForward { protocol: Protocol::Tcp, host: 2251, guest: 22 },
                PortForward { protocol: Protocol::Udp, host: 5353, guest: 5353 },
            ],
            bridge_interface: None,
        },
        ..launch()
    };
    let args = qemu_args(&linux_all);

    // Legacy devices replaced by Kosm-Bus Wave 2 services MUST be omitted, and `-nic none`
    // suppresses QEMU's implicit default virtio-net-pci when Kosm-Bus owns NAT networking.
    assert!(!args.iter().any(|a| a.contains("guesthouse-fs-pci") || a.contains("fs-io")));
    assert!(!args.iter().any(|a| a == "-netdev" || a.contains("virtio-net-pci")));
    assert!(args.windows(2).any(|w| w == ["-nic", "none"]));
    assert!(
        !args.iter().any(|a| a == "-audiodev" || a.contains("ich9-intel-hda") || a.contains("hda-output"))
    );
    assert!(!args.iter().any(|a| a.contains("virtio-serial-pci") || a.contains("virtserialport")));

    // Share fw_cfg tag is still emitted for guest mount discovery.
    assert!(args.contains(&format!("name={SHARE_FILE},string={VIRTIOFS_TAG}-rw")));

    let bus_dev = args.iter().find(|a| a.starts_with("kosm-bus-pci,")).expect("kosm-bus-pci");
    assert_eq!(
        bus_dev,
        concat!(
            "kosm-bus-pci,id=kosm-bus,addr=0x10.1,run-dir=/s/Run/vm,,1,",
            "services=input+stream+fs+net+audio,",
            "fs-path=/Users/alex/Work,,Share,",
            "fs-bin=/helpers/guesthouse-fsd,",
            "fs-tag=guesthouse-fs,fs-writable=on,fs-project=on,fs-noflush=off,fs-quarantine=on,fs-cache-ms=1000,",
            "net-mac=52:54:00:ab:cd:ef,net-mtu=32768,net-queues=2,net-host-loopback=off,",
            "net-hostfwd=tcp:2251:22+udp:5353:5353,",
            "audio-rate=48000,audio-channels=2,audio-volume=204,audio-muted=off"
        )
    );

    // Bridged networking keeps vmnet-bridged + virtio-net-pci and omits `net` from kosm-bus-pci.
    let bridged = Launch {
        network: NetworkSettings {
            mode: NetworkMode::Bridged,
            mac: Some("52:54:00:11:22:33".into()),
            forwards: vec![],
            bridge_interface: Some("en0".into()),
        },
        shared_folder: None,
        sound: false,
        ..linux_all.clone()
    };
    let b_args = qemu_args(&bridged);
    assert!(b_args.contains(&"vmnet-bridged,id=net,ifname=en0".to_string()));
    assert!(b_args.iter().any(|a| a.starts_with("virtio-net-pci,")));
    assert!(b_args.iter().any(|a| a == "ich9-intel-hda"));
    let b_bus = b_args.iter().find(|a| a.starts_with("kosm-bus-pci,")).unwrap();
    assert_eq!(b_bus, "kosm-bus-pci,id=kosm-bus,addr=0x10.1,run-dir=/s/Run/vm,,1,services=input+stream");

    // WebDav socket share emits net-guestfwd when Kosm-Bus net is active.
    let with_guestfwd = Launch {
        shared_folder: Some(SharedFolder {
            path: PathBuf::from("/Users/alex/Shared"),
            read_only: false,
            quarantine: false,
            way: ShareWay::WebDav {
                program: "/helpers/guesthouse-share".into(),
                key: "secretkey123".into(),
                socket: true,
                folders: vec![],
            },
        }),
        sound: false,
        ..linux_all
    };
    let gf_args = qemu_args(&with_guestfwd);
    let gf_bus = gf_args.iter().find(|a| a.starts_with("kosm-bus-pci,")).unwrap();
    assert!(gf_bus.contains("services=input+stream+net,"), "{gf_bus}");
    assert!(gf_bus.contains("net-guestfwd=10.0.2.4:80:/s/Run/vm,,1/share.sock"), "{gf_bus}");
}
