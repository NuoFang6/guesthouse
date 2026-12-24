//! Which parts it has, and the switch that keeps the app's machines from starting on it.

use super::*;

/// Every file that the installer puts beside the service for it.
const ALL: [&str; 6] = [
    VMM,
    SOUND_HELPER,
    TPM,
    r"firmware\OVMF_CODE.fd",
    r"firmware\OVMF_VARS.fd",
    r"firmware\OVMF_VARS.secboot.fd",
];

/// See [`MAY_START`]. Whoever turns it on turns this around.
#[test]
fn the_app_starts_no_machine_on_it_yet() {
    assert_eq!(available(), NativeVmm::default());
    let folder = Folder::new("off");
    // One that has nothing against it.
    let disk = folder.path("m.vhdx");
    fs::write(&disk, b"vhdxfile").unwrap();
    Record { guest: Guest::Linux, installed: true, ..Record::default() }.save(&disk).unwrap();
    fs::write(crate::firmware_state::variables(&disk), b"variables").unwrap();
    let before = fs::read(Record::path(&disk)).unwrap();
    let settings = BootSettings {
        gpu: GpuChoice::None,
        vmm_backend: VmmBackend::Native,
        ..BootSettings::new("guesthouse-test-off", disk.clone())
    };
    let watched = Watched::default();
    let sink: Arc<dyn Sink> = Arc::<Kept>::clone(&watched.kept);
    let refused = boot(&settings, sink, Arc::default(), GuestCtl::new(), &Running::default()).unwrap_err();
    assert_eq!(refused, NOT_YET);
    assert_eq!(watched.log(), [Event::State(State::Starting), Event::State(State::Off)]);
    assert_eq!(fs::read(Record::path(&disk)).unwrap(), before);
}

#[test]
fn a_part_that_is_not_there_is_named() {
    let folder = Folder::new("parts");
    let parts = Parts::in_folder(&folder.0);
    let refused = parts.are_there().unwrap_err();
    assert!(ALL.iter().all(|part| refused.contains(&folder.path(part).display().to_string())), "{refused}");
    fs::create_dir_all(folder.path(FIRMWARE)).unwrap();
    for part in ALL {
        fs::write(folder.path(part), part).unwrap();
    }
    assert_eq!(parts.are_there(), Ok(()));
    for part in ALL {
        let whole = folder.path(part);
        let named = format!("there is no {}. Installing", whole.display());
        fs::write(&whole, "").unwrap();
        assert!(parts.are_there().unwrap_err().contains(&named), "an empty {part}");
        fs::remove_file(&whole).unwrap();
        assert!(parts.are_there().unwrap_err().contains(&named), "without {part}");
        fs::write(&whole, part).unwrap();
    }
    let without = Parts { start: None, ..parts };
    assert!(without.are_there().unwrap_err().contains("no firmware"));
}

/// What the app is told of a PC once [`MAY_START`] is on.
#[test]
fn a_pc_is_said_to_run_it_only_with_every_part_and_windows_own() {
    let folder = Folder::new("can-run");
    let said = |parts| can_run_with(Ok(parts));
    let parts = Parts::in_folder(&folder.0);
    let refused = said(parts.clone());
    assert_eq!(refused, NativeVmm { available: false, reason: parts.are_there().err() });
    assert!(refused.reason.unwrap().contains(VMM));

    fs::create_dir_all(folder.path(FIRMWARE)).unwrap();
    for part in ALL {
        fs::write(folder.path(part), part).unwrap();
    }
    // The rest is Windows', which may have it off on this PC.
    let platform = whp::available().err();
    assert_eq!(said(parts), NativeVmm { available: platform.is_none(), reason: platform });

    let unknown = "Guesthouse's own folder isn't known.".to_owned();
    let without = NativeVmm { available: false, reason: Some(unknown.clone()) };
    assert_eq!(can_run_with(Err(unknown)), without);
}
