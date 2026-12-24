//! What a machine keeps for its firmware and its TPM: made once, and never again for one that has run.

use super::*;
use crate::firmware_state::{of_hyper_v, variables};
use crate::native_vmm::tpm_state;
use crate::snapshots;
use crate::windows::RealDisks;
use crate::windows::native_vmm::restarts::MOST_QUICK_RESTARTS;
use guesthouse_tpm::windows::open_alone;
use std::process::Command;

/// Parts that are named as the installer's are and do nothing, but for a VMM that is there.
pub(super) fn parts(folder: &Folder) -> Parts {
    let vmm = PathBuf::from(std::env::var_os("ComSpec").unwrap());
    let firmware = folder.path("installed").join(FIRMWARE);
    fs::create_dir_all(&firmware).unwrap();
    let parts = Parts { vmm: vmm.clone(), tpm: vmm, ..Parts::in_folder(&folder.path("installed")) };
    for (name, what) in [("CODE", "code"), ("VARS", "no keys"), ("VARS.secboot", "keys")] {
        fs::write(firmware.join(format!("OVMF_{name}.fd")), what).unwrap();
    }
    parts
}

/// The files of a machine that never ran, as the app makes them.
fn new_machine(folder: &Folder, guest: Guest) -> BootSettings {
    let disk = folder.path("m.vhdx");
    let installer = folder.path("m.iso");
    for file in [&disk, &files_disk(&disk), &installer] {
        fs::write(file, b"vhdxfile").unwrap();
    }
    let installer = (guest == Guest::Linux).then_some(installer);
    Record { guest, installer, ..Record::default() }.save(&disk).unwrap();
    // Nobody's own machine has this name, as a start ends what runs under it.
    let name = format!("guesthouse-test-state-{}", std::process::id());
    BootSettings { gpu: GpuChoice::None, vmm_backend: VmmBackend::Native, ..BootSettings::new(&name, disk) }
}

fn read(file: &Path) -> Option<String> {
    fs::read(file).ok().map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

fn on_hyper_v(settings: &BootSettings) -> Result<(), String> {
    let sink: Arc<dyn Sink> = Arc::new(Kept::default());
    crate::windows::boot::boot(settings, sink, Arc::new(AtomicBool::new(false)))
}

#[test]
fn a_new_linux_machine_gets_its_own_variables_and_id_once() {
    let folder = Folder::new("new-linux");
    let running = Running::with(parts(&folder));
    let settings = new_machine(&folder, Guest::Linux);
    let disk = &settings.disk;
    let first = ready(&settings, &HeldShares::default(), &running).unwrap();
    assert_eq!(first.to_set_up, Some((disk.clone(), Guest::Linux)));
    assert_eq!(first.told[0], Event::Note(SETS_UP.into()));
    assert_eq!(read(&variables(disk)).unwrap(), "no keys");
    assert!(!tpm_state(disk).exists() && !of_hyper_v(disk).exists());
    let record = Record::load(disk).unwrap();
    assert!(record.id(disk).is_some() && record.mac.is_some());

    // What the firmware writes stays, and so does the id, also once it's set up.
    fs::write(variables(disk), "written").unwrap();
    drop(first);
    for installed in [false, true] {
        Record { installed, ..Record::load(disk).unwrap() }.save(disk).unwrap();
        let again = ready(&settings, &HeldShares::default(), &running).unwrap();
        assert_eq!(again.to_set_up.is_some(), !installed);
        assert_eq!(read(&variables(disk)).unwrap(), "written");
        assert_eq!(Record::load(disk).unwrap().id(disk), record.id(disk));
    }
    // Hyper-V would make new ones. It's refused there before anything of the machine's is touched.
    let refused = on_hyper_v(&settings).unwrap_err();
    assert!(refused.contains("has run on Guesthouse's own VMM"), "{refused}");
    assert!(!of_hyper_v(disk).exists());

    // Nor does this one make new ones if they are gone.
    fs::remove_file(variables(disk)).unwrap();
    let refused = ready(&settings, &HeldShares::default(), &running).err().unwrap();
    assert!(refused.contains("isn't beside its disk"), "{refused}");
    assert!(on_hyper_v(&settings).unwrap_err().contains("aren't all beside its disk"));
    assert!(!variables(disk).exists() && !of_hyper_v(disk).exists());
}

/// The installer replaces the firmware and the variables that a new machine begins with.
#[test]
fn a_machine_starts_with_a_newer_firmware_and_keeps_its_own_variables_and_tpm() {
    let folder = Folder::new("newer-firmware");
    let running = Running::with(parts(&folder));
    let firmware = folder.path("installed").join(FIRMWARE);
    let code = firmware.join("OVMF_CODE.fd").display().to_string();
    for guest in [Guest::Linux, Guest::Windows] {
        let settings = new_machine(&folder, guest);
        let disk = &settings.disk;
        let first = ready(&settings, &HeldShares::default(), &running).unwrap();
        fs::write(variables(disk), "the machine's").unwrap();
        drop(first);
        let tpm = fs::read(tpm_state(disk)).ok();
        assert_eq!(tpm.is_some(), guest == Guest::Windows);
        for installed in [false, true] {
            Record { installed, ..Record::load(disk).unwrap() }.save(disk).unwrap();
            for name in ["CODE", "VARS", "VARS.secboot"] {
                // Of another size too.
                fs::write(firmware.join(format!("OVMF_{name}.fd")), format!("newer {installed}")).unwrap();
            }
            let again = ready(&settings, &HeldShares::default(), &running).unwrap();
            assert!(again.line.iter().any(|word| word.to_string_lossy().contains(&code)));
            drop(again);
            assert_eq!(read(&variables(disk)).unwrap(), "the machine's");
            assert!(fs::read(tpm_state(disk)).ok() == tpm);
        }
        // The next one is a new machine in the same place.
        for file in [variables(disk), tpm_state(disk)] {
            let _ = fs::remove_file(file);
        }
    }
}

/// It starts, at its first start and at each one after, and says what isn't ready.
#[test]
fn a_machine_with_a_desktop_says_how_it_is_drawn() {
    let folder = Folder::new("desktop");
    let running = Running::with(parts(&folder));
    let settings = new_machine(&folder, Guest::Linux);
    let says_so = || {
        let told = ready(&settings, &HeldShares::default(), &running).unwrap().told;
        // The firmware has run, so the machine keeps what it was given.
        fs::write(variables(&settings.disk), "written").unwrap();
        told.contains(&Event::Note(PLAIN_DESKTOP.into()))
    };
    assert!(!says_so(), "it's a server");
    for installed in [false, true] {
        let desktop = Some(crate::machine::Desktop::Gnome);
        let record = Record::load(&settings.disk).unwrap();
        Record { installed, desktop, ..record }.save(&settings.disk).unwrap();
        assert!(says_so());
    }
}

/// Whether it was turned off on Hyper-V a moment ago or has been there for years.
#[test]
fn a_machine_from_hyper_v_is_refused_and_nothing_of_it_is_changed() {
    let folder = Folder::new("from-hyper-v");
    let running = Running::with(parts(&folder));
    for (guest, installed) in
        [Guest::Linux, Guest::Windows].map(|guest| [(guest, false), (guest, true)]).concat()
    {
        let settings = new_machine(&folder, guest);
        let disk = &settings.disk;
        fs::write(of_hyper_v(disk), "Hyper-V's").unwrap();
        Record { installed, ..Record::load(disk).unwrap() }.save(disk).unwrap();
        let before = read(&Record::path(disk));
        let refused = ready(&settings, &HeldShares::default(), &running).err().unwrap();
        assert!(refused.contains("it has run on Hyper-V"), "{refused}");
        assert!(refused.contains("Turn off Native Backend"), "{refused}");
        assert!(!variables(disk).exists() && !tpm_state(disk).exists());
        assert_eq!(
            (read(&of_hyper_v(disk)).unwrap(), read(&Record::path(disk))),
            ("Hyper-V's".into(), before)
        );
    }
}

/// So that a machine which is refused for anything else can still be Hyper-V's.
#[test]
fn a_machine_that_is_refused_gets_nothing() {
    let folder = Folder::new("refused-new");
    let settings = new_machine(&folder, Guest::Linux);
    let disk = &settings.disk;
    let with_a_card = BootSettings { gpu: GpuChoice::Default, ..settings.clone() };
    let refused = ready(&with_a_card, &HeldShares::default(), &Running::with(parts(&folder))).err().unwrap();
    assert!(refused.contains("a graphics card"), "{refused}");
    let without_a_vmm = Parts { vmm: folder.path("none.exe"), ..parts(&folder) };
    ready(&settings, &HeldShares::default(), &Running::with(without_a_vmm)).err().unwrap();
    assert!(!variables(disk).exists());
    assert_eq!(Record::load(disk).unwrap().identity, None);
}

/// The VMM here is a program that ends by itself at once, as the guest's network and as the VMM, and the TPM is too.
#[test]
fn a_start_in_which_no_guest_ran_leaves_the_machine_to_either() {
    let ends = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"System32\hostname.exe");
    for (guest, test) in [(Guest::Linux, "no-linux"), (Guest::Windows, "no-windows")] {
        let folder = Folder::new(test);
        let running = Running::with(Parts { vmm: ends.clone(), tpm: ends.clone(), ..parts(&folder) });
        no_guest_runs(&new_machine(&folder, guest), &running);
    }
}

fn no_guest_runs(settings: &BootSettings, running: &Running) {
    let disk = &settings.disk;
    let started = |network, tpm| {
        let settings = BootSettings { network, tpm, ..settings.clone() };
        let (sink, stop): (Arc<dyn Sink>, _) = (Arc::new(Kept::default()), Arc::new(AtomicBool::new(false)));
        boot(&settings, &HeldShares::default(), sink, stop, GuestCtl::new(), running)
    };
    let now = || held(disk, &Record::load(disk).unwrap()).unwrap();
    // It fails at the TPM, at the network and at the VMM itself.
    for (network, tpm) in [(true, true), (true, false), (false, false)] {
        started(network, tpm).unwrap_err();
        let record = Record::load(disk).unwrap();
        assert!(record.identity.is_none() && record.mac.is_some());
        assert_eq!(now(), Held::Nobody);
        assert!(!variables(disk).exists() && !tpm_state(disk).exists());
    }

    // The same if an earlier start was cut off before it could clear up.
    std::mem::forget(ready(settings, &HeldShares::default(), running).unwrap());
    assert_eq!(now(), Held::Own);
    started(false, false).unwrap_err();
    assert_eq!(now(), Held::Nobody);

    // Once the firmware has written to them, it's this VMM's, however the start ends.
    let first = ready(settings, &HeldShares::default(), running).unwrap();
    let its_tpm = read(&tpm_state(disk));
    fs::write(variables(disk), "written").unwrap();
    drop(first);
    started(false, false).unwrap_err();
    assert_eq!(now(), Held::Own);
    assert_eq!((read(&variables(disk)).unwrap(), read(&tpm_state(disk))), ("written".into(), its_tpm));
}

#[test]
fn a_new_windows_machine_gets_secure_boots_keys_and_a_tpm_first() {
    let folder = Folder::new("new-windows");
    let running = Running::with(parts(&folder));
    let settings = new_machine(&folder, Guest::Windows);
    let disk = &settings.disk;
    let new = Record::load(disk).unwrap();
    let first = ready(&settings, &HeldShares::default(), &running).unwrap();
    assert_eq!(first.to_set_up, Some((disk.clone(), Guest::Windows)));
    assert_eq!(first.tpm.unwrap().1, tpm_state(disk));
    assert_eq!(read(&variables(disk)).unwrap(), "keys");
    assert_eq!(state::tpm_of(disk), Ok(Some(Tpm::Full)));

    // Cut short before the variables and the record, the next start goes on with the same TPM.
    let tpm = fs::read(tpm_state(disk)).unwrap();
    fs::remove_file(variables(disk)).unwrap();
    new.save(disk).unwrap();
    let _second = ready(&settings, &HeldShares::default(), &running).unwrap();
    assert!(fs::read(tpm_state(disk)).unwrap() == tpm);
    assert_eq!(read(&variables(disk)).unwrap(), "keys");

    // Cut short while Windows sets itself up, it goes on with all that it had, and only here.
    fs::write(variables(disk), "written").unwrap();
    for installed in [false, true] {
        Record { installed, ..Record::load(disk).unwrap() }.save(disk).unwrap();
        let again = ready(&settings, &HeldShares::default(), &running).unwrap();
        assert_eq!(again.to_set_up.is_some(), !installed);
        assert_eq!(read(&variables(disk)).unwrap(), "written");
        assert!(fs::read(tpm_state(disk)).unwrap() == tpm);
        let refused = on_hyper_v(&settings).unwrap_err();
        assert!(refused.contains("Windows would find an empty TPM"), "{refused}");
    }
    assert!(!of_hyper_v(disk).exists());
    assert_eq!(
        fs::read_dir(disk.parent().unwrap())
            .unwrap()
            .filter(|file| { file.as_ref().unwrap().file_name().to_string_lossy().ends_with(".new") })
            .count(),
        0
    );
}

/// In a folder that everybody may read, where Windows gives every new file the same rights.
#[test]
fn a_snapshot_of_a_tpm_is_as_secret_as_the_tpm() {
    let folder = Folder::new("secret");
    let mut icacls = Command::new("icacls");
    let let_in = icacls.arg(&folder.0).args(["/grant", "*S-1-1-0:(OI)(CI)(R)"]).output().unwrap();
    assert!(let_in.status.success());
    let disk = folder.path("m.vhdx");
    guesthouse_hcs::disk::create_vhdx(&disk, 1 << 30).unwrap();
    tpm::make_state_at(&tpm_state(&disk), Kind::Full);
    let first = fs::read(tpm_state(&disk)).unwrap();
    fs::copy(tpm_state(&disk), folder.path("plain")).unwrap();
    open_alone(&folder.path("plain")).expect_err("Windows' own copy is everybody's to read");

    let id = snapshots::take(&disk, "", 1, &RealDisks).unwrap();
    let kept = tpm_state(&snapshots::chain(&disk).unwrap()[0]);
    fs::remove_file(tpm_state(&disk)).unwrap();
    tpm::make_state_at(&tpm_state(&disk), Kind::Full);
    assert!(fs::read(tpm_state(&disk)).unwrap() != first);
    snapshots::revert(&disk, id, &RealDisks).unwrap();
    for file in [&kept, &tpm_state(&disk)] {
        drop(open_alone(file).unwrap());
        assert!(fs::read(file).unwrap() == first);
    }
    // One that a TPM has open could be written to in the middle of it.
    let open = open_alone(&tpm_state(&disk)).unwrap();
    assert!(snapshots::take(&disk, "", 2, &RealDisks).unwrap_err().contains("in use"));
    drop(open);
    snapshots::take(&disk, "", 3, &RealDisks).unwrap();
}

/// The words are those of Linux' installer and of the report in Windows. A stand-in for the VMM writes them where the
/// guest would.
#[test]
fn a_guest_that_says_it_is_set_up_is_and_its_installer_does_not_run_again() {
    let folder = Folder::new("set-up");
    let console = folder.path("console.log");
    let says = |line: &str, ends: u32| format!("echo {line}>>{}& exit {ends}", console.display());
    let run = |guest, line: &str, ends| {
        let settings = new_machine(&folder, guest);
        let watched = Watched::default();
        let to_set_up = Some((settings.disk.clone(), guest));
        let ran = watched.run(&Ready { to_set_up, ..folder.stand_in(&says(line, ends)) });
        let restarts =
            watched.log().iter().filter(|event| **event == Event::Note("The guest restarts.".into())).count();
        (ran.is_ok(), restarts, Record::load(&settings.disk).unwrap().installed)
    };
    let too_many = MOST_QUICK_RESTARTS as usize;
    assert_eq!(run(Guest::Linux, "guesthouse-install-failed", 0), (true, 0, false));
    // Again and again until it's one time too many.
    assert_eq!(run(Guest::Linux, "nothing yet", RESTARTS), (false, too_many, false));
    assert_eq!(run(Guest::Linux, "guesthouse-install-finished", RESTARTS), (true, 0, true));
    // Windows has no installer that could run again, and restarts as it likes.
    assert_eq!(run(Guest::Windows, "guesthouse: started", 0), (true, 0, false));
    assert_eq!(run(Guest::Windows, "guesthouse: report done", 0), (true, 0, true));
    assert_eq!(run(Guest::Windows, "guesthouse: report done", RESTARTS), (false, too_many, true));
}
