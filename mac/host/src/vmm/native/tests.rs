// SPDX-License-Identifier: GPL-2.0-or-later
use super::*;
use crate::launch::{self, DiskFlush, KosmBusServices, Launch, ShareWay, SharedFolder};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::sync::{Arc, Mutex};
use std::thread;

#[test]
fn native_control_handles_full_json_rpc_surface_over_unix_socket() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let sock = dir.path().join("vmm.sock");
    let listener = UnixListener::bind(&sock).unwrap();

    #[derive(Default)]
    struct FakeVmmState {
        running: bool,
        level: u8,
        muted: bool,
        disc: Option<String>,
        locked: bool,
        ops: Vec<String>,
    }

    let state =
        Arc::new(Mutex::new(FakeVmmState { running: true, level: 80, muted: false, ..Default::default() }));
    let server_state = Arc::clone(&state);

    let server = thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                continue;
            }
            let req: Value = serde_json::from_str(&line).unwrap();
            let op = req["op"].as_str().unwrap_or_default().to_string();
            let mut st = server_state.lock().unwrap();
            st.ops.push(op.clone());
            let reply = match op.as_str() {
                "status" => json!({"ok": true, "running": st.running}),
                "stop" => {
                    st.running = false;
                    json!({"ok": true})
                }
                "cont" => {
                    st.running = true;
                    json!({"ok": true})
                }
                "powerdown" | "reset" => json!({"ok": true}),
                "send_key" => {
                    assert_eq!(req["qcode"], "spc");
                    json!({"ok": true})
                }
                "blockstats" => json!({"ok": true, "hd_wr_bytes": 123_456, "cd_rd_bytes": 789_012}),
                "audio_mixer" => {
                    if let Some(lvl) = req["level"].as_u64() {
                        st.level = lvl as u8;
                    }
                    if let Some(m) = req["muted"].as_bool() {
                        st.muted = m;
                    }
                    json!({"ok": true, "level": st.level, "muted": st.muted})
                }
                "disc_change" => {
                    let force = req["force"].as_bool().unwrap_or(false);
                    if st.locked && !force {
                        json!({"ok": false, "locked": true, "error": "tray is locked"})
                    } else {
                        st.disc = req["path"].as_str().map(str::to_owned);
                        json!({"ok": true})
                    }
                }
                "disc_eject" => {
                    st.locked = false;
                    st.disc = None;
                    json!({"ok": true})
                }
                "quit" => {
                    // Simulate a VMM exiting cleanly before flushing a reply.
                    drop(st);
                    return;
                }
                other => json!({"ok": false, "error": format!("unknown op: {other}")}),
            };
            drop(st);
            let _ = writeln!(stream, "{reply}");
        }
    });

    let ctrl = NativeControl::new(sock);
    ctrl.ping().unwrap();
    assert_eq!(ctrl.is_running().unwrap(), Some(true));
    assert!(matches!(ctrl.stop().unwrap(), Stop::Held));
    assert_eq!(ctrl.is_running().unwrap(), Some(false));
    ctrl.cont().unwrap();
    assert_eq!(ctrl.is_running().unwrap(), Some(true));
    ctrl.powerdown().unwrap();
    ctrl.reset().unwrap();
    ctrl.send_key("spc").unwrap();
    assert_eq!(ctrl.bytes_written().unwrap(), Some(123_456));
    assert_eq!(ctrl.disc_bytes_read().unwrap(), Some(789_012));
    assert_eq!(ctrl.audio_mixer(None).unwrap(), Output::Mixer { level: 80, muted: false });
    assert_eq!(ctrl.audio_mixer(Some((45, true))).unwrap(), Output::Mixer { level: 45, muted: true });

    ctrl.change_disc(Some("/tmp/demo.iso"), false).unwrap();
    assert_eq!(state.lock().unwrap().disc.as_deref(), Some("/tmp/demo.iso"));
    state.lock().unwrap().locked = true;
    assert_eq!(ctrl.change_disc(None, false).unwrap_err(), DISC_LOCKED);
    ctrl.ask_guest_to_eject().unwrap();
    assert_eq!(state.lock().unwrap().disc, None);

    ctrl.quit().unwrap();
    server.join().unwrap();
    let ops = &state.lock().unwrap().ops;
    assert!(ops.contains(&"status".to_string()));
    assert!(ops.contains(&"stop".to_string()));
    assert!(ops.contains(&"cont".to_string()));
    assert!(ops.contains(&"powerdown".to_string()));
    assert!(ops.contains(&"reset".to_string()));
    assert!(ops.contains(&"send_key".to_string()));
    assert!(ops.contains(&"blockstats".to_string()));
    assert!(ops.contains(&"audio_mixer".to_string()));
    assert!(ops.contains(&"disc_change".to_string()));
    assert!(ops.contains(&"disc_eject".to_string()));
    assert!(ops.contains(&"quit".to_string()));
}

#[test]
fn native_control_rechecks_status_when_stop_reply_is_lost() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let sock = dir.path().join("vmm.sock");
    let listener = UnixListener::bind(&sock).unwrap();

    let server = thread::spawn(move || {
        for idx in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let req: Value = serde_json::from_str(&line).unwrap();
            if idx == 0 {
                assert_eq!(req["op"], "stop");
                // Drop without replying to simulate lost stop response.
            } else {
                assert_eq!(req["op"], "status");
                writeln!(stream, r#"{{"ok":true,"running":false}}"#).unwrap();
            }
        }
    });

    let ctrl = NativeControl::new(sock);
    assert!(matches!(ctrl.stop().unwrap(), Stop::Held));
    server.join().unwrap();
}

#[test]
fn native_control_propagates_explicit_error_responses() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let sock = dir.path().join("vmm.sock");
    let listener = UnixListener::bind(&sock).unwrap();

    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        writeln!(stream, r#"{{"ok":false,"error":"backend busy"}}"#).unwrap();
    });

    let ctrl = NativeControl::new(sock);
    let err = ctrl.reset().unwrap_err();
    assert_eq!(err.to_string(), "backend busy");
    server.join().unwrap();
}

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

#[test]
fn command_args_emits_full_linux_desktop_kosm_bus_pvg_balloon_and_ram_swap_contract() {
    let launch = linux_desktop_launch();
    let run_dir = Path::new("/s/Run/fed");
    let fsd = Path::new("/helpers/guesthouse-fsd");
    let all = KosmBusServices { input: true, stream: true, fs: true, net: true, audio: true };

    // 16 GiB Mac guardrail caps auto BAR 2 hostmem to 1024 MiB.
    let args =
        command_args_with_host_ram(&launch, run_dir, Some(fsd), all, launch::COMPACT_HOST_RAM_MB, None);
    assert_eq!(args.len() % 2, 0, "all flags take one value: {args:?}");

    // Verify zero duplicate single-valued flags.
    let repeatable = ["--disk", "--disk-spec", "--hostfwd", "--fw-cfg", "--net-guestfwd", "--smbios-oem"];
    let mut seen = std::collections::HashSet::new();
    for pair in args.as_chunks::<2>().0 {
        if !repeatable.contains(&pair[0].as_str()) {
            assert!(seen.insert(pair[0].as_str()), "duplicate flag {}: {args:?}", pair[0]);
        }
    }

    assert_eq!(flag_values(&args, "--guest"), ["linux"]);
    assert_eq!(flag_values(&args, "--acpi"), ["0"]);
    assert_eq!(flag_values(&args, "--smbios"), ["1"]);
    assert!(flag_values(&args, "--smbios-oem").is_empty());
    assert_eq!(flag_values(&args, "--run-dir"), ["/s/Run/fed"]);
    assert_eq!(flag_values(&args, "--cpus"), ["6"]);
    assert_eq!(flag_values(&args, "--memory-mb"), ["8192"]);
    assert_eq!(flag_values(&args, "--code"), ["/fw/edk2-aarch64-code.fd"]);
    assert_eq!(flag_values(&args, "--vars"), ["/vm/vars.fd"]);
    assert_eq!(flag_values(&args, "--disk"), ["/vm/disk.img", "/vm/data1.img"]);
    assert_eq!(
        flag_values(&args, "--disk-spec"),
        [r#"{"path":"/vm/data2.img","read_only":true,"controller":"nvme","serial":"extra2"}"#]
    );
    assert_eq!(flag_values(&args, "--disk-controller"), ["virtio"]);
    assert_eq!(flag_values(&args, "--disk-serial"), ["win0"]);
    assert_eq!(flag_values(&args, "--disk-queues"), ["4"]);
    assert_eq!(flag_values(&args, "--disk-flush"), ["full"]);
    assert_eq!(flag_values(&args, "--disk-nocache"), ["0"]);
    assert_eq!(flag_values(&args, "--ram-swap-mb"), ["2048"]);
    assert_eq!(flag_values(&args, "--mac"), ["52:54:00:ab:cd:ef"]);
    assert_eq!(flag_values(&args, "--hostfwd"), ["tcp:2222:22", "udp:5353:5353"]);
    assert_eq!(flag_values(&args, "--mtu"), ["32768"]);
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
    assert_eq!(flag_values(&args, "--tso"), ["1"]);
    assert_eq!(flag_values(&args, "--balloon"), ["1"]);
    assert_eq!(flag_values(&args, "--console-log"), ["/s/Run/fed/serial.log"]);
    assert_eq!(flag_values(&args, "--vmm-sock"), ["/s/Run/fed/vmm.sock"]);
    assert_eq!(flag_values(&args, "--pid-file"), ["/s/Run/fed/vmm.pid"]);
    assert!(flag_values(&args, "--tpm-socket").is_empty());
    assert!(flag_values(&args, "--tpm-builtin").is_empty());

    // PVG-Fwd / Kosmodrom
    assert_eq!(flag_values(&args, "--pvg-slot"), ["0x10"]);
    assert_eq!(flag_values(&args, "--pvg-socket"), ["/s/Run/fed/host.sock"]);
    assert_eq!(flag_values(&args, "--pvg-rom"), ["/fw/kosmfb.rom"]);
    assert_eq!(flag_values(&args, "--pvg-hostmem-mb"), ["1024"]);
    assert_eq!(flag_values(&args, "--pvg-kosm-only"), ["1"]);

    // Kosm-Bus all services
    assert_eq!(flag_values(&args, "--kosm-bus"), ["input+stream+fs+net+audio"]);
    assert_eq!(flag_values(&args, "--fs-path"), ["/Users/alex/Work"]);
    assert_eq!(flag_values(&args, "--fs-bin"), ["/helpers/guesthouse-fsd"]);
    assert_eq!(flag_values(&args, "--fs-tag"), ["guesthouse-fs"]);
    assert_eq!(flag_values(&args, "--fs-writable"), ["1"]);
    assert_eq!(flag_values(&args, "--fs-project"), ["1"]);
    assert_eq!(flag_values(&args, "--fs-noflush"), ["0"]);
    assert_eq!(flag_values(&args, "--fs-quarantine"), ["1"]);
    assert_eq!(flag_values(&args, "--fs-cache-ms"), ["1000"]);
    assert_eq!(flag_values(&args, "--net-queues"), ["2"]);
    assert_eq!(flag_values(&args, "--net-host-loopback"), ["0"]);
    assert!(flag_values(&args, "--net-guestfwd").is_empty());
    assert_eq!(flag_values(&args, "--audio-rate"), ["48000"]);
    assert_eq!(flag_values(&args, "--audio-channels"), ["2"]);
    assert_eq!(flag_values(&args, "--audio-volume"), ["204"]);
    assert_eq!(flag_values(&args, "--audio-muted"), ["0"]);
    assert_eq!(flag_values(&args, "--audio-capture"), ["1"]);

    // 32 GiB Mac keeps full 2048 MiB BAR 2 hostmem.
    let args_32g = command_args_with_host_ram(&launch, run_dir, Some(fsd), all, 32 * 1024, None);
    assert_eq!(flag_values(&args_32g, "--pvg-hostmem-mb"), ["2048"]);
}

#[test]
fn command_args_handles_optional_fields_virtio_net_fallback_and_webdav_guestfwd() {
    let mut minimal = linux_desktop_launch();
    minimal.cores = 2;
    minimal.keyboard = None;
    minimal.tso = false;
    minimal.memory_give_back = false;
    minimal.host_swap_mb = 0;
    minimal.sound = false;
    minimal.disk_flush = DiskFlush::Fsync;
    minimal.extra_disks.clear();
    minimal.shared_folder = None;
    minimal.kosm_rom = None;
    minimal.network.mac = None;
    minimal.network.forwards.clear();
    minimal.hostmem_mb = 512;

    let default_svc = KosmBusServices::default(); // input+stream only
    let args = NativeLaunch::new(&minimal, Path::new("/tmp/run"), None, default_svc).build_args();

    assert_eq!(flag_values(&args, "--disk"), ["/vm/disk.img"]);
    assert_eq!(flag_values(&args, "--disk-queues"), ["2"]);
    assert_eq!(flag_values(&args, "--disk-flush"), ["barrier"]);
    assert!(flag_values(&args, "--ram-swap-mb").is_empty());
    assert_eq!(flag_values(&args, "--mac"), [crate::network::DEFAULT_MAC]);
    assert!(flag_values(&args, "--hostfwd").is_empty());
    assert_eq!(flag_values(&args, "--mtu"), ["1500"]);
    assert_eq!(flag_values(&args, "--tso"), ["0"]);
    assert_eq!(flag_values(&args, "--balloon"), ["0"]);
    assert_eq!(flag_values(&args, "--pvg-socket"), ["/tmp/run/host.sock"]);
    assert!(flag_values(&args, "--pvg-rom").is_empty());
    assert_eq!(flag_values(&args, "--pvg-hostmem-mb"), ["512"]);
    assert_eq!(flag_values(&args, "--kosm-bus"), ["input+stream"]);
    assert!(flag_values(&args, "--fs-path").is_empty());
    assert!(flag_values(&args, "--net-queues").is_empty());
    assert!(flag_values(&args, "--audio-rate").is_empty());
    assert_eq!(
        flag_values(&args, "--fw-cfg"),
        ["opt/com.ruxn.guesthouse/scale=2", "opt/com.ruxn.guesthouse/graphics=kosm"]
    );

    // Headless launch (empty host_socket) omits all --pvg-* flags and graphics fw_cfg.
    let headless = Launch { host_socket: PathBuf::new(), disk_flush: DiskFlush::None, ..minimal.clone() };
    let h_args = command_args(&headless, Path::new("/tmp/run"), None, default_svc);
    assert_eq!(flag_values(&h_args, "--disk-flush"), ["none"]);
    assert!(flag_values(&h_args, "--pvg-socket").is_empty());
    assert!(flag_values(&h_args, "--pvg-hostmem-mb").is_empty());
    assert!(flag_values(&h_args, "--pvg-kosm-only").is_empty());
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
    assert_eq!(flag_values(&virtio_webdav, "--kosm-bus"), ["input+stream"]);
    assert_eq!(flag_values(&virtio_webdav, "--mtu"), ["1500"]);
    assert_eq!(flag_values(&virtio_webdav, "--net-guestfwd"), ["10.0.2.4:80:/tmp/run/share.sock"]);

    let net_svc = KosmBusServices { input: true, stream: true, fs: false, net: true, audio: false };
    let w_args = command_args(&with_webdav, Path::new("/tmp/run"), None, net_svc);
    assert_eq!(flag_values(&w_args, "--kosm-bus"), ["input+stream+net"]);
    assert_eq!(flag_values(&w_args, "--mtu"), ["32768"]);
    assert_eq!(flag_values(&w_args, "--net-guestfwd"), ["10.0.2.4:80:/tmp/run/share.sock"]);
}

#[test]
fn command_args_emits_full_windows_11_arm64_contract() {
    use crate::extra_disks::DiskController;
    use crate::launch::ExtraDiskLaunch;
    use crate::network::{NetworkMode, NetworkSettings, PortForward, Protocol};

    let win = Launch {
        kind: launch::WINDOWS.into(),
        scale: 2,
        keyboard: None,
        sound: true,
        sound_on: true,
        tso: false,
        large_mtu: false,
        memory_give_back: false,
        host_swap_mb: 0,
        kosm_input: false,
        kosm_bus: true,
        kosm_bus_services: KosmBusServices::default(),
        kosm_fs_bin: None,
        kosm_rom: Some("/fw/kosmfb.rom".into()),
        hostmem_mb: 0,
        cores: 4,
        memory_mb: 8192,
        disk: "/vm/win11/disk.img".into(),
        disk_flush: DiskFlush::Fsync,
        system_disk_virtio: false,
        firmware_code: "/fw/edk2-aarch64-secure-code.fd".into(),
        firmware_vars: "/vm/win11/vars.fd".into(),
        stick: None,
        manual_linux: false,
        installer: None,
        disc: None,
        answer_disc: None,
        installer_boot: None,
        modes: vec!["1920x1080@60".into()],
        frame_name: "guesthouse.win11".into(),
        run_dir: "/s/Run/win11".into(),
        control_socket: "/s/Run/win11/vmm.sock".into(),
        input_socket: "/s/Run/win11/input.sock".into(),
        remote_socket: "/s/Run/win11/remote.sock".into(),
        clipboard_socket: "/s/Run/win11/clip.sock".into(),
        guest_agent_socket: "/s/Run/win11/agent.sock".into(),
        app_windows_socket: None,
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
    };

    let run_dir = Path::new("/s/Run/win11");
    let svc = KosmBusServices::default(); // input+stream
    let args = command_args_with_env(
        &win,
        run_dir,
        None,
        svc,
        NativeArgsEnv { host_ram_mb: 32 * 1024, ..Default::default() },
    );
    assert_eq!(args.len() % 2, 0, "all flags take one value: {args:?}");

    let repeatable = ["--disk", "--disk-spec", "--hostfwd", "--fw-cfg", "--net-guestfwd", "--smbios-oem"];
    let mut seen = std::collections::HashSet::new();
    for pair in args.as_chunks::<2>().0 {
        if !repeatable.contains(&pair[0].as_str()) {
            assert!(seen.insert(pair[0].as_str()), "duplicate flag {}: {args:?}", pair[0]);
        }
    }

    assert_eq!(flag_values(&args, "--guest"), ["windows"]);
    assert_eq!(flag_values(&args, "--acpi"), ["1"]);
    assert_eq!(flag_values(&args, "--smbios"), ["1"]);
    assert!(flag_values(&args, "--smbios-oem").is_empty());
    assert_eq!(flag_values(&args, "--disk"), ["/vm/win11/disk.img"]);
    assert_eq!(
        flag_values(&args, "--disk-spec"),
        [r#"{"path":"/vm/win11/games.img","read_only":false,"controller":"nvme","serial":"extra1"}"#]
    );
    assert_eq!(flag_values(&args, "--disk-controller"), ["nvme"]);
    assert_eq!(flag_values(&args, "--disk-serial"), ["win0"]);
    assert_eq!(flag_values(&args, "--disk-queues"), ["4"]);
    assert_eq!(flag_values(&args, "--pvg-slot"), ["0x06"]);
    assert_eq!(flag_values(&args, "--pvg-socket"), ["/s/Run/win11/host.sock"]);
    assert_eq!(flag_values(&args, "--pvg-rom"), ["/fw/kosmfb.rom"]);
    assert_eq!(flag_values(&args, "--pvg-hostmem-mb"), ["0"]);
    assert_eq!(flag_values(&args, "--pvg-kosm-only"), ["1"]);
    assert_eq!(flag_values(&args, "--tpm-socket"), ["/s/Run/win11/tpm.sock"]);
    assert!(flag_values(&args, "--tpm-builtin").is_empty());
    assert_eq!(flag_values(&args, "--kosm-bus"), ["input+stream"]);
    assert_eq!(flag_values(&args, "--hostfwd"), ["tcp:3389:3389"]);
    assert_eq!(flag_values(&args, "--tso"), ["0"]);
    assert_eq!(flag_values(&args, "--balloon"), ["0"]);
    assert!(flag_values(&args, "--ram-swap-mb").is_empty());
    assert!(flag_values(&args, "--fw-cfg").is_empty());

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
    launch.extra_disks = vec![
        ExtraDiskLaunch {
            path: "/vm/simple rw.img".into(),
            read_only: false,
            controller: DiskController::VirtioBlk,
        },
        ExtraDiskLaunch {
            path: "/vm/My Disks, Archive/read \"only\".img".into(),
            read_only: true,
            controller: DiskController::VirtioBlk,
        },
        ExtraDiskLaunch {
            path: "/vm/My Disks, Fast/rw nvme.img".into(),
            read_only: false,
            controller: DiskController::Nvme,
        },
        ExtraDiskLaunch {
            path: "/vm/My Disks, Iso/ro nvme.img".into(),
            read_only: true,
            controller: DiskController::Nvme,
        },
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
            json!({
                "path": "/vm/My Disks, Archive/read \"only\".img",
                "read_only": true,
                "controller": "virtio-blk",
                "serial": "extra2"
            }),
            json!({
                "path": "/vm/My Disks, Fast/rw nvme.img",
                "read_only": false,
                "controller": "nvme",
                "serial": "extra3"
            }),
            json!({
                "path": "/vm/My Disks, Iso/ro nvme.img",
                "read_only": true,
                "controller": "nvme",
                "serial": "extra4"
            }),
        ]
    );

    // VirtioBlkIoThread RW stays on --disk; VirtioBlkIoThread RO emits controller "virtio-blk".
    launch.extra_disks = vec![
        ExtraDiskLaunch {
            path: "/vm/iothread-rw.img".into(),
            read_only: false,
            controller: DiskController::VirtioBlkIoThread,
        },
        ExtraDiskLaunch {
            path: "/vm/iothread, ro.img".into(),
            read_only: true,
            controller: DiskController::VirtioBlkIoThread,
        },
    ];
    let io_args = command_args_with_env(
        &launch,
        Path::new("/s/Run/fed"),
        None,
        KosmBusServices::default(),
        NativeArgsEnv { host_ram_mb: 32 * 1024, ..Default::default() },
    );
    assert_eq!(flag_values(&io_args, "--disk"), ["/vm/disk.img", "/vm/iothread-rw.img"]);
    let io_specs: Vec<Value> = flag_values(&io_args, "--disk-spec")
        .into_iter()
        .map(|raw| serde_json::from_str(raw).unwrap())
        .collect();
    assert_eq!(
        io_specs,
        vec![json!({
            "path": "/vm/iothread, ro.img",
            "read_only": true,
            "controller": "virtio-blk",
            "serial": "extra2"
        })]
    );
}

#[test]
fn command_args_emits_cdrom_answer_disc_boot_order_kernel_stick_serial_sock_and_win_webdav() {
    use crate::launch::InstallerBoot;

    let run_dir = Path::new("/s/Run/vm");
    let svc = KosmBusServices::default();
    let env = NativeArgsEnv { host_ram_mb: 32 * 1024, ..Default::default() };

    // 1. User removable CD (`disc`) emits --cdrom without --boot-order cd,hd.
    let mut user_disc = linux_desktop_launch();
    user_disc.extra_disks.clear();
    user_disc.disc = Some("/iso/data.iso".into());
    user_disc.stick = Some("/vm/stick.img".into());
    let disc_args = command_args_with_env(&user_disc, run_dir, None, svc, env);
    assert_eq!(flag_values(&disc_args, "--cdrom"), ["/iso/data.iso"]);
    assert!(flag_values(&disc_args, "--boot-order").is_empty());
    assert!(flag_values(&disc_args, "--answer-disc").is_empty());
    assert_eq!(flag_values(&disc_args, "--console-log"), ["/s/Run/vm/serial.log"]);
    assert!(flag_values(&disc_args, "--serial-sock").is_empty());
    let lin_stick: Value = serde_json::from_str(flag_values(&disc_args, "--disk-spec")[0]).unwrap();
    assert_eq!(
        lin_stick,
        json!({"path": "/vm/stick.img", "read_only": false, "controller": "virtio-blk", "serial": "stick"})
    );

    // 2. Installer ISO takes Port 0 ahead of disc and emits --boot-order cd,hd (without installer_boot).
    let mut manual_iso = user_disc.clone();
    manual_iso.manual_linux = true;
    manual_iso.installer = Some("/iso/custom.iso".into());
    let manual_args = command_args_with_env(&manual_iso, run_dir, None, svc, env);
    assert_eq!(flag_values(&manual_args, "--cdrom"), ["/iso/custom.iso"]);
    assert_eq!(flag_values(&manual_args, "--boot-order"), ["cd,hd"]);
    assert_eq!(flag_values(&manual_args, "--serial-sock"), ["/s/Run/vm/serial.sock"]);
    assert!(flag_values(&manual_args, "--console-log").is_empty());

    // 3. Ubuntu direct kernel boot emits --kernel, --initrd, --append, --cdrom, --answer-disc,
    //    and omits --boot-order cd,hd; empty command_line omits --append.
    let mut ubuntu = linux_desktop_launch();
    ubuntu.extra_disks.clear();
    ubuntu.installer = Some("/iso/ubuntu.iso".into());
    ubuntu.answer_disc = Some("/vm/answers.iso".into());
    ubuntu.installer_boot = Some(InstallerBoot {
        kernel: "/vm/installer-boot/vmlinuz".into(),
        initrd: "/vm/installer-boot/initrd".into(),
        command_line: "autoinstall ds=nocloud".into(),
    });
    let ub_args = command_args_with_env(&ubuntu, run_dir, None, svc, env);
    assert_eq!(flag_values(&ub_args, "--cdrom"), ["/iso/ubuntu.iso"]);
    assert_eq!(flag_values(&ub_args, "--answer-disc"), ["/vm/answers.iso"]);
    assert!(flag_values(&ub_args, "--boot-order").is_empty());
    assert_eq!(flag_values(&ub_args, "--kernel"), ["/vm/installer-boot/vmlinuz"]);
    assert_eq!(flag_values(&ub_args, "--initrd"), ["/vm/installer-boot/initrd"]);
    assert_eq!(flag_values(&ub_args, "--append"), ["autoinstall ds=nocloud"]);
    assert_eq!(flag_values(&ub_args, "--smbios-oem"), ["ds=nocloud"]);

    ubuntu.installer_boot.as_mut().unwrap().command_line.clear();
    let ub_empty_cmd = command_args_with_env(&ubuntu, run_dir, None, svc, env);
    assert!(flag_values(&ub_empty_cmd, "--append").is_empty());

    // 4. Windows Express/WebDAV emits NVMe stick --disk-spec, --cdrom, --answer-disc,
    //    --boot-order cd,hd, and single --net-guestfwd over virtio-net-pci (kosm_net_active=false)
    //    as well as without duplication when kosm_net_active=true.
    let mut win = linux_desktop_launch();
    win.kind = launch::WINDOWS.into();
    win.system_disk_virtio = false;
    win.extra_disks.clear();
    win.installer = Some("/iso/win11.iso".into());
    win.answer_disc = Some("/vm/answers.iso".into());
    win.stick = Some("/vm/win-stick.img".into());
    win.shared_folder = Some(SharedFolder {
        path: PathBuf::from("/Users/alex/Shared"),
        read_only: false,
        quarantine: false,
        way: ShareWay::WebDav {
            program: "/helpers/guesthouse-share".into(),
            key: "secretkey123".into(),
            socket: true,
            folders: vec![],
        },
    });
    let win_args = command_args_with_env(&win, run_dir, None, svc, env);
    assert_eq!(flag_values(&win_args, "--cdrom"), ["/iso/win11.iso"]);
    assert_eq!(flag_values(&win_args, "--answer-disc"), ["/vm/answers.iso"]);
    assert_eq!(flag_values(&win_args, "--boot-order"), ["cd,hd"]);
    assert!(flag_values(&win_args, "--smbios-oem").is_empty());
    assert_eq!(flag_values(&win_args, "--net-guestfwd"), ["10.0.2.4:80:/s/Run/vm/share.sock"]);
    let win_stick: Value = serde_json::from_str(flag_values(&win_args, "--disk-spec")[0]).unwrap();
    assert_eq!(
        win_stick,
        json!({"path": "/vm/win-stick.img", "read_only": false, "controller": "nvme", "serial": "stick"})
    );

    let net_svc = KosmBusServices { input: true, stream: true, fs: false, net: true, audio: false };
    let win_knet_args = command_args_with_env(&win, run_dir, None, net_svc, env);
    assert_eq!(flag_values(&win_knet_args, "--net-guestfwd"), ["10.0.2.4:80:/s/Run/vm/share.sock"]);
}

#[test]
fn command_args_with_helpers_emits_supervisor_and_helper_sockets() {
    let mut launch = linux_desktop_launch();
    launch.shared_folder = Some(SharedFolder {
        path: PathBuf::from("/Users/alex/Shared"),
        read_only: false,
        quarantine: true,
        way: ShareWay::VirtioFs { project_files: false, cache_ms: 5000, iothread: false },
    });
    launch.sound = true;
    let svc = KosmBusServices { input: true, stream: true, fs: true, net: true, audio: true };
    let run_dir = Path::new("/s/Run/vm");
    let helpers = NativeHelperSockets {
        fs: Some(Path::new("/s/Run/vm/fsd-sup.sock")),
        audio: Some(Path::new("/s/Run/vm/audio-sup.sock")),
        net: Some(Path::new("/s/Run/vm/net-sup.sock")),
    };
    let args =
        command_args_with_helpers(&launch, run_dir, Some(Path::new("/helpers/guesthouse-fsd")), svc, helpers);
    assert_eq!(flag_values(&args, "--fs-supervisor-sock"), ["/s/Run/vm/fsd-sup.sock"]);
    assert!(flag_values(&args, "--fs-path").is_empty());
    assert!(flag_values(&args, "--fs-bin").is_empty());
    assert_eq!(flag_values(&args, "--audio-helper-sock"), ["/s/Run/vm/audio-sup.sock"]);
    assert_eq!(flag_values(&args, "--audio-capture"), ["1"]);
    assert_eq!(flag_values(&args, "--net-helper-sock"), ["/s/Run/vm/net-sup.sock"]);
}
