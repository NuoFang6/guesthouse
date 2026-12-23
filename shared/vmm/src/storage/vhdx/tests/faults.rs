// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A write, a growth or a flush of the file fails once, and what was on its way is lost, as with a drive that was
//! gone for a moment. All works again after it, so only the disk itself can know better than to go on. Then the
//! power goes, too.

use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use super::crash::Drive;
use super::fake::Kind;
use super::*;

const SECTOR: usize = 512;
/// How many sectors a thread has to itself of a block that it shares.
const PART: usize = 128;
/// The blocks that are used, on several pages of the table: an entry of the log mustn't happen to have what the
/// one before it changed.
const BLOCKS: [usize; 6] = [0, 1, 600, 1029, 601, 2];
const DISK: usize = 1030 * M;
/// Behind the tables the blocks begin.
const TABLES_END: u64 = 4 * M as u64;

/// A sector that says which write it is of, and where it belongs. The first write is of zeros.
fn stamp(id: usize, sector: usize) -> [u8; 8] {
    if id == 0 { [0; 8] } else { ((id as u64) << 32 | sector as u64).to_le_bytes() }
}

fn stamped(id: usize, first: usize, count: usize) -> Vec<u8> {
    (first..first + count).flat_map(|sector| stamp(id, sector).repeat(SECTOR / 8)).collect()
}

fn id_of(sector: usize, data: &[u8]) -> usize {
    let words = data.as_chunks::<8>().0;
    assert!(words.iter().all(|word| *word == words[0]), "sector {sector} is of two writes");
    let word = u64::from_le_bytes(words[0]);
    assert!(word == 0 || word as u32 as usize == sector, "sector {sector} has {word:#x}");
    (word >> 32) as usize
}

struct Version {
    began: usize,
    /// Never, if it failed, and may be there or not.
    ended: usize,
    id: usize,
}

/// All that the guest did, by the numbers of the file's events.
struct Past {
    /// Of each sector of [`BLOCKS`], in the order of its writes.
    sectors: Vec<Mutex<Vec<Version>>>,
    flushes: Mutex<Vec<(usize, usize)>>,
    next: AtomicU64,
    /// A flush has failed.
    lost: AtomicBool,
}

impl Past {
    /// `ids` are the writes that each of the blocks is of at the start.
    fn new(ids: [usize; BLOCKS.len()]) -> Self {
        let sectors = ids.iter().flat_map(|id| std::iter::repeat_n(*id, M / SECTOR));
        let version = |id| Mutex::new(vec![Version { began: 0, ended: 0, id }]);
        Self {
            sectors: sectors.map(version).collect(),
            flushes: Mutex::default(),
            next: AtomicU64::new(100),
            lost: AtomicBool::new(false),
        }
    }

    /// One thread's random requests, for the sectors that are its own.
    fn work(&self, disk: &VhdxBackend, file: &Fake, random: &mut Random, thread: usize, threads: usize) {
        for _ in 0..60 / threads {
            // The first blocks are one thread's each, and the last ones everybody's.
            let index =
                if threads == 1 { random.below(BLOCKS.len()) } else { [thread, 4, 5][random.below(3)] };
            let own = threads == 1 || index < 4;
            let (from, count) = match random.below(5) {
                0 | 1 if own => (0, M / SECTOR),
                _ => {
                    let part = random.below(M / SECTOR / PART / threads) * threads + thread;
                    let from = random.below(PART);
                    (part * PART + from, random.below(PART - from) + 1)
                }
            };
            let began = file.mark();
            let (at, len) = (BLOCKS[index] * M + from * SECTOR, count * SECTOR);
            let first = at / SECTOR;
            let (id, done) = match random.below(10) {
                0..5 => {
                    let id = self.next.fetch_add(1, Ordering::Relaxed) as usize;
                    (Some(id), write(disk, at, &stamped(id, first, count)))
                }
                5 | 6 => (Some(0), disk.write_zeroes(at as u64, len as u64, random.below(3) != 0)),
                7 => (None, disk.discard(at as u64, len as u64)),
                _ => {
                    let lost = self.lost.load(Ordering::SeqCst);
                    match disk.flush() {
                        Ok(()) if lost => panic!("a flush succeeds behind one that failed"),
                        Ok(()) => self.flushes.lock().unwrap().push((began, file.mark())),
                        Err(_) => self.lost.store(true, Ordering::SeqCst),
                    }
                    continue;
                }
            };
            let now = read(disk, at, len);
            let ended = file.mark();
            for (sector, now) in now.chunks(SECTOR).enumerate() {
                let now = id_of(first + sector, now);
                let mut past = self.sectors[index * (M / SECTOR) + from + sector].lock().unwrap();
                let was = past.last().unwrap().id;
                match (&done, id) {
                    (Ok(()), Some(id)) => assert_eq!(now, id),
                    (_, id) => {
                        assert!(now == was || now == id.unwrap_or(0), "{now} is neither {was} nor {id:?}")
                    }
                }
                if done.is_err() {
                    past.push(Version { began, ended: usize::MAX, id: id.unwrap_or(0) });
                }
                past.push(Version { began, ended, id: now });
            }
        }
    }

    /// Each sector is as at the last flush that had succeeded when the power went, or as a later write made it.
    fn check(&self, disk: &VhdxBackend, count: usize, what: &str) {
        let flushes = self.flushes.lock().unwrap();
        let promised = flushes.iter().filter(|(_, ended)| *ended < count).map(|(began, _)| *began).max();
        for (index, block) in BLOCKS.iter().enumerate() {
            let found = read(disk, block * M, M);
            for (sector, found) in found.chunks(SECTOR).enumerate() {
                let found = id_of(block * M / SECTOR + sector, found);
                let past = self.sectors[index * (M / SECTOR) + sector].lock().unwrap();
                let saved =
                    past.iter().rposition(|version| promised.is_some_and(|began| version.ended < began));
                let later = &past[saved.unwrap_or(0)..];
                assert!(
                    later.iter().any(|version| version.id == found && version.began < count.max(1)),
                    "{what}: sector {sector} of block {block} is of write {found}, and {} was saved",
                    later[0].id
                );
            }
        }
    }
}

/// An empty disk, or one that is made on another and has a block with only some of its sectors.
fn start(child: bool) -> (Image, Option<Arc<VhdxBackend>>, Past) {
    let (id_below, id_here) = (7, 8);
    let data = |id, index: usize| Some(stamped(id, BLOCKS[index] * M / SECTOR, M / SECTOR));
    let mut maker = Maker::dynamic(DISK, M, SECTOR);
    if !child {
        maker.blocks.push((BLOCKS[1], PRESENT, data(id_here, 1)));
        return (Image::of(&maker.build()), None, Past::new([0, id_here, 0, 0, 0, 0]));
    }
    let mut below = Maker::dynamic(DISK, M, SECTOR);
    below.blocks = [0, 2, 4].map(|index| (BLOCKS[index], PRESENT, data(id_below, index))).into();
    let below_file = Arc::new(Fake::new(Image::of(&below.build())));
    let opened = Arc::new(open_with(&below_file, None, options(BlockFlushMode::None, true)).unwrap());
    maker.parent = Some((below.data_guid, vec![("relative_path", "below.vhdx".into())]));
    maker.blocks.push((BLOCKS[4], PARTIAL, data(id_here, 4)));
    maker.blocks.push((BLOCKS[1], PRESENT, data(id_here, 1)));
    let some = (0..M / SECTOR).filter(|sector| sector % 10 < 4);
    maker.sectors.push(some.clone().map(|sector| BLOCKS[4] * M / SECTOR + sector).collect());
    let past = Past::new([id_below, id_here, id_below, 0, id_below, 0]);
    some.for_each(|sector| past.sectors[4 * (M / SECTOR) + sector].lock().unwrap()[0].id = id_here);
    (Image::of(&maker.build()), Some(opened), past)
}

fn play_and_cut(threads: usize, seed: u64, fault: Option<(Kind, usize)>) -> bool {
    let what = format!("{threads} threads, seed {seed}, {fault:?}");
    let mut random = Random(seed);
    let (image, below, past) = start(seed % 2 == 1);
    let file = Arc::new(Fake::new(image.clone()));
    let disk = open(&file, below.as_ref()).unwrap();
    if let Some((kind, count)) = fault {
        file.fail_once(kind, count, Duration::from_millis(if threads == 1 { 0 } else { 15 }));
    }
    std::thread::scope(|scope| {
        for thread in 0..threads {
            let mut random = Random(random.below(1 << 30) as u64);
            let (past, disk, file) = (&past, &disk, &file);
            scope.spawn(move || past.work(disk, file, &mut random, thread, threads));
        }
    });
    let events = file.events();
    let mut from = 0;
    if let Some(failed) = file.failed() {
        from = failed.saturating_sub(4);
        // What held the tables together has to stay as it is, and a write of a block's contents is nothing to them.
        let tables = |event: &Event| matches!(event, Event::Write(at, _) if *at < TABLES_END);
        let for_good = matches!(events[failed], Event::Lost) || tables(&events[failed]);
        assert_eq!(disk.usable().is_err(), for_good, "{what}");
        let after = &events[failed + 1..];
        let touched = after.iter().any(|event| tables(event) || matches!(event, Event::Length(_)));
        assert!(!for_good || !touched, "{what}: something was written behind it");
        assert_eq!(disk.flush().is_err(), for_good, "{what}");
    }
    drop(disk);

    let events = file.events();
    let mut drive = Drive::new(image, &events);
    let mut count = from;
    while count <= events.len() {
        let way = random.below(4);
        let mut whole = false;
        let image = drive.cut(count, |part| match way {
            0 => true,
            1 => false,
            2 => random.below(3) != 0,
            _ => {
                if part == 0 {
                    whole = random.below(2) == 0;
                }
                whole
            }
        });
        let what = format!("{what}, cut after {count} of {}, way {way}", events.len());
        let file = Arc::new(Fake::new(image));
        let disk = open(&file, below.as_ref()).unwrap_or_else(|e| panic!("{what}: {e}"));
        past.check(&disk, count, &what);
        drop(disk);
        // The end is cut, too, and there all is saved that a flush promised.
        count =
            if count == events.len() { count + 1 } else { events.len().min(count + 1 + random.below(24)) };
    }
    file.failed().is_some()
}

/// Another run of the tests can start from other numbers.
fn seeds(count: u64) -> std::ops::Range<u64> {
    let from = std::env::var("GUESTHOUSE_TEST_SEED").ok().and_then(|seed| seed.parse().ok()).unwrap_or(0);
    from..from + count
}

#[test]
fn a_power_cut_after_many_threads_leaves_what_was_flushed() {
    for seed in seeds(12) {
        play_and_cut(1, seed, None);
        play_and_cut(4, seed, None);
    }
}

fn one_failure(threads: usize, rounds: u64) {
    let mut failed = 0;
    for seed in seeds(rounds) {
        let mut random = Random(!seed);
        // Most runs have no more of each than this.
        let (kind, most) =
            [(Kind::Sync, 30), (Kind::Sync, 30), (Kind::Write, 60), (Kind::Length, 5)][seed as usize / 2 % 4];
        failed += u64::from(play_and_cut(threads, seed, Some((kind, random.below(most)))));
    }
    assert!(failed > rounds / 2, "only {failed} of {rounds} had a failure");
}

#[test]
fn a_file_that_fails_once_loses_nothing_that_was_flushed() {
    one_failure(1, 48);
}

#[test]
fn a_file_that_fails_once_with_many_threads_on_it_loses_nothing_that_was_flushed() {
    one_failure(4, 48);
}

/// The flush says that it failed only after a while. Another thread has blocks to put into the table meanwhile, and
/// the changes that the lost pages of the table had are only in the log until then.
#[test]
fn nobody_changes_the_table_while_a_flush_fails() {
    let maker = Maker::dynamic(DISK, M, SECTOR);
    let start = Image::of(&maker.build());
    let file = Arc::new(Fake::new(start.clone()));
    let disk = open(&file, None).unwrap();
    write(&disk, 0, &stamped(1, 0, 8)).unwrap();
    disk.flush().unwrap();
    // In its place, so there is something to flush and nothing to put into the table.
    write(&disk, 0, &stamped(2, 0, 8)).unwrap();
    file.fail_once(Kind::Sync, 0, Duration::from_millis(100));
    std::thread::scope(|scope| {
        scope.spawn(|| assert!(disk.flush().is_err()));
        while file.failed().is_none() {
            std::thread::yield_now();
        }
        for block in 0..MOST_CHANGED + 1 {
            let done = write(&disk, (600 + block) * M, &[1; SECTOR]);
            assert!(done.unwrap_err().to_string().contains("gone for a moment"));
        }
    });
    assert!(disk.flush().is_err());
    assert_same(&read(&disk, 0, 8 * SECTOR), &stamped(2, 0, 8), "it is still read");
    drop(disk);
    let events = file.events();
    assert!(matches!(events.last(), Some(Event::Lost)), "nothing is written behind it");
    let image = Drive::new(start, &events).cut(events.len(), |_| false);
    let disk = open(&Arc::new(Fake::new(image)), None).unwrap();
    assert!([1, 2].contains(&id_of(0, &read(&disk, 0, SECTOR))), "what the first flush saved is in the log");
}

/// With `--disk-flush none` the guest is told that it needn't flush. So the table can't wait for that: if our
/// process ends without a word, what the guest wrote is there, as the system has it.
#[test]
fn a_process_that_dies_without_flushes_leaves_all_that_was_written() {
    let start = Image::of(&Maker::dynamic(DISK, M, SECTOR).build());
    let file = Arc::new(Fake::new(start.clone()));
    let disk = open_with(&file, None, options(BlockFlushMode::None, false)).unwrap();
    for (index, block) in BLOCKS.into_iter().enumerate() {
        write(&disk, block * M, &stamped(index + 1, block * M / SECTOR, 8)).unwrap();
        disk.discard((BLOCKS[0] * M) as u64, M as u64).unwrap();
        // The disk is still open.
        let left = open(&Arc::new(Fake::new(file.image())), None).unwrap();
        for (index, block) in BLOCKS.into_iter().enumerate().take(index + 1).skip(1) {
            assert_eq!(id_of(block * M / SECTOR, &read(&left, block * M, SECTOR)), index + 1);
        }
        assert_same(&read(&left, BLOCKS[0] * M, M), &vec![0; M], "given up");
    }
}

/// The first write changes the headers and the table, and any of that can fail. Each flush says so from then on,
/// also where a flush does nothing else.
#[test]
fn each_flush_says_that_the_tables_could_not_be_written() {
    for mode in [BlockFlushMode::None, BlockFlushMode::Barrier, BlockFlushMode::Full] {
        for count in 0..2 {
            let file = Arc::new(Fake::new(Image::of(&Maker::dynamic(DISK, M, SECTOR).build())));
            let disk = open_with(&file, None, options(mode, false)).unwrap();
            disk.flush().unwrap();
            // The headers are written one after the other.
            file.fail_once(Kind::Sync, count, Duration::ZERO);
            write(&disk, 0, &[1; SECTOR]).unwrap_err();
            let events = file.event_count();
            for _ in 0..3 {
                let error = disk.flush().unwrap_err().to_string();
                assert!(
                    error.contains("until it is opened again") && error.contains("gone for a moment"),
                    "{error}"
                );
                write(&disk, M, &[1; SECTOR]).unwrap_err();
                disk.discard(0, M as u64).unwrap_err();
            }
            assert_same(&read(&disk, 0, SECTOR), &[0; SECTOR], "it is still read");
            drop(disk);
            assert_eq!(file.event_count(), events, "and left as it is");
        }
    }
}

/// A full drive, for one. The request fails, and the next one finds all as it was.
#[test]
fn a_block_that_could_not_be_written_leaves_its_place_to_the_next() {
    for kind in [Kind::Length, Kind::Write] {
        let file = Arc::new(Fake::new(Image::of(&Maker::dynamic(DISK, M, SECTOR).build())));
        let before = file.len();
        let disk = open(&file, None).unwrap();
        // The file's numbers are changed first, with writes of their own.
        disk.write_zeroes(0, M as u64, true).unwrap();
        write(&disk, 2 * M, &stamped(1, 2 * M / SECTOR, 8)).unwrap();
        for round in 0..20 {
            file.fail_once(kind, 0, Duration::ZERO);
            write(&disk, 600 * M, &stamped(2, 600 * M / SECTOR, 8)).unwrap_err();
            assert_same(&read(&disk, 600 * M, M), &vec![0; M], &format!("{kind:?} failed, round {round}"));
        }
        write(&disk, 600 * M, &stamped(3, 600 * M / SECTOR, 8)).unwrap();
        disk.flush().unwrap();
        drop(disk);
        assert_eq!(file.len(), before + 2 * M as u64);
        let disk = open(&file, None).unwrap();
        assert_eq!(id_of(600 * M / SECTOR, &read(&disk, 600 * M, SECTOR)), 3);
        assert_same(
            &read(&disk, 600 * M + 8 * SECTOR, M - 8 * SECTOR),
            &vec![0; M - 8 * SECTOR],
            "behind it",
        );
    }
}
