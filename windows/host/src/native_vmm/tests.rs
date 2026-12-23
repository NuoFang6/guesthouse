use super::*;
use crate::settings::{DriveChoice, Share};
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

/// A machine with nothing the VMM hasn't got.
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
    Record { guest: Guest::Linux, installed: true, ..Record::default() }
}

fn launch(folder: &Folder) -> Launch {
    Launch {
        start: Some(Start::Kernel {
            kernel: folder.0.join("kernel"),
            initrd: folder.0.join("initrd"),
            append: "console=ttyS0 panic=-1".into(),
        }),
        console_log: folder.0.join("console.log"),
        control_pipe: Some(r"\\.\pipe\guesthouse-test".into()),
    }
}

fn refusal(settings: &BootSettings, record: &Record, launch: &Launch) -> String {
    command_line(settings, record, launch).unwrap_err()
}

#[test]
fn a_machine_the_vmm_can_run_is_put_in_its_words() {
    let folder = Folder::new("words");
    let disk = folder.file("m.raw", &[0; 512]);
    let line = command_line(&plain(disk.clone()), &linux(), &launch(&folder)).unwrap();
    let path = |name: &str| folder.0.join(name).display().to_string();
    let spec = json!({"path": disk, "read_only": false}).to_string();
    #[rustfmt::skip]
    let words = [
        "--guest", "linux", "--cpus", "3", "--memory-mb", "3072",
        "--kernel", &path("kernel"), "--initrd", &path("initrd"), "--append", "console=ttyS0 panic=-1",
        "--disk-spec", &spec, "--no-net", "1", "--console-log", &path("console.log"),
        "--vmm-sock", r"\\.\pipe\guesthouse-test",
    ];
    assert_eq!(line, words);
}

/// The VMM's own reading of the words, so that neither changes without the other.
#[cfg(windows)]
#[test]
fn the_vmm_reads_from_the_words_what_was_meant() {
    use guesthouse_vmm::{CliParseOutcome, GuestOs, MachineConfig};

    let folder = Folder::new("read");
    let disk = folder.file("m.raw", &[0; 512]);
    let files = folder.file("m.files.vhdx", &[0; 512]);
    let read = |launch: &Launch| {
        let line = command_line(&plain(disk.clone()), &linux(), launch).unwrap();
        match MachineConfig::parse_args(line.into_iter().map(|word| word.into_string().unwrap())) {
            Ok(CliParseOutcome::Run(config)) => config,
            _ => panic!("the VMM doesn't take the words"),
        }
    };
    let config = read(&launch(&folder));
    assert_eq!((config.guest, config.cpus, config.memory_mb), (GuestOs::Linux, 3, 3072));
    let disks: Vec<_> = config.disks.iter().map(|disk| (disk.path.clone(), disk.read_only)).collect();
    assert_eq!(disks, [(disk.clone(), false), (files.clone(), true)]);
    assert_eq!(config.kernel, Some(folder.0.join("kernel")));
    assert_eq!(config.initrd, Some(folder.0.join("initrd")));
    assert_eq!(config.append.as_deref(), Some("console=ttyS0 panic=-1"));
    assert_eq!(config.console_log, Some(folder.0.join("console.log")));
    assert_eq!(config.vmm_sock, Some(r"\\.\pipe\guesthouse-test".into()));
    assert!(config.no_net);

    let (code, vars) = (folder.0.join("code.fd"), folder.0.join("vars.fd"));
    let firmware = Some(Start::Firmware { code: code.clone(), vars: vars.clone() });
    let config = read(&Launch { start: firmware, control_pipe: None, ..launch(&folder) });
    assert_eq!((config.code_path, config.vars_path), (code, vars));
    assert_eq!((config.kernel, config.vmm_sock), (None, None));
}

#[test]
fn what_the_vmm_has_nothing_for_is_refused_by_name() {
    let folder = Folder::new("missing");
    let plain = plain(folder.file("m.raw", &[0; 512]));
    let share = Share { folder: folder.0.clone(), read_only: true, slot: 0 };
    let drive = DriveChoice { drive: 1, partitions: vec![2] };
    let machine = || plain.clone();
    let desktop = Some(crate::machine::Desktop::Gnome);
    for (settings, record, said) in [
        (BootSettings { drive: Some(drive), ..machine() }, linux(), "this PC's own partitions"),
        (machine(), Record { installed: false, ..linux() }, "isn't set up yet"),
        (machine(), Record { desktop, ..linux() }, "its screen"),
        (machine(), Record { guest: Guest::Windows, ..linux() }, "a TPM and Secure Boot"),
        (BootSettings { gpu: GpuChoice::Default, ..machine() }, linux(), "a graphics card"),
        (BootSettings { network: true, ..machine() }, linux(), "a network"),
        (BootSettings { shares: vec![share], ..machine() }, linux(), "shares folders"),
        (BootSettings { nested_virtualization: true, ..machine() }, linux(), "virtual machines of its own"),
        (BootSettings { processors: 65, ..machine() }, linux(), "more than 64 processors"),
    ] {
        let refused = refusal(&settings, &record, &launch(&folder));
        assert!(refused.contains(said), "{refused}");
        assert!(refused.contains("Turn off Native Backend"), "{refused}");
        assert_eq!(refused.contains("; "), record.guest == Guest::Windows, "only what is missing: {refused}");
    }
    let nothing = Launch { start: None, ..launch(&folder) };
    assert!(refusal(&plain, &linux(), &nothing).contains("no firmware"));
}

#[test]
fn a_vhdx_is_refused_whatever_its_name_and_so_is_a_disk_that_does_not_open() {
    let folder = Folder::new("vhdx");
    let named_raw = plain(folder.file("m.raw", b"vhdxfile and the rest of its header"));
    assert!(refusal(&named_raw, &linux(), &launch(&folder)).contains("its disk is a VHDX"));
    let raw = plain(folder.file("n.raw", b"a boot sector"));
    assert!(command_line(&raw, &linux(), &launch(&folder)).is_ok());
    folder.file("n.files.vhdx", b"vhdxfile");
    assert!(refusal(&raw, &linux(), &launch(&folder)).contains("its disk is a VHDX"));
    let gone = plain(folder.0.join("gone.raw"));
    assert!(refusal(&gone, &linux(), &launch(&folder)).contains("gone.raw"));
}

/// A new machine as the app makes it, which nothing here can start yet. What stands in the way is said
/// all at once.
#[test]
fn a_machine_as_the_app_makes_it_is_told_everything_that_is_missing() {
    let folder = Folder::new("usual");
    let settings = BootSettings::new("guesthouse-win", folder.file("win.vhdx", b"vhdxfile"));
    let record = Record { installed: true, ..Record::default() };
    let refused = refusal(&settings, &record, &Launch { start: None, ..launch(&folder) });
    for said in ["its screen", "a graphics card", "a network", "a TPM", "a VHDX", "no firmware"] {
        assert!(refused.contains(said), "{refused}");
    }
}
