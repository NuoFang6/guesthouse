//! Which parts it has, and the switch that keeps the app's machines from starting on it.

use super::super::whole::{UNINSTALLER, WHOLE};
use super::*;

/// Every file that the installer puts beside the service for it.
const ALL: [&str; 8] = [
    VMM,
    SOUND_HELPER,
    CAMERA_HELPER,
    TPM,
    FOLDERS,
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
    let refused =
        boot(&settings, &HeldShares::default(), sink, Arc::default(), GuestCtl::new(), &Running::default())
            .unwrap_err();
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

#[test]
fn nothing_starts_from_an_install_that_was_cut_short() {
    let folder = Folder::new("whole");
    // A build of the repo has no uninstaller, and nobody says that it's whole.
    assert_eq!(is_whole(&folder.0), Ok(()));
    fs::write(folder.path(UNINSTALLER), "MZ").unwrap();
    assert!(is_whole(&folder.0).unwrap_err().contains("Install it again"));
    fs::write(folder.path(WHOLE), "").unwrap();
    assert!(is_whole(&folder.0).is_err(), "an empty one");
    fs::write(folder.path(WHOLE), "9.9.9").unwrap();
    assert_eq!(is_whole(&folder.0), Ok(()));
}

#[test]
fn the_installer_calls_the_file_that_it_writes_last_the_same() {
    let installers = include_str!("../../../../../setup/src/product/host.rs");
    assert!(installers.contains(&format!("pub const WHOLE: Option<&str> = Some(\"{WHOLE}\");")));
}
