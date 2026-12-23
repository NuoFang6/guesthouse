// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The log, a ring of entries with whole pages for elsewhere in the file. A change of the tables is written
//! here first. After a crash it is done again from here, so the tables are never left half changed.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::io;
use std::ops::Range;

use super::bits::{Guid, PAGE, Page, checksum, damaged, le32, le64};
use super::header::HEADERS_END;

const PAGE_U64: u64 = PAGE as u64;
/// An entry's own fields, and each description of a page behind them.
const HEAD: usize = 64;
const DESCRIPTOR: usize = 32;
/// Of a page the first 8 and the last 4 bytes are kept in its description. A number that must be right stands
/// in their place, so that a page that wasn't written whole shows.
const LEADING: usize = 8;
const TRAILING: usize = PAGE - 4;

/// The most pages in one entry of ours. Three of that size fit into the smallest log, so that the entry before
/// is never written over.
pub(super) const MOST_PAGES: usize = 64;
/// The longest log that is replayed. Windows makes them 1 MiB long.
pub(super) const LONGEST: u64 = 64 << 20;

/// What the file is changed by when its log is replayed.
#[derive(Debug, Default)]
pub(super) struct Replay {
    /// First these become zeros. In order, and apart from each other.
    pub(super) zeros: Vec<Range<u64>>,
    /// Then these are written.
    pub(super) pages: BTreeMap<u64, Box<Page>>,
    /// How long the file is after it.
    pub(super) len: u64,
}

struct Entry<'a> {
    at: usize,
    tail: usize,
    sequence: u64,
    bytes: Cow<'a, [u8]>,
}

impl Entry<'_> {
    fn descriptors(&self) -> impl Iterator<Item = &[u8; DESCRIPTOR]> {
        self.bytes[HEAD..].as_chunks::<DESCRIPTOR>().0.iter().take(le32(&self.bytes, 24) as usize)
    }

    /// Where the pages begin.
    fn described(count: u32) -> usize {
        (HEAD + count as usize * DESCRIPTOR).next_multiple_of(PAGE)
    }
}

struct Ring<'a> {
    log: &'a [u8],
    guid: Guid,
    /// How much may still be added up. A log that was made up could have us go over the same bytes for hours.
    budget: usize,
}

impl<'a> Ring<'a> {
    /// The entry at `at`, if there is a whole one of this log.
    fn entry(&mut self, at: usize) -> io::Result<Option<Entry<'a>>> {
        let head = &self.log[at..at + PAGE];
        let (len, tail, count) = (le32(head, 8) as usize, le32(head, 12) as usize, le32(head, 24));
        let sequence = le64(head, 16);
        if &head[..4] != b"loge"
            || Guid::at(head, 32) != self.guid
            || sequence == 0
            || !(PAGE..=self.log.len()).contains(&len)
            || !(len | tail).is_multiple_of(PAGE)
            || tail >= self.log.len()
            || Entry::described(count) > len
        {
            return Ok(None);
        }
        let bytes = match self.log.get(at..at + len) {
            Some(whole) => Cow::Borrowed(whole),
            // It goes on at the start of the ring.
            None => Cow::Owned([&self.log[at..], &self.log[..at + len - self.log.len()]].concat()),
        };
        self.budget =
            self.budget.checked_sub(len).ok_or_else(|| damaged("its log is not to be made sense of"))?;
        if checksum(&bytes, 4) != le32(&bytes, 4) {
            return Ok(None);
        }
        let entry = Entry { at, tail, sequence, bytes };
        let mut pages = entry.bytes[Entry::described(count)..].as_chunks::<PAGE>().0.iter();
        let whole = entry.descriptors().all(|descriptor| {
            let kind = &descriptor[..4];
            le64(descriptor, 24) == sequence
                && (kind == b"zero"
                    || kind == b"desc"
                        && pages.next().is_some_and(|page| {
                            &page[..4] == b"data"
                                && le32(page, 4) == (sequence >> 32) as u32
                                && le32(page, TRAILING) == sequence as u32
                        }))
        });
        Ok(whole.then_some(entry))
    }

    /// The entries to replay, in their order: those that follow each other up to the newest one, from the one
    /// it names on.
    fn active(&mut self) -> io::Result<Vec<Entry<'a>>> {
        let mut best: Vec<Entry<'a>> = Vec::new();
        let mut start = 0;
        loop {
            let mut run: Vec<Entry<'a>> = Vec::new();
            let (mut at, mut gone) = (start, 0);
            while gone < self.log.len()
                && let Some(entry) = self.entry(at)?
                && run.last().is_none_or(|last| last.sequence.checked_add(1) == Some(entry.sequence))
                && gone + entry.bytes.len() <= self.log.len()
            {
                gone += entry.bytes.len();
                at = (at + entry.bytes.len()) % self.log.len();
                run.push(entry);
            }
            if let Some(head) = run.last()
                && best.last().is_none_or(|best| best.sequence < head.sequence)
                && let Some(first) = run.iter().position(|entry| entry.at == head.tail)
            {
                best = run.split_off(first);
            }
            start += gone.max(PAGE);
            if start >= self.log.len() {
                return Ok(best);
            }
        }
    }
}

/// What replaying `log` does to a file of `file_len` bytes, in which the log is at `place`.
pub(super) fn read(log: &[u8], guid: Guid, file_len: u64, place: &Range<u64>) -> io::Result<Replay> {
    let entries = Ring { log, guid, budget: log.len().saturating_mul(8) }.active()?;
    let newest =
        entries.last().ok_or_else(|| damaged("it has changes in its log, and none of them is whole"))?;
    let (flushed, last) = (le64(&newest.bytes, 48), le64(&newest.bytes, 56));
    if flushed > file_len {
        return Err(damaged(format!("{flushed} bytes of it were written, and {file_len} are left")));
    }
    let mut replay = Replay { len: file_len.max(last), ..Replay::default() };
    let mut zeros = Vec::new();
    for entry in &entries {
        let mut pages = entry.bytes[Entry::described(le32(&entry.bytes, 24))..].as_chunks::<PAGE>().0.iter();
        for descriptor in entry.descriptors() {
            let at = le64(descriptor, 16);
            let data = &descriptor[..4] == b"desc";
            let len = if data { PAGE_U64 } else { le64(descriptor, 8) };
            let end = at.checked_add(len).filter(|end| *end <= replay.len);
            let end = end.ok_or_else(|| damaged("its log changes what is past its end"))?;
            let ours = at < HEADERS_END || at < place.end && end > place.start;
            if ours || !(at | len).is_multiple_of(PAGE_U64) {
                return Err(damaged(format!("its log changes {len} bytes at {at}, which no log may")));
            }
            if data {
                let page = pages.next().expect("counted when the entry was read");
                let mut whole: Box<Page> = Box::new(*page);
                whole[..LEADING].copy_from_slice(&descriptor[8..16]);
                whole[TRAILING..].copy_from_slice(&descriptor[4..8]);
                replay.pages.insert(at, whole);
            } else if len != 0 {
                let gone: Vec<u64> = replay.pages.range(at..end).map(|(at, _)| *at).collect();
                gone.iter().for_each(|at| drop(replay.pages.remove(at)));
                zeros.push(at..end);
            }
        }
    }
    zeros.sort_unstable_by_key(|range: &Range<u64>| range.start);
    for next in zeros {
        match replay.zeros.last_mut() {
            Some(last) if next.start <= last.end => last.end = last.end.max(next.end),
            _ => replay.zeros.push(next),
        }
    }
    Ok(replay)
}

/// Adds to a log that was empty.
///
/// Each entry says that nothing before it is to be replayed. So whatever the entry before it changed must be on
/// the disk by then.
pub(super) struct Writer {
    pub(super) guid: Guid,
    place: Range<u64>,
    /// Where the next entry goes, from the log's start.
    next: u64,
    sequence: u64,
    /// Whether the headers name this log yet.
    pub(super) named: bool,
}

impl Writer {
    pub(super) fn new(place: Range<u64>) -> io::Result<Self> {
        Ok(Self { guid: Guid::random()?, place, next: 0, sequence: 1, named: false })
    }

    /// The next entry, and where in the file it goes. All of the file's `file_len` bytes are on the disk.
    pub(super) fn entry(&mut self, pages: &[(u64, Page)], file_len: u64) -> (u64, Vec<u8>) {
        assert!(pages.len() <= MOST_PAGES);
        let described = Entry::described(pages.len() as u32);
        let mut entry = vec![0; described + pages.len() * PAGE];
        let room = self.place.end - self.place.start;
        if self.next + entry.len() as u64 > room {
            self.next = 0;
        }
        let (at, sequence) = (self.next, self.sequence);
        entry[..4].copy_from_slice(b"loge");
        let numbers = [entry.len() as u32, at as u32];
        entry[8..16].copy_from_slice(&numbers.map(u32::to_le_bytes).concat());
        entry[16..24].copy_from_slice(&sequence.to_le_bytes());
        entry[24..28].copy_from_slice(&(pages.len() as u32).to_le_bytes());
        entry[32..48].copy_from_slice(&self.guid.0);
        entry[48..64].copy_from_slice(&[file_len; 2].map(u64::to_le_bytes).concat());
        let (head, data) = entry.split_at_mut(described);
        let descriptors = head[HEAD..].as_chunks_mut::<DESCRIPTOR>().0;
        let places = descriptors.iter_mut().zip(data.as_chunks_mut::<PAGE>().0);
        for ((to, page), (descriptor, data)) in pages.iter().zip(places) {
            descriptor[..4].copy_from_slice(b"desc");
            descriptor[4..8].copy_from_slice(&page[TRAILING..]);
            descriptor[8..16].copy_from_slice(&page[..LEADING]);
            descriptor[16..24].copy_from_slice(&to.to_le_bytes());
            descriptor[24..].copy_from_slice(&sequence.to_le_bytes());
            data.copy_from_slice(page);
            data[..4].copy_from_slice(b"data");
            data[4..8].copy_from_slice(&((sequence >> 32) as u32).to_le_bytes());
            data[TRAILING..].copy_from_slice(&(sequence as u32).to_le_bytes());
        }
        let sum = checksum(&entry, 4);
        entry[4..8].copy_from_slice(&sum.to_le_bytes());
        self.next += entry.len() as u64;
        self.sequence += 1;
        (self.place.start + at, entry)
    }
}
