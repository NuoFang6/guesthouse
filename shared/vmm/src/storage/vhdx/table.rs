// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The table that says where in the file each block of the disk is.

use std::collections::BTreeSet;
use std::io;

use super::MOST_CHANGED;
use super::bits::{MIB, PAGE, Page, damaged, unknown};
use super::layout::{LARGEST_DISK, Regions, Shape};
use super::medium::View;
use super::space::Space;

const ENTRIES: usize = PAGE / 8;
/// The state is in the lowest three bits and the place, in MiB, from bit 20 on. Between them is nothing.
const STATE: u64 = 7;
const NOTHING: u64 = (MIB - 1) & !STATE;
/// How much memory the tables of a disk and of all that it is made on may take when they are read. The largest
/// that Windows makes has 512 MiB once it is full: 64 TiB in blocks of 1 MiB.
pub(super) const MOST_MEMORY: u64 = 1 << 30;
/// No disk needs a longer file, and what is free of it is kept in memory.
const LONGEST_FILE: u64 = 2 * LARGEST_DISK;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u64)]
pub(super) enum State {
    /// Never written. The disk this one is made on has it, if there is one.
    Absent = 0,
    /// Nobody may ask what is in it. Here it is zeros, as the two after it are.
    Undefined = 1,
    Zero = 2,
    /// The guest gave it up.
    Unmapped = 3,
    Present = 6,
    /// The sectors with their bit set are here, and the others in the disk this one is made on.
    Partial = 7,
}

/// Where a block is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Block {
    pub(super) state: State,
    /// Its place in the file, or 0. One that isn't present can still have one that is kept for it.
    pub(super) at: u64,
}

impl Block {
    fn parse(entry: u64) -> io::Result<Self> {
        let state = match entry & STATE {
            0 => State::Absent,
            1 => State::Undefined,
            2 => State::Zero,
            3 => State::Unmapped,
            6 => State::Present,
            7 => State::Partial,
            other => return Err(unknown(format!("a block of it is in the state {other}"))),
        };
        if entry & NOTHING != 0 {
            return Err(unknown(format!("an entry of its table is {entry:#x}")));
        }
        Ok(Self { state, at: entry & !(MIB - 1) })
    }

    pub(super) fn here(self) -> bool {
        matches!(self.state, State::Present | State::Partial)
    }
}

pub(super) struct Table {
    /// Its pages, as in the file. There is none in memory for one that is all zeros, as most are on a disk that is
    /// large and nearly empty.
    pages: Vec<Option<Box<[u64; ENTRIES]>>>,
    /// How many entries are the disk's.
    count: u64,
    place: u64,
    chunk: u64,
    /// The pages that aren't in the file as they are here.
    changed: BTreeSet<usize>,
}

/// What the file has room for, and what of it is taken so far.
struct Room {
    space: Space,
    /// How long the file is with its log replayed.
    len: u64,
    /// How far its blocks may reach.
    most: u64,
    /// How long it must be for all that is in it.
    needed: u64,
}

impl Room {
    /// Puts `what` of `size` bytes at `at`. The file may lack all but the first `used` of them.
    fn put(&mut self, what: impl FnOnce() -> String, at: u64, size: u64, used: u64) -> io::Result<()> {
        let Some(end) = at.checked_add(size).filter(|_| at + used <= self.len) else {
            return Err(damaged(format!("{} at {at} is past its end", what())));
        };
        if at + used > self.most {
            return Err(damaged(format!("its log makes it {end} bytes long")));
        }
        if !self.space.is_free(&(at..end)) {
            return Err(damaged(format!("it has two things at {at}")));
        }
        self.space.fill(&(at..end));
        self.needed = self.needed.max(end.min(self.len));
        Ok(())
    }
}

impl Table {
    /// Reads it, and checks that everything it names is in the file and nothing is there twice. It may take
    /// `memory` bytes. Says how long the file must be, too: its log can name a length that nothing in it needs.
    pub(super) fn read(
        view: &View,
        regions: &Regions,
        shape: &Shape,
        memory: u64,
    ) -> io::Result<(Self, Space, u64)> {
        let (blocks, chunk) = (shape.blocks(), shape.chunk());
        let count = match shape.child {
            true => blocks.div_ceil(chunk) * (chunk + 1),
            false => blocks + (blocks - 1) / chunk,
        };
        let bytes = (count * 8).next_multiple_of(PAGE as u64);
        if bytes > regions.table.end - regions.table.start {
            return Err(damaged("the table of its blocks is too short for the disk"));
        }
        let mut pages = Vec::with_capacity(bytes as usize / PAGE);
        let mut left = memory / PAGE as u64;
        let mut buf = vec![0; bytes.min(MIB) as usize];
        for done in (0..bytes).step_by(buf.len()) {
            let part = &mut buf[..(bytes - done).min(MIB) as usize];
            view.read(regions.table.start + done, part)?;
            for page in part.as_chunks::<PAGE>().0 {
                if *page == [0; PAGE] {
                    pages.push(None);
                    continue;
                }
                left = left.checked_sub(1).ok_or_else(|| {
                    unknown(
                        "its table, with those of the disks it is made on, is more than is held in memory",
                    )
                })?;
                let entries = page.as_chunks::<8>().0;
                pages.push(Some(Box::new(std::array::from_fn(|index| u64::from_le_bytes(entries[index])))));
            }
        }
        let mut table = Self { pages, count, place: regions.table.start, chunk, changed: BTreeSet::new() };
        let room = table.check(view, regions, shape)?;
        Ok((table, room.space.of_a_file(room.needed), room.needed))
    }

    /// How much memory it takes.
    pub(super) fn memory(&self) -> u64 {
        (self.pages.iter().flatten().count() * PAGE) as u64
    }

    fn check(&mut self, view: &View, regions: &Regions, shape: &Shape) -> io::Result<Room> {
        let real = view.real_len();
        if real > LONGEST_FILE {
            return Err(unknown(format!("it is {real} bytes long, more than any disk needs")));
        }
        let whole = regions.taken.iter().map(|range| range.end - range.start).sum::<u64>()
            + shape.blocks() * shape.block
            + shape.blocks().div_ceil(self.chunk) * MIB;
        // A block that was given up keeps its place until the next entry of the log, so there can be more of them
        // in the file than on the disk.
        let most = real.max(whole) + MOST_CHANGED as u64 * shape.block;
        let mut room = Room { space: Space::default(), len: view.len(), most, needed: real };
        for region in &regions.taken {
            let size = region.end - region.start;
            room.put(|| "a region".into(), region.start, size, size)?;
        }
        let mut kept = false;
        for slot in self.slots() {
            let entry = self.entry(slot);
            if entry == 0 {
                continue;
            }
            let Some(number) = self.block_at(slot) else {
                // A disk that isn't made on another has no entry behind its last blocks.
                if let Some(at) = self.bitmap(slot / (self.chunk + 1) * self.chunk)? {
                    room.put(|| "the list of its sectors".into(), at, MIB, MIB)?;
                }
                continue;
            };
            // The table goes on up to the end of the last chunk.
            if number >= shape.blocks() {
                continue;
            }
            let block = Block::parse(entry)?;
            if !block.here() {
                kept |= block.at != 0;
                continue;
            }
            // Of the last block, the file may lack what the disk doesn't have.
            room.put(|| format!("its block {number}"), block.at, shape.block, shape.used(number))?;
            if block.state == State::Partial && !shape.child {
                return Err(damaged(format!("its block {number} is half in a disk it isn't made on")));
            }
            if block.state == State::Partial && self.bitmap(number)?.is_none() {
                return Err(damaged(format!("its block {number} has no list of its sectors")));
            }
        }
        if kept {
            self.check_kept(&mut room, shape);
        }
        Ok(room)
    }

    /// A place that is kept for a block is worth something only if nothing else is there. It isn't free either, as
    /// Windows would write the block to it. One that is worth nothing is taken out of the table, and out of the
    /// file's with the first change of it: it could become another block's place, and the file would name both.
    fn check_kept(&mut self, room: &mut Room, shape: &Shape) {
        for slot in self.slots() {
            let entry = self.entry(slot);
            let Some(number) = self.block_at(slot).filter(|number| *number < shape.blocks()) else {
                continue;
            };
            let at = entry & !(MIB - 1);
            if at == 0 || Block::parse(entry).is_ok_and(Block::here) {
                continue;
            }
            let fits = at.checked_add(shape.used(number)).is_some_and(|end| end <= room.needed);
            if fits && room.space.is_free(&(at..at + shape.block)) {
                room.space.fill(&(at..at + shape.block));
            } else {
                self.set_entry(slot, entry & STATE);
            }
        }
    }

    /// The entries that are the disk's, but for those of pages that are all zeros.
    fn slots(&self) -> impl Iterator<Item = u64> + use<> {
        let pages: Vec<usize> = (0..self.pages.len()).filter(|page| self.pages[*page].is_some()).collect();
        let count = self.count;
        let slots = pages.into_iter().flat_map(|page| page * ENTRIES..(page + 1) * ENTRIES);
        slots.map(|slot| slot as u64).filter(move |slot| *slot < count)
    }

    /// Which block the entry at `slot` is of. Behind those of a chunk is one for the list of their sectors.
    fn block_at(&self, slot: u64) -> Option<u64> {
        let (chunk, within) = (slot / (self.chunk + 1), slot % (self.chunk + 1));
        (within != self.chunk).then_some(chunk * self.chunk + within)
    }

    fn slot(&self, block: u64) -> u64 {
        block + block / self.chunk
    }

    fn entry(&self, slot: u64) -> u64 {
        self.pages[slot as usize / ENTRIES].as_ref().map_or(0, |page| page[slot as usize % ENTRIES])
    }

    fn set_entry(&mut self, slot: u64, entry: u64) {
        let (page, within) = (slot as usize / ENTRIES, slot as usize % ENTRIES);
        self.pages[page].get_or_insert_with(|| Box::new([0; ENTRIES]))[within] = entry;
        self.changed.insert(page);
    }

    /// Where the list is that says which sectors of `block`, and of the others of its chunk, are here.
    pub(super) fn bitmap(&self, block: u64) -> io::Result<Option<u64>> {
        let slot = block / self.chunk * (self.chunk + 1) + self.chunk;
        let entry = Block::parse(self.entry(slot))?;
        match entry.state {
            State::Present => Ok(Some(entry.at)),
            State::Absent => Ok(None),
            state => Err(damaged(format!("the list of its sectors is {state:?}"))),
        }
    }

    pub(super) fn block(&self, number: u64) -> Block {
        Block::parse(self.entry(self.slot(number))).expect("checked when it was read")
    }

    pub(super) fn set(&mut self, number: u64, block: Block) {
        self.set_entry(self.slot(number), block.at | block.state as u64);
    }

    pub(super) fn is_changed(&self) -> bool {
        !self.changed.is_empty()
    }

    /// Takes up to `most` pages that have changed, with where each goes in the file.
    pub(super) fn take_changed(&mut self, most: usize) -> Vec<(u64, Page)> {
        let page = |number: usize| {
            let mut page = [0; PAGE];
            let entries = self.pages[number].as_ref().expect("a page that has changed is in memory");
            for (to, entry) in page.as_chunks_mut::<8>().0.iter_mut().zip(entries.iter()) {
                *to = entry.to_le_bytes();
            }
            (self.place + (number * PAGE) as u64, page)
        };
        let pages = self.changed.iter().take(most).map(|number| page(*number)).collect();
        self.changed = self.changed.iter().skip(most).copied().collect();
        pages
    }
}
