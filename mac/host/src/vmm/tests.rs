// SPDX-License-Identifier: GPL-2.0-or-later
use super::*;
use std::os::unix::net::UnixListener;

#[test]
fn preference_serializes_deserializes_and_parses_env_aliases() {
    assert_eq!(VmmPreference::default(), VmmPreference::Auto);
    assert_eq!(serde_json::to_string(&VmmPreference::Auto).unwrap(), "\"auto\"");
    assert_eq!(serde_json::to_string(&VmmPreference::Qemu).unwrap(), "\"qemu\"");
    assert_eq!(serde_json::to_string(&VmmPreference::GuesthouseVmm).unwrap(), "\"guesthouse-vmm\"");

    assert_eq!(serde_json::from_str::<VmmPreference>("\"auto\"").unwrap(), VmmPreference::Auto);
    assert_eq!(serde_json::from_str::<VmmPreference>("\"qemu\"").unwrap(), VmmPreference::Qemu);
    assert_eq!(
        serde_json::from_str::<VmmPreference>("\"guesthouse-vmm\"").unwrap(),
        VmmPreference::GuesthouseVmm
    );
    assert!(serde_json::from_str::<VmmPreference>("\"unknown\"").is_err());

    assert_eq!(VmmPreference::parse("qemu"), Some(VmmPreference::Qemu));
    assert_eq!(VmmPreference::parse(" QEMU "), Some(VmmPreference::Qemu));
    assert_eq!(VmmPreference::parse("native"), Some(VmmPreference::GuesthouseVmm));
    assert_eq!(VmmPreference::parse("guesthouse-vmm"), Some(VmmPreference::GuesthouseVmm));
    assert_eq!(VmmPreference::parse("auto"), Some(VmmPreference::Auto));
    assert_eq!(VmmPreference::parse(""), None);
    assert_eq!(VmmPreference::parse("virtualbox"), None);
}

#[test]
fn kind_metadata_names_match_expected_conventions() {
    assert_eq!(VmmKind::Qemu.control_socket_name(), "qmp.sock");
    assert_eq!(VmmKind::Qemu.pid_file_name(), "qemu.pid");
    assert_eq!(VmmKind::Qemu.log_file_name(), "qemu.log");
    assert_eq!(VmmKind::Qemu.display_name(), "QEMU");

    assert_eq!(VmmKind::GuesthouseVmm.control_socket_name(), "vmm.sock");
    assert_eq!(VmmKind::GuesthouseVmm.pid_file_name(), "vmm.pid");
    assert_eq!(VmmKind::GuesthouseVmm.log_file_name(), "vmm.log");
    assert_eq!(VmmKind::GuesthouseVmm.display_name(), "guesthouse-vmm");
}

#[test]
fn routing_policy_enforces_auto_explicit_and_env_override_rules() {
    let linux_native = VmmEligibility { native_available: true, is_linux: true, ..Default::default() };

    // Auto routes eligible Linux VMs to native when available.
    assert!(linux_native.is_auto_eligible());
    assert_eq!(
        resolve_vmm_decision_with_env(VmmPreference::Auto, None, &linux_native),
        Ok(VmmKind::GuesthouseVmm)
    );
    if VmmPreference::from_env().is_none() {
        assert_eq!(resolve_vmm(VmmPreference::Auto, &linux_native), VmmKind::GuesthouseVmm);
    }

    // Any disqualifier sends Auto to QEMU.
    for disqualified in [
        VmmRoutingContext { is_unsupported_arch: true, ..linux_native },
        VmmRoutingContext { native_available: false, ..linux_native },
        VmmRoutingContext { is_linux: false, ..linux_native },
        VmmRoutingContext { has_usb_host: true, ..linux_native },
        VmmRoutingContext { is_bridged_net: true, ..linux_native },
        VmmRoutingContext { is_offline_net: true, ..linux_native },
        VmmRoutingContext { is_installer: true, ..linux_native },
        VmmRoutingContext { has_cdrom_disc: true, ..linux_native },
        VmmRoutingContext { has_legacy_9p_share: true, ..linux_native },
        VmmRoutingContext { has_legacy_pvg: true, ..linux_native },
        VmmRoutingContext { has_tpm: true, ..linux_native },
        VmmRoutingContext { has_readonly_extra_disk: true, ..linux_native },
        VmmRoutingContext { has_nvme_extra_disk: true, ..linux_native },
        VmmRoutingContext { has_remote_view: true, ..linux_native },
        VmmRoutingContext { has_mcp_control: true, ..linux_native },
        VmmRoutingContext { kosm_bus_disabled: true, ..linux_native },
    ] {
        assert!(!disqualified.is_auto_eligible());
        assert_eq!(
            resolve_vmm_decision_with_env(VmmPreference::Auto, None, &disqualified),
            Ok(VmmKind::Qemu)
        );
    }

    // Unsupported host arch and read-only extra disks block explicit native too.
    for (blocked, needle) in [
        (VmmRoutingContext { is_unsupported_arch: true, ..linux_native }, "arm64"),
        (VmmRoutingContext { has_readonly_extra_disk: true, ..linux_native }, "Read-only"),
    ] {
        let err = resolve_vmm_decision_with_env(VmmPreference::GuesthouseVmm, None, &blocked)
            .expect_err("must reject unsafe or unsupported native launch");
        assert!(err.contains(needle), "expected '{needle}' in '{err}'");
    }

    // Explicit Qemu always selects Qemu.
    assert_eq!(resolve_vmm_decision_with_env(VmmPreference::Qemu, None, &linux_native), Ok(VmmKind::Qemu));

    // Explicit GuesthouseVmm succeeds when available, errors via decision when unavailable,
    // and falls back to Qemu via resolve_vmm*.
    assert_eq!(
        resolve_vmm_decision_with_env(VmmPreference::GuesthouseVmm, None, &linux_native),
        Ok(VmmKind::GuesthouseVmm)
    );
    let unavailable = VmmRoutingContext { native_available: false, ..linux_native };
    assert!(resolve_vmm_decision_with_env(VmmPreference::GuesthouseVmm, None, &unavailable).is_err());
    assert_eq!(resolve_vmm_with_env(VmmPreference::GuesthouseVmm, None, &unavailable), VmmKind::Qemu);
    assert_eq!(resolve_vmm(VmmPreference::GuesthouseVmm, &unavailable), VmmKind::Qemu);

    // Env override takes precedence over machine.json preference in both directions.
    assert_eq!(
        resolve_vmm_decision_with_env(VmmPreference::Qemu, Some(VmmPreference::GuesthouseVmm), &linux_native),
        Ok(VmmKind::GuesthouseVmm)
    );
    assert_eq!(
        resolve_vmm_decision_with_env(VmmPreference::GuesthouseVmm, Some(VmmPreference::Qemu), &linux_native),
        Ok(VmmKind::Qemu)
    );
    assert_eq!(
        resolve_vmm_decision_with_env(
            VmmPreference::GuesthouseVmm,
            Some(VmmPreference::Auto),
            &VmmRoutingContext { is_linux: false, ..linux_native }
        ),
        Ok(VmmKind::Qemu)
    );
}

#[test]
fn from_launch_derives_full_eligibility_matrix_for_linux_and_windows() {
    use crate::launch::{DiskFlush, Launch, ShareWay, SharedFolder};
    use crate::network::{NetworkMode, NetworkSettings};

    let base_linux = Launch {
        kind: crate::launch::LINUX.into(),
        scale: 2,
        keyboard: None,
        sound: true,
        sound_on: true,
        tso: true,
        large_mtu: true,
        memory_give_back: true,
        host_swap_mb: 2048,
        kosm_input: false,
        kosm_bus: true,
        kosm_bus_services: Default::default(),
        kosm_fs_bin: None,
        kosm_rom: Some("/fw/kosmfb.rom".into()),
        hostmem_mb: 1024,
        cores: 4,
        memory_mb: 4096,
        disk: "/vm/disk.img".into(),
        disk_flush: DiskFlush::Fsync,
        system_disk_virtio: true,
        firmware_code: "/fw/code.fd".into(),
        firmware_vars: "/vm/vars.fd".into(),
        stick: None,
        manual_linux: false,
        installer: None,
        disc: None,
        answer_disc: None,
        installer_boot: None,
        modes: vec!["1920x1080@60".into()],
        frame_name: "guesthouse.fed".into(),
        run_dir: "/run/fed".into(),
        control_socket: "/run/fed/qmp.sock".into(),
        input_socket: "/run/fed/input.sock".into(),
        remote_socket: "/run/fed/remote.sock".into(),
        clipboard_socket: "/run/fed/clip.sock".into(),
        guest_agent_socket: "/run/fed/agent.sock".into(),
        app_windows_socket: None,
        host_socket: "/run/fed/host.sock".into(),
        host_control: "/run/fed/control.sock".into(),
        shared_folder: None,
        extra_disks: vec![],
        network: NetworkSettings::default(),
        tpm_state: None,
        tpm_socket: None,
        secure_boot: false,
        vmm: VmmPreference::Auto,
    };

    // Standard Linux NAT desktop -> eligible for GuesthouseVmm.
    let ctx = VmmRoutingContext::from_launch(&base_linux, true, false);
    assert_eq!(resolve_vmm_decision_with_env(VmmPreference::Auto, None, &ctx), Ok(VmmKind::GuesthouseVmm));

    // VirtIO-FS / Kosm-FS shared folder -> still eligible for GuesthouseVmm.
    let with_virtiofs = Launch {
        shared_folder: Some(SharedFolder {
            path: "/Users/me/Work".into(),
            read_only: false,
            quarantine: true,
            way: ShareWay::VirtioFs { project_files: true, cache_ms: 1000, iothread: true },
        }),
        ..base_linux.clone()
    };
    assert_eq!(
        resolve_vmm_decision_with_env(
            VmmPreference::Auto,
            None,
            &VmmRoutingContext::from_launch(&with_virtiofs, true, false)
        ),
        Ok(VmmKind::GuesthouseVmm)
    );

    // Windows -> QEMU in Auto with a clear reason note; native when explicitly requested.
    let win = Launch {
        kind: crate::launch::WINDOWS.into(),
        system_disk_virtio: false,
        tpm_state: Some("/vm/tpm".into()),
        tpm_socket: Some("/run/win/tpm.sock".into()),
        ..base_linux.clone()
    };
    let win_ctx = VmmRoutingContext::from_launch(&win, true, false);
    assert!(win_ctx.is_windows);
    assert!(!win_ctx.is_linux);
    assert!(win_ctx.has_tpm);
    assert_eq!(resolve_vmm_decision_with_env(VmmPreference::Auto, None, &win_ctx), Ok(VmmKind::Qemu));
    let win_note = win_ctx.auto_fallback_reason().expect("windows auto fallback must explain why");
    assert!(win_note.contains("windows defaults to qemu in auto mode"), "{win_note}");
    assert!(win_note.contains("GUESTHOUSE_VMM=native"), "{win_note}");
    assert_eq!(
        resolve_vmm_decision_with_env(VmmPreference::GuesthouseVmm, None, &win_ctx),
        Ok(VmmKind::GuesthouseVmm)
    );
    assert_eq!(
        resolve_vmm_decision_with_env(VmmPreference::Auto, Some(VmmPreference::GuesthouseVmm), &win_ctx),
        Ok(VmmKind::GuesthouseVmm)
    );

    // Explicit native still blocks truly unsupported features (USB host, bridged net,
    // installer ISO, legacy 9p, legacy PVG, missing native binary).
    for (blocked, expected_substr) in [
        (VmmRoutingContext { native_available: false, ..win_ctx }, "not available"),
        (VmmRoutingContext { has_usb_host: true, ..win_ctx }, "USB"),
        (VmmRoutingContext { is_bridged_net: true, ..win_ctx }, "Bridged"),
        (VmmRoutingContext { is_installer: true, ..win_ctx }, "Installer"),
        (VmmRoutingContext { has_legacy_9p_share: true, ..win_ctx }, "9p"),
        (VmmRoutingContext { has_legacy_pvg: true, ..win_ctx }, "PVG"),
    ] {
        let err = resolve_vmm_decision_with_env(VmmPreference::GuesthouseVmm, None, &blocked)
            .expect_err("unsupported feature must be rejected for explicit native");
        assert!(err.contains(expected_substr), "expected '{expected_substr}' in '{err}'");
    }

    // Bridged networking -> QEMU.
    let bridged = Launch {
        network: NetworkSettings { mode: NetworkMode::Bridged, ..Default::default() },
        ..base_linux.clone()
    };
    assert_eq!(
        resolve_vmm_decision_with_env(
            VmmPreference::Auto,
            None,
            &VmmRoutingContext::from_launch(&bridged, true, false)
        ),
        Ok(VmmKind::Qemu)
    );

    // Legacy 9p share -> QEMU.
    let nine_p = Launch {
        shared_folder: Some(SharedFolder {
            path: "/Users/me/Work".into(),
            read_only: true,
            quarantine: false,
            way: ShareWay::Virtio9p { mount_tag: "guesthouse-share".into() },
        }),
        ..base_linux.clone()
    };
    assert_eq!(
        resolve_vmm_decision_with_env(
            VmmPreference::Auto,
            None,
            &VmmRoutingContext::from_launch(&nine_p, true, false)
        ),
        Ok(VmmKind::Qemu)
    );

    // Installer ISO, CD-ROM disc, USB host, manual Linux, TPM, read-only/NVMe extra disks,
    // binary missing -> QEMU in Auto.
    use crate::extra_disks::DiskController;
    use crate::launch::ExtraDiskLaunch;
    let ro_extra = Launch {
        extra_disks: vec![ExtraDiskLaunch {
            path: "/vm/ro.img".into(),
            read_only: true,
            controller: DiskController::VirtioBlk,
        }],
        ..base_linux.clone()
    };
    let nvme_extra = Launch {
        extra_disks: vec![ExtraDiskLaunch {
            path: "/vm/data.img".into(),
            read_only: false,
            controller: DiskController::Nvme,
        }],
        ..base_linux.clone()
    };
    let virtio_rw_extra = Launch {
        extra_disks: vec![ExtraDiskLaunch {
            path: "/vm/rw.img".into(),
            read_only: false,
            controller: DiskController::VirtioBlk,
        }],
        ..base_linux.clone()
    };
    // Writable virtio-blk extra disk remains eligible for Auto native.
    assert_eq!(
        resolve_vmm_decision_with_env(
            VmmPreference::Auto,
            None,
            &VmmRoutingContext::from_launch(&virtio_rw_extra, true, false)
        ),
        Ok(VmmKind::GuesthouseVmm)
    );
    // Writable NVMe extra disk falls back in Auto, but remains allowed for explicit native.
    let nvme_extra_ctx = VmmRoutingContext::from_launch(&nvme_extra, true, false);
    assert_eq!(resolve_vmm_decision_with_env(VmmPreference::Auto, None, &nvme_extra_ctx), Ok(VmmKind::Qemu));
    assert_eq!(
        resolve_vmm_decision_with_env(VmmPreference::GuesthouseVmm, None, &nvme_extra_ctx),
        Ok(VmmKind::GuesthouseVmm)
    );
    // Read-only extra disk falls back in Auto AND is blocked for explicit native.
    let ro_extra_ctx = VmmRoutingContext::from_launch(&ro_extra, true, false);
    assert_eq!(resolve_vmm_decision_with_env(VmmPreference::Auto, None, &ro_extra_ctx), Ok(VmmKind::Qemu));
    assert!(resolve_vmm_decision_with_env(VmmPreference::GuesthouseVmm, None, &ro_extra_ctx).is_err());

    for (launch_case, has_usb, native_avail) in [
        (Launch { installer: Some("/iso/fed.iso".into()), ..base_linux.clone() }, false, true),
        (Launch { disc: Some("/iso/data.iso".into()), ..base_linux.clone() }, false, true),
        (Launch { manual_linux: true, ..base_linux.clone() }, false, true),
        (Launch { tpm_socket: Some("/run/fed/swtpm.sock".into()), ..base_linux.clone() }, false, true),
        (ro_extra, false, true),
        (nvme_extra, false, true),
        (base_linux.clone(), true, true),
        (base_linux, false, false),
    ] {
        let ctx = VmmRoutingContext::from_launch(&launch_case, native_avail, has_usb);
        assert_eq!(resolve_vmm_decision_with_env(VmmPreference::Auto, None, &ctx), Ok(VmmKind::Qemu));
    }
}

#[test]
fn find_native_vmm_binary_prefers_env_then_qemu_sibling_then_bundle() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let env_dir = dir.path().join("env");
    let qemu_dir = dir.path().join("qemu");
    let bundle_macos = dir.path().join("Guesthouse.app/Contents/MacOS");
    let bundle_helpers = dir.path().join("Guesthouse.app/Contents/Helpers");
    for d in [&env_dir, &qemu_dir, &bundle_macos, &bundle_helpers] {
        fs::create_dir_all(d).unwrap();
    }
    let make_exec = |p: &Path| {
        fs::write(p, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(p, fs::Permissions::from_mode(0o755)).unwrap();
    };
    let env_bin = env_dir.join("custom-vmm");
    let qemu_bin = qemu_dir.join("qemu-system-aarch64");
    let sibling_vmm = qemu_dir.join("guesthouse-vmm");
    let agent_exe = bundle_macos.join("guesthouse-agent");
    let bundled_vmm = bundle_helpers.join("guesthouse-vmm");
    make_exec(&qemu_bin);
    make_exec(&agent_exe);

    // Missing everywhere -> None (Auto cleanly falls back to QEMU).
    assert_eq!(find_native_vmm_binary_in(None, Some(&qemu_bin), Some(&agent_exe), false), None);

    // Non-executable placeholder is ignored so Auto falls back to QEMU instead of EACCES.
    fs::write(&bundled_vmm, b"not-executable").unwrap();
    fs::set_permissions(&bundled_vmm, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(find_native_vmm_binary_in(None, Some(&qemu_bin), Some(&agent_exe), false), None);
    assert!(!NativeBackend::is_available(Some(&bundled_vmm)));

    // App bundle helper discovered via Contents/MacOS/guesthouse-agent once executable.
    make_exec(&bundled_vmm);
    assert!(NativeBackend::is_available(Some(&bundled_vmm)));
    assert_eq!(
        find_native_vmm_binary_in(None, Some(&qemu_bin), Some(&agent_exe), false),
        Some(bundled_vmm.clone())
    );

    // Sibling next to qemu-system-aarch64 takes precedence over bundle.
    make_exec(&sibling_vmm);
    assert_eq!(
        find_native_vmm_binary_in(None, Some(&qemu_bin), Some(&agent_exe), false),
        Some(sibling_vmm.clone())
    );

    // Explicit GUESTHOUSE_VMM_BIN overrides everything.
    make_exec(&env_bin);
    assert_eq!(
        find_native_vmm_binary_in(Some(&env_bin), Some(&qemu_bin), Some(&agent_exe), false),
        Some(env_bin)
    );
}

#[test]
fn live_pid_recognizes_vmm_pid_with_responsive_vmm_sock_and_rejects_stale_vmm_pid() {
    use std::io::{BufRead, BufReader, Write};
    use std::thread;

    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let run = dir.path();

    // Stale vmm.pid without a live vmm.sock is NOT treated as running.
    fs::write(run.join(NATIVE_PID_FILE), format!("{}\n", std::process::id())).unwrap();
    assert_eq!(live_pid(run), None);

    // Bind a responsive vmm.sock alongside vmm.pid -> detected as alive.
    let listener = UnixListener::bind(run.join(NATIVE_CONTROL_SOCKET)).unwrap();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut line = String::new();
        BufReader::new(stream.try_clone().unwrap()).read_line(&mut line).unwrap();
        writeln!(stream, r#"{{"ok":true,"running":true}}"#).unwrap();
    });
    let found = live_pid(run).expect("live native VM should be detected");
    assert_eq!(found.pid, std::process::id() as i32);
    server.join().unwrap();
}

#[test]
fn detect_kind_prefers_marker_then_socket_then_pid_and_defaults_to_qemu() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let run = dir.path();
    assert_eq!(detect_kind(run), VmmKind::Qemu);
    assert_eq!(control_socket_for_run_dir(run), run.join("qmp.sock"));

    // Presence of vmm.sock without qmp.sock selects native.
    let _vmm_listener = UnixListener::bind(run.join("vmm.sock")).unwrap();
    assert_eq!(detect_kind(run), VmmKind::GuesthouseVmm);
    assert_eq!(control_socket_for_run_dir(run), run.join("vmm.sock"));

    // Presence of qmp.sock takes precedence over vmm.sock when there is no marker.
    let _qmp_listener = UnixListener::bind(run.join("qmp.sock")).unwrap();
    assert_eq!(detect_kind(run), VmmKind::Qemu);

    // Explicit backend marker overrides both sockets.
    fs::write(run.join(BACKEND_MARKER_FILE), "guesthouse-vmm\n").unwrap();
    assert_eq!(detect_kind(run), VmmKind::GuesthouseVmm);
    fs::write(run.join(BACKEND_MARKER_FILE), "qemu\n").unwrap();
    assert_eq!(detect_kind(run), VmmKind::Qemu);
}

#[test]
fn kind_for_socket_distinguishes_vmm_sock_from_qmp() {
    assert_eq!(kind_for_socket(Path::new("/tmp/run/vmm.sock")), VmmKind::GuesthouseVmm);
    assert_eq!(kind_for_socket(Path::new("/tmp/run/qmp.sock")), VmmKind::Qemu);
    assert_eq!(kind_for_socket(Path::new("/tmp/run/custom.sock")), VmmKind::Qemu);
}
