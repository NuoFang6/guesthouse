// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The disk against a plain model of it, on files made here. Next to these: power cuts, damaged files, and
//! what Windows makes of our files and we of its.

mod crash;
mod damage;
pub(super) mod fake;
mod faults;
mod maker;
mod replay;
pub(crate) mod windows;

use std::sync::Arc;

use self::fake::{Event, Fake, Image};
use self::maker::{ABSENT, Maker, PARTIAL, PRESENT, UNDEFINED, UNMAPPED, ZERO};
use super::*;

const M: usize = 1 << 20;

/// Numbers that are the same in each run.
struct Random(u64);

impl Random {
    fn below(&mut self, end: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mixed = (self.0 ^ self.0 >> 30).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        ((mixed ^ mixed >> 27).wrapping_mul(0x94d0_49bb_1331_11eb) >> 33) as usize % end
    }

    fn bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len.div_ceil(4)).flat_map(|_| (self.below(1 << 30) as u32 | 1).to_le_bytes()).take(len).collect()
    }
}

fn options(flush_mode: BlockFlushMode, read_only: bool) -> Options {
    Options { serial: "vhdx".into(), flush_mode, read_only, above: Vec::new(), memory: table::MOST_MEMORY }
}

/// Opens `fake`, on top of `below` if it is made on another.
fn open(fake: &Arc<Fake>, below: Option<&Arc<VhdxBackend>>) -> io::Result<VhdxBackend> {
    open_with(fake, below, options(BlockFlushMode::Barrier, false))
}

fn open_with(
    fake: &Arc<Fake>,
    below: Option<&Arc<VhdxBackend>>,
    options: Options,
) -> io::Result<VhdxBackend> {
    VhdxBackend::on(Medium::Fake(Arc::clone(fake)), options, |_, _| {
        below.cloned().ok_or_else(|| io::ErrorKind::NotFound.into())
    })
}

fn read(disk: &dyn BlockBackend, at: usize, len: usize) -> Vec<u8> {
    let mut data = vec![0xee; len];
    // In three spans, one of them empty.
    let (first, second) = data.split_at_mut(len / 3);
    let mut spans =
        [(first.as_mut_ptr(), first.len()), (first.as_mut_ptr(), 0), (second.as_mut_ptr(), second.len())];
    // SAFETY: the spans are writable for the whole call.
    unsafe { disk.readv(at as u64, &mut spans) }.unwrap();
    data
}

fn write(disk: &dyn BlockBackend, at: usize, data: &[u8]) -> io::Result<()> {
    let (first, second) = data.split_at(data.len() / 3);
    // SAFETY: the spans are readable for the whole call.
    unsafe { disk.writev(at as u64, &[(first.as_ptr(), first.len()), (second.as_ptr(), second.len())]) }
}

/// Not `assert_eq`, which would print both disks.
fn assert_same(found: &[u8], wanted: &[u8], what: &str) {
    assert_eq!(found.len(), wanted.len(), "{what}");
    if let Some(at) = found.iter().zip(wanted).position(|(one, other)| one != other) {
        panic!("{what}: at {at:#x} there is {:#x} and not {:#x}", found[at], wanted[at]);
    }
}

/// A disk with blocks in every state, and what a guest is to find on it.
fn every_state(sector: usize) -> (Maker, Vec<u8>) {
    let mut random = Random(sector as u64);
    let mut maker = Maker::dynamic(8 * M - 4096, M, sector);
    let mut wanted = vec![0; maker.disk];
    for number in [1, 6, 7] {
        let data = random.bytes(M.min(maker.disk - number * M));
        wanted[number * M..][..data.len()].copy_from_slice(&data);
        maker.blocks.push((number, PRESENT, Some(data)));
    }
    let old = vec![0xdd; M];
    for (number, state) in [(2, ZERO), (3, UNMAPPED), (4, UNDEFINED), (5, ABSENT)] {
        maker.blocks.push((number, state, (number != 2).then(|| old.clone())));
    }
    (maker, wanted)
}

/// A disk made on the one of [`every_state`], in part sector by sector.
fn on_every_state(sector: usize) -> (Maker, Vec<u8>, Arc<VhdxBackend>, Arc<Fake>) {
    let (below, mut wanted) = every_state(sector);
    let below_file = Arc::new(Fake::new(Image::of(&below.build())));
    let below = Arc::new(open_with(&below_file, None, options(BlockFlushMode::None, true)).unwrap());
    let mut random = Random(99);
    // Larger than the one below.
    let mut maker = Maker::dynamic(9 * M, M, sector);
    maker.parent = Some((below.data_guid(), vec![("relative_path", "below.vhdx".into())]));
    wanted.resize(maker.disk, 0);
    let mut here = Vec::new();
    for number in [0, 1, 7] {
        let data = random.bytes(M);
        for index in (0..M / sector).filter(|index| index % 7 < 3 || index / 40 == 1) {
            let at = index * sector;
            wanted[number * M + at..][..sector].copy_from_slice(&data[at..at + sector]);
            here.push(number * M / sector + index);
        }
        maker.blocks.push((number, PARTIAL, Some(data)));
    }
    maker.sectors.push(here);
    let data = random.bytes(M);
    wanted[3 * M..4 * M].copy_from_slice(&data);
    maker.blocks.push((3, PRESENT, Some(data)));
    wanted[6 * M..7 * M].fill(0);
    maker.blocks.push((6, ZERO, None));
    (maker, wanted, below, below_file)
}

#[test]
fn a_block_in_any_state_reads_as_the_specification_says() {
    for sector in [512, 4096] {
        let (maker, wanted) = every_state(sector);
        let file = Arc::new(Fake::new(Image::of(&maker.build())));
        let disk = open(&file, None).unwrap();
        assert_eq!((disk.capacity_bytes(), disk.logical_block_size()), (maker.disk as u64, sector as u32));
        assert_eq!((disk.physical_block_size(), disk.discard_granularity()), (4096, M as u32));
        assert_same(&read(&disk, 0, maker.disk), &wanted, "all of it");
        for (at, len) in [(M - 3, 7), (2 * M - 1, 2), (5, 0), (maker.disk - 1, 1), (M + 511, 2 * M)] {
            assert_same(&read(&disk, at, len), &wanted[at..at + len], "a part");
        }
        let mut byte = 0;
        // SAFETY: refused before anything is written there.
        assert!(unsafe { disk.readv(maker.disk as u64, &mut [(&raw mut byte, 1)]) }.is_err());
        disk.flush().unwrap();
        drop(disk);

        let (maker, wanted, below, below_file) = on_every_state(sector);
        let child = Arc::new(Fake::new(Image::of(&maker.build())));
        let disk = open(&child, Some(&below)).unwrap();
        assert_same(&read(&disk, 0, maker.disk), &wanted, "made on another");
        for (at, len) in [(M - 3, 7), (sector * 3 - 1, 2), (sector + 1, sector * 9), (7 * M + 5, M + 9)] {
            assert_same(&read(&disk, at, len), &wanted[at..at + len], "a part of it");
        }
        drop(disk);
        for file in [file, child, below_file] {
            assert_eq!(file.event_count(), 0, "a disk that is only read stays as it is");
        }
    }
}

/// Does `count` random things to `disk` and to `model`, and compares them.
fn play(disk: &dyn BlockBackend, model: &mut [u8], random: &mut Random, count: usize) {
    let sector = disk.logical_block_size() as usize;
    for _ in 0..count {
        let len = match random.below(4) {
            0 => random.below(8) + 1,
            1 => random.below(300) + 1,
            2 => M / sector,
            _ => random.below(2 * M / sector) + 1,
        };
        let len = len * sector;
        let at = if random.below(4) == 0 {
            random.below(model.len() / M) * M
        } else {
            random.below((model.len() - len) / sector) * sector
        };
        let len = len.min(model.len() - at);
        match random.below(9) {
            0..4 => {
                let data = random.bytes(len);
                write(disk, at, &data).unwrap();
                model[at..at + len].copy_from_slice(&data);
            }
            4 => {
                disk.write_zeroes(at as u64, len as u64, random.below(2) == 0).unwrap();
                model[at..at + len].fill(0);
            }
            5 => {
                disk.discard(at as u64, len as u64).unwrap();
                // Each sector is what it was or zeros.
                let now = read(disk, at, len);
                for (now, was) in now.chunks(sector).zip(model[at..at + len].chunks_mut(sector)) {
                    assert!(now == was || now.iter().all(|byte| *byte == 0));
                    was.copy_from_slice(now);
                }
            }
            6 => disk.flush().unwrap(),
            _ => assert_same(&read(disk, at, len), &model[at..at + len], "read back"),
        }
    }
    assert_same(&read(disk, 0, model.len()), model, "all of it");
}

#[test]
fn random_requests_do_what_they_do_to_a_plain_disk() {
    for sector in [512, 4096] {
        let (grows, contents) = every_state(sector);
        let mut fixed = Maker::fixed(&contents, 2 * M, sector);
        // One that another program has given up, on a disk that keeps its places.
        fixed.blocks[1].1 = UNMAPPED;
        let mut given_up = contents.clone();
        given_up[2 * M..4 * M].fill(0);
        let (child, on_it, below, below_file) = on_every_state(sector);
        let kinds = [(grows, contents, None), (fixed, given_up, None), (child, on_it, Some(&below))];
        for (kind, (maker, mut model, below)) in kinds.into_iter().enumerate() {
            for mode in [BlockFlushMode::Barrier, BlockFlushMode::None] {
                let file = Arc::new(Fake::new(Image::of(&maker.build())));
                let mut random = Random(kind as u64);
                let mut model = model.clone();
                for _ in 0..3 {
                    let disk = open_with(&file, below, options(mode, false)).unwrap();
                    assert_eq!(disk.writeback(), mode != BlockFlushMode::None);
                    play(&disk, &mut model, &mut random, 25);
                }
                let disk = open_with(&file, below, options(mode, true)).unwrap();
                assert_same(&read(&disk, 0, model.len()), &model, "opened again");
                assert_eq!(disk.tables.read().unwrap().headers.log_guid(), Guid::ZERO, "closed");
                if maker.fixed {
                    assert_eq!(file.len(), maker.build().len() as u64, "a fixed disk doesn't grow");
                }
            }
            model.clear();
        }
        assert_eq!(below_file.event_count(), 0, "nothing is written to the disk below");
    }
}

#[test]
fn what_a_guest_gives_up_is_used_again() {
    let file = Arc::new(Fake::new(Image::of(&Maker::dynamic(64 * M, M, 512).build())));
    let mut random = Random(3);
    let data = random.bytes(8 * M);
    for round in 0..4 {
        let disk = open(&file, None).unwrap();
        for step in 0..4 {
            let at = (round * 4 + step) * 4 * M;
            write(&disk, at, &data).unwrap_or_else(|e| panic!("{e}"));
            assert_same(&read(&disk, at, 8 * M), &data, "written");
            // The place of a block that is only partly written had other things in it before.
            disk.write_zeroes(at as u64, 8 * M as u64, true).unwrap();
            disk.flush().unwrap();
            write(&disk, at + 4096, &data[..512]).unwrap();
            let mut wanted = vec![0; 8 * M];
            wanted[4096..4608].copy_from_slice(&data[..512]);
            assert_same(&read(&disk, at, 8 * M), &wanted, "zeros around what is written");
            disk.discard(at as u64, 8 * M as u64).unwrap();
            disk.flush().unwrap();
            if round * 4 + step == 13 {
                break;
            }
        }
        if round == 3 {
            break;
        }
    }
    assert!(file.len() <= 22 * M as u64, "it has grown to {} MiB", file.len() / M as u64);
}

#[test]
fn a_flush_puts_the_data_on_the_disk_before_the_table_and_does_nothing_twice() {
    let file = Arc::new(Fake::new(Image::of(&Maker::dynamic(16 * M, M, 512).build())));
    let disk = open(&file, None).unwrap();
    write(&disk, 5 * M, &[1; 512]).unwrap();
    assert_eq!(file.events().iter().filter(|event| touches_table(event)).count(), 0);
    disk.flush().unwrap();
    let after = file.event_count();
    let table = file.events().iter().position(touches_table).unwrap();
    assert!(file.events()[..table].iter().rev().any(|event| matches!(event, Event::Sync)));
    disk.flush().unwrap();
    assert_eq!(file.event_count(), after, "nothing was written since");
    write(&disk, 5 * M + 512, &[2; 512]).unwrap();
    disk.flush().unwrap();
    let events = file.events();
    assert!(matches!(events[after..], [Event::Write(..), Event::Sync]), "in place, and nothing else");

    // With no flush asked for, the table still doesn't stay behind for good.
    for block in 0..16 {
        write(&disk, block * M, &[3; 512]).unwrap();
    }
    drop(disk);
    let large = Arc::new(Fake::new(Image::of(&Maker::dynamic(80 * M, M, 512).build())));
    let disk = open(&large, None).unwrap();
    for block in 0..80 {
        write(&disk, block * M, &[4; 512]).unwrap();
    }
    assert!(large.events().iter().any(touches_table));
}

/// Whoever knows a file by the numbers in its headers has to see that it isn't the same any more, a disk that is
/// made on this one above all. Either header may be the one that is left.
#[test]
fn a_file_gets_new_numbers_before_anything_in_it_changes() {
    let file = Arc::new(Fake::new(Image::of(&Maker::dynamic(4 * M, M, 512).build())));
    let numbers = |bytes: &[u8]| {
        [64 << 10, 128 << 10].map(|at| (bits::Guid::at(bytes, at + 16), bits::Guid::at(bytes, at + 32)))
    };
    let old = numbers(&file.image().bytes());
    let disk = open(&file, None).unwrap();
    read(&disk, 0, M);
    disk.flush().unwrap();
    assert_eq!(file.event_count(), 0, "it was only read");
    write(&disk, 0, &[1; 512]).unwrap();
    let new = numbers(&file.image().bytes());
    assert_eq!(new[0], new[1]);
    assert!(new[0].0 != old[0].0 && new[0].1 != old[0].1);
    let events = file.events();
    let headers = |event: &Event| matches!(event, Event::Write(at, _) if *at < M as u64);
    assert!(headers(&events[0]) && headers(&events[2]));
    assert!(matches!((&events[1], &events[3]), (Event::Sync, Event::Sync)));
    assert!(!events[4..].iter().any(headers));
    write(&disk, M, &[1; 512]).unwrap();
    drop(disk);
    assert_eq!(numbers(&file.image().bytes()), new, "once for each time it's open");
    write(&open(&file, None).unwrap(), 0, &[2; 512]).unwrap();
    let again = numbers(&file.image().bytes());
    assert!(again[0].0 != new[0].0 && again[0].1 != new[0].1);
}

fn touches_table(event: &Event) -> bool {
    matches!(event, Event::Write(at, _) if (maker::TABLE..maker::TABLE + M).contains(&(*at as usize)))
}

#[test]
fn many_threads_at_once_get_what_they_wrote() {
    let (maker, mut model, below, _) = on_every_state(512);
    let file = Arc::new(Fake::new(Image::of(&maker.build())));
    let disk = open(&file, Some(&below)).unwrap();
    // Each has every fourth 64 KiB, so that all of them are in each block.
    const PART: usize = 64 << 10;
    std::thread::scope(|scope| {
        for thread in 0..4 {
            let disk = &disk;
            scope.spawn(move || {
                let mut random = Random(thread as u64);
                for round in 0..3 {
                    for part in (thread..9 * 16).step_by(4) {
                        let data = vec![(part + round * 7 + 1) as u8; PART];
                        write(disk, part * PART, &data).unwrap();
                        assert_same(&read(disk, part * PART, PART), &data, "its own");
                        match random.below(12) {
                            0 => disk.flush().unwrap(),
                            1 => disk.write_zeroes((part * PART) as u64, PART as u64, true).unwrap(),
                            _ => continue,
                        }
                        write(disk, part * PART, &data).unwrap();
                    }
                }
            });
        }
    });
    model.chunks_mut(PART).enumerate().for_each(|(part, data)| data.fill((part + 15) as u8));
    assert_same(&read(&disk, 0, model.len()), &model, "at the end");
    drop(disk);
    assert_same(&read(&open(&file, Some(&below)).unwrap(), 0, model.len()), &model, "opened again");
}

#[test]
fn a_disk_that_takes_no_more_writes_leaves_a_file_that_holds_together() {
    let (maker, wanted, below, _) = on_every_state(512);
    let start = Image::of(&maker.build());
    let mut count = 0;
    loop {
        let file = Arc::new(Fake::new(start.clone()));
        let disk = open(&file, Some(&below)).unwrap();
        file.fail_after(count);
        let mut model = wanted.clone();
        let (mut said, mut tried) = (0, None);
        for (at, byte) in [(5 * M, 1), (M + 512, 2), (2 * M, 3), (M, 4), (4 * M, 5)] {
            let done = write(&disk, at, &[byte; 1024]).and_then(|()| disk.flush());
            if done.is_err() {
                tried = Some((at, byte));
                break;
            }
            model[at..at + 1024].fill(byte);
            said += 1;
        }
        // What isn't said to be saved isn't said to be saved later either.
        assert!(said == 5 || disk.flush().is_err(), "after {count}");
        read(&disk, 0, model.len());
        drop(disk);
        let file = Arc::new(Fake::new(file.image()));
        let found = read(&open(&file, Some(&below)).unwrap(), 0, model.len());
        // Of the write that failed, any sector may be there.
        for (sector, (found, model)) in found.chunks(512).zip(model.chunks(512)).enumerate() {
            let tried = tried.is_some_and(|(at, byte)| {
                (at..at + 1024).contains(&(sector * 512)) && found.iter().all(|found| *found == byte)
            });
            assert!(found == model || tried, "after {count}, at {sector}");
        }
        if said == 5 {
            return;
        }
        count += 1;
    }
}
