use super::*;
use crate::firmware_state::{refusal_on_hyper_v, refusal_on_the_own};
use crate::settings::DriveChoice;
use crate::snapshots::repair;
use crate::snapshots::tests::whole_life::cut_after;
use crate::snapshots::tests::{Fake, Machine, copy_all, machine, read, write};
use std::path::PathBuf;

const ADDRESS: &str = "00-15-5D-00-00-01";

/// A machine that Hyper-V has set up, whose guest has written something since.
fn from_hyper_v(test: &str, guest: Guest) -> Machine {
    let m = machine(test);
    let mac = Some(ADDRESS.into());
    Record { guest, mac, ..Record::load(&m.disk).unwrap() }.save(&m.disk).unwrap();
    write(&m.disk, "before");
    m
}

fn move_with(
    disk: &Path,
    has_bitlocker: bool,
    is_ready: bool,
    make_tpm: &dyn Fn(&Path) -> Result<(), String>,
) -> Result<u64, String> {
    let new = New { variables: b"no entries".to_vec(), make_tpm };
    move_over(disk, has_bitlocker, is_ready, new, 1, &Fake::default())
}

fn new_tpm(path: &Path) -> Result<(), String> {
    assert!(!path.exists(), "it's made where nothing is");
    fs::write(path, "a new TPM").map_err(|error| error.to_string())
}

fn moves(disk: &Path) -> Result<u64, String> {
    move_with(disk, false, true, &new_tpm)
}

fn now(disk: &Path) -> Held {
    held(disk, &Record::load(disk).unwrap()).unwrap()
}

fn text(file: PathBuf) -> Option<String> {
    fs::read_to_string(file).ok()
}

/// All that is in the machine's folder but its snapshots.
fn all(m: &Machine) -> Vec<(PathBuf, Vec<u8>)> {
    let mut files: Vec<_> = fs::read_dir(&m.root)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_file())
        .map(|path| (path.clone(), fs::read(path).unwrap()))
        .collect();
    files.sort();
    files
}

/// The machine is Hyper-V's, with all that it had when it was moved.
fn is_as_before(disk: &Path) {
    assert_eq!(now(disk), Held::HyperV);
    refusal_on_hyper_v(disk).unwrap();
    assert_eq!(read(disk).unwrap(), ["installed", "before"]);
    assert_eq!(text(of_hyper_v(disk)).unwrap(), "tpm 1");
    assert_eq!(Record::load(disk).unwrap().mac.as_deref(), Some(ADDRESS));
}

#[test]
fn a_linux_machine_moves_and_goes_back_in_one_step() {
    let m = from_hyper_v("move-linux", Guest::Linux);
    let disk = &m.disk;
    refusal_on_the_own(disk).unwrap_err();
    let id = moves(disk).unwrap();
    assert_eq!((now(disk), way_back(disk)), (Held::Own, Ok(Some(id))));
    refusal_on_the_own(disk).unwrap();
    refusal_on_hyper_v(disk).unwrap_err();
    // Hyper-V's file is as it was, and Linux gets no TPM.
    assert_eq!(text(of_hyper_v(disk)).unwrap(), "tpm 1");
    assert!(!tpm_state(disk).exists());
    assert_eq!(text(variables(disk)).unwrap(), "no entries");
    // Its network card keeps its address.
    assert_eq!(Record::load(disk).unwrap().mac.as_deref(), Some(ADDRESS));
    assert_eq!(snapshots::list(disk).unwrap()[0].label, LABEL);
    assert!(moves(disk).unwrap_err().contains("already"));

    write(disk, "after");
    go_back(disk, &Fake::default()).unwrap();
    is_as_before(disk);
    assert!(!variables(disk).exists());
    assert!(go_back(disk, &Fake::default()).unwrap_err().contains("no way back"));
    // It can be moved again.
    moves(disk).unwrap();
    assert_eq!(now(disk), Held::Own);
}

#[test]
fn windows_gets_an_empty_tpm_and_is_refused_with_bitlocker() {
    let m = from_hyper_v("move-windows", Guest::Windows);
    let disk = &m.disk;
    let before = all(&m);
    let refused = move_with(disk, true, true, &new_tpm).unwrap_err();
    assert!(refused.contains("Turn BitLocker off"), "{refused}");
    assert_eq!(all(&m), before);

    // One is left from an earlier move that was cut off.
    fs::write(tpm_state(disk), "an old TPM").unwrap();
    moves(disk).unwrap();
    assert_eq!(now(disk), Held::Own);
    assert_eq!(text(tpm_state(disk)).unwrap(), "a new TPM");
    go_back(disk, &Fake::default()).unwrap();
    is_as_before(disk);
    assert!(!tpm_state(disk).exists());
}

#[test]
fn a_machine_moves_only_when_its_user_says_that_it_is_ready() {
    for (guest, driver) in [(Guest::Linux, "virtio_blk"), (Guest::Windows, "NVMe")] {
        let m = from_hyper_v(&format!("move-ready-{driver}"), guest);
        let before = all(&m);
        let refused = move_with(&m.disk, false, false, &new_tpm).unwrap_err();
        assert!(refused.contains(driver) && refused.contains("doesn't start"), "{refused}");
        assert_eq!(all(&m), before);
        assert!(snapshots::list(&m.disk).unwrap().is_empty());
    }
}

#[test]
fn a_machine_with_nothing_to_move_is_refused() {
    let m = from_hyper_v("move-none", Guest::Linux);
    let disk = &m.disk;
    let is_set_up = |installed| Record { installed, ..Record::load(disk).unwrap() }.save(disk).unwrap();
    may_move(disk).unwrap();
    assert!(keep(disk, &Fake::default()).unwrap_err().contains("wasn't moved"));
    is_set_up(false);
    assert!(may_move(disk).unwrap_err().contains("isn't set up yet"));
    fs::remove_file(of_hyper_v(disk)).unwrap();
    assert!(may_move(disk).unwrap_err().contains("never ran"));
    // Without Hyper-V's file there is nothing to go back to.
    is_set_up(true);
    assert!(may_move(disk).unwrap_err().contains("no way back"));
}

/// Whichever VMM ran it, its files would give another reason each time, and none that fits.
#[test]
fn a_machine_on_this_pcs_own_partitions_is_told_that_it_needs_no_move() {
    let m = from_hyper_v("move-partitions", Guest::Linux);
    let with_a_disk = BootSettings::new("m", m.disk.clone());
    has_a_disk(&with_a_disk).unwrap();
    let on_partitions = BootSettings { drive: Some(DriveChoice::numbered(1, &[1, 2])), ..with_a_disk };
    let refused = has_a_disk(&on_partitions).unwrap_err();
    for part in ["this PC's own partitions", "nothing to move", "turn on Native Backend on its Hardware page"]
    {
        assert!(refused.contains(part), "{refused}");
    }
}

#[test]
fn a_move_that_fails_leaves_the_machine_with_hyper_v() {
    let m = from_hyper_v("move-fails", Guest::Windows);
    let fails = |_: &Path| Err("no TPM".to_owned());
    assert_eq!(move_with(&m.disk, false, true, &fails), Err("no TPM".into()));
    is_as_before(&m.disk);
    assert!(snapshots::list(&m.disk).unwrap().is_empty());
}

/// A snapshot brings the VMM along that had the machine then, also once Hyper-V's file is gone.
#[test]
fn snapshots_from_before_and_after_know_whose_the_machine_was() {
    let m = from_hyper_v("move-snapshots", Guest::Linux);
    let (disk, fake) = (&m.disk, Fake::default());
    let first = snapshots::take(disk, "first", 1, &fake).unwrap();
    moves(disk).unwrap();
    let after = snapshots::take(disk, "after", 2, &fake).unwrap();
    keep(disk, &fake).unwrap();
    assert!(!of_hyper_v(disk).exists());
    assert_eq!((now(disk), way_back(disk)), (Held::Own, Ok(None)));
    for (id, held_by) in [(first, Held::HyperV), (after, Held::Own), (first, Held::HyperV)] {
        snapshots::revert(disk, id, &fake).unwrap();
        assert_eq!(now(disk), held_by, "snapshot {id}");
    }
}

/// The variables of a machine that was moved aren't made anew, and neither that nor a damaged record takes away what
/// it can go back to.
#[test]
fn a_moved_machine_that_lost_something_can_go_back() {
    let m = from_hyper_v("move-lost", Guest::Linux);
    let (disk, fake) = (&m.disk, Fake::default());
    moves(disk).unwrap();
    fs::remove_file(variables(disk)).unwrap();
    assert_eq!(now(disk), Held::Lost);
    refusal_on_hyper_v(disk).unwrap_err();
    go_back(disk, &fake).unwrap();
    is_as_before(disk);

    // Without its record it may as well have gone on with Hyper-V. Its user can still choose the snapshot.
    let id = moves(disk).unwrap();
    fs::write(Record::path(disk), [0; 200]).unwrap();
    stops_and_keeps_both(&m);
    snapshots::revert(disk, id, &fake).unwrap();
    is_as_before(disk);
}

/// Going back says that it doesn't know which disk is the right one, and changes nothing.
fn stops_and_keeps_both(m: &Machine) {
    let (files, kept) = (all(m), snapshots::list(&m.disk).unwrap());
    let said = go_back(&m.disk, &Fake::default()).unwrap_err();
    assert!(said.contains("isn't known") && said.contains(LABEL), "{said}");
    assert!(all(m) == files);
    assert_eq!(snapshots::list(&m.disk).unwrap(), kept);
}

#[test]
fn a_move_cut_off_before_its_last_step_never_costs_what_hyper_v_wrote_since() {
    let m = from_hyper_v("move-unsure", Guest::Linux);
    let (disk, fake) = (&m.disk, Fake::default());
    // The power is cut when the variables are there, and the record doesn't say yet that the machine was moved.
    let saved = m.root.with_extension("saved");
    copy_all(&m.root, &saved);
    let mut cuts = 0;
    loop {
        assert!(cut_after(cuts, || moves(disk).unwrap()).is_none(), "no cut leaves the variables alone");
        if variables(disk).exists() {
            break;
        }
        fs::remove_dir_all(&m.root).unwrap();
        copy_all(&saved, &m.root);
        cuts += 1;
    }
    fs::remove_dir_all(&saved).unwrap();
    repair(disk, &fake).unwrap();
    is_as_before(disk);
    // It goes on with Hyper-V, and its guest writes there.
    refusal_on_the_own(disk).unwrap_err();
    write(disk, "since");
    let wrote = ["installed", "before", "since"];
    stops_and_keeps_both(&m);
    // Later its record is damaged, or lost.
    fs::write(Record::path(disk), [0; 200]).unwrap();
    stops_and_keeps_both(&m);
    fs::remove_file(Record::path(disk)).unwrap();
    stops_and_keeps_both(&m);
    keep(disk, &fake).unwrap_err();
    assert_eq!(read(disk).unwrap(), wrote);
    // Its user decides.
    let id = snapshots::list(disk).unwrap()[0].id;
    snapshots::revert(disk, id, &fake).unwrap();
    is_as_before(disk);
}

/// Does `step` on the machine again and again, with the power cut after one change of a file more each time. After
/// each cut the service starts again, and `check` looks at the machine. Then it's as it was before the step.
fn cut_off_everywhere(m: &Machine, step: impl Fn(), check: impl Fn()) {
    let saved = m.root.with_extension("saved");
    let _ = fs::remove_dir_all(&saved);
    copy_all(&m.root, &saved);
    let mut cuts = 0;
    while cut_after(cuts, &step).is_none() {
        println!("cut off after change {cuts}");
        repair(&m.disk, &Fake::default()).unwrap();
        check();
        fs::remove_dir_all(&m.root).unwrap();
        copy_all(&saved, &m.root);
        cuts += 1;
    }
    fs::remove_dir_all(&saved).unwrap();
    assert!(cuts > 5, "{cuts}");
}

#[test]
fn a_move_that_is_cut_off_leaves_the_machine_with_one_of_the_two() {
    for guest in [Guest::Linux, Guest::Windows] {
        let m = from_hyper_v(&format!("move-cut-{guest:?}"), guest);
        let disk = &m.disk;
        let check = || {
            if now(disk) == Held::HyperV {
                is_as_before(disk);
                moves(disk).unwrap();
            }
            assert_eq!(now(disk), Held::Own);
            assert_eq!(text(variables(disk)).unwrap(), "no entries");
            assert_eq!(text(tpm_state(disk)).is_some(), guest == Guest::Windows);
            assert_eq!(read(disk).unwrap(), ["installed", "before"]);
            go_back(disk, &Fake::default()).unwrap();
            is_as_before(disk);
        };
        cut_off_everywhere(&m, || assert!(moves(disk).is_ok()), check);
    }
}

#[test]
fn going_back_that_is_cut_off_can_be_done_again() {
    for guest in [Guest::Linux, Guest::Windows] {
        let m = from_hyper_v(&format!("back-cut-{guest:?}"), guest);
        let disk = &m.disk;
        moves(disk).unwrap();
        write(disk, "after");
        let check = || {
            if now(disk) == Held::Own {
                assert_eq!(read(disk).unwrap(), ["installed", "before", "after"]);
                go_back(disk, &Fake::default()).unwrap();
            }
            is_as_before(disk);
            // What may be left of the own VMM's is in nobody's way.
            moves(disk).unwrap();
        };
        cut_off_everywhere(&m, || go_back(disk, &Fake::default()).unwrap(), check);
    }
}

#[test]
fn keeping_a_machine_that_is_cut_off_can_be_done_again() {
    let m = from_hyper_v("keep-cut", Guest::Windows);
    let disk = &m.disk;
    moves(disk).unwrap();
    write(disk, "after");
    let check = || {
        for _ in 0..2 {
            assert_eq!(now(disk), Held::Own);
            assert_eq!(read(disk).unwrap(), ["installed", "before", "after"]);
            assert_eq!(text(tpm_state(disk)).unwrap(), "a new TPM");
            keep(disk, &Fake::default()).unwrap();
        }
        assert!(!of_hyper_v(disk).exists() && snapshots::list(disk).unwrap().is_empty());
    };
    cut_off_everywhere(&m, || keep(disk, &Fake::default()).unwrap(), check);
}

#[test]
fn bitlocker_is_known_by_how_a_volume_begins() {
    let start = |mark: &[u8]| [&[0xeb, 0x58, 0x90], mark, &[0; 501]].concat();
    assert!(has_bitlocker(&start(b"-FVE-FS-")));
    assert!(!has_bitlocker(&start(b"NTFS    ")));
    assert!(!has_bitlocker(b"-FVE-FS-") && !has_bitlocker(&[]));
}
