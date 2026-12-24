use super::*;
use crate::firmware_state::of_hyper_v as state_file;
use crate::identity::MachineId;
use crate::identity::tests::identify;
use serde_json::{Value, json};
use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};

mod cut_off;
mod half_made;
mod held;
#[cfg(windows)]
mod names;
#[cfg(windows)]
mod watched;
mod went_back;
pub(crate) mod whole_life;

/// Disks as files of JSON: a disk's own writes, and its parent by path with the parent's generation
/// when it was made. A merge changes the parent's generation, so a disk made on it before no longer
/// reads, as a real one wouldn't. A disk whose parent is gone doesn't read either.
#[derive(Default)]
pub(crate) struct Fake {
    fail_next: Cell<bool>,
    /// How many more times another program has the disks open.
    in_use: Cell<u32>,
}

fn read_file(path: &Path) -> Result<serde_json::Value, String> {
    let text = fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))?;
    serde_json::from_str(&text).map_err(|error| format!("{} is damaged: {error}", path.display()))
}

/// What a disk reads as: its parents' writes, then its own.
pub(crate) fn read(path: &Path) -> Result<Vec<String>, String> {
    let disk = read_file(path)?;
    let mut data = match disk["parent"].as_str() {
        Some(parent) => {
            let parent_disk = read_file(Path::new(parent))?;
            if parent_disk["gen"] != disk["parent_gen"] {
                return Err(format!("{} has changed under {}", parent, path.display()));
            }
            read(Path::new(parent))?
        }
        None => Vec::new(),
    };
    data.extend(disk["data"].as_array().unwrap().iter().map(|item| item.as_str().unwrap().to_owned()));
    Ok(data)
}

/// The guest writes `what` to the disk.
/// What a disk gets with each change of what's in it. A new one has that of the disk it's made on until then.
fn another_identity() -> Value {
    static NEXT: AtomicU64 = AtomicU64::new(1000);
    json!(NEXT.fetch_add(1, Ordering::Relaxed))
}

pub(crate) fn write(path: &Path, what: &str) {
    let mut disk = read_file(path).unwrap();
    disk["data"].as_array_mut().unwrap().push(json!(what));
    disk["gen"] = another_identity();
    fs::write(path, disk.to_string()).unwrap();
}

impl Fake {
    fn not_in_use(&self) -> Result<(), String> {
        let Some(left) = self.in_use.get().checked_sub(1) else { return Ok(()) };
        self.in_use.set(left);
        Err("another program has it open".into())
    }
}

impl Disks for Fake {
    fn differencing(&self, child: &Path, parent: &Path) -> Result<(), String> {
        if self.fail_next.replace(false) {
            return Err("the disk couldn't be made".into());
        }
        assert!(!child.exists(), "{} is made only once", child.display());
        read(parent)?;
        let generation = read_file(parent)?["gen"].clone();
        let disk = json!({"parent": parent.to_str().unwrap(), "parent_gen": generation, "gen": generation, "data": []});
        fs::write(child, disk.to_string()).map_err(|error| error.to_string())
    }

    fn merge_into_parent(&self, child: &Path) -> Result<(), String> {
        read(child)?;
        let disk = read_file(child)?;
        let parent = PathBuf::from(disk["parent"].as_str().ok_or("it has no parent")?);
        let mut parent_disk = read_file(&parent)?;
        for item in disk["data"].as_array().unwrap() {
            parent_disk["data"].as_array_mut().unwrap().push(item.clone());
        }
        parent_disk["gen"] = another_identity();
        fs::write(&parent, parent_disk.to_string()).map_err(|error| error.to_string())
    }

    fn knows(&self, child: &Path, parent: &Path) -> Result<bool, String> {
        let is_there = self.names(child, parent)?;
        let now = read_file(parent).map(|parent| parent["gen"].clone());
        Ok(is_there && now.as_ref() == Ok(&read_file(child)?["parent_gen"]))
    }

    fn names(&self, child: &Path, parent: &Path) -> Result<bool, String> {
        Ok(same_path(&self.parent_of(child)?, parent))
    }

    fn know_again(&self, child: &Path, parent: &Path) -> Result<(), String> {
        if self.fail_next.replace(false) {
            return Err("the disk couldn't be told".into());
        }
        assert_eq!(self.names(child, parent), Ok(true));
        let mut disk = read_file(child)?;
        disk["parent_gen"] = read_file(parent)?["gen"].clone();
        fs::write(child, disk.to_string()).map_err(|error| error.to_string())
    }

    fn names_no_parent(&self, disk: &Path) -> Result<(), String> {
        let named = read_file(disk)?["parent"].clone();
        if named.is_null() { Ok(()) } else { Err(format!("{} names {named}", disk.display())) }
    }

    fn knows_its_parent(&self, child: &Path) -> Result<bool, String> {
        self.not_in_use()?;
        let disk = read_file(child)?;
        let parent = disk["parent"].as_str().ok_or("it has no parent")?;
        Ok(read_file(Path::new(parent))?["gen"] == disk["parent_gen"])
    }

    fn is_unreadable(&self, disk: &Path) -> bool {
        self.is_damaged(disk)
    }

    fn is_damaged(&self, disk: &Path) -> bool {
        self.not_in_use().is_ok() && read_file(disk).is_err_and(|error| error.contains("is damaged"))
    }

    fn set_parent(&self, child: &Path, parent: &Path) -> Result<(), String> {
        if self.names(child, parent)? {
            return Ok(());
        }
        if self.fail_next.replace(false) {
            return Err("the disk couldn't be told".into());
        }
        let mut disk = read_file(child)?;
        if disk["parent_gen"] != read_file(parent)?["gen"] {
            return Err(format!("{} was made on another disk", child.display()));
        }
        disk["parent"] = json!(parent.to_str().unwrap());
        fs::write(child, disk.to_string()).map_err(|error| error.to_string())
    }

    fn parent_of(&self, child: &Path) -> Result<PathBuf, String> {
        self.not_in_use()?;
        let disk = read_file(child)?;
        disk["parent"].as_str().map(PathBuf::from).ok_or_else(|| "it has no parent".into())
    }

    fn copy_secret(&self, from: &Path, to: &Path) -> Result<(), String> {
        assert!(!to.exists(), "{} would keep the rights it has", to.display());
        fs::write(to, format!("in secret: {}", fs::read_to_string(from).unwrap())).unwrap();
        Ok(())
    }
}

/// Copies a folder and everything in it, as moving a machine does.
pub(crate) fn copy_all(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_all(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

pub(crate) struct Machine {
    pub(crate) root: PathBuf,
    pub(crate) disk: PathBuf,
}

impl Drop for Machine {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

pub(crate) fn machine(test: &str) -> Machine {
    let root = std::env::temp_dir().join(format!("gh-snapshots-{test}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let disk = root.join("win.vhdx");
    fs::write(&disk, json!({"parent": null, "gen": 0, "data": ["installed"]}).to_string()).unwrap();
    fs::write(state_file(&disk), "tpm 1").unwrap();
    Record { installed: true, ..Record::default() }.save(&disk).unwrap();
    Machine { root, disk }
}

#[test]
fn going_back_gives_the_disk_its_tpm_and_its_record_as_they_were() {
    let m = machine("back");
    let id = take(&m.disk, "before", 100, &Fake::default()).unwrap();
    write(&m.disk, "after");
    fs::write(state_file(&m.disk), "tpm 2").unwrap();
    Record { installed: true, screen: Some("later".into()), ..Record::default() }.save(&m.disk).unwrap();
    assert_eq!(read(&m.disk).unwrap(), ["installed", "after"]);
    assert!(made_on_another(&m.disk).unwrap());

    revert(&m.disk, id, &Fake::default()).unwrap();
    assert_eq!(read(&m.disk).unwrap(), ["installed"]);
    assert_eq!(fs::read_to_string(state_file(&m.disk)).unwrap(), "tpm 1");
    assert_eq!(Record::load(&m.disk).unwrap().screen, None);
    assert_eq!(list(&m.disk).unwrap(), [Snapshot { id, label: "before".into(), taken: 100, current: true }]);
}

/// What Guesthouse's own VMM has beside the disk, too.
#[test]
fn a_snapshot_has_the_firmwares_variables_and_the_tpms_state_of_either_vmm() {
    let m = machine("own-state");
    let fake = Fake::default();
    let own = |disk: &Path| [variables(disk), tpm_state(disk)];
    let kept = |disk: &Path| own(disk).map(|file| fs::read_to_string(file).ok());
    let write_both = |text: &str| own(&m.disk).map(|file| fs::write(file, text).unwrap());
    write_both("1");
    let id = take(&m.disk, "before", 1, &fake).unwrap();
    // As the copy of a file that nobody else may read is made.
    let copy = [Some("1".into()), Some("in secret: 1".to_owned())];
    assert_eq!(kept(&snapshot_disk(&m.disk, id)), copy);
    write_both("2");
    // What an attempt left that a crash ended is no reason not to go back.
    let new = going_back(&m.disk);
    fs::copy(&m.disk, &new).unwrap();
    fs::write(tpm_state(&new), "left").unwrap();
    revert(&m.disk, id, &fake).unwrap();
    assert_eq!(kept(&m.disk), [Some("1".into()), Some("in secret: in secret: 1".to_owned())]);
    assert!(own(&new).iter().all(|file| !file.exists()));

    // They go with the snapshot, and the machine keeps its own.
    delete(&m.disk, id, &fake).unwrap();
    assert_eq!(kept(&snapshot_disk(&m.disk, id)), [None, None]);
    assert!(own(&m.disk).iter().all(|file| file.exists()));
}

#[test]
fn going_back_leaves_the_machine_its_id() {
    let m = machine("back-id");
    let fake = Fake::default();
    let (made, none) = (|| Ok(MachineId(7)), || panic!("it has an id"));
    let before = take(&m.disk, "from before there were ids", 1, &fake).unwrap();
    assert_eq!(identify(&m.disk, made), Ok(MachineId(7)));
    let after = take(&m.disk, "after", 2, &fake).unwrap();
    for snapshot in [before, after, before] {
        revert(&m.disk, snapshot, &fake).unwrap();
        assert_eq!(identify(&m.disk, none), Ok(MachineId(7)), "back at {snapshot}");
        assert!(Record::load(&m.disk).unwrap().installed);
    }
    // An older version wrote the machine's record and lost the id. The snapshot still has it.
    Record { identity: None, ..Record::load(&m.disk).unwrap() }.save(&m.disk).unwrap();
    revert(&m.disk, after, &fake).unwrap();
    assert_eq!(identify(&m.disk, none), Ok(MachineId(7)));
}

#[test]
fn the_disks_of_snapshots_the_machine_isnt_made_on_are_set_aside() {
    let m = machine("aside");
    let fake = Fake::default();
    let of = |id| snapshot_disk(&m.disk, id);
    assert_eq!(set_aside(&m.disk).unwrap(), Vec::<PathBuf>::new());
    let first = take(&m.disk, "one", 1, &fake).unwrap();
    let second = take(&m.disk, "two", 2, &fake).unwrap();
    assert_eq!(chain(&m.disk).unwrap(), [of(second), of(first)]);
    assert_eq!(set_aside(&m.disk).unwrap(), Vec::<PathBuf>::new());
    revert(&m.disk, first, &fake).unwrap();
    assert_eq!((chain(&m.disk).unwrap(), set_aside(&m.disk).unwrap()), (vec![of(first)], vec![of(second)]));
    let third = take(&m.disk, "three", 3, &fake).unwrap();
    assert_eq!(set_aside(&m.disk).unwrap(), [of(second)]);
    revert(&m.disk, second, &fake).unwrap();
    assert_eq!(set_aside(&m.disk).unwrap(), [of(third)]);
    delete(&m.disk, third, &fake).unwrap();
    assert_eq!(set_aside(&m.disk).unwrap(), Vec::<PathBuf>::new(), "its disk is gone");
}

#[test]
fn deleting_every_snapshot_leaves_one_disk_as_it_is() {
    let m = machine("delete-all");
    let fake = Fake::default();
    let first = take(&m.disk, "one", 1, &fake).unwrap();
    write(&m.disk, "b");
    let second = take(&m.disk, "two", 2, &fake).unwrap();
    write(&m.disk, "c");
    assert_eq!(chain(&m.disk).unwrap(), [snapshot_disk(&m.disk, second), snapshot_disk(&m.disk, first)]);

    delete(&m.disk, first, &fake).unwrap();
    assert!(snapshot_disk(&m.disk, first).exists(), "kept while the second is made on it");
    assert_eq!(list(&m.disk).unwrap().len(), 1);
    delete(&m.disk, second, &fake).unwrap();
    assert_eq!(read(&m.disk).unwrap(), ["installed", "b", "c"]);
    assert!(!made_on_another(&m.disk).unwrap(), "a disk of its own again, which can grow");
    let left: Vec<String> = fs::read_dir(folder(&m.disk))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(left, ["index.json"]);
}

#[test]
fn a_disk_that_couldnt_be_made_leaves_the_machine_as_it_was() {
    let m = machine("fail");
    let fake = Fake::default();
    fake.fail_next.set(true);
    assert!(take(&m.disk, "x", 1, &fake).is_err());
    assert_eq!(read(&m.disk).unwrap(), ["installed"]);
    assert!(list(&m.disk).unwrap().is_empty());
    assert!(!made_on_another(&m.disk).unwrap());
    let id = take(&m.disk, "y", 2, &fake).unwrap();
    fake.fail_next.set(true);
    write(&m.disk, "kept");
    assert!(revert(&m.disk, id, &fake).is_err());
    assert_eq!(read(&m.disk).unwrap(), ["installed", "kept"], "a failed revert keeps what was there");
}

#[test]
fn a_take_cut_short_after_the_disk_moved_is_undone() {
    let m = machine("crash-take");
    let mut index = load(&m.disk).unwrap();
    index.taking = Some(Entry { id: 1, label: "x".into(), taken: 1, parent: None, hidden: false });
    index.next_id = 2;
    save(&m.disk, &index).unwrap();
    fs::copy(state_file(&m.disk), state_file(&snapshot_disk(&m.disk, 1))).unwrap();
    fs::rename(&m.disk, snapshot_disk(&m.disk, 1)).unwrap();
    repair(&m.disk, &Fake::default()).unwrap();
    assert_eq!(read(&m.disk).unwrap(), ["installed"]);
    assert!(!state_file(&snapshot_disk(&m.disk, 1)).exists());
    assert!(list(&m.disk).unwrap().is_empty());
    assert_eq!(load(&m.disk).unwrap().taking, None);
}

#[test]
fn a_collapse_cut_short_before_the_index_was_written_is_finished() {
    let m = machine("crash-collapse");
    let fake = Fake::default();
    fs::write(tpm_state(&m.disk), "keys").unwrap();
    fs::write(variables(&m.disk), "variables").unwrap();
    let id = take(&m.disk, "x", 1, &fake).unwrap();
    write(&m.disk, "b");
    let mut index = load(&m.disk).unwrap();
    index.snapshots[0].hidden = true;
    save(&m.disk, &index).unwrap();
    fake.merge_into_parent(&m.disk).unwrap();
    fs::rename(snapshot_disk(&m.disk, id), &m.disk).unwrap();
    let are_there = |disk: &Path| beside(disk).map(|(file, _)| file.exists());
    assert_eq!(are_there(&snapshot_disk(&m.disk, id)), [true; 4]);
    repair(&m.disk, &fake).unwrap();
    // What was kept for the snapshot goes with it, and the machine's own stays.
    assert_eq!((are_there(&snapshot_disk(&m.disk, id)), are_there(&m.disk)), ([false; 4], [true; 4]));
    assert!(!made_on_another(&m.disk).unwrap());
    assert_eq!(read(&m.disk).unwrap(), ["installed", "b"]);
}

/// Takes, goes back, deletes and writes in a long run, checking after each step that the machine's
/// disk and every snapshot read as a model of them says.
#[test]
fn every_disk_reads_as_it_should_through_any_run_of_steps() {
    let m = machine("run");
    let fake = Fake::default();
    let mut model: Vec<(u64, Vec<String>)> = Vec::new();
    let mut now: Vec<String> = vec!["installed".into()];
    let mut seed: u64 = 7;
    let mut next = |below: u64| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (seed >> 33) % below
    };
    for step in 0..300u64 {
        match next(5) {
            0 if model.len() < MOST => {
                let id = take(&m.disk, &format!("s{step}"), step, &fake).unwrap();
                model.push((id, now.clone()));
            }
            1 if !model.is_empty() => {
                let (id, data) = model[next(model.len() as u64) as usize].clone();
                revert(&m.disk, id, &fake).unwrap();
                now = data;
            }
            2 if !model.is_empty() => {
                let (id, _) = model.remove(next(model.len() as u64) as usize);
                delete(&m.disk, id, &fake).unwrap();
            }
            _ => {
                let what = format!("w{step}");
                write(&m.disk, &what);
                now.push(what);
            }
        }
        assert_eq!(read(&m.disk).unwrap(), now, "the machine's disk after step {step}");
        for (id, data) in &model {
            assert_eq!(&read(&snapshot_disk(&m.disk, *id)).unwrap(), data, "snapshot {id} after step {step}");
        }
        let shown: Vec<u64> = list(&m.disk).unwrap().iter().map(|snapshot| snapshot.id).collect();
        assert_eq!(shown, model.iter().map(|(id, _)| *id).collect::<Vec<_>>());
    }
    for (id, _) in std::mem::take(&mut model) {
        delete(&m.disk, id, &fake).unwrap();
    }
    assert_eq!(read(&m.disk).unwrap(), now);
    assert!(!made_on_another(&m.disk).unwrap(), "every snapshot deleted, the disk stands alone");
}

/// The same steps on real disk files through virtdisk, with nothing attached, which needs no
/// elevation. It proves the calls and the order of the files, not what the guest wrote.
#[cfg(windows)]
#[test]
fn real_disks_take_go_back_and_delete() {
    use crate::windows::RealDisks;
    use guesthouse_hcs::disk::{Kind, VirtualDisk, create_vhdx};
    let root = std::env::temp_dir().join(format!("gh-real-snapshots-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let disk = root.join("win.vhdx");
    create_vhdx(&disk, 1 << 30).unwrap();
    fs::write(state_file(&disk), "tpm").unwrap();
    let opens =
        |path: &Path| VirtualDisk::open(path, Kind::Vhdx).map(drop).map_err(|error| error.to_string());

    let first = take(&disk, "one", 1, &RealDisks).unwrap();
    let second = take(&disk, "two", 2, &RealDisks).unwrap();
    opens(&disk).unwrap();
    revert(&disk, first, &RealDisks).unwrap();
    opens(&disk).unwrap();
    opens(&snapshot_disk(&disk, second)).unwrap();
    delete(&disk, first, &RealDisks).unwrap();
    opens(&snapshot_disk(&disk, second)).expect("still made on the first, which is kept hidden");
    delete(&disk, second, &RealDisks).unwrap();
    opens(&disk).expect("the disk, merged into the first, opens alone");
    assert!(!made_on_another(&disk).unwrap());
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn a_copied_machines_disks_are_told_where_their_parents_are_and_read_without_the_old_copy() {
    let m = machine("relocate");
    let fake = Fake::default();
    let first = take(&m.disk, "one", 1, &fake).unwrap();
    write(&m.disk, "b");
    let second = take(&m.disk, "two", 2, &fake).unwrap();
    write(&m.disk, "c");
    // A deleted snapshot that two disks are made on is a parent too, and its disk is there.
    revert(&m.disk, first, &fake).unwrap();
    write(&m.disk, "d");
    delete(&m.disk, first, &fake).unwrap();
    let installer = m.root.join("installer.iso");
    fs::write(&installer, "iso").unwrap();
    Record { installer: Some(installer), installed: true, ..Record::default() }.save(&m.disk).unwrap();
    identify(&m.disk, || Ok(MachineId(7))).unwrap();
    assert_eq!(links(&m.disk).unwrap().len(), 2, "the second's on the first, and the machine's on the first");
    let before = read(&m.disk).unwrap();
    assert!(snapshot_disk(&m.disk, second).exists());

    let new_root = m.root.with_file_name(format!("{}-moved", m.root.file_name().unwrap().to_string_lossy()));
    let _ = fs::remove_dir_all(&new_root);
    copy_all(&m.root, &new_root);
    let new_disk = new_root.join("win.vhdx");
    assert_eq!(
        read(&new_disk).unwrap(),
        before,
        "before it's told, the copy reads through the old one, as a real copy does"
    );
    relocate(&m.disk, &new_disk, &fake).unwrap();
    fs::remove_dir_all(&m.root).unwrap();
    assert_eq!(read(&new_disk).unwrap(), before, "the copy reads on its own");
    assert_eq!(
        read(&snapshot_disk(&new_disk, second)).unwrap().first().map(String::as_str),
        Some("installed")
    );
    assert_eq!(Record::load(&new_disk).unwrap().installer, Some(new_root.join("installer.iso")));
    assert_eq!(Record::load(&new_disk).unwrap().id(&new_disk), Some(MachineId(7)), "it's the same machine");
    let _ = fs::remove_dir_all(&new_root);
}

#[test]
fn a_copy_that_is_a_machine_of_its_own_has_its_own_id_wherever_the_original_had_one() {
    let m = machine("make-own");
    let fake = Fake::default();
    let record = Record { installed: true, mac: Some("00-15-5D-00-00-01".into()), ..Record::default() };
    record.save(&m.disk).unwrap();
    identify(&m.disk, || Ok(MachineId(7))).unwrap();
    let first = take(&m.disk, "one", 1, &fake).unwrap();
    let new_root = m.root.with_file_name(format!("{}-own", m.root.file_name().unwrap().to_string_lossy()));
    let _ = fs::remove_dir_all(&new_root);
    copy_all(&m.root, &new_root);
    let new_disk = new_root.join("win.vhdx");

    let own = Own::from_random(&[9; crate::copied::RANDOM]);
    make_own(&m.disk, &new_disk, &own, &fake).unwrap();
    for disk in [new_disk.clone(), snapshot_disk(&new_disk, first)] {
        let record = Record::load(&disk).unwrap();
        assert_eq!(record.id(&new_disk), Some(MachineId(u128::from_le_bytes([9; 16]))));
        assert_eq!(record.mac.as_deref(), Some("00-15-5D-09-09-09"));
    }
    for disk in [m.disk.clone(), snapshot_disk(&m.disk, first)] {
        assert_eq!(
            Record::load(&disk).unwrap().id(&m.disk),
            Some(MachineId(7)),
            "the original keeps its own"
        );
    }
    for root in [&m.root, &new_root] {
        let _ = fs::remove_dir_all(root);
    }
}

#[test]
fn a_disk_still_reading_the_old_copy_fails_the_relocation() {
    struct Stubborn(Fake);
    impl Disks for Stubborn {
        fn differencing(&self, child: &Path, parent: &Path) -> Result<(), String> {
            self.0.differencing(child, parent)
        }
        fn merge_into_parent(&self, child: &Path) -> Result<(), String> {
            self.0.merge_into_parent(child)
        }
        fn knows(&self, child: &Path, parent: &Path) -> Result<bool, String> {
            self.0.knows(child, parent)
        }
        fn names(&self, child: &Path, parent: &Path) -> Result<bool, String> {
            self.0.names(child, parent)
        }
        fn know_again(&self, child: &Path, parent: &Path) -> Result<(), String> {
            self.0.know_again(child, parent)
        }
        fn names_no_parent(&self, disk: &Path) -> Result<(), String> {
            self.0.names_no_parent(disk)
        }
        fn knows_its_parent(&self, child: &Path) -> Result<bool, String> {
            self.0.knows_its_parent(child)
        }
        fn is_unreadable(&self, disk: &Path) -> bool {
            self.0.is_unreadable(disk)
        }
        fn is_damaged(&self, disk: &Path) -> bool {
            self.0.is_damaged(disk)
        }
        fn set_parent(&self, _: &Path, _: &Path) -> Result<(), String> {
            Ok(())
        }
        fn parent_of(&self, child: &Path) -> Result<PathBuf, String> {
            self.0.parent_of(child)
        }
        fn copy_secret(&self, from: &Path, to: &Path) -> Result<(), String> {
            self.0.copy_secret(from, to)
        }
    }
    let m = machine("stubborn");
    take(&m.disk, "one", 1, &Fake::default()).unwrap();
    let new_root = m.root.with_file_name(format!("{}-copy", m.root.file_name().unwrap().to_string_lossy()));
    let _ = fs::remove_dir_all(&new_root);
    copy_all(&m.root, &new_root);
    let error = relocate(&m.disk, &new_root.join("win.vhdx"), &Stubborn(Fake::default())).unwrap_err();
    assert!(error.contains("reads from"), "{error}");
    let _ = fs::remove_dir_all(&new_root);
}

/// A snapshot chain copied to another folder and told where its parents are, on real disk files
/// through virtdisk: the copy opens, and reads from the new place once the old is gone.
#[cfg(windows)]
#[test]
fn real_disks_follow_a_copied_chain() {
    use crate::windows::RealDisks;
    use guesthouse_hcs::disk::{Kind, VirtualDisk, create_vhdx};
    let root = std::env::temp_dir().join(format!("gh-real-relocate-{}", std::process::id()));
    let moved = std::env::temp_dir().join(format!("gh-real-relocate-{}-moved", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&moved);
    fs::create_dir_all(&root).unwrap();
    let disk = root.join("win.vhdx");
    create_vhdx(&disk, 1 << 30).unwrap();
    take(&disk, "one", 1, &RealDisks).unwrap();
    take(&disk, "two", 2, &RealDisks).unwrap();
    copy_all(&root, &moved);
    let new = moved.join("win.vhdx");
    relocate(&disk, &new, &RealDisks).unwrap();
    fs::remove_dir_all(&root).unwrap();
    VirtualDisk::open(&new, Kind::Vhdx).expect("the copy opens with the old one gone");
    fs::remove_dir_all(&moved).unwrap();
}
