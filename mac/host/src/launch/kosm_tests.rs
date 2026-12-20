// SPDX-License-Identifier: GPL-2.0-or-later
//! Kosmodrom device, host-memory, host-swap, disc, and app-window launch tests.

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
