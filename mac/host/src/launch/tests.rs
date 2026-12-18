// SPDX-License-Identifier: GPL-2.0-or-later
use super::*;

fn launch() -> Launch {
    Launch {
        kind: "windows".into(),
        scale: DEFAULT_SCALE,
        keyboard: None,
        sound: false,
        sound_on: true,
        tso: false,
        large_mtu: false,
        memory_give_back: false,
        host_swap_mb: 0,
        kosm_rom: Some("/m/win/kosmfb.rom".into()),
        hostmem_mb: 0,
        cores: 4,
        memory_mb: 6144,
        disk: "/m/win/win.img".into(),
        disk_flush: DiskFlush::default(),
        firmware_code: "/m/win/code.fd".into(),
        firmware_vars: "/m/win/vars.fd".into(),
        stick: None,
        installer: None,
        disc: None,
        manual_linux: false,
        answer_disc: None,
        installer_boot: None,
        modes: vec!["1024x768@60".into()],
        frame_name: "guesthouse.win".into(),
        run_dir: "/s/Run/win".into(),
        control_socket: "/s/Run/win/qmp.sock".into(),
        input_socket: "/s/Run/win/input.sock".into(),
        remote_socket: "/s/Run/win/remote.sock".into(),
        clipboard_socket: "/s/Run/win/clip.sock".into(),
        app_windows_socket: None,
        guest_agent_socket: "/s/Run/win/agent.sock".into(),
        host_socket: "/s/Run/win/host.sock".into(),
        host_control: "/s/Run/win/control.sock".into(),
        shared_folder: None,
        extra_disks: vec![],
        network: Default::default(),
        tpm_state: None,
        tpm_socket: None,
        secure_boot: false,
    }
}

/// The clipboard and guest-agent ports, which a Windows or Linux machine gets after everything run.sh has.
const CLIPBOARD_PORT_ARGS: [&str; 14] = [
    "-device",
    "virtio-serial-pci,id=ports",
    "-chardev",
    "socket,id=clipboard,path=/s/Run/win/clip.sock,server=on,wait=off",
    "-device",
    "virtserialport,chardev=clipboard,name=com.ruxn.guesthouse.clipboard",
    "-chardev",
    "socket,id=guestagent,path=/s/Run/win/agent.sock,server=on,wait=off",
    "-device",
    "virtserialport,chardev=guestagent,name=com.ruxn.guesthouse.agent",
    "-chardev",
    "socket,id=vdec,path=/s/Run/win/vdec.sock,server=on,wait=off",
    "-device",
    "virtserialport,chardev=vdec,name=com.ruxn.guesthouse.vdec",
];

fn with_clipboard_port<T: ToString>(run_sh: &[T]) -> Vec<String> {
    let mut line: Vec<String> = run_sh.iter().map(ToString::to_string).collect();
    line.extend(CLIPBOARD_PORT_ARGS.map(String::from));
    line
}

#[test]
fn the_qemu_line_matches_run_sh_argument_by_argument() {
    let got = qemu_args(&launch());
    let want = with_clipboard_port(&expected_like_run_sh());
    for (index, (got, want)) in got.iter().zip(&want).enumerate() {
        assert_eq!(got, want, "argument {index}");
    }
    assert_eq!(got.len(), want.len());
    // No frame export on QEMU: the graphics process publishes the frames.
    assert!(!got.iter().any(|a| a.contains("frame-export")));
}

#[test]
fn the_graphics_process_gets_its_sockets_frame_name_and_modes_as_run_sh_gives_them() {
    let mut launch = launch();
    launch.modes = vec!["1024x768@60".into(), "640x480@60".into()];
    assert_eq!(
        host_args(&launch),
        [
            "--socket",
            "/s/Run/win/host.sock",
            "--control",
            "/s/Run/win/control.sock",
            "--frames",
            "guesthouse.win",
            "--modes",
            "1024x768@60,640x480@60"
        ]
    );
    assert!(!host_args(&launch).iter().any(|arg| arg == "--window" || arg == "--kosm-only"));
}

#[test]
fn without_a_rom_pvg_fwd_has_no_romfile_and_the_graphics_sockets_count_for_length() {
    let plain = Launch { kosm_rom: None, ..launch() };
    let device = qemu_args(&plain).into_iter().find(|arg| arg.starts_with("pvg-fwd")).unwrap();
    assert_eq!(device, "pvg-fwd,id=pvg,socket=/s/Run/win/host.sock,kosm-only=on");
    let mut long = launch();
    long.host_control = PathBuf::from("/x".repeat(60));
    assert!(long.problem().unwrap().contains("too long"));
}

/// What run.sh passes for `WIN_PVG=host WIN_RMHOST=guesthouse.win WIN_MODES=1024x768@60` with
/// `-m 6144 -smp 4`, read off its lines in order, with its relative names (qmp.sock, serial.log)
/// made absolute: the shared memory first and `pvg-fwd` for Kosmodrom's device last, with its ROM.
/// The trace options it adds for debugging are left out on purpose. The app's Windows machine has
/// the clipboard's port after these.
fn expected_like_run_sh() -> Vec<&'static str> {
    vec![
        "-M",
        "virt,memory-backend=ram",
        "-object",
        "memory-backend-shm,id=ram,size=6144M",
        "-M",
        "virt",
        "-accel",
        "hvf",
        "-cpu",
        "host",
        "-m",
        "6144",
        "-smp",
        "4",
        "-drive",
        "if=pflash,format=raw,readonly=on,file=/m/win/code.fd",
        "-drive",
        "if=pflash,format=raw,file=/m/win/vars.fd",
        "-display",
        "none",
        "-qmp",
        "unix:/s/Run/win/qmp.sock,server,nowait",
        "-serial",
        "file:/s/Run/win/serial.log",
        // Not run.sh's: QEMU's own pid file, which tells a crash from a clean end.
        "-pidfile",
        "/s/Run/win/qemu.pid",
        "-netdev",
        "user,id=net,host-loopback=off",
        "-device",
        "virtio-net-pci,netdev=net,romfile=",
        "-rtc",
        "base=localtime",
        "-device",
        "qemu-xhci,id=xhci",
        "-device",
        "usb-kbd",
        "-device",
        "usb-tablet",
        "-device",
        "usb-mouse",
        "-audiodev",
        "none,id=silent",
        "-device",
        "ich9-intel-hda",
        "-device",
        "hda-output,audiodev=silent",
        "-drive",
        "if=none,id=hd,format=raw,file=/m/win/win.img,discard=unmap",
        "-device",
        "nvme,drive=hd,serial=win0,bootindex=1",
        "-qmp",
        "unix:/s/Run/win/input.sock,server,nowait",
        "-qmp",
        "unix:/s/Run/win/remote.sock,server,nowait",
        "-device",
        "pvg-fwd,id=pvg,socket=/s/Run/win/host.sock,kosm-only=on,romfile=/m/win/kosmfb.rom",
    ]
}

/// A Linux machine's line is the Windows one with the clock in UTC and its scale and way to the
/// GPU as firmware files after `-rtc`; both get the user-mode network, `virtio-net-pci`, the sound
/// card and the clipboard's port at the end.
#[test]
fn a_linux_machine_gets_a_network_its_scale_and_sound_and_nothing_else_changes() {
    let linux = Launch { kind: LINUX.into(), scale: 1, ..launch() };
    let got = qemu_args(&linux);
    let mut want = qemu_args(&launch());
    let rtc = want.iter().position(|arg| arg == "-rtc").unwrap();
    assert_eq!(want[rtc + 1], "base=localtime");
    want[rtc + 1] = "base=utc".into();
    let files = [
        "-fw_cfg",
        "name=opt/com.ruxn.guesthouse/scale,string=1",
        "-fw_cfg",
        "name=opt/com.ruxn.guesthouse/graphics,string=kosm",
    ];
    want.splice(rtc + 2..rtc + 2, files.map(String::from));
    want.truncate(want.len() - 4);
    want.extend(["-device", RNG_DEVICE].map(String::from));
    for (index, (got, want)) in got.iter().zip(&want).enumerate() {
        assert_eq!(got, want, "argument {index}");
    }
    assert_eq!(got.len(), want.len());
}

/// The port comes after every device a Windows machine had before it, so that each keeps its slot; a machine of a kind the app did not make gets none, and its
/// socket's length is then not a reason it cannot start.
#[test]
fn a_windows_machine_gets_the_clipboard_port_last_and_other_kinds_none() {
    let windows = launch();
    let args = qemu_args(&windows);
    assert!(args.ends_with(&CLIPBOARD_PORT_ARGS.map(String::from)), "{args:?}");
    let graphics = args.iter().position(|arg| arg.starts_with("pvg-fwd"));
    assert_eq!(graphics, Some(args.len() - CLIPBOARD_PORT_ARGS.len() - 1));
    let other = Launch { kind: "other".into(), ..windows.clone() };
    assert!(!qemu_args(&other).iter().any(|arg| arg.contains("virtio-serial") || arg.contains("clipboard")));
    let linux = Launch { kind: LINUX.into(), ..windows.clone() };
    assert!(
        !qemu_args(&linux).iter().any(|arg| arg.contains("com.ruxn.guesthouse.vdec")),
        "Linux guests do not get the Windows vdec port"
    );
    let long_socket = PathBuf::from("/x".repeat(60));
    let windows = Launch { clipboard_socket: long_socket.clone(), ..launch() };
    assert!(windows.problem().unwrap().contains("too long"));
    let other = Launch { kind: "other".into(), clipboard_socket: long_socket, ..launch() };
    assert!(other.problem().unwrap().contains("is not there"));
}

#[test]
fn a_linux_machine_is_told_the_mac_s_keyboard_after_its_scale_and_other_kinds_are_not() {
    let linux = Launch { kind: LINUX.into(), keyboard: Some("ch fr".into()), ..launch() };
    let args = qemu_args(&linux);
    let scale = args.iter().position(|arg| arg.contains("guesthouse/scale")).unwrap();
    assert_eq!(args[scale + 1], "-fw_cfg");
    assert_eq!(args[scale + 2], "name=opt/com.ruxn.guesthouse/keyboard,string=ch fr");
    let windows = Launch { keyboard: Some("de".into()), ..launch() };
    assert!(!qemu_args(&windows).iter().any(|arg| arg.contains("keyboard")));
}

#[test]
fn sound_plays_on_the_mac_only_through_a_qemu_that_can_for_both_windows_and_linux() {
    let after = |args: &[String], option: &str| {
        args.iter().position(|arg| arg == option).map(|at| args[at + 1].clone())
    };
    for kind in ["windows", LINUX] {
        let silent = qemu_args(&Launch { kind: kind.into(), ..launch() });
        assert_eq!(after(&silent, "-audiodev").as_deref(), Some("none,id=silent"), "{kind}");
        assert!(silent.contains(&"hda-output,audiodev=silent".to_string()), "{kind}");
        let playing = qemu_args(&Launch { kind: kind.into(), sound: true, ..launch() });
        assert_eq!(after(&playing, "-audiodev").as_deref(), Some("coreaudio,id=sound"), "{kind}");
        assert!(playing.contains(&"hda-output,audiodev=sound".to_string()), "{kind}");
        // No input on the card: nothing of the machine's asks for the microphone.
        assert!(!playing.iter().any(|arg| arg.contains("hda-duplex") || arg.contains("hda-micro")), "{kind}");
    }
}

#[test]
fn a_sharp_linux_machine_is_told_2_and_other_kinds_are_told_nothing() {
    let linux = Launch { kind: LINUX.into(), ..launch() };
    assert!(qemu_args(&linux).contains(&"name=opt/com.ruxn.guesthouse/scale,string=2".to_string()));
    for kind in ["windows", "Linux", "other"] {
        let other = Launch { kind: kind.into(), scale: 1, ..launch() };
        let args = qemu_args(&other);
        assert!(!args.iter().any(|arg| arg == "-fw_cfg"), "{kind}");
        assert!(args.windows(2).any(|pair| pair == ["-netdev", NETWORK]), "{kind}");
        assert!(args.windows(2).any(|pair| pair == ["-device", NETWORK_DEVICE]), "{kind}");
    }
}

/// A Linux machine that asks runs every processor in x86's ordering and is told so after its
/// keyboard; without the key, and for any other kind, the line is as before.
#[test]
fn a_linux_machine_that_asks_for_x86_ordering_gets_it_and_is_told_and_no_other_machine_is() {
    let linux = Launch { kind: LINUX.into(), keyboard: Some("de".into()), ..launch() };
    let plain = qemu_args(&linux);
    let ordered = qemu_args(&Launch { tso: true, ..linux.clone() });
    let accel = |args: &[String]| args.windows(2).find(|pair| pair[0] == "-accel").unwrap()[1].clone();
    assert_eq!(accel(&plain), "hvf");
    assert_eq!(accel(&ordered), "hvf,tso=on");
    assert!(!plain.iter().any(|arg| arg.contains("tso")));
    let keyboard = ordered.iter().position(|arg| arg.contains("guesthouse/keyboard")).unwrap();
    assert_eq!(ordered[keyboard + 1..keyboard + 3], ["-fw_cfg", "name=opt/com.ruxn.guesthouse/tso,string=1"]);
    // Nothing else moves.
    let mut want = plain.clone();
    let hvf = want.iter().position(|arg| arg == "hvf").unwrap();
    want[hvf] = "hvf,tso=on".into();
    want.splice(
        keyboard + 1..keyboard + 1,
        ["-fw_cfg", "name=opt/com.ruxn.guesthouse/tso,string=1"].map(String::from),
    );
    assert_eq!(ordered, want);
    for kind in ["windows", "Linux", "other"] {
        let other = qemu_args(&Launch { kind: kind.into(), tso: true, ..launch() });
        assert!(!other.iter().any(|arg| arg.contains("tso")), "{kind}");
    }
}

/// A Linux machine is told its way to the GPU, Kosmodrom, last of its firmware files, after the
/// x86 ordering; no other kind is told.
#[test]
fn a_linux_machine_is_told_kosm_last_of_its_firmware_files() {
    let linux = Launch { kind: LINUX.into(), tso: true, keyboard: Some("de".into()), ..launch() };
    let args = qemu_args(&linux);
    let tso = args.iter().position(|arg| arg.contains("guesthouse/tso")).unwrap();
    assert_eq!(args[tso + 1..tso + 3], ["-fw_cfg", "name=opt/com.ruxn.guesthouse/graphics,string=kosm"]);
    assert_eq!(args.iter().filter(|arg| *arg == "-fw_cfg").count(), 4);
    for kind in ["windows", "Linux", "other"] {
        let other = Launch { kind: kind.into(), ..launch() };
        assert!(!qemu_args(&other).iter().any(|arg| arg.contains("guesthouse/graphics")), "{kind}");
    }
}

#[test]
fn modes_at_refresh_updates_rate_and_clamps_bounds() {
    let base = vec!["1280x800@60".into(), "1920x1080@120".into(), "plain".into()];
    assert_eq!(modes_at_refresh(&base, 240), vec!["1280x800@240", "1920x1080@240", "plain"]);
    assert_eq!(modes_at_refresh(&base, 0), vec!["1280x800@60", "1920x1080@60", "plain"]);
    assert_eq!(modes_at_refresh(&base, 500), vec!["1280x800@240", "1920x1080@240", "plain"]);
}

#[test]
fn a_stick_comes_after_the_disk_and_before_the_input_socket() {
    let mut with_stick = launch();
    with_stick.stick = Some("/m/win/stick.img".into());
    let got = qemu_args(&with_stick);
    let mut want = expected_like_run_sh();
    let at = want.iter().position(|arg| arg.starts_with("unix:/s/Run/win/input")).unwrap() - 1;
    want.splice(
        at..at,
        [
            "-drive",
            "if=none,id=stick,format=raw,file=/m/win/stick.img",
            "-device",
            "usb-storage,drive=stick,removable=on",
        ],
    );
    assert_eq!(got, with_clipboard_port(&want));
}

/// Every path in one of QEMU's `key=value,...` options has its commas doubled, so that a
/// file's name stays one value. The serial file's path is QEMU's as written.
#[test]
fn a_comma_in_a_path_stays_part_of_the_path() {
    let folder = PathBuf::from("/m/a,b");
    let at = |name: &str| folder.join(name);
    let launch = Launch {
        kind: LINUX.into(),
        keyboard: Some("ch,fr".into()),
        disk: at("win.img"),
        firmware_code: at("code.fd"),
        firmware_vars: at("vars.fd"),
        stick: Some(at("stick.img")),
        installer: Some(at("Windows 11, ARM.iso")),
        answer_disc: Some(at("answers.iso")),
        kosm_rom: Some(at("kosmfb.rom")),
        run_dir: at("run"),
        control_socket: at("qmp.sock"),
        input_socket: at("input.sock"),
        remote_socket: at("remote.sock"),
        clipboard_socket: at("clip.sock"),
        guest_agent_socket: at("agent.sock"),
        host_socket: at("host.sock"),
        ..launch()
    };
    let args = qemu_args(&launch);
    let doubled = "/m/a,,b";
    for (option, start) in [
        ("-drive", "if=pflash,format=raw,readonly=on,file="),
        ("-drive", "if=pflash,format=raw,file="),
        ("-drive", "if=none,id=hd,format=raw,file="),
        ("-drive", "if=none,id=answers,format=raw,media=cdrom,readonly=on,file="),
        ("-drive", "if=none,id=stick,format=raw,file="),
        ("-qmp", "unix:"),
        ("-chardev", "socket,id=clipboard,path="),
        ("-device", "pvg-fwd,id=pvg,socket="),
    ] {
        let found = args.windows(2).filter(|pair| pair[0] == option && pair[1].starts_with(start));
        for pair in found {
            assert!(pair[1].starts_with(&format!("{start}{doubled}/")), "{pair:?}");
        }
    }
    let cd = "if=none,id=cd,format=raw,media=cdrom,readonly=on,file=/m/a,,b/Windows 11,, ARM.iso";
    assert!(args.iter().any(|arg| arg == cd), "{args:?}");
    assert!(args.iter().any(|arg| arg.ends_with(",romfile=/m/a,,b/kosmfb.rom")), "{args:?}");
    assert!(args.iter().any(|arg| arg == "name=opt/com.ruxn.guesthouse/keyboard,string=ch,,fr"), "{args:?}");
    assert!(args.iter().any(|arg| arg == "file:/m/a,b/run/serial.log"), "{args:?}");
}

/// run.sh's WIN_ISO then WIN_STICK, after the disk: the installer boots first, and the answers
/// are a disc of their own.
#[test]
fn an_installer_and_its_answers_come_after_the_disk_and_before_the_stick() {
    let mut installing = launch();
    installing.installer = Some("/m/win/Win11.iso".into());
    installing.answer_disc = Some("/m/win/answers.iso".into());
    installing.stick = Some("/m/win/stick.img".into());
    let got = qemu_args(&installing);
    let mut want: Vec<String> = expected_like_run_sh().iter().map(|a| a.to_string()).collect();
    let at = want.iter().position(|arg| arg.starts_with("unix:/s/Run/win/input")).unwrap() - 1;
    let extra = [
        "-drive",
        "if=none,id=cd,format=raw,media=cdrom,readonly=on,file=/m/win/Win11.iso",
        "-device",
        "usb-storage,drive=cd,bootindex=0",
        "-drive",
        "if=none,id=answers,format=raw,media=cdrom,readonly=on,file=/m/win/answers.iso",
        "-device",
        "usb-storage,drive=answers",
        "-drive",
        "if=none,id=stick,format=raw,file=/m/win/stick.img",
        "-device",
        "usb-storage,drive=stick,removable=on",
    ];
    want.splice(at..at, extra.iter().map(|a| a.to_string()));
    let mut want = with_clipboard_port(&want);
    // The installed machine drops this whole tail without changing the slots of its GPU or ports.
    want.extend(
        [
            "-drive",
            "if=none,id=cd-sata,format=raw,media=cdrom,readonly=on,file=/m/win/Win11.iso",
            "-device",
            "ich9-ahci,id=sata",
            "-device",
            "ide-cd,drive=cd-sata,bus=sata.0",
        ]
        .map(String::from),
    );
    assert_eq!(got, want);
}

/// Ubuntu's installer: its disc and answers as Windows', then its kernel, initrd and kernel
/// line for the firmware, and nothing else changed.
#[test]
fn an_installer_kernel_comes_right_after_the_installer_disc() {
    let mut installing = launch();
    installing.kind = LINUX.into();
    installing.installer = Some("/m/u/ubuntu.iso".into());
    installing.answer_disc = Some("/m/u/answers.iso".into());
    installing.installer_boot = Some(InstallerBoot {
        kernel: "/m/u/installer-boot/casper/vmlinuz".into(),
        initrd: "/m/u/installer-boot/casper/initrd".into(),
        command_line: "autoinstall ds=nocloud ---".into(),
    });
    let got = qemu_args(&installing);
    let mut without = installing.clone();
    without.installer_boot = None;
    let mut want = qemu_args(&without);
    // The answers tell cloud-init by the firmware that they are its seed.
    let answers = want.iter().position(|arg| arg == "usb-storage,drive=answers").unwrap();
    assert_eq!(want[answers + 1..answers + 3], ["-smbios", NOCLOUD_SMBIOS]);
    let at = want.iter().position(|arg| arg == "usb-storage,drive=cd,bootindex=0").unwrap() + 1;
    let extra = [
        "-kernel",
        "/m/u/installer-boot/casper/vmlinuz",
        "-initrd",
        "/m/u/installer-boot/casper/initrd",
        "-append",
        "autoinstall ds=nocloud ---",
    ];
    want.splice(at..at, extra.iter().map(|a| a.to_string()));
    assert_eq!(got, want);
    assert!(!qemu_args(&launch()).contains(&"-kernel".to_string()));
    // Ubuntu's installer reads its disc fast enough over USB: no second copy on SATA.
    assert!(!got.iter().any(|arg| arg.contains("cd-sata")));
    // Neither without the answers nor for Windows.
    let mut after = installing.clone();
    after.answer_disc = None;
    assert!(!qemu_args(&after).contains(&"-smbios".to_string()));
}

#[test]
fn a_manual_linux_overlay_is_read_only_and_does_not_request_cloud_init() {
    let vm = Launch {
        kind: LINUX.into(),
        manual_linux: true,
        installer: Some("/m/a/alpine.iso".into()),
        answer_disc: Some("/m/a/display.iso".into()),
        ..launch()
    };
    let args = qemu_args(&vm);
    assert!(args.iter().any(|a| a.ends_with("media=cdrom,readonly=on,file=/m/a/display.iso")));
    assert!(args.iter().any(|a| a == "usb-storage,drive=cd,bootindex=0"));
    assert!(!args.iter().any(|a| a == NOCLOUD_SMBIOS || a == "-kernel"));
}

#[test]
fn a_path_with_quotes_or_spaces_stays_one_argument() {
    let odd = Launch { disk: "/m/My \"Disk\".img".into(), ..launch() };
    let args = qemu_args(&odd);
    assert!(args.contains(&"if=none,id=hd,format=raw,file=/m/My \"Disk\".img,discard=unmap".to_string()));
}

#[test]
fn long_socket_paths_and_missing_files_are_reported_before_starting() {
    let mut long = launch();
    long.input_socket = PathBuf::from("/x".repeat(60));
    assert!(long.problem().unwrap().contains("too long"));
    // The files in the fixture do not exist.
    assert!(launch().problem().unwrap().contains("is not there"));
}

#[test]
fn windows_shared_folder_adds_guestfwd_keeps_loopback_off_and_passes_key_in_env() {
    let mut win = launch();
    win.shared_folder = Some(SharedFolder {
        path: PathBuf::from("/Users/alex/Shared Files"),
        read_only: true,
        quarantine: false,
        way: ShareWay::WebDav {
            program: PathBuf::from("/Applications/Guesthouse.app/Contents/Helpers/guesthouse-share"),
            key: "secretkey123".into(),
            socket: false,
            folders: vec![],
        },
    });
    let args = qemu_args(&win);
    let netdev = args.windows(2).find(|p| p[0] == "-netdev").unwrap()[1].clone();
    assert!(netdev.contains("host-loopback=off"), "{netdev}");
    assert!(netdev.contains("guestfwd=tcp:10.0.2.4:80-cmd:"), "{netdev}");
    assert!(!args.iter().any(|arg| arg.contains("secretkey123")));

    let env = qemu_env(&win);
    assert_eq!(
        env,
        vec![
            ("SHARE", "/Users/alex/Shared Files".to_string()),
            ("SHARE_KEY", "secretkey123".to_string()),
            ("SHARE_ACCESS", "read-only".to_string()),
            (
                "SHARE_DRIVE_STATUS",
                win.run_dir.join(guesthouse_share_core::drive::STATUS).display().to_string()
            ),
        ]
    );
}

#[test]
fn windows_shared_folder_server_keeps_the_key_and_folder_out_of_qemu() {
    let mut win = launch();
    win.shared_folder = Some(SharedFolder {
        path: "/Users/alex/My Shared Files".into(),
        read_only: false,
        quarantine: false,
        way: ShareWay::WebDav {
            program: "/helpers/guesthouse-share".into(),
            key: "secretkey123".into(),
            socket: true,
            folders: vec![],
        },
    });
    let args = qemu_args(&win);
    let net = &args.windows(2).find(|p| p[0] == "-netdev").unwrap()[1];
    assert!(net.contains("host-loopback=off"));
    assert!(net.contains("guestfwd=tcp:10.0.2.4:80-unix-connect:share.sock"));
    assert!(!args.iter().any(|a| a.contains("secretkey123") || a.contains("My Shared Files")));
    assert!(qemu_env(&win).is_empty());
}

#[test]
fn linux_shared_folder_adds_fw_cfg_and_virtio_9p_device() {
    let mut linux = Launch { kind: LINUX.into(), ..launch() };
    linux.shared_folder = Some(SharedFolder {
        path: PathBuf::from("/Users/alex/Work,Temp"),
        read_only: true,
        quarantine: false,
        way: ShareWay::Virtio9p { mount_tag: SHARE_MOUNT_TAG.into() },
    });
    let args = qemu_args(&linux);
    assert!(args.contains(&format!("name={SHARE_FILE},string={SHARE_MOUNT_TAG}")));
    assert!(
        args.contains(
            &"local,id=share,path=/Users/alex/Work,,Temp,security_model=mapped-xattr,fmode=0600,dmode=0700,readonly=on".to_string()
        )
    );
    assert!(args.contains(&format!("virtio-9p-pci,fsdev=share,mount_tag={SHARE_MOUNT_TAG}")));
    assert!(qemu_env(&linux).is_empty());
    linux.shared_folder.as_mut().unwrap().read_only = false;
    let args = qemu_args(&linux);
    assert!(
        args.contains(
            &"local,id=share,path=/Users/alex/Work,,Temp,security_model=mapped-xattr,fmode=0600,dmode=0700"
                .to_string()
        )
    );
    assert!(!args.iter().any(|arg| arg.contains("security_model=none")));
    linux.shared_folder.as_mut().unwrap().quarantine = true;
    assert!(
        qemu_args(&linux)
            .iter()
            .any(|arg| arg.ends_with(",security_model=mapped-xattr-quarantine,fmode=0600,dmode=0700"))
    );
    linux.shared_folder.as_mut().unwrap().read_only = true;
    assert!(!qemu_args(&linux).iter().any(|arg| arg.contains("quarantine")));
}

#[test]
fn virtiofs_project_files_do_not_change_the_mount_tag_or_write_access() {
    let mut vm = Launch { kind: LINUX.into(), ..launch() };
    for (read_only, project_files, tag, options) in [
        (true, false, "guesthouse-fs", ""),
        (false, false, "guesthouse-fs-rw", ",writable=on"),
        (true, true, "guesthouse-fs", ",project=on"),
        (false, true, "guesthouse-fs-rw", ",writable=on,project=on"),
    ] {
        vm.shared_folder = Some(SharedFolder {
            path: PathBuf::from("/Users/alex/Shared, Files"),
            read_only,
            quarantine: false,
            way: ShareWay::VirtioFs { project_files },
        });
        let args = qemu_args(&vm);
        assert!(args.contains(&format!("name={SHARE_FILE},string={tag}")));
        assert!(
            args.contains(&format!("guesthouse-fs-pci,id=share,path=/Users/alex/Shared,, Files{options}"))
        );
        assert!(!args.iter().any(|a| a.contains("virtio-9p") || a == "-fsdev"));
        vm.shared_folder.as_mut().unwrap().quarantine = true;
        assert_eq!(qemu_args(&vm).iter().any(|arg| arg.ends_with(",quarantine=on")), !read_only);
        let windows = Launch { kind: WINDOWS.into(), ..vm.clone() };
        assert!(!qemu_args(&windows).iter().any(|a| a.contains(VIRTIOFS_TAG)));
    }
}

#[test]
fn extra_disks_append_nvme_drives_after_existing_devices() {
    let mut vm = launch();
    vm.extra_disks = vec![
        ExtraDiskLaunch {
            path: PathBuf::from("/Volumes/Fast,SSD/games.img"),
            read_only: false,
            controller: DiskController::Nvme,
        },
        ExtraDiskLaunch {
            path: PathBuf::from("/m/win/archive.img"),
            read_only: true,
            controller: DiskController::Nvme,
        },
    ];
    let args = qemu_args(&vm);
    let n = args.len();
    assert_eq!(
        &args[n - 8..],
        &[
            "-drive",
            "if=none,id=extra1,format=raw,file=/Volumes/Fast,,SSD/games.img,discard=unmap",
            "-device",
            "nvme,drive=extra1,serial=extra1",
            "-drive",
            "if=none,id=extra2,format=raw,file=/m/win/archive.img,discard=unmap,readonly=on",
            "-device",
            "nvme,drive=extra2,serial=extra2",
        ]
    );
}

#[test]
fn disk_controller_shares_one_thread_only_for_opted_in_linux_disks() {
    let mut vm = Launch { kind: LINUX.into(), cores: 8, ..launch() };
    let extra = |controller| ExtraDiskLaunch { path: "/m/d,isk".into(), read_only: true, controller };
    vm.extra_disks = vec![extra(DiskController::Nvme), extra(DiskController::VirtioBlk)];
    let plain = qemu_args(&vm);
    assert!(!plain.iter().any(|a| a.contains("iothread")));
    assert!(plain.contains(&"nvme,drive=extra1,serial=extra1".into()));
    assert!(plain.contains(&"virtio-blk-pci,id=extra2-blk,drive=extra2,serial=extra2,num-queues=4".into()));
    vm.extra_disks.push(extra(DiskController::VirtioBlkIoThread));
    vm.extra_disks.push(extra(DiskController::VirtioBlkIoThread));
    let args = qemu_args(&vm);
    assert!(args.contains(&"nvme,drive=hd,serial=win0,bootindex=1".into()));
    assert_eq!(args.iter().filter(|a| *a == "iothread,id=extra-io,poll-max-ns=0").count(), 1);
    assert!(args.contains(&"if=none,id=extra3,format=raw,file=/m/d,,isk,discard=unmap,readonly=on".into()));
    assert_eq!(args.iter().filter(|a| a.ends_with("num-queues=4,iothread=extra-io")).count(), 2);
    vm.cores = 1;
    assert!(qemu_args(&vm).iter().any(|a| a.ends_with("num-queues=1,iothread=extra-io")));
    vm.kind = WINDOWS.into();
    assert!(!qemu_args(&vm).iter().any(|a| a.contains("iothread") || a.contains("virtio-blk")));
}

/// Only a data disk's own arguments change with its controller, and an IOThread comes just before
/// the first disk that uses it: the system disk on NVMe, every device before the data disks and
/// every one after them stay as they were.
#[test]
fn a_virtio_data_disk_changes_only_its_own_arguments() {
    let nvme =
        ExtraDiskLaunch { path: "/m/l/data.img".into(), read_only: false, controller: DiskController::Nvme };
    let on = |controller| ExtraDiskLaunch { controller, ..nvme.clone() };
    let linux = Launch {
        kind: LINUX.into(),
        tpm_socket: Some("/s/Run/win/tpm.sock".into()),
        memory_give_back: true,
        extra_disks: vec![nvme.clone()],
        ..launch()
    };
    let before = qemu_args(&linux);
    let at = before.iter().position(|a| a.starts_with("if=none,id=extra1,")).unwrap() - 1;
    assert_eq!(
        &before[at..at + 4],
        [
            "-drive",
            "if=none,id=extra1,format=raw,file=/m/l/data.img,discard=unmap",
            "-device",
            "nvme,drive=extra1,serial=extra1"
        ]
    );
    let system = [
        "-drive",
        "if=none,id=hd,format=raw,file=/m/win/win.img,discard=unmap",
        "-device",
        "nvme,drive=hd,serial=win0,bootindex=1",
    ];
    assert!(before[..at].windows(4).any(|w| w == system));

    let plain = qemu_args(&Launch { extra_disks: vec![on(DiskController::VirtioBlk)], ..linux.clone() });
    assert_eq!(before[..at], plain[..at]);
    assert_eq!(plain[at + 3], "virtio-blk-pci,id=extra1-blk,drive=extra1,serial=extra1,num-queues=4");
    assert_eq!(before[at + 4..], plain[at + 4..]);

    let threaded =
        qemu_args(&Launch { extra_disks: vec![on(DiskController::VirtioBlkIoThread)], ..linux.clone() });
    assert_eq!(before[..at], threaded[..at]);
    assert_eq!(
        &threaded[at..at + 6],
        [
            "-object",
            "iothread,id=extra-io,poll-max-ns=0",
            "-drive",
            "if=none,id=extra1,format=raw,file=/m/l/data.img,discard=unmap",
            "-device",
            "virtio-blk-pci,id=extra1-blk,drive=extra1,serial=extra1,num-queues=4,iothread=extra-io",
        ]
    );
    assert_eq!(before[at + 4..], threaded[at + 6..]);
    assert_eq!(threaded.iter().filter(|a| a.contains("id=hd,")).count(), 1);
}

/// A Windows machine has no VirtIO block driver on the Mac's install path: whatever its file says,
/// its line has the data disk on NVMe, and a start is refused with the reason.
#[test]
fn a_windows_machine_keeps_its_data_disk_on_nvme_and_a_start_says_why() {
    let folder = std::env::temp_dir().join(format!("gh-launch-disk-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    for file in ["win.img", "code.fd", "vars.fd", "data.img"] {
        std::fs::write(folder.join(file), b"").unwrap();
    }
    let data =
        ExtraDiskLaunch { path: folder.join("data.img"), read_only: false, controller: DiskController::Nvme };
    let windows = Launch {
        disk: folder.join("win.img"),
        firmware_code: folder.join("code.fd"),
        firmware_vars: folder.join("vars.fd"),
        extra_disks: vec![data.clone()],
        ..launch()
    };
    assert_eq!(windows.problem(), None);
    for controller in [DiskController::VirtioBlk, DiskController::VirtioBlkIoThread] {
        let asked =
            Launch { extra_disks: vec![ExtraDiskLaunch { controller, ..data.clone() }], ..windows.clone() };
        assert_eq!(qemu_args(&asked), qemu_args(&windows));
        assert_eq!(asked.problem().as_deref(), Some("Extra disk 1 requires a Linux guest for VirtIO block."));
        let linux = Launch { kind: LINUX.into(), ..asked };
        assert_eq!(linux.problem(), None);
    }
    let _ = std::fs::remove_dir_all(&folder);
}

#[test]
fn network_modes_forwards_and_custom_mac_build_expected_args() {
    use crate::network::{NetworkMode, NetworkSettings, PortForward, Protocol};

    let mut nat = launch();
    nat.network = NetworkSettings {
        mode: NetworkMode::Nat,
        mac: Some("52:54:00:ab:cd:ef".into()),
        forwards: vec![
            PortForward { protocol: Protocol::Tcp, host: 2222, guest: 22 },
            PortForward { protocol: Protocol::Udp, host: 5000, guest: 5001 },
        ],
        bridge_interface: None,
    };
    let args = qemu_args(&nat);
    let netdev = args.windows(2).find(|p| p[0] == "-netdev").unwrap()[1].clone();
    assert!(netdev.contains("host-loopback=off"), "{netdev}");
    assert!(netdev.contains("hostfwd=tcp:127.0.0.1:2222-:22"), "{netdev}");
    assert!(netdev.contains("hostfwd=udp:127.0.0.1:5000-:5001"), "{netdev}");
    assert!(args.contains(&"virtio-net-pci,netdev=net,romfile=,mac=52:54:00:ab:cd:ef".to_string()));

    let mut bridged = launch();
    bridged.network = NetworkSettings {
        mode: NetworkMode::Bridged,
        mac: Some("52:54:00:11:22:33".into()),
        forwards: vec![],
        bridge_interface: Some("en0".into()),
    };
    let b_args = qemu_args(&bridged);
    assert!(b_args.contains(&"vmnet-bridged,id=net,ifname=en0".to_string()));
    assert!(b_args.contains(&"virtio-net-pci,netdev=net,romfile=,mac=52:54:00:11:22:33".to_string()));

    let mut offline = launch();
    offline.network = NetworkSettings { mode: NetworkMode::None, ..Default::default() };
    let o_args = qemu_args(&offline);
    assert!(o_args.windows(2).any(|p| p == ["-nic", "none"]));
    assert!(!o_args.contains(&"-netdev".to_string()));
    assert!(!o_args.iter().any(|a| a.contains("virtio-net-pci")));
}

#[test]
fn large_mtu_changes_both_ends_only_for_linux_nat() {
    use crate::network::NetworkMode;
    for kind in [LINUX, WINDOWS] {
        let mut vm = Launch { kind: kind.into(), ..launch() };
        for mode in [NetworkMode::Nat, NetworkMode::Bridged, NetworkMode::None] {
            vm.network.mode = mode;
            let mut expected = qemu_args(&vm);
            assert!(!expected.iter().any(|arg| arg.contains("mtu=")));
            if kind == LINUX && mode == NetworkMode::Nat {
                expected.iter_mut().find(|arg| *arg == NETWORK).unwrap().push_str(",mtu=32768");
                expected.iter_mut().find(|arg| *arg == NETWORK_DEVICE).unwrap().push_str(",host_mtu=32768");
            }
            assert_eq!(qemu_args(&Launch { large_mtu: true, ..vm.clone() }), expected);
        }
    }
}

#[test]
fn tpm_adds_emulator_chardev_and_tis_device_last() {
    let mut with_tpm = launch();
    with_tpm.tpm_socket = Some("/s/Run/win/tpm.sock".into());
    with_tpm.tpm_state = Some("/m/win/tpm".into());
    let args = qemu_args(&with_tpm);
    assert!(args.ends_with(&[
        "-chardev".to_owned(),
        "socket,id=tpm,path=/s/Run/win/tpm.sock".to_owned(),
        "-tpmdev".to_owned(),
        "emulator,id=tpm0,chardev=tpm".to_owned(),
        "-device".to_owned(),
        "tpm-tis-device,tpmdev=tpm0".to_owned(),
    ]));
}

/// A Linux machine gets the Mac's random numbers, after the devices it names by slot; a Windows
/// machine, which has no driver for the device, does not.
#[test]
fn a_linux_machine_gets_a_random_number_device_and_windows_does_not() {
    let linux = qemu_args(&Launch { kind: LINUX.into(), ..launch() });
    let at = linux.iter().position(|arg| arg == RNG_DEVICE).expect("the device");
    assert_eq!(linux[at - 1], "-device");
    let nic = linux.iter().position(|arg| arg.starts_with("virtio-net-pci")).expect("a network card");
    assert!(nic < at);
    assert_eq!(linux.iter().filter(|arg| arg.contains("virtio-rng")).count(), 1);
    for kind in ["windows", "other"] {
        let other = qemu_args(&Launch { kind: kind.into(), ..launch() });
        assert!(!other.iter().any(|arg| arg.contains("virtio-rng")), "{kind}");
    }
}

/// A Linux machine that asks for its memory to be given back gets the balloon after every other
/// device, so no device before it moves on the bus; without the key, and for any other kind, the
/// line is as before.
#[test]
fn a_linux_machine_that_gives_memory_back_gets_the_balloon_last_and_nothing_moves() {
    let linux = Launch {
        kind: LINUX.into(),
        tso: true,
        tpm_socket: Some("/s/Run/win/tpm.sock".into()),
        extra_disks: vec![ExtraDiskLaunch {
            path: "/m/win/extra.img".into(),
            read_only: false,
            controller: DiskController::Nvme,
        }],
        ..launch()
    };
    let plain = qemu_args(&linux);
    assert!(!plain.iter().any(|arg| arg.contains("balloon")));
    let given = qemu_args(&Launch { memory_give_back: true, ..linux.clone() });
    let mut want = plain.clone();
    want.extend(["-device", BALLOON_DEVICE].map(String::from));
    assert_eq!(given, want);
    assert_eq!(BALLOON_DEVICE, "virtio-balloon-pci,id=balloon,free-page-reporting=on,deflate-on-oom=on");
    for kind in ["windows", "Linux", "other"] {
        let other = Launch { kind: kind.into(), memory_give_back: true, ..launch() };
        assert!(!qemu_args(&other).iter().any(|arg| arg.contains("balloon")), "{kind}");
    }
}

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
