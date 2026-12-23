use super::*;
use crate::settings::{DriveChoice, Share};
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
        has_few_rights: true,
        console_log: folder.0.join("console.log"),
        pipes: Pipes::new(PIPES, "guesthouse-test", "7"),
    }
}

fn refusal(settings: &BootSettings, record: &Record, launch: &Launch) -> String {
    command_line(settings, record, launch).unwrap_err()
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
            "--kernel", &path("kernel"), "--initrd", &path("initrd"), "--append", "console=ttyS0 panic=-1",
            "--disk-spec", &spec,
        ];
        #[rustfmt::skip]
        let after = [
            "--xhci", "1", "--frame-sock", r"\\.\pipe\guesthouse-test-frames-7",
            "--input-sock", r"\\.\pipe\guesthouse-test-input-7", "--vmm-sock", r"\\.\pipe\guesthouse-test-vmm-7",
            "--console-log", &path("console.log"),
        ];
        [&before, network, &after].concat().into_iter().map(OsString::from).collect()
    };
    let without = plain(disk);
    let line = |settings: &BootSettings| command_line(settings, &linux(), &launch(&folder)).unwrap();
    assert_eq!(line(&without), words(&["--no-net", "1"]));

    let web = Forward { host_port: 8080, guest_port: 80 };
    let with = BootSettings { network: true, ssh_port: Some(2201), forwards: vec![web], ..without.clone() };
    #[rustfmt::skip]
    let network = ["--mac", "00:15:5D:0A:0B:0C", "--hostfwd", "tcp:2201:22", "--hostfwd", "tcp:8080:80"];
    assert_eq!(line(&with), words(&network));
    // A port leads nowhere without a network.
    assert_eq!(line(&BootSettings { network: false, ..with }), words(&["--no-net", "1"]));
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
        let line = command_line(settings, record, launch).unwrap();
        let words = line.into_iter().map(|word| word.into_string().unwrap());
        match MachineConfig::parse_args(words.chain(launch.pipes.sound_words().map(str::to_owned))) {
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
    let pipes = Pipes {
        control: pipe(config.vmm_sock),
        frames: pipe(config.frame_sock),
        input: pipe(config.input_sock),
        sound: pipe(config.sound_sock),
    };
    assert_eq!(pipes, launch.pipes);
    assert_eq!(config.xhci, Some(true));
    assert!(config.no_net && !config.sound_microphone);

    let web = Forward { host_port: 8080, guest_port: 80 };
    let with = BootSettings { network: true, ssh_port: Some(2201), forwards: vec![web], ..without };
    let config = read(&with, &linux(), &launch);
    assert_eq!(config.mac, [0x00, 0x15, 0x5d, 0x0a, 0x0b, 0x0c]);
    let forwards = |config: &MachineConfig| -> Vec<_> {
        config.hostfwds.iter().map(|forward| (forward.host_port, forward.guest_port, forward.udp)).collect()
    };
    assert_eq!(forwards(&config), [(2201, 22, false), (8080, 80, false)]);
    assert!(!config.no_net);

    // Its own Hyper-V devices would come by themselves with Windows. It has no sshd to lead to.
    let (code, vars) = (folder.0.join("code.fd"), folder.0.join("vars.fd"));
    let firmware = Some(Start::Firmware { code: code.clone(), vars: vars.clone() });
    let windows = Record { guest: Guest::Windows, ..linux() };
    let config =
        read(&BootSettings { tpm: false, ..with }, &windows, &Launch { start: firmware, ..launch.clone() });
    assert_eq!(config.guest, GuestOs::Windows);
    assert!(!config.hyperv_enabled());
    assert_eq!(forwards(&config), [(8080, 80, false)]);
    assert_eq!((config.code_path, config.vars_path, config.kernel), (code, vars, None));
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
    let as_the_system = Launch { has_few_rights: false, ..launch(&folder) };
    assert!(refusal(&plain, &linux(), &as_the_system).contains("all the rights"));

    let desktop = Record { desktop: Some(crate::machine::Desktop::Gnome), ..linux() };
    assert!(command_line(&plain, &desktop, &launch(&folder)).is_ok());
    assert!(command_line(&BootSettings { tpm: false, ..machine() }, &windows(), &launch(&folder)).is_ok());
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
    let pipes = Pipes::new(PIPES, "guesthouse-test", "7");
    let line = pipes.sound_helper_line("guesthouse-test");
    let pipe = r"\\.\pipe\guesthouse-test-sound-7";
    assert_eq!(line, ["sound-helper", "--sock", pipe, "--name", "guesthouse-test"]);
    assert_eq!(pipes.sound_words(), ["--sound-sock", pipe]);
}
