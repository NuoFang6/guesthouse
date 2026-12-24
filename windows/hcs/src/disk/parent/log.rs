//! The log of a VHDX: what was still to be changed in the file when the power went or the program that had it
//! open was killed. Windows writes each change of a disk's tables and metadata there first, and does it again from
//! there as it next opens the disk.
//!
//! A merge has the new words about the parent in the child's log from its start to its end, and a disk that grew has
//! its new size there. So such a log is no sign of anything bad, and refusing it would lose the machine. Where
//! it changes what the disk says of itself, it's done here, as the VMM does for its own disks in
//! `shared/vmm/src/storage/vhdx/log.rs`. After that the disk names no log.

use super::{HEADERS, MIB, PAGE, checksum, damaged, le16, le32, le64, read};
use std::fs::File;
use std::io;
use std::ops::Range;
use std::os::windows::fs::FileExt;

/// Windows makes logs of 1 MiB.
const LONGEST: u64 = 64 * MIB;
/// The most that is made zeros. The table of the largest disk there can be is a quarter of that.
const MOST_ZEROS: u64 = 1 << 30;
/// How far past the file's end a log may reach. Windows makes the file longer before the log says so, and a power
/// cut takes only what wasn't flushed, of which there were never more than 256 MiB in merges of up to 4 GiB.
const MOST_LOST: u64 = 1 << 30;
/// An entry's own fields, and each description of a change behind them.
const HEAD: usize = 64;
const DESCRIPTION: usize = 32;
/// The end of the headers, which aren't changed through the log.
const HEADERS_END: u64 = 192 << 10;

/// The log that the newer of a disk's two headers names.
pub(super) struct Log {
    /// Which of the two that is, and what is in it.
    newest: usize,
    header: Vec<u8>,
    place: Range<u64>,
    ring: Vec<u8>,
}

/// What a log still does to its file, in this order.
pub(super) struct Left {
    /// With None, all of it becomes zeros.
    changes: Vec<(Range<u64>, Option<Vec<u8>>)>,
    /// How long the file is then.
    pub(super) len: u64,
}

struct Entry {
    at: usize,
    tail: usize,
    number: u64,
    bytes: Vec<u8>,
}

impl Entry {
    fn descriptions(&self) -> impl Iterator<Item = &[u8; DESCRIPTION]> {
        self.bytes[HEAD..].as_chunks::<DESCRIPTION>().0.iter().take(le32(&self.bytes, 24) as usize)
    }

    fn pages(&self) -> impl Iterator<Item = &[u8; PAGE]> {
        self.bytes[described(le32(&self.bytes, 24))..].as_chunks::<PAGE>().0.iter()
    }
}

/// Where the pages of an entry with so many descriptions begin.
fn described(count: u32) -> usize {
    (HEAD + count as usize * DESCRIPTION).next_multiple_of(PAGE)
}

/// The header that holds, and which of the two it is.
pub(super) fn newest_header(file: &File) -> io::Result<(usize, Vec<u8>)> {
    let mut headers = Vec::new();
    for (which, at) in HEADERS.into_iter().enumerate() {
        let header = read(file, at, PAGE)?;
        if &header[..4] == b"head" && le32(&header, 4) == checksum(&header) {
            headers.push((which, header));
        }
    }
    if headers.iter().any(|(_, header)| (le16(header, 66), le16(header, 64)) != (1, 0)) {
        return Err(damaged("it is of a version that isn't known here"));
    }
    if let [(_, one), (_, other)] = &headers[..]
        && le64(one, 8) == le64(other, 8)
        && one != other
    {
        return Err(damaged("its two headers contradict each other"));
    }
    let newest = headers.into_iter().max_by_key(|(_, header)| le64(header, 8));
    newest.ok_or_else(|| damaged("neither of its two headers is whole"))
}

impl Log {
    /// None if there is nothing left to do.
    pub(super) fn of(file: &File, len: u64) -> io::Result<Option<Self>> {
        let (newest, header) = newest_header(file)?;
        if header[48..64] == [0; 16] {
            return Ok(None);
        }
        let (start, length) = (le64(&header, 72), u64::from(le32(&header, 68)));
        let whole = (PAGE as u64..=LONGEST).contains(&length) && length.is_multiple_of(PAGE as u64);
        let end = start.checked_add(length).filter(|end| whole && *end <= len);
        let end = end.ok_or_else(|| damaged("its log can't be where it says"))?;
        let ring = read(file, start, length as usize)?;
        Ok(Some(Self { newest, header, place: start..end, ring }))
    }

    fn guid(&self) -> &[u8] {
        &self.header[48..64]
    }

    /// All that Windows could change in the file from this log. It is more than what it would, as each entry
    /// counts, whether or not it is whole and among the newest.
    ///
    /// The file is `len` bytes long. A log that reaches far past that is neither Windows' nor our VMM's.
    pub(super) fn may_change(&self, len: u64) -> io::Result<Vec<Range<u64>>> {
        let mut changes = Vec::new();
        let mut longest = 0;
        // No log needs the same bytes gone over again and again.
        let mut budget = self.ring.len();
        for (index, head) in self.ring.as_chunks::<PAGE>().0.iter().enumerate() {
            if &head[..4] != b"loge" || head[32..48] != *self.guid() {
                continue;
            }
            longest = longest.max(le64(head, 56));
            let count = le32(head, 24) as usize;
            budget = budget.checked_sub(count).ok_or_else(senseless)?;
            for number in 0..count.min(self.ring.len() / DESCRIPTION) {
                // It goes on at the start of the log.
                let at = (index * PAGE + HEAD + DESCRIPTION * number) % self.ring.len();
                let change = &self.ring[at..at + DESCRIPTION];
                let length = match &change[..4] {
                    b"desc" => PAGE as u64,
                    b"zero" => le64(change, 8),
                    _ => continue,
                };
                // Windows refuses a disk with one of another number.
                if change[24..32] == head[16..24] {
                    let start = le64(change, 16);
                    let end = start.saturating_add(length);
                    longest = longest.max(end);
                    changes.push(start..end);
                }
            }
        }
        if longest > len.saturating_add(MOST_LOST) {
            return Err(damaged("its log wants it far longer than it is"));
        }
        Ok(changes)
    }

    /// The entry at `at`, if there is a whole one.
    fn entry(&self, at: usize, budget: &mut usize) -> io::Result<Option<Entry>> {
        let head = &self.ring[at..at + PAGE];
        let (len, tail, count) = (le32(head, 8) as usize, le32(head, 12) as usize, le32(head, 24));
        let number = le64(head, 16);
        if &head[..4] != b"loge"
            || head[32..48] != *self.guid()
            || number == 0
            || !(PAGE..=self.ring.len()).contains(&len)
            || !(len | tail).is_multiple_of(PAGE)
            || tail >= self.ring.len()
            || described(count) > len
        {
            return Ok(None);
        }
        *budget = budget.checked_sub(len).ok_or_else(senseless)?;
        // It goes on at the start of the log.
        let bytes: Vec<u8> = self.ring[at..].iter().chain(&self.ring[..at]).take(len).copied().collect();
        let entry = Entry { at, tail, number, bytes };
        if checksum(&entry.bytes) != le32(&entry.bytes, 4) {
            return Ok(None);
        }
        let mut pages = entry.pages();
        // A page that wasn't written whole has another number at one of its ends.
        let whole = entry.descriptions().all(|change| {
            le64(change, 24) == number
                && match &change[..4] {
                    b"zero" => true,
                    b"desc" => pages.next().is_some_and(|page| {
                        &page[..4] == b"data"
                            && le32(page, 4) == (number >> 32) as u32
                            && le32(page, PAGE - 4) == number as u32
                    }),
                    _ => false,
                }
        });
        drop(pages);
        Ok(whole.then_some(entry))
    }

    /// The entries that count, in their order: those that follow each other up to the newest, from the one on that
    /// it names as the first.
    fn entries(&self) -> io::Result<Vec<Entry>> {
        let mut budget = self.ring.len().saturating_mul(8);
        let mut best: Vec<Entry> = Vec::new();
        let mut start = 0;
        while start < self.ring.len() {
            let mut run: Vec<Entry> = Vec::new();
            let mut gone = 0;
            while gone < self.ring.len()
                && let Some(entry) = self.entry((start + gone) % self.ring.len(), &mut budget)?
                && run.last().is_none_or(|last| last.number.checked_add(1) == Some(entry.number))
                && gone + entry.bytes.len() <= self.ring.len()
            {
                gone += entry.bytes.len();
                run.push(entry);
            }
            if let Some(newest) = run.last()
                && best.last().is_none_or(|best| best.number < newest.number)
                && let Some(first) = run.iter().position(|entry| entry.at == newest.tail)
            {
                best = run.split_off(first);
            }
            start += gone.max(PAGE);
        }
        Ok(best)
    }

    /// What is left to do to the file, which is `len` bytes long.
    pub(super) fn left(&self, len: u64) -> io::Result<Left> {
        let entries = self.entries()?;
        let newest = entries.last().ok_or_else(|| damaged("no change in its log is whole"))?;
        if le64(&newest.bytes, 48) > len {
            return Err(damaged("a part of it is gone"));
        }
        let mut left = Left { changes: Vec::new(), len: len.max(le64(&newest.bytes, 56)) };
        let mut zeros = 0u64;
        for entry in &entries {
            let mut pages = entry.pages();
            for change in entry.descriptions() {
                let page = (&change[..4] == b"desc").then(|| {
                    let mut page = pages.next().expect("counted when the entry was read").to_vec();
                    page[..8].copy_from_slice(&change[8..16]);
                    page[PAGE - 4..].copy_from_slice(&change[4..8]);
                    page
                });
                let start = le64(change, 16);
                let length = if page.is_some() { PAGE as u64 } else { le64(change, 8) };
                let end = start.checked_add(length).filter(|end| *end <= left.len);
                let place = start..end.ok_or_else(|| damaged("its log changes what is past its end"))?;
                if start < HEADERS_END
                    || super::overlap(&place, &self.place)
                    || !(start | length).is_multiple_of(PAGE as u64)
                {
                    return Err(damaged("its log changes what no log may"));
                }
                if page.is_none() {
                    zeros = zeros.saturating_add(length);
                }
                left.changes.push((place, page));
            }
        }
        if zeros > MOST_ZEROS { Err(senseless()) } else { Ok(left) }
    }

    /// Does it, and then has the disk name no log. If the power goes before that, all of it is still in the log.
    pub(super) fn finish(&self, file: &File, left: &Left) -> io::Result<()> {
        let number = le64(&self.header, 8);
        number.checked_add(2).ok_or_else(|| damaged("its headers can't be counted on"))?;
        if file.metadata()?.len() < left.len {
            file.set_len(left.len)?;
        }
        let zeros = vec![0; MIB as usize];
        for (place, page) in &left.changes {
            match page {
                Some(page) => put(file, place.start, page)?,
                None => {
                    for at in place.clone().step_by(zeros.len()) {
                        put(file, at, &zeros[..(place.end - at).min(MIB) as usize])?;
                    }
                }
            }
        }
        file.sync_all()?;
        // The older one first, so that one of them is whole at any time.
        let mut header = self.header.clone();
        header[48..64].fill(0);
        for (which, number) in [(1 - self.newest, number + 1), (self.newest, number + 2)] {
            header[8..16].copy_from_slice(&number.to_le_bytes());
            let sum = checksum(&header);
            header[4..8].copy_from_slice(&sum.to_le_bytes());
            put(file, HEADERS[which], &header)?;
            file.sync_all()?;
        }
        Ok(())
    }
}

impl Left {
    /// Changes `bytes`, which are those of the file from `at` on.
    pub(super) fn change(&self, at: u64, bytes: &mut [u8]) {
        let whole = at..at + bytes.len() as u64;
        for (place, page) in &self.changes {
            let (start, end) = (place.start.max(whole.start), place.end.min(whole.end));
            if start < end {
                let to = &mut bytes[(start - at) as usize..(end - at) as usize];
                match page {
                    Some(page) => {
                        let from = (start - place.start) as usize;
                        to.copy_from_slice(&page[from..from + to.len()]);
                    }
                    None => to.fill(0),
                }
            }
        }
    }
}

fn senseless() -> io::Error {
    damaged("its log is not to be made sense of")
}

fn put(file: &File, at: u64, bytes: &[u8]) -> io::Result<()> {
    if file.seek_write(bytes, at)? != bytes.len() {
        return Err(io::ErrorKind::WriteZero.into());
    }
    Ok(())
}
