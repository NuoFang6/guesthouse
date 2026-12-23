// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Files that are broken, or made up to do harm. Each is refused with its reason and left as it is.

use super::crash::{Drive, run};
use super::maker::{LOG, METADATA, TABLE, VALUES, seal};
use super::*;

const HEADERS: [usize; 2] = [64 << 10, 128 << 10];
const LISTS: [usize; 2] = [192 << 10, 256 << 10];
const LIST: usize = 64 << 10;

fn put(file: &mut [u8], at: usize, bytes: &[u8]) {
    file[at..at + bytes.len()].copy_from_slice(bytes);
}

/// Changes both headers or both lists of regions, and gives them their checksums.
fn in_both(file: &mut [u8], places: [usize; 2], at: usize, bytes: &[u8]) {
    let len = if places == HEADERS { 4096 } else { LIST };
    for place in places {
        put(file, place + at, bytes);
        seal(&mut file[place..place + len]);
    }
}

/// The disk of [`every_state`], or the one made on it, with `change` made to its file.
fn opened(child: bool, change: impl FnOnce(&mut Vec<u8>)) -> (io::Result<VhdxBackend>, Arc<Fake>) {
    let (maker, below) = if child {
        let (maker, _, below, _) = on_every_state(512);
        (maker, Some(below))
    } else {
        (every_state(512).0, None)
    };
    let mut file = maker.build();
    change(&mut file);
    let file = Arc::new(Fake::new(Image::of(&file)));
    (open(&file, below.as_ref()), file)
}

#[test]
fn a_file_that_says_what_can_not_be_is_refused_and_not_touched() {
    type Change = Box<dyn Fn(&mut Vec<u8>)>;
    let entry = |slot: usize, entry: u64| -> Change {
        Box::new(move |file| put(file, TABLE + slot * 8, &entry.to_le_bytes()))
    };
    let value = |at: usize, value: u64, len: usize| -> Change {
        Box::new(move |file| put(file, METADATA + VALUES + at, &value.to_le_bytes()[..len]))
    };
    let header = |at: usize, bytes: &'static [u8]| -> Change {
        Box::new(move |file| in_both(file, HEADERS, at, bytes))
    };
    let region =
        |at: usize, bytes: &'static [u8]| -> Change { Box::new(move |file| in_both(file, LISTS, at, bytes)) };
    let item =
        |at: usize, bytes: &'static [u8]| -> Change { Box::new(move |file| put(file, METADATA + at, bytes)) };
    let block = M as u64;
    let cases: Vec<(&str, Change)> = vec![
        ("not a VHDX file", Box::new(|file| put(file, 0, b"conectix"))),
        ("not a VHDX file", Box::new(|file| file.truncate(M - 1))),
        ("neither of its two headers", Box::new(|file| HEADERS.iter().for_each(|at| file[at + 100] ^= 1))),
        ("contradict each other", header(8, &[9])),
        ("of version 2", header(66, &[2])),
        ("its log of version 1", header(64, &[1])),
        ("its log can't be", header(72, &[0; 8])),
        ("its log can't be", header(72, &[1])),
        ("its log can't be", header(68, &[0; 4])),
        ("its log can't be", header(72, &[0xff; 8])),
        ("none of them is whole", header(48, &[5; 16])),
        ("neither list of its regions", Box::new(|file| LISTS.iter().for_each(|at| file[at + 100] ^= 1))),
        (
            "lists of its regions differ",
            Box::new(|file| {
                file[LISTS[0] + 5000] = 1;
                seal(&mut file[LISTS[0]..LISTS[0] + LIST]);
            }),
        ),
        ("it has 2048 regions", region(8, &[0, 8])),
        ("it has no metadata", region(8, &[1])),
        ("it needs a region", region(16, &[1])),
        ("is past its end", region(16 + 16, &[0xff; 8])),
        ("bytes long", region(16 + 24, &[0; 4])),
        ("bytes long", region(16 + 16, &[1])),
        (
            "in the same place",
            Box::new(|file| {
                in_both(file, LISTS, 16 + 16, &(METADATA as u64).to_le_bytes());
            }),
        ),
        ("in the same place", Box::new(|file| in_both(file, LISTS, 16 + 16, &(LOG as u64).to_le_bytes()))),
        ("in the same place", region(16 + 16, &[0; 8])),
        ("list of its metadata", item(0, b"METADATA")),
        ("list of its metadata", item(10, &[0xff; 2])),
        ("it needs metadata", item(32, &[1])),
        ("it needs metadata", item(32 + 24, &[5])),
        ("its metadata", item(32 + 16, &[0xff; 4])),
        ("its metadata", item(32 + 16, &[0; 4])),
        ("its metadata", item(32 + 20, &[0xff; 4])),
        ("how large its blocks", item(32 + 20, &[7])),
        ("twice", Box::new(|file| file.copy_within(METADATA + 32..METADATA + 64, METADATA + 64))),
        ("its blocks have 0", value(0, 0, 4)),
        ("its blocks have 3145728", value(0, 3 * block, 4)),
        ("its blocks have 536870912", value(0, 512 * block, 4)),
        ("the properties 0x4", value(4, 4, 4)),
        ("which disk it is made on", value(4, 2, 4)),
        ("the disk has 0", value(8, 0, 8)),
        ("the disk has 513", value(8, 513, 8)),
        ("the disk has 1844674407", value(8, u64::MAX, 8)),
        ("too short for the disk", value(8, 64 << 40, 8)),
        ("its sectors have 1024", value(16, 1024, 4)),
        ("physically 0", value(20, 0, 4)),
        ("in the state 4", entry(0, 4)),
        ("in the state 5", entry(5, 5)),
        ("an entry of its table", entry(0, 1 << 19)),
        ("past its end", entry(0, u64::MAX << 20 | PRESENT)),
        ("past its end", entry(0, (14 * block) | PRESENT)),
        ("two things at", entry(0, (4 * block) | PRESENT)),
        ("two things at", entry(0, PRESENT)),
        ("two things at", entry(0, block | PRESENT)),
        ("a disk it isn't made on", entry(1, (4 * block) | PARTIAL)),
    ];
    for (reason, change) in cases {
        let (disk, file) = opened(false, |file| {
            change(file);
            if reason.starts_with("contradict") {
                file[HEADERS[0] + 16] ^= 1;
                seal(&mut file[HEADERS[0]..HEADERS[0] + 4096]);
            }
        });
        let error = disk.err().unwrap_or_else(|| panic!("accepted, not: {reason}")).to_string();
        assert!(error.contains(reason), "{reason}: {error}");
        assert_eq!(file.event_count(), 0, "{reason}");
    }

    // 4096 blocks of 1 MiB are a chunk, and the list of its sectors is behind them.
    let list = 4096;
    let child: Vec<(&str, Change)> = vec![
        ("no list of its sectors", entry(list, 0)),
        ("the list of its sectors is Zero", entry(list, (11 * block) | ZERO)),
        ("past its end", entry(list, (11 * block) | PRESENT)),
        ("two things at", entry(list, (5 * block) | PRESENT)),
        ("of the kind", value(40, 1, 1)),
        ("which disk it is made on", value(40 + 18, 9, 1)),
        ("which disk it is made on", value(40 + 18, 0, 1)),
        ("which disk it is made on", value(40 + 20, u64::MAX, 4)),
    ];
    for (reason, change) in child {
        let (disk, file) = opened(true, |file| change(file));
        let error = disk.err().unwrap_or_else(|| panic!("accepted, not: {reason}")).to_string();
        assert!(error.contains(reason), "{reason}: {error}");
        assert_eq!(file.event_count(), 0, "{reason}");
    }
}

#[test]
fn a_disk_with_other_sectors_than_the_one_below_is_refused() {
    let (maker, ..) = on_every_state(4096);
    let (_, _, below, below_file) = on_every_state(512);
    let file = Arc::new(Fake::new(Image::of(&maker.build())));
    let error = open(&file, Some(&below)).err().unwrap().to_string();
    assert!(error.contains("other sectors"), "{error}");
    assert_eq!(file.event_count() + below_file.event_count(), 0);
}

#[test]
fn what_is_there_twice_may_be_broken_once_and_what_need_not_be_known_is_left_alone() {
    let (_, wanted) = every_state(512);
    for at in [HEADERS[0], HEADERS[1], LISTS[0], LISTS[1]] {
        let disk = opened(false, |file| file[at + 50] ^= 1).0.unwrap();
        assert_same(&read(&disk, 0, wanted.len()), &wanted, "one is whole");
        write(&disk, 0, &[1; 512]).unwrap();
    }
    // A region that need not be known, right behind the last block.
    let mut end = 0;
    let (disk, file) = opened(false, |file| {
        end = file.len();
        file.extend_from_slice(&[0xab; M]);
        let mut entry = [0; 32];
        entry[0] = 9;
        put(&mut entry, 16, &(end as u64).to_le_bytes());
        put(&mut entry, 24, &(M as u32).to_le_bytes());
        in_both(file, LISTS, 16 + 64, &entry);
        in_both(file, LISTS, 8, &[3]);
        // And metadata of the user's.
        put(file, METADATA + 10, &[6]);
        put(file, METADATA + 32 + 5 * 32, &[9]);
        put(file, METADATA + 32 + 5 * 32 + 24, &[1]);
    });
    let disk = disk.unwrap();
    for block in 0..7 {
        write(&disk, block * M, &[1; M]).unwrap();
    }
    drop(disk);
    assert!(file.image().bytes()[end..end + M] == [0xab; M]);
}

/// A run that was cut short with a change in its log, and where the last entry of that is.
fn with_a_log() -> (Vec<u8>, usize) {
    let maker = Maker::dynamic(3 * M, M, 512);
    let run = run(Image::of(&maker.build()), vec![0; maker.disk], None, 21, 30);
    let entry = |event: &Event| match event {
        Event::Write(at, data) if data.starts_with(b"loge") => Some(*at as usize),
        _ => None,
    };
    let last = run.events.iter().rposition(|event| entry(event).is_some()).unwrap();
    let file = Drive::new(run.start, &run.events).cut(last + 2, |_| true).bytes();
    (file, entry(&run.events[last]).unwrap())
}

fn seal_entry(file: &mut [u8], at: usize) {
    let len = bits::le32(file, at + 8) as usize;
    if (64..=LOG + M - at).contains(&len) {
        seal(&mut file[at..at + len]);
    }
}

#[test]
fn a_log_that_would_do_harm_is_not_replayed() {
    let (whole, entry) = with_a_log();
    let descriptor = entry + 64;
    let number = |number: u64| number.to_le_bytes().to_vec();
    let kind = b"zero\0\0\0\0".to_vec();
    type Bytes = (usize, Vec<u8>);
    let cases: Vec<(&str, Vec<Bytes>)> = vec![
        ("which no log may", vec![(descriptor + 16, number(64 << 10))]),
        ("which no log may", vec![(descriptor + 16, number(LOG as u64 + 4096))]),
        ("which no log may", vec![(descriptor + 16, number(TABLE as u64 + 512))]),
        ("past its end", vec![(descriptor + 16, number(u64::MAX - 4095))]),
        ("past its end", vec![(descriptor + 16, number(1 << 40))]),
        ("past its end", vec![(descriptor, kind.clone()), (descriptor + 8, number(1 << 60))]),
        ("bytes of it were written", vec![(entry + 48, number(1 << 40))]),
        ("its log makes it", vec![(entry + 56, number(1 << 50))]),
        ("none of them is whole", vec![(LOG, vec![0; M])]),
        // The table and the metadata are checked as they are after it.
        ("the table of its blocks", vec![(descriptor + 16, number(METADATA as u64))]),
        (
            "list of its metadata",
            vec![
                (descriptor, kind),
                (descriptor + 8, number(4096)),
                (descriptor + 16, number(METADATA as u64)),
            ],
        ),
    ];
    let open_file = |file: &[u8]| {
        let file = Arc::new(Fake::new(Image::of(file)));
        (open(&file, None), file)
    };
    assert!(open_file(&whole).0.is_ok());
    for (reason, changes) in cases {
        let mut file = whole.clone();
        for (at, bytes) in &changes {
            put(&mut file, *at, bytes);
        }
        if file[entry] != 0 {
            seal_entry(&mut file, entry);
        }
        let (disk, file) = open_file(&file);
        let error = disk.err().unwrap_or_else(|| panic!("accepted, not: {reason}")).to_string();
        assert!(error.contains(reason) || error.contains("metadata"), "{reason}: {error}");
        assert_eq!(file.event_count(), 0, "{reason}");
    }
    // Without its last page the entry isn't one, and what was before it holds.
    let mut torn = whole;
    let len = bits::le32(&torn, entry + 8) as usize;
    torn[entry + len - 1] ^= 1;
    assert!(open_file(&torn).0.is_ok());
}

/// Whatever is in the file, nothing here panics, and nothing is written past the end of it.
#[test]
fn random_damage_is_survived() {
    let (log, entry) = with_a_log();
    let (child, _, below, _) = on_every_state(512);
    let files = [log, child.build(), every_state(4096).0.build()];
    let mut random = Random(77);
    let mut accepted = 0;
    let rounds = 600;
    for round in 0..rounds {
        let mut file = files[round % files.len()].clone();
        for _ in 0..random.below(3) + 1 {
            let (at, len) = match random.below(6) {
                0 => (HEADERS[random.below(2)], 80),
                1 => (LISTS[random.below(2)], 80),
                2 => (METADATA, 32 + 6 * 32),
                3 => (METADATA + VALUES, 200),
                4 => (TABLE + random.below(2) * 4096 * 8, 80),
                _ => (entry, 160),
            };
            let number =
                [0, 1, 2, 7, 4096, M as u64, 1 << 32, 1 << 43, 1 << 63, u64::MAX, 6 | (4 * M) as u64];
            let number = number[random.below(number.len())].to_le_bytes();
            let size = [1, 2, 4, 8][random.below(4)];
            put(&mut file, at + random.below(len / size) * size, &number[..size]);
        }
        HEADERS.iter().for_each(|at| seal(&mut file[*at..*at + 4096]));
        LISTS.iter().for_each(|at| seal(&mut file[*at..*at + LIST]));
        if round % files.len() == 0 {
            seal_entry(&mut file, entry);
        }
        let file = Arc::new(Fake::new(Image::of(&file)));
        let Ok(disk) = open(&file, Some(&below)) else {
            assert_eq!(file.event_count(), 0);
            continue;
        };
        accepted += 1;
        let capacity = disk.capacity_bytes() as usize;
        for at in [0, capacity / 2 / 4096 * 4096, capacity - 4096.min(capacity)] {
            let len = 4096.min(capacity - at);
            read(&disk, at, len);
            write(&disk, at, &vec![1; len]).unwrap();
            disk.write_zeroes(at as u64, len as u64, true).unwrap();
        }
        disk.flush().unwrap();
        drop(disk);
        open(&file, Some(&below)).map(drop).unwrap();
    }
    assert!((rounds / 10..rounds * 9 / 10).contains(&accepted), "{accepted} of {rounds} were accepted");
}

/// Each names the next by three paths, as the disks that Windows makes do.
#[test]
fn a_chain_that_ends_nowhere_or_in_itself_is_refused_at_once() {
    let dir = tempfile::tempdir().unwrap();
    const COUNT: usize = 14;
    let name = |number: usize| format!("{number}.vhdx");
    let guid = |number: usize| Guid::new(number as u128 + 1);
    let mut maker = Maker::dynamic(M, M, 512);
    for number in 0..COUNT {
        let next = name(number + 1);
        let paths =
            [format!(r".\{next}"), format!(r".\.\{next}"), dir.path().join(&next).display().to_string()];
        maker.data_guid = guid(number);
        let keys = ["relative_path", "volume_path", "absolute_win32_path"];
        maker.parent = Some((guid(number + 1), keys.into_iter().zip(paths).collect()));
        std::fs::write(dir.path().join(name(number)), maker.build()).unwrap();
    }
    let open = || {
        let started = std::time::Instant::now();
        let options = options(BlockFlushMode::Full, true);
        let error = VhdxBackend::open(&dir.path().join(name(0)), options).err().unwrap().to_string();
        assert!(started.elapsed().as_secs() < 20 && error.len() < 10_000, "{error}");
        error
    };
    let last = name(COUNT - 1);
    assert!(open().contains(&format!("{last} is made on can't be used")), "the one that lacks its own");
    // The last is on the first.
    maker.parent = Some((guid(0), vec![("relative_path", name(0))]));
    std::fs::write(dir.path().join(&last), maker.build()).unwrap();
    assert!(open().contains(&format!("{} is made on itself", name(0))));
    // A path that has come to lead there is passed over for one that is still right.
    let one = dir.path().join("one.vhdx");
    let right = dir.path().join("two.vhdx").display().to_string();
    maker.data_guid = guid(50);
    maker.parent =
        Some((guid(50), vec![("relative_path", "one.vhdx".into()), ("absolute_win32_path", right)]));
    std::fs::write(&one, maker.build()).unwrap();
    let mut two = Maker::fixed(&[7; M], M, 512);
    two.data_guid = guid(50);
    std::fs::write(dir.path().join("two.vhdx"), two.build()).unwrap();
    let disk = VhdxBackend::open(&one, options(BlockFlushMode::Full, false)).unwrap();
    assert_same(&read(&disk, 0, M), &[7; M], "from the right one");
    drop(disk);
    maker.data_guid = guid(COUNT - 1);
    maker.parent = None;
    std::fs::write(dir.path().join(&last), maker.build()).unwrap();
    let whole = VhdxBackend::open(&dir.path().join(name(0)), options(BlockFlushMode::Full, true));
    assert_same(&read(&whole.unwrap(), 0, M), &vec![0; M], "with its last in place");
}
