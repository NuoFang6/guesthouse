// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The table that says where in the file each block of the disk is, and what of the file is free.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::ops::Range;

use super::bits::{MIB, PAGE, Page, damaged, unknown};
use super::layout::{Regions, Shape};
use super::medium::View;

const ENTRIES_PER_PAGE: usize = PAGE / 8;
/// The state is in the lowest three bits and the place, in MiB, from bit 20 on. Between them is nothing.
const STATE: u64 = 7;
const NOTHING: u64 = (MIB - 1) & !STATE;
/// The longest table there is memory for: a disk of 16 TiB in blocks of 2 MiB.
const LONGEST_TABLE: u64 = 64 * MIB;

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
    /// As in the file, up to the end of the last page that is used.
    entries: Vec<u64>,
    /// How many of them are the disk's.
    count: u64,
    place: u64,
    chunk: u64,
    /// The pages that aren't in the file as they are here.
    changed: BTreeSet<usize>,
}

impl Table {
    /// Reads it, and checks that everything it names is in the file and nothing is there twice.
    pub(super) fn read(view: &View, regions: &Regions, shape: &Shape) -> io::Result<(Self, Space)> {
        let (blocks, chunk) = (shape.blocks(), shape.chunk());
        let count = match shape.child {
            true => blocks.div_ceil(chunk) * (chunk + 1),
            false => blocks + (blocks - 1) / chunk,
        };
        let bytes = (count * 8).next_multiple_of(PAGE as u64);
        if bytes > regions.table.end - regions.table.start {
            return Err(damaged("the table of its blocks is too short for the disk"));
        }
        if bytes > LONGEST_TABLE {
            return Err(unknown(format!(
                "the table of its blocks has {bytes} bytes, more than is held in memory"
            )));
        }
        let mut raw = vec![0; bytes as usize];
        view.read(regions.table.start, &mut raw)?;
        let entries = raw.as_chunks::<8>().0.iter().map(|entry| u64::from_le_bytes(*entry)).collect();
        let mut table = Self { entries, count, place: regions.table.start, chunk, changed: BTreeSet::new() };
        let space = table.check(view.len(), regions, shape)?;
        Ok((table, space))
    }

    fn check(&mut self, len: u64, regions: &Regions, shape: &Shape) -> io::Result<Space> {
        let mut taken = regions.taken.clone();
        let mut kept = Vec::new();
        for number in 0..shape.blocks() {
            let block = Block::parse(self.entries[self.slot(number)])?;
            if !block.here() {
                if block.at != 0 {
                    kept.push((block.at, number));
                }
                continue;
            }
            // Of the last block, the file may lack what the disk doesn't have.
            if block.at.checked_add(shape.used(number)).is_none_or(|end| end > len) {
                return Err(damaged(format!("its block {number} is at {}, past its end", block.at)));
            }
            if block.state == State::Partial && !shape.child {
                return Err(damaged(format!("its block {number} is half in a disk it isn't made on")));
            }
            if block.state == State::Partial && self.bitmap(number)?.is_none() {
                return Err(damaged(format!("its block {number} has no list of its sectors")));
            }
            taken.push(block.at..block.at + shape.block);
        }
        for first in (0..shape.blocks()).step_by(self.chunk as usize) {
            // A disk that isn't made on another has no entry behind its last blocks.
            if self.bitmap_slot(first) < self.count
                && let Some(at) = self.bitmap(first)?
            {
                if at.checked_add(MIB).is_none_or(|end| end > len) {
                    return Err(damaged(format!("the list of its sectors at {at} is past its end")));
                }
                taken.push(at..at + MIB);
            }
        }
        taken.sort_unstable_by_key(|range| range.start);
        if let Some(pair) = taken.windows(2).find(|pair| pair[0].end > pair[1].start) {
            return Err(damaged(format!("it has two things at {}", pair[1].start)));
        }
        // A place that is kept for a block is worth something only if nothing else is there. It isn't free
        // either, as Windows would write the block to it.
        kept.sort_unstable();
        let mut end = 0;
        let mut ours = Vec::new();
        for (at, number) in kept {
            let place = at..at.saturating_add(shape.block);
            let next = taken.partition_point(|range| range.end <= place.start);
            if place.start < end
                || place.end > len
                || taken.get(next).is_some_and(|next| next.start < place.end)
            {
                let slot = self.slot(number);
                self.entries[slot] &= STATE;
                continue;
            }
            end = place.end;
            ours.push(place);
        }
        taken.extend(ours);
        taken.sort_unstable_by_key(|range| range.start);
        Ok(Space::between(&taken, len))
    }

    fn slot(&self, block: u64) -> usize {
        (block + block / self.chunk) as usize
    }

    fn bitmap_slot(&self, block: u64) -> u64 {
        block / self.chunk * (self.chunk + 1) + self.chunk
    }

    /// Where the list is that says which sectors of `block`, and of the others of its chunk, are here.
    pub(super) fn bitmap(&self, block: u64) -> io::Result<Option<u64>> {
        let entry = Block::parse(self.entries[self.bitmap_slot(block) as usize])?;
        match entry.state {
            State::Present => Ok(Some(entry.at)),
            State::Absent => Ok(None),
            state => Err(damaged(format!("the list of its sectors is {state:?}"))),
        }
    }

    pub(super) fn block(&self, number: u64) -> Block {
        Block::parse(self.entries[self.slot(number)]).expect("checked when it was read")
    }

    pub(super) fn set(&mut self, number: u64, block: Block) {
        let slot = self.slot(number);
        self.entries[slot] = block.at | block.state as u64;
        self.changed.insert(slot / ENTRIES_PER_PAGE);
    }

    pub(super) fn is_changed(&self) -> bool {
        !self.changed.is_empty()
    }

    /// Takes up to `most` pages that have changed, with where each goes in the file.
    pub(super) fn take_changed(&mut self, most: usize) -> Vec<(u64, Page)> {
        let page = |number: usize| {
            let mut page = [0; PAGE];
            let entries = &self.entries[number * ENTRIES_PER_PAGE..][..ENTRIES_PER_PAGE];
            for (to, entry) in page.as_chunks_mut::<8>().0.iter_mut().zip(entries) {
                *to = entry.to_le_bytes();
            }
            (self.place + (number * PAGE) as u64, page)
        };
        let pages = self.changed.iter().take(most).map(|number| page(*number)).collect();
        self.changed = self.changed.iter().skip(most).copied().collect();
        pages
    }
}

/// What of the file nothing is in.
#[derive(Debug)]
pub(super) struct Space {
    /// How long each free piece is, by where it starts. All of it can hold what was there before.
    free: BTreeMap<u64, u64>,
    /// Behind this nothing is.
    end: u64,
    /// Behind this nothing ever was, so it reads as zeros.
    new: u64,
}

impl Space {
    /// Between what is `taken`, in order, of a file of `len` bytes.
    fn between(taken: &[Range<u64>], len: u64) -> Self {
        let mut space = Self { free: BTreeMap::new(), end: 0, new: len };
        for range in taken {
            if range.start > space.end {
                space.free.insert(space.end, range.start - space.end);
            }
            space.end = space.end.max(range.end);
        }
        let end = len.next_multiple_of(MIB);
        if end > space.end {
            space.free.insert(space.end, end - space.end);
            space.end = end;
        }
        space
    }

    /// A place for `len` bytes, and how many of them, from its start, may not be zeros.
    pub(super) fn take(&mut self, len: u64) -> (u64, u64) {
        let fits = self.free.iter().find(|(_, free)| **free >= len).map(|(at, free)| (*at, *free));
        // The piece at the end needs no fitting, as the file can grow.
        let last = self
            .free
            .last_key_value()
            .map(|(at, free)| (*at, *free))
            .filter(|(at, free)| at + free == self.end);
        let at = match fits.or(last) {
            Some((at, free)) => {
                self.free.remove(&at);
                if free > len {
                    self.free.insert(at + len, free - len);
                }
                at
            }
            None => self.end,
        };
        let end = at + len;
        self.end = self.end.max(end);
        let old = self.new.clamp(at, end) - at;
        self.new = self.new.max(end);
        (at, old)
    }

    pub(super) fn give_back(&mut self, at: u64, mut len: u64) {
        if let Some(next) = self.free.remove(&(at + len)) {
            len += next;
        }
        match self.free.range_mut(..at).next_back() {
            Some((before, free)) if before + *free == at => *free += len,
            _ => drop(self.free.insert(at, len)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_space_is_used_before_the_file_grows_and_only_what_is_new_is_known_to_be_zeros() {
        const M: u64 = MIB;
        // A hole of two, one of one, and half a MiB at the end that nothing is in.
        let mut space = Space::between(&[0..4 * M, 6 * M..8 * M, 9 * M..10 * M], 10 * M + M / 2);
        assert_eq!(space.take(2 * M), (4 * M, 2 * M));
        assert_eq!(space.take(2 * M), (10 * M, M / 2), "from the end on, where only the first half is old");
        assert_eq!(space.take(M), (8 * M, M));
        assert_eq!(space.take(2 * M), (12 * M, 0));
        space.give_back(4 * M, 2 * M);
        space.give_back(12 * M, 2 * M);
        space.give_back(10 * M, 2 * M);
        assert_eq!(space.take(4 * M), (10 * M, 4 * M), "joined, and no longer new");
        assert_eq!(space.take(M), (4 * M, M));
        assert_eq!(space.take(3 * M), (14 * M, 0));
        assert_eq!(space.take(M), (5 * M, M));
        assert!(space.free.is_empty(), "{space:?}");
    }
}
