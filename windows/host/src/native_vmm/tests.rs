use super::*;
use crate::settings::{DriveChoice, Share};
use crate::snapshots::Disks;
use guesthouse_control::Forward;
use std::fs;

/// A folder of the test's own, gone with it.
struct Folder(PathBuf);

impl Folder {
    fn new(test: &str) -> Self {
        let folder = std::env::temp_dir().join(format!("gh-native-{test}-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        Self(folder)
    }

    fn file(&self, name: &str, contents: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, contents).unwrap();
        path
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A machine with nothing the VMM hasn't got, and no network.
fn plain(disk: PathBuf) -> BootSettings {
    BootSettings {
        memory_mb: 3072,
        processors: 3,
        gpu: GpuChoice::None,
        network: false,
        ..BootSettings::new("guesthouse-test", disk)
    }
}

fn linux() -> Record {
    Record {
        guest: Guest::Linux,
        installed: true,
        mac: Some("00-15-5D-0A-0B-0C".into()),
        ..Record::default()
    }
}

fn launch(folder: &Folder) -> Launch {
    Launch {
        start: Some(Start::Kernel {
            kernel: folder.0.join("kernel"),
            initrd: folder.0.join("initrd"),
            append: "console=ttyS0 panic=-1".into(),
        }),
        held: Held::Own,
        tpm: None,
        can_have_hyper_vs_devices: true,
        can_bridge: false,
        no_nesting: None,
        has_few_rights: true,
        console_log: folder.0.join("console.log"),
    }
}

fn firmware(folder: &Folder) -> Option<Start> {
    Some(Start::Firmware(Firmware::in_folder(&folder.0.join("firmware"))))
}

fn pipes() -> Pipes {
    Pipes::new(PIPES, "guesthouse-test", "7")
}

fn refusal(settings: &BootSettings, record: &Record, launch: &Launch) -> String {
    needs(settings, record, launch).unwrap_err()
}

#[test]
fn a_machine_the_vmm_can_run_is_put_in_its_words() {
    let folder = Folder::new("words");
    let disk = folder.file("m.vhdx", &[0; 512]);
    let path = |name: &str| folder.0.join(name).display().to_string();
    let spec = json!({"path": disk, "read_only": false}).to_string();
    let words = |network: &[&str]| -> Vec<OsString> {
        #[rustfmt::skip]
        let before = [
            "--guest", "linux", "--cpus", "3", "--memory-mb", "3072", "--hyperv", "on",
            "--require-sandbox", "1", "--kernel", &path("kernel"), "--initrd", &path("initrd"), "--append", "console=ttyS0 panic=-1",
            "--disk-spec", &spec,
        ];
        let log = path("console.log");
        let after = ["--xhci", "1", "--console-log", &log, "--console-log-leave-out", "guesthouse: ctl "];
        [&before, network, &after].concat().into_iter().map(OsString::from).collect()
    };
    let without = plain(disk);
    let needed = |settings: &BootSettings| needs(settings, &linux(), &launch(&folder)).unwrap();
    assert_eq!((needed(&without).line, needed(&without).network), (words(&["--no-net", "1"]), None));

    let web = Forward { host_port: 8080, guest_port: 80 };
    let with = BootSettings { network: true, ssh_port: Some(2201), forwards: vec![web], ..without.clone() };
    let mac = [0x00, 0x15, 0x5d, 0x0a, 0x0b, 0x0c];
    let network = GuestNetwork {
        mac,
        bridge: None,
        forwards: vec![(2201, 22), (8080, 80)],
        for_others: vec![8080],
        listens_at: Ipv4Addr::UNSPECIFIED,
    };
    assert_eq!(needed(&with).line, words(&["--mac", "00:15:5D:0A:0B:0C"]));
    assert_eq!(needed(&with).network, Some(network));
    for broken in [None, Some("00-15-5D-0A-0B".into()), Some("00-15-5D-0A-0B-0C-0D".into())] {
        let record = Record { mac: broken, ..linux() };
        assert!(refusal(&with, &record, &launch(&folder)).contains("isn't an address"));
    }
    // The folders are on the bus of Hyper-V's devices, and its card isn't. Which they are is not the VMM's to know.
    let share = Share { folder: folder.0.join("of the user's"), read_only: false, slot: 0 };
    let sharing = needed(&BootSettings { shares: vec![share], ..with.clone() });
    assert_eq!((sharing.line, sharing.files), (words(&["--mac", "00:15:5D:0A:0B:0C"]), needed(&with).files));
    // A port leads nowhere without a network, and SSH's does by Hyper-V's sockets, which the VMM hears of later.
    let offline = BootSettings { network: false, ..with };
    assert_eq!(needed(&offline), needed(&without));
    assert_eq!(called(&offline, &linux()), Some(Called::Ssh(2201)));
    let not_set_up = Record { installed: false, ..linux() };
    let windows = Record { guest: Guest::Windows, ..linux() };
    assert_eq!([&not_set_up, &windows].map(|record| called(&offline, record)), [None, Some(Called::Helper)]);
    let with = BootSettings { network: true, ..offline };
    assert_eq!([&linux(), &windows].map(|record| called(&with, record)), [None, Some(Called::Helper)]);
}

/// Snapshots' disks that are there and hold only which one they're made on.
struct Empty;

impl Disks for Empty {
    fn differencing(&self, child: &Path, parent: &Path) -> Result<(), String> {
        fs::write(child, parent.to_str().unwrap()).map_err(|error| error.to_string())
    }

    fn copy_secret(&self, _: &Path, _: &Path) -> Result<(), String> {
        unreachable!()
    }

    fn merge_into_parent(&self, _: &Path) -> Result<(), String> {
        unreachable!()
    }

    fn knows(&self, child: &Path, parent: &Path) -> Result<bool, String> {
        Ok(self.parent_of(child)? == parent)
    }

    fn names(&self, child: &Path, parent: &Path) -> Result<bool, String> {
        self.knows(child, parent)
    }

    fn know_again(&self, _: &Path, _: &Path) -> Result<(), String> {
        unreachable!()
    }

    fn names_no_parent(&self, _: &Path) -> Result<(), String> {
        Ok(())
    }

    fn knows_its_parent(&self, _: &Path) -> Result<bool, String> {
        unreachable!()
    }

    fn is_unreadable(&self, _: &Path) -> bool {
        false
    }

    fn is_damaged(&self, _: &Path) -> bool {
        false
    }

    fn set_parent(&self, _: &Path, _: &Path) -> Result<(), String> {
        Ok(())
    }

    fn parent_of(&self, child: &Path) -> Result<PathBuf, String> {
        fs::read_to_string(child).map(PathBuf::from).map_err(|error| error.to_string())
    }
}

#[test]
fn the_vmm_is_let_at_the_machines_own_files_and_at_no_others() {
    let folder = Folder::new("files");
    let disk = folder.file("m.vhdx", b"vhdxfile");
    let settings = plain(disk.clone());
    let in_folder = |name: &str| folder.0.join(name);
    let files = || needs(&settings, &linux(), &launch(&folder)).unwrap().files;
    let (own, log) = ((disk.clone(), Use::Changes), (in_folder("console.log"), Use::Changes));
    assert_eq!(files(), [own.clone(), log.clone()]);

    // The snapshots that its disk is made on, and what the host puts on a disk for it.
    folder.file("m.files.vhdx", b"vhdxfile");
    let ids = [1, 2].map(|now| snapshots::take(&disk, "", now, &Empty).unwrap());
    let snapshot = |id| (guesthouse_snapshot_core::windows_host::snapshot_disk(&disk, id), Use::Reads);
    let host = (in_folder("m.files.vhdx"), Use::Reads);
    assert_eq!(files(), [snapshot(ids[1]), snapshot(ids[0]), own.clone(), host.clone(), log.clone()]);
    snapshots::revert(&disk, ids[0], &Empty).unwrap();
    assert_eq!(files(), [snapshot(ids[0]), own.clone(), host, log]);

    // The machine's own variables, and nothing of the firmware's folder, which every machine starts from.
    let start = firmware(&folder);
    let windows = Record { guest: Guest::Windows, ..linux() };
    let without_a_tpm = BootSettings { tpm: false, ..settings.clone() };
    let needed = needs(&without_a_tpm, &windows, &Launch { start, ..launch(&folder) }).unwrap();
    assert_eq!(needed.files[0], (in_folder("m.vars.fd"), Use::Changes));
    assert!(needed.files.iter().all(|(file, _)| !file.starts_with(in_folder("firmware"))));

    // An installer that somebody keeps elsewhere isn't let at.
    for elsewhere in [folder.0.with_file_name("linux.iso"), in_folder("..").join("linux.iso")] {
        let record = Record { installed: false, installer: Some(elsewhere), ..linux() };
        let refused = refusal(&settings, &record, &launch(&folder));
        assert!(refused.contains("linux.iso isn't in the machine's folder"), "{refused}");
    }
}

/// The VMM's own reading of the words, so that neither changes without the other.
#[cfg(windows)]
#[test]
fn the_vmm_reads_from_the_words_what_was_meant() {
    use guesthouse_vmm::machine::{BootOrder, NetCard};
    use guesthouse_vmm::{CliParseOutcome, DiskController, GuestOs, MachineConfig};

    let folder = Folder::new("read");
    let disk = folder.file("m.vhdx", &[0; 512]);
    let files = folder.file("m.files.vhdx", &[0; 512]);
    let read = |settings: &BootSettings, record: &Record, launch: &Launch| {
        let needs = needs(settings, record, launch).unwrap();
        let words = needs.line.into_iter().map(|word| word.into_string().unwrap());
        let pipes = pipes();
        let of_pipes = pipes.all_words(true, true, true);
        // By its keeper, with made up numbers.
        let network = needs.network.iter().flat_map(|_| ["--net-helper-handles", "section=4"]);
        let tpm = needs.tpm.iter().flat_map(|_| ["--tpm-handles", "requests=12"]);
        let given = network.chain(tpm).chain(["--frame-memory", "8"]).map(str::to_owned);
        match MachineConfig::parse_args(words.chain(of_pipes).chain(given)) {
            Ok(CliParseOutcome::Run(config)) => config,
            _ => panic!("the VMM doesn't take the words"),
        }
    };
    let (without, launch) = (plain(disk.clone()), launch(&folder));
    let config = read(&without, &linux(), &launch);
    assert_eq!((config.guest, config.cpus, config.memory_mb), (GuestOs::Linux, 3, 3072));
    let disks: Vec<_> = config.disks.iter().map(|disk| (disk.path.clone(), disk.read_only)).collect();
    assert_eq!(disks, [(disk.clone(), false), (files.clone(), true)]);
    let on = |config: &MachineConfig| -> Vec<_> {
        config.disks.iter().map(|disk| disk.effective_controller(config.disk_controller)).collect()
    };
    assert_eq!(on(&config), [DiskController::Virtio; 2]);
    assert_eq!(config.kernel, Some(folder.0.join("kernel")));
    assert_eq!(config.initrd, Some(folder.0.join("initrd")));
    assert_eq!(config.append.as_deref(), Some("console=ttyS0 panic=-1"));
    assert_eq!(config.console_log, Some(folder.0.join("console.log")));
    assert_eq!(config.console_log_leave_out.as_deref(), Some(CHANNEL));
    let pipe = |path: Option<PathBuf>| path.unwrap().into_os_string().into_string().unwrap();
    let [port] = &config.virtio_serial.ports[..] else { panic!("{:?}", config.virtio_serial) };
    // The guest's program and its rule for the port know it by this name.
    assert_eq!(port.name, "com.ruxn.guesthouse.clipboard");
    let read_pipes = Pipes {
        control: pipe(config.vmm_sock),
        frames: pipe(config.frame_sock),
        input: pipe(config.input_sock),
        serial: pipe(config.serial_sock),
        sound: pipe(config.sound_sock),
        camera: pipe(config.camera_sock),
        clipboard: pipe(Some(port.socket.clone())),
    };
    assert_eq!(read_pipes, pipes());
    assert_eq!(config.xhci, Some(true));
    assert!(config.require_sandbox);
    assert!(config.no_net && !config.sound_microphone);

    let web = Forward { host_port: 8080, guest_port: 80 };
    let with = BootSettings { network: true, ssh_port: Some(2201), forwards: vec![web], ..without };
    let config = read(&with, &linux(), &launch);
    assert_eq!(config.mac, [0x00, 0x15, 0x5d, 0x0a, 0x0b, 0x0c]);
    // Its clock is kept right by one of Hyper-V's devices, but its network card is virtio's.
    assert!(config.hyperv_enabled() && config.net_card == NetCard::Virtio);
    let on_an_old_windows = Launch { can_have_hyper_vs_devices: false, ..launch.clone() };
    assert!(!read(&with, &linux(), &on_an_old_windows).hyperv_enabled());
    assert!(!config.no_net && !config.nested);
    // The VMM refuses the two together.
    let nested = BootSettings { nested_virtualization: true, ..with.clone() };
    let config = read(&nested, &linux(), &launch);
    assert!(config.nested && !config.hyperv_enabled() && config.net_card == NetCard::Virtio);
    // So such a guest isn't said to be asked by Hyper-V's shutdown service either.
    assert!(launch.gives_hyper_vs_devices(&with) && !launch.gives_hyper_vs_devices(&nested));

    // With firmware it starts from the first disk. That is the machine's own but for an installer, which has its
    // disc and is on the other, that the guest only reads.
    let launch = Launch { start: firmware(&folder), ..launch.clone() };
    let (code, own) = (folder.0.join(r"firmware\OVMF_CODE.fd"), Some(folder.0.join("m.vars.fd")));
    let config = read(&with, &linux(), &launch);
    assert_eq!((&config.code_path, &config.uefi_vars, &config.kernel), (&code, &own, &None));
    assert!(config.vars_path.as_os_str().is_empty() && !config.secure_boot.on);
    assert_eq!((config.boot_order, config.cdrom), (Some(BootOrder::HdCd), None));
    assert_eq!((&config.disks[0].path, config.disks[0].read_only), (&disk, false));
    let installer = Some(folder.file("linux.iso", &[0; 2048]));
    let new = Record { installed: false, installer: installer.clone(), ..linux() };
    let config = read(&with, &new, &launch);
    assert_eq!((config.boot_order, config.cdrom), (Some(BootOrder::HdCd), installer));
    let disks: Vec<_> = config.disks.iter().map(|disk| (disk.path.clone(), disk.read_only)).collect();
    assert_eq!(disks, [(files, true), (disk, false)]);

    // Windows has drivers for NVMe and for Hyper-V's devices, and none for virtio's disk and network card. It has no
    // sshd to lead to.
    let windows = Record { guest: Guest::Windows, ..linux() };
    let with = BootSettings { tpm: false, ..with };
    let config = read(&with, &windows, &launch);
    assert_eq!(config.guest, GuestOs::Windows);
    assert!(on(&config).iter().all(|controller| *controller == DiskController::Nvme), "{:?}", config.disks);
    assert!(config.hyperv_enabled() && config.net_card == NetCard::HyperV);
    assert_eq!((config.no_net, config.mac), (false, [0x00, 0x15, 0x5d, 0x0a, 0x0b, 0x0c]));
    let alone = read(&BootSettings { network: false, ..with.clone() }, &windows, &launch);
    assert!(alone.no_net && alone.hyperv_enabled());
    assert_eq!(needs(&with, &windows, &launch).unwrap().network.unwrap().forwards, [(8080, 80)]);
    assert!(!config.tpm_enabled());
    assert_eq!((config.code_path, config.uefi_vars, config.kernel), (code, own, None));
    assert!(config.secure_boot.on && !config.secure_boot.keys_unlocked);

    let with = BootSettings { tpm: true, ..with };
    let config = read(&with, &windows, &Launch { tpm: Some(Tpm::BuiltIn), ..launch.clone() });
    assert_eq!((config.tpm_builtin, config.tpm_state), (true, Some(folder.0.join("m.tpm"))));
    let config = read(&with, &windows, &Launch { tpm: Some(Tpm::Full), ..launch });
    assert_eq!((config.tpm_handles.as_deref(), config.tpm_state), (Some("requests=12"), None));
}

/// It has no file for a disk, not even one that is beside its record. The disk comes by handles, at each start.
#[test]
fn a_machine_from_a_drive_has_no_disk_among_its_files() {
    let folder = Folder::new("drive");
    let disk = folder.0.join("m.vhdx");
    folder.file("m.files.vhdx", b"vhdxfile");
    let settings = BootSettings { drive: Some(DriveChoice::numbered(1, &[2])), ..plain(disk) };
    for held in [Held::Own, Held::Nobody] {
        let launch = Launch { start: firmware(&folder), held, ..launch(&folder) };
        let needed = needs(&settings, &linux(), &launch).unwrap();
        assert!(!needed.line.iter().any(|word| word == "--disk-spec"), "{:?}", needed.line);
        let files = ["m.vars.fd", "console.log"].map(|name| (folder.0.join(name), Use::Changes));
        assert_eq!(needed.files, files);
    }

    // Its system may have been set up on Hyper-V, and by a Guesthouse that knew nothing else.
    let old = "# guesthouse drive manifest 1\nadd /usr/local/lib/guesthouse/guest-mode.sh\n";
    let list = "drive-setup-manifest.txt";
    folder.file(list, old.as_bytes());
    let refused = refusal(&settings, &linux(), &launch(&folder));
    assert!(refused.contains("set it up on Hyper-V, or remove Guesthouse from it there, first"), "{refused}");
    folder.file(list, format!("{old}{}\n", crate::drive_setup::plan::KNOWS_THE_OWN_VMM).as_bytes());
    assert!(needs(&settings, &linux(), &launch(&folder)).is_ok());

    // What sets up its system starts from another disk of its own, on Hyper-V.
    folder.file("drive-setup.vhdx", b"vhdxfile");
    let refused = refusal(&settings, &linux(), &launch(&folder));
    assert!(
        refused.contains("only Hyper-V does") && refused.contains("Turn off Native Backend"),
        "{refused}"
    );
    // That is nothing to a machine with a disk of its own.
    folder.file(list, old.as_bytes());
    let with_a_disk = plain(folder.file("m.vhdx", b"vhdxfile"));
    assert!(needs(&with_a_disk, &linux(), &launch(&folder)).is_ok());
}

#[test]
fn what_the_vmm_has_nothing_for_is_refused_by_name() {
    let folder = Folder::new("missing");
    let plain = plain(folder.file("m.vhdx", &[0; 512]));
    let share = Share { folder: folder.0.clone(), read_only: true, slot: 0 };
    let bridge = Some("Ethernet".into());
    let machine = || plain.clone();
    let without_a_tpm = || BootSettings { tpm: false, ..plain.clone() };
    let windows = || Record { guest: Guest::Windows, ..linux() };
    for (settings, record, said) in [
        (machine(), Record { installed: false, ..linux() }, "its installer isn't there"),
        (machine(), windows(), "a TPM"),
        (BootSettings { gpu: GpuChoice::Default, ..machine() }, linux(), "a graphics card"),
        (BootSettings { network: true, bridge, ..machine() }, linux(), "bridged"),
        (
            BootSettings { nested_virtualization: true, ..without_a_tpm() },
            windows(),
            "virtual machines of its own, and",
        ),
        (BootSettings { processors: 65, ..machine() }, linux(), "more than 64 processors"),
    ] {
        let refused = refusal(&settings, &record, &launch(&folder));
        assert!(refused.contains(said), "{refused}");
        assert!(!refused.contains("; "), "only what is missing: {refused}");
        // It runs on Hyper-V then, if it's not this VMM that has its firmware's settings.
        assert!(refused.contains("Hyper-V can't run it instead"), "{refused}");
        let nobodys = Launch { held: Held::Nobody, ..launch(&folder) };
        assert!(refusal(&settings, &record, &nobodys).contains("Turn off Native Backend"));
    }
    let on_an_old_windows = Launch { can_have_hyper_vs_devices: false, ..launch(&folder) };
    assert!(refusal(&without_a_tpm(), &windows(), &on_an_old_windows).contains("Windows is too old"));
    assert!(needs(&plain, &linux(), &on_an_old_windows).is_ok());
    let shares = BootSettings { shares: vec![share], ..machine() };
    assert!(refusal(&shares, &linux(), &on_an_old_windows).contains("its shared folders need"));
    let nested = BootSettings { nested_virtualization: true, ..without_a_tpm() };
    let without = Launch { no_nesting: Some("it has no NestedVirtSupport (0x0)".into()), ..launch(&folder) };
    for record in [linux(), windows()] {
        let refused = refusal(&nested, &record, &without);
        assert!(
            refused.contains("doesn't offer on this PC: it has no NestedVirtSupport (0x0)."),
            "{refused}"
        );
        assert!(!refused.contains("; "), "{refused}");
        assert!(needs(&without_a_tpm(), &record, &without).is_ok());
    }
    // It would start without its folders otherwise.
    let both = BootSettings { nested_virtualization: true, ..shares.clone() };
    let refused = refusal(&both, &linux(), &launch(&folder));
    assert!(
        refused.contains("then it has no Hyper-V sockets, which its shared folders need. Hyper-V"),
        "{refused}"
    );
    assert!(!refused.contains("; "), "{refused}");
    for one in [shares, BootSettings { nested_virtualization: true, ..machine() }] {
        assert!(needs(&one, &linux(), &launch(&folder)).is_ok());
    }
    let nothing = Launch { start: None, ..launch(&folder) };
    assert!(refusal(&plain, &linux(), &nothing).contains("firmware"));
    let without_a_jail = Launch { has_few_rights: false, ..launch(&folder) };
    assert!(refusal(&plain, &linux(), &without_a_jail).contains("all the rights"));

    let desktop = Record { desktop: Some(crate::machine::Desktop::Gnome), ..linux() };
    assert!(needs(&plain, &desktop, &launch(&folder)).is_ok());
    // A new one needs no installer, as the service has put Windows on its disk already.
    for installed in [false, true] {
        let windows = Record { installed, ..windows() };
        assert!(needs(&without_a_tpm(), &windows, &launch(&folder)).is_ok());
    }
}

/// Whoever chooses the settings is told what the start would refuse them for, and of nothing that isn't theirs.
#[test]
fn what_its_settings_lack_the_vmm_for_is_known_before_a_start() {
    let folder = Folder::new("chosen");
    let disk = folder.0.join("not-there-yet.vhdx");
    let plain = plain(disk);
    for guest in [Guest::Linux, Guest::Windows] {
        assert_eq!(lacks_for(&plain, guest, true, false, None), [""; 0], "{guest:?}");
    }
    let share = Share { folder: folder.0.clone(), read_only: true, slot: 0 };
    let much = BootSettings { gpu: GpuChoice::Default, shares: vec![share], ..plain.clone() };
    assert_eq!(lacks_for(&much, Guest::Linux, true, false, None), ["it has a graphics card"]);
    let on_an_old_windows = lacks_for(&much, Guest::Linux, false, false, None);
    let [card, folders] = &on_an_old_windows[..] else { panic!("{on_an_old_windows:?}") };
    assert_eq!(card, "it has a graphics card");
    assert!(folders.contains("too old") && folders.ends_with("which its shared folders need"), "{folders}");
    assert!(lacks_for(&plain, Guest::Windows, false, false, None)[0].contains("Windows is too old"));
    let nested = BootSettings { nested_virtualization: true, ..plain };
    assert_eq!(lacks_for(&nested, Guest::Linux, true, false, None), [""; 0]);
    assert!(
        lacks_for(&nested, Guest::Windows, true, false, None)[0].contains("virtual machines of its own, and")
    );
    let sharing = BootSettings { shares: much.shares, ..nested.clone() };
    let lacks = lacks_for(&sharing, Guest::Linux, true, false, None);
    assert!(lacks.len() == 1 && lacks[0].ends_with("which its shared folders need"), "{lacks:?}");
    let on_this_pc = lacks_for(&nested, Guest::Linux, true, false, Some("not here".into()));
    assert!(on_this_pc[0].ends_with("doesn't offer on this PC: not here"), "{on_this_pc:?}");
}

/// It would start with an empty TPM or without what its firmware knew. What it's told is what it has, once.
#[test]
fn a_machine_that_another_vmm_has_is_refused() {
    let folder = Folder::new("others");
    let machine = plain(folder.file("m.vhdx", &[0; 512]));
    let windows = Record { guest: Guest::Windows, ..linux() };
    let without_a_tpm = BootSettings { tpm: false, ..machine.clone() };
    let with = |held| Launch { start: firmware(&folder), held, ..launch(&folder) };
    for (settings, record) in [(&machine, &linux()), (&machine, &windows), (&without_a_tpm, &windows)] {
        let refused = refusal(settings, record, &with(Held::HyperV));
        assert!(refused.contains("it has run on Hyper-V, which has its firmware's settings"), "{refused}");
        assert!(refused.contains("Turn off Native Backend") && !refused.contains("; "), "{refused}");
    }
    for (held, instead) in
        [(Held::Lost, "Hyper-V can't run it instead"), (Held::Unknown, "Turn off Native Backend")]
    {
        let refused = refusal(&machine, &linux(), &with(held));
        assert!(refused.contains("isn't beside its disk") && refused.contains(instead), "{refused}");
        assert_eq!(refused.contains("Going back to a snapshot"), held == Held::Lost, "{refused}");
    }
    for held in [Held::Own, Held::Nobody] {
        assert!(needs(&machine, &linux(), &with(held)).is_ok());
    }
}

#[test]
fn a_windows_machine_has_the_tpm_whose_state_is_beside_its_disk() {
    let folder = Folder::new("with-a-state");
    let settings = plain(folder.file("m.vhdx", &[0; 512]));
    let windows = Record { guest: Guest::Windows, ..linux() };
    let state = folder.0.join("m.tpm");
    let with = |tpm| Launch { tpm: Some(tpm), ..launch(&folder) };
    let without = needs(&settings, &linux(), &launch(&folder)).unwrap();

    // The small one is in the VMM, which has its state.
    let small = needs(&settings, &windows, &with(Tpm::BuiltIn)).unwrap();
    let words = ["--tpm-builtin".into(), "1".into(), "--tpm-state".into(), OsString::from(&state)];
    assert!(small.line.windows(4).any(|four| four == words), "{:?}", small.line);
    assert!(small.files.contains(&(state.clone(), Use::Changes)));
    assert_eq!(small.tpm, None);

    // The full one is another program. The VMM isn't let at its state, nor told where it is.
    let full = needs(&settings, &windows, &with(Tpm::Full)).unwrap();
    assert_eq!((full.tpm.as_ref(), &full.files), (Some(&state), &without.files));
    assert!(!full.line.iter().any(|word| word.to_string_lossy().contains("tpm")), "{:?}", full.line);

    // One that the machine isn't to have stays where it is.
    let off = BootSettings { tpm: false, ..settings.clone() };
    for (settings, record) in [(&off, &windows), (&settings, &linux())] {
        for tpm in [Tpm::BuiltIn, Tpm::Full] {
            let needs = needs(settings, record, &with(tpm)).unwrap();
            assert_eq!((needs.tpm, needs.files), (None, without.files.clone()));
        }
    }
}

/// A new machine as the app makes it, which nothing here can start yet. What stands in the way is said
/// all at once, and what no longer does isn't.
#[test]
fn a_machine_as_the_app_makes_it_is_told_everything_that_is_missing() {
    let folder = Folder::new("usual");
    let settings = BootSettings::new("guesthouse-win", folder.file("win.vhdx", b"vhdxfile"));
    let record = Record { installed: true, ..Record::default() };
    let launch = Launch { start: None, held: Held::Unknown, has_few_rights: false, ..launch(&folder) };
    let refused = refusal(&settings, &record, &launch);
    for said in ["a graphics card", "a TPM", "the firmware", "all the rights"] {
        assert!(refused.contains(said), "{refused}");
    }
    assert_eq!(refused.matches("; ").count(), 3, "{refused}");
}

#[test]
fn the_guests_clipboard_helper_looks_for_the_port_that_the_vmm_makes() {
    let [flag, port] = pipes().clipboard_words();
    let name = port.strip_suffix(r"=\\.\pipe\guesthouse-test-clipboard-7").unwrap();
    assert_eq!(flag, "--virtio-serial-port");
    let device = format!("/dev/virtio-ports/{name}");
    let rule = format!("ATTR{{name}}==\"{name}\"");
    for (file, said) in [
        ("clipboard.py", &device),
        ("guesthouse-clipboard.service", &device),
        ("70-guesthouse-clipboard.rules", &rule),
        ("gpu.sh", &device),
    ] {
        let path = format!(r"guesthouse\{file}");
        let (_, text) = crate::guest::linux::FILES.iter().find(|(name, _)| *name == path).unwrap();
        assert!(text.contains(said.as_str()), "{file} has no {said}");
    }
}

#[test]
fn the_cameras_pipe_is_no_containers_either() {
    let pipe = r"\\.\pipe\guesthouse-test-camera-7";
    assert_eq!(pipes().camera_words(), ["--camera-sock", pipe]);
    assert_eq!(Pipes::in_a_container(PIPES_INSIDE, "guesthouse-test", "7").camera, pipe);
}

#[test]
fn the_sounds_pipe_is_no_containers_and_nothing_is_said_of_a_microphone() {
    let pipes = pipes();
    let pipe = r"\\.\pipe\guesthouse-test-sound-7";
    assert_eq!(pipes.sound_words(), ["--sound-sock", pipe]);
    // Which isn't in the container's place.
    let inside = Pipes::in_a_container(PIPES_INSIDE, "guesthouse-test", "7");
    assert_eq!((inside.sound, inside.control), (pipes.sound, r"\\.\pipe\LOCAL\machine-vmm-7".into()));
}
