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
        tpm: None,
        has_few_rights: true,
        console_log: folder.0.join("console.log"),
    }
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
            "--guest", "linux", "--cpus", "3", "--memory-mb", "3072", "--hyperv", "off",
            "--require-sandbox", "1", "--kernel", &path("kernel"), "--initrd", &path("initrd"), "--append", "console=ttyS0 panic=-1",
            "--disk-spec", &spec,
        ];
        let after = ["--xhci", "1", "--console-log", &path("console.log")];
        [&before, network, &after].concat().into_iter().map(OsString::from).collect()
    };
    let without = plain(disk);
    let needed = |settings: &BootSettings| needs(settings, &linux(), &launch(&folder)).unwrap();
    assert_eq!((needed(&without).line, needed(&without).network), (words(&["--no-net", "1"]), None));

    let web = Forward { host_port: 8080, guest_port: 80 };
    let with = BootSettings { network: true, ssh_port: Some(2201), forwards: vec![web], ..without.clone() };
    let mac = [0x00, 0x15, 0x5d, 0x0a, 0x0b, 0x0c];
    let network = GuestNetwork { mac, forwards: vec![(2201, 22), (8080, 80)] };
    assert_eq!(needed(&with).line, words(&["--mac", "00:15:5D:0A:0B:0C"]));
    assert_eq!(needed(&with).network, Some(network));
    for broken in [None, Some("00-15-5D-0A-0B".into()), Some("00-15-5D-0A-0B-0C-0D".into())] {
        let record = Record { mac: broken, ..linux() };
        assert!(refusal(&with, &record, &launch(&folder)).contains("isn't an address"));
    }
    // A port leads nowhere without a network.
    assert_eq!(needed(&BootSettings { network: false, ..with }), needed(&without));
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

    fn knows_its_parent(&self, _: &Path) -> Result<bool, String> {
        unreachable!()
    }

    fn is_damaged(&self, _: &Path) -> bool {
        false
    }

    fn set_parent(&self, _: &Path, _: &Path) -> Result<(), String> {
        unreachable!()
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

    let start = |vars: PathBuf| Some(Start::Firmware { code: "C:/firmware/code.fd".into(), vars });
    let windows = Record { guest: Guest::Windows, ..linux() };
    let settings = BootSettings { tpm: false, ..settings.clone() };
    let with = |vars| needs(&settings, &windows, &Launch { start: start(vars), ..launch(&folder) });
    assert_eq!(with(in_folder("vars.fd")).unwrap().files[0], (in_folder("vars.fd"), Use::Changes));
    for elsewhere in [folder.0.with_file_name("vars.fd"), in_folder("..").join("vars.fd")] {
        let refused = with(elsewhere).unwrap_err();
        assert!(refused.contains("vars.fd isn't in the machine's folder"), "{refused}");
    }
}

/// The VMM's own reading of the words, so that neither changes without the other.
#[cfg(windows)]
#[test]
fn the_vmm_reads_from_the_words_what_was_meant() {
    use guesthouse_vmm::{CliParseOutcome, GuestOs, MachineConfig};

    let folder = Folder::new("read");
    let disk = folder.file("m.vhdx", &[0; 512]);
    let files = folder.file("m.files.vhdx", &[0; 512]);
    let read = |settings: &BootSettings, record: &Record, launch: &Launch| {
        let needs = needs(settings, record, launch).unwrap();
        let words = needs.line.into_iter().map(|word| word.into_string().unwrap());
        let pipes = pipes();
        let of_pipes = pipes.words().into_iter().chain(pipes.sound_words());
        // By its keeper, with made up numbers.
        let network = needs.network.iter().flat_map(|_| ["--net-helper-handles", "section=4"]);
        let tpm = needs.tpm.iter().flat_map(|_| ["--tpm-handles", "requests=12"]);
        let given = of_pipes.chain(network).chain(tpm).chain(["--frame-memory", "8"]).map(str::to_owned);
        match MachineConfig::parse_args(words.chain(given)) {
            Ok(CliParseOutcome::Run(config)) => config,
            _ => panic!("the VMM doesn't take the words"),
        }
    };
    let (without, launch) = (plain(disk.clone()), launch(&folder));
    let config = read(&without, &linux(), &launch);
    assert_eq!((config.guest, config.cpus, config.memory_mb), (GuestOs::Linux, 3, 3072));
    let disks: Vec<_> = config.disks.iter().map(|disk| (disk.path.clone(), disk.read_only)).collect();
    assert_eq!(disks, [(disk.clone(), false), (files.clone(), true)]);
    assert_eq!(config.kernel, Some(folder.0.join("kernel")));
    assert_eq!(config.initrd, Some(folder.0.join("initrd")));
    assert_eq!(config.append.as_deref(), Some("console=ttyS0 panic=-1"));
    assert_eq!(config.console_log, Some(folder.0.join("console.log")));
    let pipe = |path: Option<PathBuf>| path.unwrap().into_os_string().into_string().unwrap();
    let read_pipes = Pipes {
        control: pipe(config.vmm_sock),
        frames: pipe(config.frame_sock),
        input: pipe(config.input_sock),
        sound: pipe(config.sound_sock),
    };
    assert_eq!(read_pipes, pipes());
    assert_eq!(config.xhci, Some(true));
    assert!(config.require_sandbox);
    assert!(config.no_net && !config.sound_microphone);

    let web = Forward { host_port: 8080, guest_port: 80 };
    let with = BootSettings { network: true, ssh_port: Some(2201), forwards: vec![web], ..without };
    let config = read(&with, &linux(), &launch);
    assert_eq!(config.mac, [0x00, 0x15, 0x5d, 0x0a, 0x0b, 0x0c]);
    assert!(!config.no_net);

    // Its own Hyper-V devices would come by themselves with Windows. It has no sshd to lead to.
    let (code, vars) = (folder.0.join("code.fd"), folder.0.join("vars.fd"));
    let firmware = Some(Start::Firmware { code: code.clone(), vars: vars.clone() });
    let windows = Record { guest: Guest::Windows, ..linux() };
    let (with, launch) = (BootSettings { tpm: false, ..with }, Launch { start: firmware, ..launch.clone() });
    let config = read(&with, &windows, &launch);
    assert_eq!(config.guest, GuestOs::Windows);
    assert!(!config.hyperv_enabled());
    assert_eq!(needs(&with, &windows, &launch).unwrap().network.unwrap().forwards, [(8080, 80)]);
    assert!(!config.tpm_enabled());
    assert_eq!((config.code_path, config.vars_path, config.kernel), (code, vars, None));

    let with = BootSettings { tpm: true, ..with };
    let config = read(&with, &windows, &Launch { tpm: Some(Tpm::BuiltIn), ..launch.clone() });
    assert_eq!((config.tpm_builtin, config.tpm_state), (true, Some(folder.0.join("m.tpm"))));
    let config = read(&with, &windows, &Launch { tpm: Some(Tpm::Full), ..launch });
    assert_eq!((config.tpm_handles.as_deref(), config.tpm_state), (Some("requests=12"), None));
}

#[test]
fn what_the_vmm_has_nothing_for_is_refused_by_name() {
    let folder = Folder::new("missing");
    let plain = plain(folder.file("m.vhdx", &[0; 512]));
    let share = Share { folder: folder.0.clone(), read_only: true, slot: 0 };
    let drive = DriveChoice { drive: 1, partitions: vec![2] };
    let bridge = Some("Ethernet".into());
    let machine = || plain.clone();
    let windows = || Record { guest: Guest::Windows, ..linux() };
    for (settings, record, said) in [
        (BootSettings { drive: Some(drive), ..machine() }, linux(), "this PC's own partitions"),
        (machine(), Record { installed: false, ..linux() }, "isn't set up yet"),
        (machine(), windows(), "a TPM"),
        (BootSettings { gpu: GpuChoice::Default, ..machine() }, linux(), "a graphics card"),
        (BootSettings { network: true, bridge, ..machine() }, linux(), "bridged"),
        (BootSettings { shares: vec![share], ..machine() }, linux(), "shares folders"),
        (BootSettings { remote_view: true, ..machine() }, linux(), "other devices"),
        (BootSettings { nested_virtualization: true, ..machine() }, linux(), "virtual machines of its own"),
        (BootSettings { processors: 65, ..machine() }, linux(), "more than 64 processors"),
    ] {
        let refused = refusal(&settings, &record, &launch(&folder));
        assert!(refused.contains(said), "{refused}");
        assert!(refused.contains("Turn off Native Backend"), "{refused}");
        assert!(!refused.contains("; "), "only what is missing: {refused}");
    }
    let nothing = Launch { start: None, ..launch(&folder) };
    assert!(refusal(&plain, &linux(), &nothing).contains("firmware"));
    let without_a_jail = Launch { has_few_rights: false, ..launch(&folder) };
    assert!(refusal(&plain, &linux(), &without_a_jail).contains("all the rights"));

    let desktop = Record { desktop: Some(crate::machine::Desktop::Gnome), ..linux() };
    assert!(needs(&plain, &desktop, &launch(&folder)).is_ok());
    assert!(needs(&BootSettings { tpm: false, ..machine() }, &windows(), &launch(&folder)).is_ok());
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
    let launch = Launch { start: None, has_few_rights: false, ..launch(&folder) };
    let refused = refusal(&settings, &record, &launch);
    for said in ["a graphics card", "a TPM", "the firmware", "all the rights"] {
        assert!(refused.contains(said), "{refused}");
    }
    assert_eq!(refused.matches("; ").count(), 3, "{refused}");
}

#[test]
fn the_sound_helper_waits_where_the_vmm_looks_and_has_no_microphone() {
    let pipes = pipes();
    let line = |container| pipes.sound_helper_line("guesthouse-test", container);
    let pipe = r"\\.\pipe\guesthouse-test-sound-7";
    let alone = ["sound-helper", "--sock", pipe, "--name", "guesthouse-test"];
    assert_eq!(line(None), alone);
    assert_eq!(line(Some("S-1-15-2-1")), [&alone[..], &["--container", "S-1-15-2-1"]].concat());
    assert_eq!(pipes.sound_words(), ["--sound-sock", pipe]);
    // Which isn't in the container's place.
    let inside = Pipes::in_a_container(PIPES_INSIDE, "guesthouse-test", "7");
    assert_eq!((inside.sound, inside.control), (pipes.sound, r"\\.\pipe\LOCAL\machine-vmm-7".into()));
}
