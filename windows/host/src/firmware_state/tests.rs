use super::*;
use crate::identity::MachineId;
use crate::machine::Guest;
use crate::snapshots::{self, Disks};
use std::fs;

/// A folder of the test's own, gone with it.
struct Folder(PathBuf);

impl Folder {
    fn new(test: &str) -> Self {
        let folder = std::env::temp_dir().join(format!("gh-state-{test}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        Self(folder)
    }

    /// The disk of a machine that never ran, as the app makes it.
    fn machine(&self, guest: Guest) -> PathBuf {
        let disk = self.0.join("m.vhdx");
        fs::write(&disk, "disk").unwrap();
        Record { guest, ..Record::default() }.save(&disk).unwrap();
        disk
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Disks that are files, with nothing in them but which one they're made on.
struct Files;

impl Disks for Files {
    fn differencing(&self, child: &Path, parent: &Path) -> Result<(), String> {
        fs::write(child, parent.to_str().unwrap()).map_err(|error| error.to_string())
    }

    fn merge_into_parent(&self, _: &Path) -> Result<(), String> {
        Ok(())
    }

    fn knows(&self, child: &Path, parent: &Path) -> Result<bool, String> {
        self.names(child, parent)
    }

    fn names(&self, child: &Path, parent: &Path) -> Result<bool, String> {
        Ok(self.parent_of(child)? == parent)
    }

    fn know_again(&self, _: &Path, _: &Path) -> Result<(), String> {
        unreachable!()
    }

    fn knows_its_parent(&self, _: &Path) -> Result<bool, String> {
        Ok(true)
    }

    fn is_unreadable(&self, _: &Path) -> bool {
        false
    }

    fn is_damaged(&self, _: &Path) -> bool {
        false
    }

    fn set_parent(&self, child: &Path, parent: &Path) -> Result<(), String> {
        assert!(self.names(child, parent)?, "{} has another parent", child.display());
        Ok(())
    }

    fn names_no_parent(&self, disk: &Path) -> Result<(), String> {
        let is_on = self.parent_of(disk)?;
        if is_on == Path::new("disk") { Ok(()) } else { Err(format!("it's made on {}", is_on.display())) }
    }

    fn parent_of(&self, child: &Path) -> Result<PathBuf, String> {
        fs::read_to_string(child).map(PathBuf::from).map_err(|error| error.to_string())
    }

    fn copy_secret(&self, from: &Path, to: &Path) -> Result<(), String> {
        fs::copy(from, to).map(drop).map_err(|error| error.to_string())
    }
}

fn now(disk: &Path) -> Held {
    held(disk, &Record::load(disk).unwrap()).unwrap()
}

/// What a start leaves, on Hyper-V.
fn runs_on_hyper_v(disk: &Path) {
    refusal_on_hyper_v(disk).unwrap();
    fs::write(of_hyper_v(disk), "Hyper-V's").unwrap();
}

/// The same on Guesthouse's own VMM.
fn runs_on_the_own(disk: &Path) {
    assert!(matches!(now(disk), Held::Nobody | Held::Own));
    let mut record = Record::load(disk).unwrap();
    if record.guest == Guest::Windows {
        fs::write(tpm_state(disk), "keys").unwrap();
    }
    fs::write(variables(disk), "variables").unwrap();
    record.identify(disk, || Ok(MachineId(7))).unwrap();
    record.save(disk).unwrap();
}

/// Which of the two VMMs refuse it for what is beside its disk.
fn refused_by(disk: &Path) -> (bool, bool) {
    (refusal_on_hyper_v(disk).is_err(), refusal_on_the_own(disk).is_err())
}

fn is_set_up(disk: &Path) {
    Record { installed: true, ..Record::load(disk).unwrap() }.save(disk).unwrap();
}

#[test]
fn a_machine_belongs_to_the_vmm_that_ran_it_first() {
    let folder = Folder::new("first");
    let disk = folder.machine(Guest::Windows);
    assert_eq!((now(&disk), refused_by(&disk)), (Held::Nobody, (false, false)));
    runs_on_hyper_v(&disk);
    assert_eq!((now(&disk), refused_by(&disk)), (Held::HyperV, (false, true)));
    is_set_up(&disk);
    assert_eq!((now(&disk), refused_by(&disk)), (Held::HyperV, (false, true)));
    let refused = refusal_on_the_own(&disk).unwrap_err();
    assert!(refused.contains("only Hyper-V reads") && refused.contains("TPM's keys"), "{refused}");

    let folder = Folder::new("first-own");
    let disk = folder.machine(Guest::Windows);
    runs_on_the_own(&disk);
    for _ in 0..2 {
        assert_eq!((now(&disk), refused_by(&disk)), (Held::Own, (true, false)));
        let refused = refusal_on_hyper_v(&disk).unwrap_err();
        assert!(refused.contains("an empty TPM") && refused.contains("Turn on Native Backend"), "{refused}");
        assert!(!of_hyper_v(&disk).exists());
        is_set_up(&disk);
    }
    // Linux has no TPM to lose.
    let folder = Folder::new("first-linux");
    let disk = folder.machine(Guest::Linux);
    runs_on_the_own(&disk);
    let refused = refusal_on_hyper_v(&disk).unwrap_err();
    assert!(refused.contains("its firmware's settings in files") && !refused.contains("TPM"), "{refused}");
    let folder = Folder::new("first-linux-hyper-v");
    let disk = folder.machine(Guest::Linux);
    runs_on_hyper_v(&disk);
    let refused = refusal_on_the_own(&disk).unwrap_err();
    assert!(refused.contains("its firmware's settings in a file") && !refused.contains("TPM"), "{refused}");
}

/// Hyper-V's file is made before the machine is, and either can fail.
#[test]
fn a_start_on_hyper_v_that_fails_leaves_the_machine_to_either() {
    let folder = Folder::new("failed-hyper-v");
    let disk = folder.machine(Guest::Windows);
    let start = |then: fn(NewOnHyperV)| {
        let new = NewOnHyperV::before(&disk).unwrap();
        if now(&disk) == Held::Nobody {
            runs_on_hyper_v(&disk);
        }
        then(new);
        now(&disk)
    };
    assert_eq!(start(drop), Held::Nobody);
    assert_eq!(start(NewOnHyperV::runs), Held::HyperV);
    // Once it has run, no failure changes that.
    assert_eq!(start(drop), Held::HyperV);
}

/// A machine never ran only if its record is there and says nothing of a start.
#[test]
fn what_is_not_there_is_not_made_anew_for_a_machine_that_ran() {
    let folder = Folder::new("lost");
    let disk = folder.machine(Guest::Windows);
    runs_on_the_own(&disk);
    fs::remove_file(variables(&disk)).unwrap();
    assert_eq!(now(&disk), Held::Lost);
    let refused = refusal_on_hyper_v(&disk).unwrap_err();
    assert!(refused.contains("aren't all beside its disk any more"), "{refused}");
    // It isn't sent to the own VMM, which refuses it too.
    assert!(refused.contains("Going back to a snapshot") && !refused.contains("Turn on"), "{refused}");
    // Nor if its TPM's state has gone too.
    fs::remove_file(tpm_state(&disk)).unwrap();
    assert_eq!(now(&disk), Held::Lost);
    refusal_on_hyper_v(&disk).unwrap_err();
    // Nor if that alone has.
    fs::write(variables(&disk), "variables").unwrap();
    assert_eq!(now(&disk), Held::Own);
    let refused = refusal_on_hyper_v(&disk).unwrap_err();
    assert!(refused.contains("its TPM's keys") && !refused.contains("Turn on"), "{refused}");

    // One from before, that lost Hyper-V's file. Hyper-V starts it as it always did.
    let folder = Folder::new("lost-hyper-v");
    let disk = folder.machine(Guest::Windows);
    is_set_up(&disk);
    assert_eq!((now(&disk), refusal_on_hyper_v(&disk)), (Held::Unknown, Ok(())));
    // And a disk that nothing is known of.
    fs::remove_file(Record::path(&disk)).unwrap();
    assert_eq!((now(&disk), refusal_on_hyper_v(&disk)), (Held::Unknown, Ok(())));
}

/// Copied or renamed by hand, with everything that is beside the disk or without some of it.
#[test]
fn a_copied_or_renamed_machine_stays_with_its_vmm() {
    let files = |disk: &Path| [of_hyper_v(disk), variables(disk), tpm_state(disk), Record::path(disk)];
    for (own, held_by) in [(false, Held::HyperV), (true, Held::Own)] {
        let folder = Folder::new(if own { "copied-own" } else { "copied" });
        let disk = folder.machine(Guest::Windows);
        if own {
            runs_on_the_own(&disk)
        } else {
            runs_on_hyper_v(&disk)
        }
        is_set_up(&disk);
        let copied = |name: &str, left: &[PathBuf]| {
            let copy = folder.0.join(name);
            fs::copy(&disk, &copy).unwrap();
            for (from, to) in files(&disk).into_iter().zip(files(&copy)) {
                if from.exists() && !left.contains(&from) {
                    fs::copy(from, to).unwrap();
                }
            }
            copy
        };
        let copy = copied("renamed.vhdx", &[]);
        assert_eq!((now(&copy), refused_by(&copy)), (held_by, (own, !own)));
        // Without the state it isn't taken for a new one.
        let copy = copied("without.vhdx", &[of_hyper_v(&disk), variables(&disk), tpm_state(&disk)]);
        let without = if own { Held::Lost } else { Held::Unknown };
        assert_eq!((now(&copy), refused_by(&copy)), (without, (own, false)));
        // Nor is a disk alone.
        let copy = copied("alone.vhdx", &files(&disk));
        assert_eq!(now(&copy), Held::Unknown);
    }
}

/// A snapshot from before the switch, and one from after.
#[test]
fn going_back_to_a_snapshot_leaves_a_machine_with_its_vmm() {
    for (own, held_by) in [(false, Held::HyperV), (true, Held::Own)] {
        let folder = Folder::new(if own { "back-own" } else { "back" });
        let disk = folder.machine(Guest::Windows);
        let run = if own { runs_on_the_own } else { runs_on_hyper_v };
        let never_ran = snapshots::take(&disk, "never ran", 1, &Files).unwrap();
        run(&disk);
        let not_set_up = snapshots::take(&disk, "not set up", 2, &Files).unwrap();
        is_set_up(&disk);
        let set_up = snapshots::take(&disk, "set up", 3, &Files).unwrap();
        for id in [never_ran, set_up, not_set_up, never_ran] {
            snapshots::revert(&disk, id, &Files).unwrap();
            assert_eq!((now(&disk), refused_by(&disk)), (held_by, (own, !own)), "snapshot {id}");
            assert_eq!((tpm_state(&disk).exists(), of_hyper_v(&disk).exists()), (own, !own));
        }
    }
}
