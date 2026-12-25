// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
use super::*;
use crate::launch::{self, DiskFlush, KosmBusServices, Launch, ShareWay, SharedFolder};

#[path = "control_tests.rs"]
mod control_tests;

fn linux_desktop_launch() -> Launch {
    use crate::extra_disks::DiskController;
    use crate::launch::ExtraDiskLaunch;
    use crate::network::{NetworkMode, NetworkSettings, PortForward, Protocol};

    Launch {
        kind: launch::LINUX.into(),
        scale: 2,
        keyboard: Some("de".into()),
        sound: true,
        sound_on: true,
        tso: true,
        large_mtu: true,
        memory_give_back: true,
        nested: false,
        host_swap_mb: 2048,
        kosm_input: false,
        kosm_bus: true,
        kosm_bus_services: KosmBusServices { input: true, stream: true, fs: true, net: true, audio: true },
        kosm_fs_bin: Some("/helpers/guesthouse-fsd".into()),
        kosm_rom: Some("/fw/kosmfb.rom".into()),
        hostmem_mb: 0,
        cores: 6,
        memory_mb: 8192,
        disk: "/vm/disk.img".into(),
        disk_flush: DiskFlush::Full,
        system_disk_virtio: true,
        firmware_code: "/fw/edk2-aarch64-code.fd".into(),
        firmware_vars: "/vm/vars.fd".into(),
        stick: None,
        manual_linux: false,
        disk_first: false,
        installer: None,
        disc: None,
        answer_disc: None,
        installer_boot: None,
        modes: vec!["1920x1080@60".into()],
        frame_name: "guesthouse.fed".into(),
        run_dir: "/s/Run/fed".into(),
        control_socket: "/s/Run/fed/vmm.sock".into(),
        input_socket: "/s/Run/fed/input.sock".into(),
        remote_socket: "/s/Run/fed/remote.sock".into(),
        clipboard_socket: "/s/Run/fed/clip.sock".into(),
        guest_agent_socket: "/s/Run/fed/agent.sock".into(),
        app_windows_socket: None,
        host_socket: "/s/Run/fed/host.sock".into(),
        host_control: "/s/Run/fed/control.sock".into(),
        shared_folder: Some(SharedFolder {
            path: PathBuf::from("/Users/alex/Work"),
            read_only: false,
            quarantine: true,
            way: ShareWay::VirtioFs { project_files: true, cache_ms: 1000, iothread: true },
        }),
        extra_disks: vec![
            ExtraDiskLaunch {
                path: "/vm/data1.img".into(),
                read_only: false,
                controller: DiskController::VirtioBlk,
            },
            ExtraDiskLaunch {
                path: "/vm/data2.img".into(),
                read_only: true,
                controller: DiskController::Nvme,
            },
        ],
        network: NetworkSettings {
            mode: NetworkMode::Nat,
            mac: Some("52:54:00:ab:cd:ef".into()),
            forwards: vec![
                PortForward { protocol: Protocol::Tcp, host: 2222, guest: 22 },
                PortForward { protocol: Protocol::Udp, host: 5353, guest: 5353 },
            ],
            bridge_interface: None,
        },
        tpm_state: None,
        tpm_socket: None,
        secure_boot: false,
        vmm: super::super::VmmPreference::Auto,
    }
}

fn flag_values<'a>(args: &'a [String], flag: &str) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 1 < args.len() {
        if args[i] == flag {
            out.push(args[i + 1].as_str());
            i += 2;
        } else {
            i += 1;
        }
    }
    out
}

fn assert_no_duplicate_flags(args: &[String]) {
    assert_eq!(args.len() % 2, 0, "all flags take one value: {args:?}");
    let repeatable = ["--disk", "--disk-spec", "--hostfwd", "--fw-cfg", "--net-guestfwd", "--smbios-oem"];
    let mut seen = std::collections::HashSet::new();
    for pair in args.as_chunks::<2>().0 {
        if !repeatable.contains(&pair[0].as_str()) {
            assert!(seen.insert(pair[0].as_str()), "duplicate flag {}: {args:?}", pair[0]);
        }
    }
}

fn assert_flags(args: &[String], expected: &str) {
    for spec in expected.split_whitespace() {
        let (flag, val) = spec.split_once('=').expect("flag=val");
        assert_eq!(flag_values(args, flag), [val], "flag {flag} in {args:?}");
    }
}

fn assert_absent(args: &[String], flags: &[&str]) {
    for &flag in flags {
        assert!(flag_values(args, flag).is_empty(), "unexpected {flag} in {args:?}");
    }
}

fn env_32g(helpers: NativeHelperSockets<'_>) -> NativeArgsEnv<'_> {
    NativeArgsEnv { host_ram_mb: 32 * 1024, helpers, ..Default::default() }
}

#[test]
fn command_args_emits_full_linux_desktop_kosm_bus_pvg_balloon_and_ram_swap_contract() {
    let launch = linux_desktop_launch();
    let run_dir = Path::new("/s/Run/fed");
    let fsd = Path::new("/helpers/guesthouse-fsd");
    let all = KosmBusServices { input: true, stream: true, fs: true, net: true, audio: true };

    // 16 GiB Mac guardrail caps auto BAR 2 hostmem to 1024 MiB.
    let args =
        command_args_with_host_ram(&launch, run_dir, Some(fsd), all, launch::COMPACT_HOST_RAM_MB, None);
    assert_no_duplicate_flags(&args);
    assert_flags(
        &args,
        "--guest=linux --acpi=0 --smbios=1 --run-dir=/s/Run/fed --cpus=6 --memory-mb=8192 \
         --code=/fw/edk2-aarch64-code.fd --vars=/vm/vars.fd --disk-controller=virtio --disk-serial=win0 \
         --disk-queues=4 --disk-flush=full --disk-nocache=0 --ram-swap-mb=2048 --mac=52:54:00:ab:cd:ef \
         --mtu=32768 --tso=1 --balloon=1 --console-log=/s/Run/fed/serial.log \
         --vmm-sock=/s/Run/fed/vmm.sock --pid-file=/s/Run/fed/vmm.pid --pvg-slot=0x10 \
         --pvg-socket=/s/Run/fed/host.sock --pvg-rom=/fw/kosmfb.rom --pvg-hostmem-mb=1024 \
         --pvg-kosm-only=1 --kosm-bus=input+stream+fs+net+audio --fs-path=/Users/alex/Work \
         --fs-bin=/helpers/guesthouse-fsd --fs-tag=guesthouse-fs --fs-writable=1 --fs-project=1 \
         --fs-noflush=0 --fs-quarantine=1 --fs-cache-ms=1000 --net-queues=2 --net-host-loopback=0 \
         --audio-rate=48000 --audio-channels=2 --audio-volume=204 --audio-muted=0 --audio-capture=1",
    );
    assert_absent(&args, &["--smbios-oem", "--tpm-socket", "--tpm-builtin", "--net-guestfwd", "--nested"]);
    assert_eq!(flag_values(&args, "--disk"), ["/vm/disk.img", "/vm/data1.img"]);
    assert_eq!(
        flag_values(&args, "--disk-spec"),
        [r#"{"path":"/vm/data2.img","read_only":true,"controller":"nvme","serial":"extra2"}"#]
    );
    assert_eq!(flag_values(&args, "--hostfwd"), ["tcp:2222:22", "udp:5353:5353"]);
    assert_eq!(
        flag_values(&args, "--fw-cfg"),
        [
            "opt/com.ruxn.guesthouse/scale=2",
            "opt/com.ruxn.guesthouse/keyboard=de",
            "opt/com.ruxn.guesthouse/tso=1",
            "opt/com.ruxn.guesthouse/graphics=kosm",
            "opt/com.ruxn.guesthouse/share=guesthouse-fs-rw",
        ]
    );

    // 32 GiB Mac keeps full 2048 MiB BAR 2 hostmem.
    let args_32g = command_args_with_host_ram(&launch, run_dir, Some(fsd), all, 32 * 1024, None);
    assert_eq!(flag_values(&args_32g, "--pvg-hostmem-mb"), ["2048"]);
}

#[test]
fn command_args_handles_optional_fields_virtio_net_fallback_and_webdav_guestfwd() {
    let mut minimal = Launch {
        cores: 2,
        keyboard: None,
        tso: false,
        memory_give_back: false,
        host_swap_mb: 0,
        sound: false,
        disk_flush: DiskFlush::Fsync,
        extra_disks: vec![],
        shared_folder: None,
        kosm_rom: None,
        hostmem_mb: 512,
        ..linux_desktop_launch()
    };
    minimal.network.mac = None;
    minimal.network.forwards.clear();

    let default_svc = KosmBusServices::default(); // input+stream only
    let args = NativeLaunch::new(&minimal, Path::new("/tmp/run"), None, default_svc).build_args();
    assert_flags(
        &args,
        "--disk=/vm/disk.img --disk-queues=2 --disk-flush=barrier --mtu=1500 --tso=0 --balloon=0 \
         --pvg-socket=/tmp/run/host.sock --pvg-hostmem-mb=512 --kosm-bus=input+stream",
    );
    assert_eq!(flag_values(&args, "--mac"), [crate::network::DEFAULT_MAC]);
    assert_absent(
        &args,
        &["--ram-swap-mb", "--hostfwd", "--pvg-rom", "--fs-path", "--net-queues", "--audio-rate"],
    );
    assert_eq!(
        flag_values(&args, "--fw-cfg"),
        ["opt/com.ruxn.guesthouse/scale=2", "opt/com.ruxn.guesthouse/graphics=kosm"]
    );

    // Headless launch (empty host_socket) omits all --pvg-* flags and graphics fw_cfg.
    let headless = Launch { host_socket: PathBuf::new(), disk_flush: DiskFlush::None, ..minimal.clone() };
    let h_args = command_args(&headless, Path::new("/tmp/run"), None, default_svc);
    assert_eq!(flag_values(&h_args, "--disk-flush"), ["none"]);
    assert_absent(&h_args, &["--pvg-socket", "--pvg-hostmem-mb", "--pvg-kosm-only"]);
    assert_eq!(flag_values(&h_args, "--fw-cfg"), ["opt/com.ruxn.guesthouse/scale=2"]);

    // WebDAV socket share emits --net-guestfwd once both over virtio-net-pci (kosm_net_active=false)
    // and over Kosm-Net (kosm_net_active=true), with zero duplication.
    let with_webdav = Launch {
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
        ..minimal
    };
    let virtio_webdav = command_args(&with_webdav, Path::new("/tmp/run"), None, default_svc);
    assert_flags(
        &virtio_webdav,
        "--kosm-bus=input+stream --mtu=1500 --net-guestfwd=10.0.2.4:80:/tmp/run/share.sock",
    );

    let net_svc = KosmBusServices { input: true, stream: true, fs: false, net: true, audio: false };
    let w_args = command_args(&with_webdav, Path::new("/tmp/run"), None, net_svc);
    assert_flags(
        &w_args,
        "--kosm-bus=input+stream+net --mtu=32768 --net-guestfwd=10.0.2.4:80:/tmp/run/share.sock",
    );
}

#[test]
fn command_args_emits_full_windows_11_arm64_contract() {
    use crate::extra_disks::DiskController;
    use crate::launch::ExtraDiskLaunch;
    use crate::network::{NetworkMode, NetworkSettings, PortForward, Protocol};

    let win = Launch {
        kind: launch::WINDOWS.into(),
        keyboard: None,
        tso: false,
        large_mtu: false,
        memory_give_back: false,
        host_swap_mb: 0,
        kosm_bus_services: KosmBusServices::default(),
        kosm_fs_bin: None,
        cores: 4,
        disk: "/vm/win11/disk.img".into(),
        disk_flush: DiskFlush::Fsync,
        system_disk_virtio: false,
        firmware_code: "/fw/edk2-aarch64-secure-code.fd".into(),
        firmware_vars: "/vm/win11/vars.fd".into(),
        frame_name: "guesthouse.win11".into(),
        run_dir: "/s/Run/win11".into(),
        control_socket: "/s/Run/win11/vmm.sock".into(),
        host_socket: "/s/Run/win11/host.sock".into(),
        host_control: "/s/Run/win11/control.sock".into(),
        shared_folder: None,
        extra_disks: vec![ExtraDiskLaunch {
            path: "/vm/win11/games.img".into(),
            read_only: false,
            controller: DiskController::Nvme,
        }],
        network: NetworkSettings {
            mode: NetworkMode::Nat,
            mac: Some("52:54:00:11:22:33".into()),
            forwards: vec![PortForward { protocol: Protocol::Tcp, host: 3389, guest: 3389 }],
            bridge_interface: None,
        },
        tpm_state: Some("/vm/win11/tpm".into()),
        tpm_socket: Some("/s/Run/win11/tpm.sock".into()),
        secure_boot: true,
        vmm: super::super::VmmPreference::GuesthouseVmm,
        ..linux_desktop_launch()
    };

    let run_dir = Path::new("/s/Run/win11");
    let svc = KosmBusServices::default(); // input+stream
    let args = command_args_with_env(&win, run_dir, None, svc, env_32g(Default::default()));
    assert_no_duplicate_flags(&args);
    assert_flags(
        &args,
        "--guest=windows --acpi=1 --smbios=1 --disk=/vm/win11/disk.img --disk-controller=nvme \
         --disk-serial=win0 --disk-queues=4 --pvg-slot=0x06 --pvg-socket=/s/Run/win11/host.sock \
         --pvg-rom=/fw/kosmfb.rom --pvg-hostmem-mb=0 --pvg-kosm-only=1 \
         --tpm-socket=/s/Run/win11/tpm.sock --kosm-bus=input+stream --hostfwd=tcp:3389:3389 \
         --tso=0 --balloon=0",
    );
    assert_eq!(
        flag_values(&args, "--disk-spec"),
        [r#"{"path":"/vm/win11/games.img","read_only":false,"controller":"nvme","serial":"extra1"}"#]
    );
    assert_absent(&args, &["--smbios-oem", "--tpm-builtin", "--ram-swap-mb", "--fw-cfg"]);

    // Opt-in Windows TSO emits `--tso=1` without Linux FEX `--fw-cfg` entries.
    let tso_win = Launch { tso: true, ..win.clone() };
    let tso_args = command_args_with_env(&tso_win, run_dir, None, svc, env_32g(Default::default()));
    assert_flags(&tso_args, "--guest=windows --tso=1 --balloon=0");
    assert_absent(&tso_args, &["--fw-cfg"]);

    // Builtin TPM override switches from --tpm-socket to --tpm-builtin 1.
    let builtin_args = command_args_with_env(
        &win,
        run_dir,
        None,
        svc,
        NativeArgsEnv { host_ram_mb: 32 * 1024, tpm_builtin_env: Some("1"), ..Default::default() },
    );
    assert_eq!(flag_values(&builtin_args, "--tpm-builtin"), ["1"]);
    assert!(flag_values(&builtin_args, "--tpm-socket").is_empty());

    // Offline mode (`NetworkMode::None`) emits `--no-net 1` and omits NIC/forwarding flags.
    let mut offline_win = win.clone();
    offline_win.network.mode = NetworkMode::None;
    let offline_args = command_args_with_env(
        &offline_win,
        run_dir,
        None,
        KosmBusServices { input: true, stream: true, fs: false, net: true, audio: false },
        NativeArgsEnv { host_ram_mb: 32 * 1024, ..Default::default() },
    );
    assert_eq!(offline_args.len() % 2, 0, "all flags take one value: {offline_args:?}");
    assert_eq!(flag_values(&offline_args, "--no-net"), ["1"]);
    assert_eq!(flag_values(&offline_args, "--kosm-bus"), ["input+stream"]);
    assert!(flag_values(&offline_args, "--mac").is_empty());
    assert!(flag_values(&offline_args, "--hostfwd").is_empty());
    assert!(flag_values(&offline_args, "--mtu").is_empty());

    // NativeLaunch::command_args matches command_args().
    assert_eq!(
        NativeLaunch::new(&win, run_dir, None, svc).command_args(),
        command_args(&win, run_dir, None, svc)
    );
}

#[test]
fn command_args_handles_linux_nvme_acpi_override_nocloud_smbios_and_kosm_bus_policy() {
    let mut lin = linux_desktop_launch();
    lin.system_disk_virtio = false;
    lin.answer_disc = Some("/vm/seed.iso".into());
    lin.manual_linux = false;

    let run_dir = Path::new("/s/Run/fed");
    let svc = KosmBusServices::default();

    // Linux with !system_disk_virtio uses NVMe, --pvg-slot 0x10, --acpi 0 by default,
    // and emits NoCloud SMBIOS OEM string when answer_disc is attached.
    let args = command_args_with_env(
        &lin,
        run_dir,
        None,
        svc,
        NativeArgsEnv { host_ram_mb: 32 * 1024, ..Default::default() },
    );
    assert_eq!(flag_values(&args, "--guest"), ["linux"]);
    assert_eq!(flag_values(&args, "--acpi"), ["0"]);
    assert_eq!(flag_values(&args, "--smbios"), ["1"]);
    assert_eq!(flag_values(&args, "--smbios-oem"), ["ds=nocloud"]);
    // A cloud image's answers are a disk, there before cloud-init looks for them, not a USB disc.
    let answers: serde_json::Value =
        serde_json::from_str(flag_values(&args, "--disk-spec").last().unwrap()).unwrap();
    assert_eq!(
        answers,
        json!({"path": "/vm/seed.iso", "read_only": true, "controller": "virtio-blk", "serial": "answers"})
    );
    assert_absent(&args, &["--answer-disc"]);
    assert_eq!(flag_values(&args, "--disk-controller"), ["nvme"]);
    assert_eq!(flag_values(&args, "--pvg-slot"), ["0x10"]);

    // GUESTHOUSE_VMM_ACPI=1 enables ACPI for Linux testing.
    let acpi_args = command_args_with_env(
        &lin,
        run_dir,
        None,
        svc,
        NativeArgsEnv { host_ram_mb: 32 * 1024, acpi_env: Some("1"), ..Default::default() },
    );
    assert_eq!(flag_values(&acpi_args, "--guest"), ["linux"]);
    assert_eq!(flag_values(&acpi_args, "--acpi"), ["1"]);

    // Manual Linux install omits NoCloud SMBIOS OEM string and uses --serial-sock instead of --console-log.
    let manual = Launch { manual_linux: true, ..lin };
    let manual_args = command_args_with_env(
        &manual,
        run_dir,
        None,
        svc,
        NativeArgsEnv { host_ram_mb: 32 * 1024, ..Default::default() },
    );
    assert!(flag_values(&manual_args, "--smbios-oem").is_empty());
    assert_eq!(flag_values(&manual_args, "--serial-sock"), ["/s/Run/fed/serial.sock"]);
    assert!(flag_values(&manual_args, "--console-log").is_empty());

    // Native Kosm-Bus defaults on for Linux and Windows, honors opt-out, off for unknown kinds.
    assert!(kosm_bus_for_with_override(launch::LINUX, None));
    assert!(kosm_bus_for_with_override(launch::WINDOWS, None));
    assert!(kosm_bus_for_with_override(launch::WINDOWS, Some("1")));
    assert!(!kosm_bus_for_with_override(launch::WINDOWS, Some("0")));
    assert!(!kosm_bus_for_with_override(launch::LINUX, Some("false")));
    assert!(!kosm_bus_for_with_override("freebsd", None));
}

#[test]
fn command_args_emits_no_net_for_offline_network_mode_and_omits_all_net_flags() {
    use crate::network::{NetworkMode, NetworkSettings, PortForward, Protocol};

    let all = KosmBusServices { input: true, stream: true, fs: false, net: true, audio: false };
    for kind in [launch::LINUX, launch::WINDOWS] {
        let mut offline = linux_desktop_launch();
        offline.kind = kind.into();
        offline.shared_folder = None;
        offline.network = NetworkSettings {
            mode: NetworkMode::None,
            mac: Some("52:54:00:aa:bb:cc".into()),
            forwards: vec![PortForward { protocol: Protocol::Tcp, host: 2222, guest: 22 }],
            bridge_interface: None,
        };

        let args = command_args_with_env(
            &offline,
            Path::new("/s/Run/offline"),
            None,
            all,
            NativeArgsEnv { host_ram_mb: 32 * 1024, ..Default::default() },
        );

        assert_eq!(args.len() % 2, 0, "{kind}: all flags take one value: {args:?}");
        assert_eq!(flag_values(&args, "--no-net"), ["1"], "{kind}: missing --no-net 1 in {args:?}");
        for forbidden in
            ["--mac", "--hostfwd", "--mtu", "--net-queues", "--net-host-loopback", "--net-guestfwd"]
        {
            assert!(
                !args.iter().any(|a| a == forbidden),
                "{kind}: unexpected {forbidden} in offline args {args:?}"
            );
        }
        assert_eq!(flag_values(&args, "--kosm-bus"), ["input+stream"]);
    }
}

#[test]
fn command_args_emits_disk_spec_for_ro_virtio_rw_nvme_ro_nvme_and_special_paths() {
    use crate::extra_disks::DiskController;
    use crate::launch::ExtraDiskLaunch;

    let mut launch = linux_desktop_launch();
    let disk = |path: &str, read_only: bool, controller: DiskController| ExtraDiskLaunch {
        path: path.into(),
        read_only,
        controller,
    };
    launch.extra_disks = vec![
        disk("/vm/simple rw.img", false, DiskController::VirtioBlk),
        disk("/vm/My Disks, Archive/read \"only\".img", true, DiskController::VirtioBlk),
        disk("/vm/My Disks, Fast/rw nvme.img", false, DiskController::Nvme),
        disk("/vm/My Disks, Iso/ro nvme.img", true, DiskController::Nvme),
    ];

    let args = command_args_with_env(
        &launch,
        Path::new("/s/Run/fed"),
        None,
        KosmBusServices::default(),
        NativeArgsEnv { host_ram_mb: 32 * 1024, ..Default::default() },
    );
    assert_eq!(args.len() % 2, 0, "all flags take one value: {args:?}");

    // Primary disk and simple RW virtio-blk stay on --disk.
    assert_eq!(flag_values(&args, "--disk"), ["/vm/disk.img", "/vm/simple rw.img"]);

    // RO virtio-blk, RW NVMe, and RO NVMe use JSON-encoded --disk-spec preserving serials and special characters.
    let specs: Vec<Value> = flag_values(&args, "--disk-spec")
        .into_iter()
        .map(|raw| serde_json::from_str(raw).unwrap_or_else(|e| panic!("invalid JSON {raw}: {e}")))
        .collect();
    assert_eq!(
        specs,
        vec![
            json!({"path": "/vm/My Disks, Archive/read \"only\".img", "read_only": true, "controller": "virtio-blk", "serial": "extra2"}),
            json!({"path": "/vm/My Disks, Fast/rw nvme.img", "read_only": false, "controller": "nvme", "serial": "extra3"}),
            json!({"path": "/vm/My Disks, Iso/ro nvme.img", "read_only": true, "controller": "nvme", "serial": "extra4"}),
        ]
    );

    // VirtioBlkIoThread RW stays on --disk; VirtioBlkIoThread RO emits controller "virtio-blk".
    launch.extra_disks = vec![
        disk("/vm/iothread-rw.img", false, DiskController::VirtioBlkIoThread),
        disk("/vm/iothread, ro.img", true, DiskController::VirtioBlkIoThread),
    ];
    let io_args = command_args_with_env(
        &launch,
        Path::new("/s/Run/fed"),
        None,
        KosmBusServices::default(),
        env_32g(Default::default()),
    );
    assert_eq!(flag_values(&io_args, "--disk"), ["/vm/disk.img", "/vm/iothread-rw.img"]);
    let io_specs: Vec<Value> = flag_values(&io_args, "--disk-spec")
        .into_iter()
        .map(|raw| serde_json::from_str(raw).unwrap())
        .collect();
    assert_eq!(
        io_specs,
        vec![
            json!({"path": "/vm/iothread, ro.img", "read_only": true, "controller": "virtio-blk", "serial": "extra2"})
        ]
    );
}

#[test]
fn command_args_emits_cdrom_answer_disc_boot_order_kernel_stick_serial_sock_and_win_webdav() {
    use crate::launch::InstallerBoot;

    let run_dir = Path::new("/s/Run/vm");
    let svc = KosmBusServices::default();
    let env = env_32g(Default::default());

    // 1. User removable CD (`disc`) emits --cdrom without --boot-order cd,hd.
    let user_disc = Launch {
        extra_disks: vec![],
        disc: Some("/iso/data.iso".into()),
        stick: Some("/vm/stick.img".into()),
        ..linux_desktop_launch()
    };
    let disc_args = command_args_with_env(&user_disc, run_dir, None, svc, env);
    assert_flags(&disc_args, "--cdrom=/iso/data.iso --console-log=/s/Run/vm/serial.log");
    assert_absent(&disc_args, &["--boot-order", "--answer-disc", "--serial-sock"]);
    let lin_stick: Value = serde_json::from_str(flag_values(&disc_args, "--disk-spec")[0]).unwrap();
    assert_eq!(
        lin_stick,
        json!({"path": "/vm/stick.img", "read_only": false, "controller": "virtio-blk", "serial": "stick"})
    );

    // 2. Installer ISO takes Port 0 ahead of disc and emits --boot-order cd,hd (without installer_boot).
    let manual_iso = Launch { manual_linux: true, installer: Some("/iso/custom.iso".into()), ..user_disc };
    let manual_args = command_args_with_env(&manual_iso, run_dir, None, svc, env);
    assert_flags(
        &manual_args,
        "--cdrom=/iso/custom.iso --boot-order=cd,hd --serial-sock=/s/Run/vm/serial.sock",
    );
    assert_absent(&manual_args, &["--console-log"]);
    // Its guest restarts, and may have been installed by now.
    let restarted = Launch { disk_first: true, ..manual_iso };
    let restarted_args = command_args_with_env(&restarted, run_dir, None, svc, env);
    assert_flags(&restarted_args, "--cdrom=/iso/custom.iso --boot-order=hd,cd");

    // 3. Ubuntu direct kernel boot emits --kernel, --initrd, --append, --cdrom, --answer-disc,
    //    and omits --boot-order cd,hd; empty command_line omits --append.
    let mut ubuntu = Launch {
        extra_disks: vec![],
        installer: Some("/iso/ubuntu.iso".into()),
        answer_disc: Some("/vm/answers.iso".into()),
        installer_boot: Some(InstallerBoot {
            kernel: "/vm/installer-boot/vmlinuz".into(),
            initrd: "/vm/installer-boot/initrd".into(),
            command_line: "autoinstall ds=nocloud".into(),
        }),
        ..linux_desktop_launch()
    };
    let ub_args = command_args_with_env(&ubuntu, run_dir, None, svc, env);
    assert_flags(
        &ub_args,
        "--cdrom=/iso/ubuntu.iso --answer-disc=/vm/answers.iso --kernel=/vm/installer-boot/vmlinuz \
         --initrd=/vm/installer-boot/initrd --smbios-oem=ds=nocloud",
    );
    assert_eq!(flag_values(&ub_args, "--append"), ["autoinstall ds=nocloud"]);
    assert_absent(&ub_args, &["--boot-order"]);

    ubuntu.installer_boot.as_mut().unwrap().command_line.clear();
    assert_absent(&command_args_with_env(&ubuntu, run_dir, None, svc, env), &["--append"]);

    // 4. Windows Express/WebDAV emits --usb-stick (not NVMe --disk-spec), --cdrom, --answer-disc,
    //    --boot-order cd,hd, and single --net-guestfwd over virtio-net-pci (kosm_net_active=false)
    //    as well as without duplication when kosm_net_active=true.
    let win = Launch {
        kind: launch::WINDOWS.into(),
        system_disk_virtio: false,
        extra_disks: vec![],
        installer: Some("/iso/win11.iso".into()),
        answer_disc: Some("/vm/answers.iso".into()),
        stick: Some("/vm/win-stick.img".into()),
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
        ..linux_desktop_launch()
    };
    let win_args = command_args_with_env(&win, run_dir, None, svc, env);
    assert_flags(
        &win_args,
        "--cdrom=/iso/win11.iso --answer-disc=/vm/answers.iso --boot-order=cd,hd \
         --usb-stick=/vm/win-stick.img --xhci=1 \
         --net-guestfwd=10.0.2.4:80:/s/Run/vm/share.sock",
    );
    assert_absent(&win_args, &["--smbios-oem", "--disk-spec"]);

    let net_svc = KosmBusServices { input: true, stream: true, fs: false, net: true, audio: false };
    let win_knet_args = command_args_with_env(&win, run_dir, None, net_svc, env);
    assert_eq!(flag_values(&win_knet_args, "--net-guestfwd"), ["10.0.2.4:80:/s/Run/vm/share.sock"]);
}

#[test]
fn command_args_with_helpers_emits_supervisor_and_helper_sockets() {
    let launch = Launch {
        shared_folder: Some(SharedFolder {
            path: PathBuf::from("/Users/alex/Shared"),
            read_only: false,
            quarantine: true,
            way: ShareWay::VirtioFs { project_files: false, cache_ms: 5000, iothread: false },
        }),
        sound: true,
        ..linux_desktop_launch()
    };
    let svc = KosmBusServices { input: true, stream: true, fs: true, net: true, audio: true };
    let run_dir = Path::new("/s/Run/vm");
    let helpers = NativeHelperSockets {
        fs: Some(Path::new("/s/Run/vm/fsd-sup.sock")),
        audio: Some(Path::new("/s/Run/vm/audio-sup.sock")),
        net: Some(Path::new("/s/Run/vm/net-sup.sock")),
        usb: None,
    };
    let args =
        command_args_with_helpers(&launch, run_dir, Some(Path::new("/helpers/guesthouse-fsd")), svc, helpers);
    assert_flags(
        &args,
        "--fs-supervisor-sock=/s/Run/vm/fsd-sup.sock --audio-helper-sock=/s/Run/vm/audio-sup.sock \
         --audio-capture=1 --net-helper-sock=/s/Run/vm/net-sup.sock --require-sandbox=1",
    );
    assert_absent(&args, &["--fs-path", "--fs-bin"]);
}

#[test]
fn command_args_wires_split_nat_for_default_linux_and_windows_and_gates_require_sandbox() {
    let run_dir = Path::new("/s/Run/vm");
    let net_sock = Path::new("/s/Run/vm/net-sup.sock");
    let audio_sock = Path::new("/s/Run/vm/audio-sup.sock");
    let fs_sock = Path::new("/s/Run/vm/fsd-sup.sock");
    let default_svc = KosmBusServices::default(); // input+stream (net=false, audio=false, fs=false)
    let net_only = NativeHelperSockets { net: Some(net_sock), ..Default::default() };

    // 1. Default Linux NAT (virtio-net-pci, kosm_services.net == false) with net helper emits
    //    both --net-helper-sock and --require-sandbox 1, and omits --audio-capture when audio off.
    let lin = Launch { shared_folder: None, sound: false, ..linux_desktop_launch() };
    let lin_args = command_args_with_env(&lin, run_dir, None, default_svc, env_32g(net_only));
    assert_flags(&lin_args, "--net-helper-sock=/s/Run/vm/net-sup.sock --require-sandbox=1");
    assert_absent(&lin_args, &["--audio-capture"]);

    // 2. Default Windows NAT (virtio-net-pci, kosm_services.net == false) with net helper emits
    //    both --net-helper-sock and --require-sandbox 1.
    let win = Launch { kind: launch::WINDOWS.into(), shared_folder: None, ..linux_desktop_launch() };
    let win_args = command_args_with_env(&win, run_dir, None, default_svc, env_32g(net_only));
    assert_flags(&win_args, "--net-helper-sock=/s/Run/vm/net-sup.sock --require-sandbox=1");

    // 3. When helpers are absent while NAT/audio/fs is active, --require-sandbox is omitted.
    let no_helpers = command_args(&lin, run_dir, None, default_svc);
    assert_absent(&no_helpers, &["--net-helper-sock", "--require-sandbox"]);

    // 4. Full Linux NAT + VirtIO-FS + Kosm-Audio requires all 3 helpers for --require-sandbox 1,
    //    and GUESTHOUSE_JAIL=off suppresses --require-sandbox.
    let full = linux_desktop_launch();
    let all_svc = KosmBusServices { input: true, stream: true, fs: true, net: true, audio: true };
    let all_helpers =
        NativeHelperSockets { fs: Some(fs_sock), audio: Some(audio_sock), net: Some(net_sock), usb: None };
    let covered = command_args_with_env(&full, run_dir, None, all_svc, env_32g(all_helpers));
    assert_flags(&covered, "--require-sandbox=1 --audio-capture=1");
    let jail_off = command_args_with_env(
        &full,
        run_dir,
        None,
        all_svc,
        NativeArgsEnv { jail_env: Some("off"), ..env_32g(all_helpers) },
    );
    assert_absent(&jail_off, &["--require-sandbox"]);
    for partial in [
        NativeHelperSockets { fs: None, ..all_helpers },
        NativeHelperSockets { audio: None, ..all_helpers },
        NativeHelperSockets { net: None, ..all_helpers },
    ] {
        let args = command_args_with_env(&full, run_dir, None, all_svc, env_32g(partial));
        assert_absent(&args, &["--require-sandbox"]);
    }
}

#[test]
fn command_args_emits_nested_only_when_opted_in_or_enabled_via_env() {
    let run_dir = Path::new("/s/Run/fed");
    let svc = KosmBusServices::default();
    let env = env_32g(Default::default());

    let default_lin = linux_desktop_launch();
    let default_args = command_args_with_env(&default_lin, run_dir, None, svc, env);
    assert_absent(&default_args, &["--nested"]);

    let nested_lin = Launch { nested: true, ..linux_desktop_launch() };
    let nested_args = command_args_with_env(&nested_lin, run_dir, None, svc, env);
    assert_no_duplicate_flags(&nested_args);
    assert_flags(&nested_args, "--nested=1");

    let nested_win = Launch { kind: launch::WINDOWS.into(), nested: true, ..linux_desktop_launch() };
    let win_args = command_args_with_env(&nested_win, run_dir, None, svc, env);
    assert_absent(&win_args, &["--nested"]);

    let env_enabled = command_args_with_env(
        &default_lin,
        run_dir,
        None,
        svc,
        NativeArgsEnv { nested_env: Some("1"), ..env },
    );
    assert_no_duplicate_flags(&env_enabled);
    assert_flags(&env_enabled, "--nested=1");

    let env_win = command_args_with_env(
        &nested_win,
        run_dir,
        None,
        svc,
        NativeArgsEnv { nested_env: Some("1"), ..env },
    );
    assert_flags(&env_win, "--nested=1");
}

#[test]
fn bridged_command_args_emit_mtu_1500_and_helper_without_hostfwd() {
    let mut launch = linux_desktop_launch();
    launch.network.mode = crate::network::NetworkMode::Bridged;
    launch.network.bridge_interface = Some("en0".into());
    launch.network.forwards =
        vec![crate::network::PortForward { protocol: crate::network::Protocol::Tcp, host: 2222, guest: 22 }];
    let helpers = NativeHelperSockets { net: Some(Path::new("/run/fed/net-sup.sock")), ..Default::default() };
    let svc = KosmBusServices { input: true, stream: true, fs: false, net: true, audio: false };
    let args = command_args_with_helpers(&launch, Path::new("/run/fed"), None, svc, helpers);
    assert!(args.windows(2).any(|w| w[0] == "--mtu" && w[1] == "1500"), "{args:?}");
    assert!(
        args.windows(2).any(|w| w[0] == "--net-helper-sock" && w[1] == "/run/fed/net-sup.sock"),
        "{args:?}"
    );
    assert!(!args.iter().any(|a| a == "--hostfwd" || a == "--net-guestfwd"), "{args:?}");
}
