//! A machine's snapshots through a whole life: taken, gone back to, deleted and taken again, with the power cut after
//! each change of a file. After each cut the service starts again, and then
//! - the machine opens, with all that was in it, or as the snapshot that it was going back to,
//! - each snapshot that the user keeps is the same, byte for byte,
//! - what was cut off can be done again, and everything can be deleted.
//!
//! It isn't shown what a power cut takes that is only in Windows' cache. So each file is flushed before it takes
//! another's place.

use super::held::Held;
use super::*;
use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

struct PowerCut;

thread_local! {
    /// How many changes are left until the power is cut.
    static LEFT: Cell<Option<u32>> = const { Cell::new(None) };
}

/// Called after each change of a file. It ends the work as a panic does, without the message, and nothing that is
/// done after an error is done.
pub(in crate::snapshots) fn may_be_cut_off() {
    match LEFT.get() {
        Some(0) => {
            LEFT.set(None);
            resume_unwind(Box::new(PowerCut));
        }
        left => LEFT.set(left.map(|left| left - 1)),
    }
}

/// Does `work` until `changes` files have been changed and one more. It's `None` if the power was cut then.
pub(crate) fn cut_after<T>(changes: u32, work: impl FnOnce() -> T) -> Option<T> {
    LEFT.set(Some(changes));
    let done = catch_unwind(AssertUnwindSafe(work));
    LEFT.set(None);
    match done {
        Ok(done) => Some(done),
        Err(cut) if cut.is::<PowerCut>() => None,
        Err(failed) => resume_unwind(failed),
    }
}

/// The disks of the model, or real ones.
trait World: Sync {
    fn disks(&self) -> Box<dyn Disks>;
    fn make(&self, disk: &Path);
    /// The guest writes `what`, which then is all or the last of what `read` finds.
    fn write(&self, disk: &Path, what: u8);
    fn read(&self, disk: &Path) -> Result<String, String>;
    /// What Windows does to a merge's parent a moment before it tells the child.
    fn give_another_identity(&self, disk: &Path);
    /// The child has nothing left after a merge.
    fn empty(&self, disk: &Path);
}

/// The disks of a world, where the power can be cut in the midst of what Windows does too.
struct Breaking<'a>(&'a dyn World, Held<Box<dyn Disks>>);

impl Disks for Breaking<'_> {
    fn differencing(&self, child: &Path, parent: &Path) -> Result<(), String> {
        // The repair would make half a disk again there, but it can't be sure of every half.
        assert_ne!(child.file_name().unwrap(), "win.vhdx", "it's made in the machine's place");
        fs::write(child, "").unwrap();
        may_be_cut_off();
        fs::remove_file(child).unwrap();
        self.1.differencing(child, parent)?;
        may_be_cut_off();
        Ok(())
    }

    fn merge_into_parent(&self, child: &Path) -> Result<(), String> {
        let parent = self.1.parent_of(child)?;
        let changed = || {
            self.0.give_another_identity(&parent);
            may_be_cut_off();
            self.1.know_again(child, &parent)
        };
        changed()?;
        may_be_cut_off();
        self.1.merge_into_parent(child)?;
        self.0.empty(child);
        changed()?;
        may_be_cut_off();
        Ok(())
    }

    fn knows(&self, child: &Path, parent: &Path) -> Result<bool, String> {
        self.1.knows(child, parent)
    }

    fn names(&self, child: &Path, parent: &Path) -> Result<bool, String> {
        self.1.names(child, parent)
    }

    fn names_no_parent(&self, disk: &Path) -> Result<(), String> {
        self.1.names_no_parent(disk)
    }

    fn know_again(&self, child: &Path, parent: &Path) -> Result<(), String> {
        self.1.know_again(child, parent)?;
        may_be_cut_off();
        Ok(())
    }

    fn knows_its_parent(&self, child: &Path) -> Result<bool, String> {
        self.1.knows_its_parent(child)
    }

    fn is_unreadable(&self, disk: &Path) -> bool {
        self.1.is_unreadable(disk)
    }

    fn is_damaged(&self, disk: &Path) -> bool {
        self.1.is_damaged(disk)
    }

    fn set_parent(&self, child: &Path, parent: &Path) -> Result<(), String> {
        self.1.set_parent(child, parent)?;
        may_be_cut_off();
        Ok(())
    }

    fn parent_of(&self, child: &Path) -> Result<PathBuf, String> {
        self.1.parent_of(child)
    }

    fn copy_secret(&self, from: &Path, to: &Path) -> Result<(), String> {
        assert!(!to.exists(), "{} would keep the rights it has", to.display());
        fs::write(to, "half of ").unwrap();
        may_be_cut_off();
        fs::copy(from, to).map(drop).map_err(|error| error.to_string())
    }
}

#[derive(Debug, Clone, Copy)]
enum Step {
    Write(u8),
    Take(&'static str),
    Back(&'static str),
    Delete(&'static str),
}
use Step::{Back, Delete, Take, Write};

/// Each way that a snapshot's file can go is in it: with nothing on it, with the machine's on it, that of a line that
/// is left, two at once, and later, as another is made on it.
const LIFE: [Step; 28] = [
    Write(1),
    Take("a"),
    Write(2),
    Take("b"),
    Write(3),
    Take("c"),
    Write(4),
    Back("a"),
    Write(5),
    Delete("c"),
    Back("b"),
    Write(6),
    Delete("a"),
    Delete("b"),
    Write(7),
    Take("d"),
    Write(8),
    Take("e"),
    Write(9),
    Back("d"),
    Delete("d"),
    Write(10),
    Back("e"),
    Take("f"),
    Write(11),
    Delete("e"),
    Back("f"),
    Delete("f"),
];

/// What a machine or a snapshot has: its disk, what either VMM keeps for its firmware and its TPM, and its record.
type Has = (String, [String; 3], Option<String>);

/// No machine has the files of both VMMs. Here it has, as each is kept for itself.
fn states(disk: &Path) -> [PathBuf; 3] {
    [state_file(disk), tpm_state(disk), variables(disk)]
}

/// All that must not change unasked.
#[derive(Clone)]
struct Before {
    machine: Has,
    kept: BTreeMap<String, (Has, Vec<u8>)>,
}

struct Life<'a> {
    world: &'a dyn World,
    m: Machine,
}

impl Life<'_> {
    fn disks(&self) -> Breaking<'_> {
        Breaking(self.world, Held::new(self.world.disks()))
    }

    fn has(&self, disk: &Path) -> Has {
        let data =
            self.world.read(disk).unwrap_or_else(|error| panic!("{} doesn't open: {error}", disk.display()));
        let kept = states(disk).map(|file| fs::read_to_string(file).unwrap());
        (data, kept, Record::load(disk).unwrap().screen)
    }

    fn find(&self, label: &str) -> Option<u64> {
        list(&self.m.disk)
            .unwrap()
            .iter()
            .find(|snapshot| snapshot.label == label)
            .map(|snapshot| snapshot.id)
    }

    fn all(&self) -> Before {
        let kept = list(&self.m.disk).unwrap().into_iter().map(|snapshot| {
            let file = snapshot_disk(&self.m.disk, snapshot.id);
            (snapshot.label, (self.has(&file), fs::read(&file).unwrap()))
        });
        Before { machine: self.has(&self.m.disk), kept: kept.collect() }
    }

    fn write(&self, what: u8) {
        let disk = &self.m.disk;
        self.world.write(disk, what);
        for (at, file) in states(disk).iter().enumerate() {
            fs::write(file, format!("state {at} {what}")).unwrap();
        }
        Record { installed: true, screen: Some(what.to_string()), ..Record::load(disk).unwrap() }
            .save(disk)
            .unwrap();
    }

    fn act(&self, step: Step) -> Result<(), String> {
        let disk = &self.m.disk;
        let id = |label| self.find(label).ok_or_else(|| format!("{label} isn't there"));
        match step {
            Write(what) => self.write(what),
            Take(label) => drop(take(disk, label, 1, &self.disks())?),
            Back(label) => revert(disk, id(label)?, &self.disks())?,
            Delete(label) => delete(disk, id(label)?, &self.disks())?,
        }
        Ok(())
    }

    /// The service has started again after `step` was cut off.
    fn check(&self, step: Step, before: &Before) {
        let now = self.all();
        let went_back = matches!(step, Back(label) if now.machine == before.kept[label].0);
        assert!(went_back || now.machine == before.machine, "the machine has {:?}", now.machine);
        for (label, kept) in &before.kept {
            match now.kept.get(label) {
                Some(now) => assert!(now == kept, "{label} is another"),
                None => assert!(matches!(step, Delete(deleted) if deleted == label), "{label} is gone"),
            }
        }
        for (label, (has, _)) in &now.kept {
            let is_new = matches!(step, Take(taken) if taken == label) && *has == before.machine;
            assert!(is_new || before.kept.contains_key(label), "{label} is new");
        }
        // What a move of the machine goes by.
        for (child, parent) in links(&self.m.disk).unwrap() {
            let reads = self.world.disks().parent_of(&child).unwrap();
            assert!(same_path(&reads, &parent), "{} is made on {}", child.display(), reads.display());
        }
    }

    /// The user does what's left of `step`, and in the end deletes everything.
    fn goes_on(&self, step: Step, before: &Before) {
        let left = match step {
            Write(_) => false,
            Take(label) => self.find(label).is_none(),
            // The machine may hold the same as the snapshot already.
            Back(label) => {
                let is_there = |snapshot: &Snapshot| snapshot.current && snapshot.label == label;
                self.has(&self.m.disk) != before.kept[label].0
                    || !list(&self.m.disk).unwrap().iter().any(is_there)
            }
            Delete(label) => self.find(label).is_some(),
        };
        if left && let Err(said) = self.act(step) {
            assert!(matches!(step, Back(_)) && said.contains("nothing is lost"), "{said}");
            self.act(step).unwrap();
        }
        match step {
            Take(label) => assert_eq!(self.all().kept[label].0, before.machine),
            Back(label) => assert_eq!(self.all().machine, before.kept[label].0),
            _ => {}
        }
        self.write(99);
        let last = self.has(&self.m.disk);
        self.act(Take("last")).unwrap();
        for snapshot in list(&self.m.disk).unwrap() {
            delete(&self.m.disk, snapshot.id, &self.disks()).unwrap();
        }
        assert_eq!(self.has(&self.m.disk), last);
        let names = |folder: &Path| {
            let mut names: Vec<_> = fs::read_dir(folder)
                .unwrap()
                .map(|file| file.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        };
        assert_eq!(names(&folder(&self.m.disk)), ["index.json"]);
        assert_eq!(
            names(&self.m.root).len(),
            6,
            "only the disk, its three states, its record and its snapshots' folder: {:?}",
            names(&self.m.root)
        );
    }

    /// Goes through the first steps, up to `at`, and cuts the next one off after each change. Says how many there were.
    fn is_cut_off_in(&self, life: &[Step], at: usize, repairs_too: bool) -> u32 {
        life[..at].iter().for_each(|step| self.act(*step).unwrap());
        let (step, before) = (life[at], self.all());
        let saved = self.m.root.with_extension("saved");
        let half = self.m.root.with_extension("half");
        let put = |from: &Path, to: &Path| {
            let _ = fs::remove_dir_all(to);
            copy_all(from, to);
        };
        put(&self.m.root, &saved);
        let mut cuts = 0;
        while cut_after(cuts, || self.act(step).unwrap()).is_none() {
            put(&self.m.root, &half);
            // The power can be cut again as that is put right.
            for again in 0.. {
                let done = cut_after(if repairs_too { again } else { u32::MAX }, || {
                    repair(&self.m.disk, &self.disks())
                });
                let is_last = done.is_some();
                let tried = catch_unwind(AssertUnwindSafe(|| {
                    done.unwrap_or_else(|| repair(&self.m.disk, &self.disks())).unwrap();
                    self.check(step, &before);
                    assert_eq!(repair(&self.m.disk, &self.disks()), Ok(false), "once is enough");
                    if is_last {
                        self.goes_on(step, &before);
                    }
                }));
                if let Err(failed) = tried {
                    eprintln!(
                        "{step:?}, step {at}, was cut off after change {cuts}, its repair after {again}"
                    );
                    resume_unwind(failed);
                }
                put(&half, &self.m.root);
                if is_last {
                    break;
                }
            }
            cuts += 1;
            put(&saved, &self.m.root);
        }
        fs::remove_dir_all(&saved).unwrap();
        let _ = fs::remove_dir_all(&half);
        cuts
    }
}

struct Model;

impl World for Model {
    fn disks(&self) -> Box<dyn Disks> {
        Box::new(Fake::default())
    }

    fn make(&self, disk: &Path) {
        fs::write(disk, json!({"parent": null, "gen": 0, "data": ["installed"]}).to_string()).unwrap();
    }

    fn write(&self, disk: &Path, what: u8) {
        write(disk, &what.to_string());
    }

    fn read(&self, disk: &Path) -> Result<String, String> {
        read(disk).map(|data| data.join(" "))
    }

    fn give_another_identity(&self, disk: &Path) {
        let mut changed = read_file(disk).unwrap();
        changed["gen"] = another_identity();
        fs::write(disk, changed.to_string()).unwrap();
    }

    fn empty(&self, disk: &Path) {
        let mut changed = read_file(disk).unwrap();
        changed["data"] = json!([]);
        fs::write(disk, changed.to_string()).unwrap();
    }
}

/// A machine that has been set up, in `world`.
fn new_life<'a>(world: &'a dyn World, test: &str) -> Life<'a> {
    let root = std::env::temp_dir().join(format!("gh-life-{test}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let life = Life { world, m: Machine { disk: root.join("win.vhdx"), root } };
    world.make(&life.m.disk);
    life.write(0);
    life
}

#[test]
fn nothing_is_lost_wherever_the_power_is_cut() {
    let cuts = cut_off_everywhere(&Model, "model", &LIFE, true);
    assert!(cuts > 100, "{cuts}");
}

/// Eight steps at a time, as they mostly wait for the drive. Says how often the power was cut.
fn cut_off_everywhere(world: &dyn World, name: &str, life: &[Step], repairs_too: bool) -> u32 {
    let (next, cuts) = (AtomicUsize::new(0), AtomicU32::new(0));
    let some = || {
        while let at = next.fetch_add(1, Ordering::Relaxed)
            && at < life.len()
        {
            let done = new_life(world, &format!("{name}-{at}")).is_cut_off_in(life, at, repairs_too);
            println!("{:?}, step {at}: cut off {done} times", life[at]);
            cuts.fetch_add(done, Ordering::Relaxed);
        }
    };
    std::thread::scope(|scope| (0..8).for_each(|_| drop(scope.spawn(some))));
    cuts.into_inner()
}

/// Nothing is written between two snapshots, or before going back. A disk has the identity of the one it's made on
/// until something is written to it, so all of these have the same one, and only their paths tell them apart.
const THE_SAME: [&[Step]; 5] = [
    &[Write(1), Take("a"), Take("b"), Back("a"), Delete("b"), Delete("a")],
    &[Write(1), Take("a"), Take("b"), Back("a"), Delete("a"), Delete("b")],
    &[Write(1), Take("a"), Take("b"), Back("b"), Delete("a"), Delete("b")],
    &[Write(1), Take("a"), Take("b"), Delete("b"), Back("a"), Delete("a")],
    &[
        Write(1),
        Take("a"),
        Take("b"),
        Take("c"),
        Back("b"),
        Take("d"),
        Delete("c"),
        Back("a"),
        Delete("b"),
        Delete("d"),
    ],
];

#[test]
fn snapshots_that_hold_the_same_are_told_apart() {
    for (index, life) in THE_SAME.iter().enumerate() {
        let cuts = cut_off_everywhere(&Model, &format!("model-same-{index}"), life, false);
        assert!(cuts > 20, "{cuts}");
    }
}

/// The same through virtdisk, with one block of the disk written.
#[cfg(windows)]
mod real {
    use super::super::cut_off::real::{
        BLOCK, MIB, THERE, at, first_entry, give_identity, number, open, put, write_block,
    };
    use super::*;
    use crate::windows::RealDisks;
    use std::sync::atomic::AtomicU8;

    struct Real;

    impl World for Real {
        fn disks(&self) -> Box<dyn Disks> {
            Box::new(RealDisks)
        }

        fn make(&self, disk: &Path) {
            guesthouse_hcs::disk::create_vhdx(disk, 1 << 30).unwrap();
        }

        fn write(&self, disk: &Path, what: u8) {
            let file = open(disk);
            let entry = number(&at(&file, first_entry(&file), 8));
            if entry & 7 == THERE {
                put(&file, entry & !(MIB - 1), &vec![what; BLOCK]);
            } else {
                write_block(disk, what);
                // One that's made on no other has larger blocks.
                if RealDisks.parent_of(disk).is_err() {
                    let entry = number(&at(&file, first_entry(&file), 8));
                    file.set_len((entry & !(MIB - 1)) + 32 * MIB).unwrap();
                }
            }
            drop(file);
            give_identity(disk, what);
        }

        fn read(&self, disk: &Path) -> Result<String, String> {
            if !RealDisks.knows_its_parent(disk)? {
                return Err("its parent is another".into());
            }
            let mut from = disk.to_owned();
            loop {
                let file = open(&from);
                let entry = number(&at(&file, first_entry(&file), 8));
                if entry & 7 == THERE {
                    let block = at(&file, entry & !(MIB - 1), BLOCK);
                    assert!(block.iter().all(|byte| *byte == block[0]), "{} is torn", from.display());
                    return Ok(block[0].to_string());
                }
                drop(file);
                from = RealDisks.parent_of(&from)?;
            }
        }

        fn give_another_identity(&self, disk: &Path) {
            static NEXT: AtomicU8 = AtomicU8::new(0);
            give_identity(disk, 0x80 | NEXT.fetch_add(1, Ordering::Relaxed));
        }

        fn empty(&self, _: &Path) {}
    }

    #[test]
    fn nothing_is_lost_on_real_disks_either() {
        // Each of what Windows does to the files is in it once.
        let life = [
            Write(1),
            Take("a"),
            Write(2),
            Take("b"),
            Write(3),
            Back("a"),
            Write(4),
            Delete("b"),
            Delete("a"),
        ];
        let cuts = cut_off_everywhere(&Real, "real", &life, false);
        assert!(cuts > 30, "{cuts}");
    }

    #[test]
    #[ignore = "takes some minutes"]
    fn nothing_is_lost_on_real_disks_in_a_whole_life() {
        let cuts = cut_off_everywhere(&Real, "real-whole", &LIFE, false);
        assert!(cuts > 100, "{cuts}");
        for (index, life) in THE_SAME.iter().enumerate() {
            let cuts = cut_off_everywhere(&Real, &format!("real-same-{index}"), life, false);
            assert!(cuts > 20, "{cuts}");
        }
    }

    #[test]
    fn real_ones_that_hold_the_same_are_told_apart() {
        for (index, steps) in THE_SAME.iter().enumerate() {
            let life = new_life(&Real, &format!("real-told-apart-{index}"));
            for step in *steps {
                let before = life.all();
                life.act(*step).unwrap();
                if !matches!(step, Write(_)) {
                    life.check(*step, &before);
                }
            }
        }
    }
}
