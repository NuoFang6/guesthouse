// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Where the tables are in the file, and what the disk is like.

use std::collections::BTreeMap;
use std::io;
use std::ops::Range;

use super::bits::{Guid, KIB, MIB, checksum, damaged, le16, le32, le64, unknown};
use super::medium::View;

/// Both copies of the list of regions, and the list of what is known of the disk at the start of its region.
const REGION_LISTS: [u64; 2] = [192 * KIB, 256 * KIB];
const LIST: usize = 64 << 10;
const ENTRY: usize = 32;
const MOST_ENTRIES: usize = 2047;
/// The header section, with everything above in it.
const HEAD_END: u64 = MIB;

const BLOCK_TABLE: Guid = Guid::new(0x2dc27766_f623_4200_9d64_115e9bfd4a08);
const METADATA: Guid = Guid::new(0x8b7ca206_4790_4b9a_b8fe_575f050f886e);

const FILE_PARAMETERS: Guid = Guid::new(0xcaa16737_fa36_4d43_b3b6_33f0aa44e76b);
const DISK_SIZE: Guid = Guid::new(0x2fa54224_cd1b_4876_b211_5dbed83bf4b8);
const DISK_ID: Guid = Guid::new(0xbeca12ab_b2e6_4523_93ef_c309e000c746);
const LOGICAL_SECTOR: Guid = Guid::new(0x8141bf1d_a96f_4709_ba47_f233a8faab5f);
const PHYSICAL_SECTOR: Guid = Guid::new(0xcda348c7_445d_4471_9cc9_e9885251c556);
const PARENT_LOCATOR: Guid = Guid::new(0xa8d35f2d_b30b_454d_abf7_d3d84834ab0c);
/// The kind of locator that names another VHDX file.
const VHDX_PARENT: Guid = Guid::new(0xb04aefb7_d19e_4a81_b789_25b8e9445913);

const LONGEST_ITEM: u32 = 1 << 20;
pub(super) const LARGEST_DISK: u64 = 64 << 40;
/// How many sectors one block of the sector bitmap speaks for.
const BITMAP_SECTORS: u64 = 1 << 23;

pub(super) struct Regions {
    pub(super) table: Range<u64>,
    metadata: Range<u64>,
    /// All of them with the log and the headers, in order. Nothing else may be there.
    pub(super) taken: Vec<Range<u64>>,
}

impl Regions {
    pub(super) fn read(view: &View, log: &Range<u64>) -> io::Result<Self> {
        let mut lists = Vec::new();
        for at in REGION_LISTS {
            let mut list = vec![0; LIST];
            view.read(at, &mut list)?;
            if &list[..4] == b"regi" && le32(&list, 4) == checksum(&list, 4) {
                lists.push(list);
            }
        }
        let list = lists.pop().ok_or_else(|| damaged("neither list of its regions is whole"))?;
        if lists.pop().is_some_and(|other| other != list) {
            return Err(damaged("the two lists of its regions differ"));
        }
        let count = le32(&list, 8) as usize;
        if count > MOST_ENTRIES {
            return Err(damaged(format!("it has {count} regions")));
        }
        let (mut table, mut metadata) = (None, None);
        let mut taken = vec![0..HEAD_END, log.clone()];
        for entry in list[16..].as_chunks::<ENTRY>().0.iter().take(count) {
            let (kind, start, length) = (Guid::at(entry, 0), le64(entry, 16), u64::from(le32(entry, 24)));
            let end = start.checked_add(length).filter(|end| *end <= view.len());
            let end = end.ok_or_else(|| damaged(format!("its region {kind} is past its end")))?;
            if length == 0 || !(start | length).is_multiple_of(MIB) {
                return Err(damaged(format!("its region {kind} is at {start}, {length} bytes long")));
            }
            let known = match kind {
                BLOCK_TABLE => Some(&mut table),
                METADATA => Some(&mut metadata),
                _ if le32(entry, 28) & 1 != 0 => return Err(unknown(format!("it needs a region {kind}"))),
                _ => None,
            };
            if known.is_some_and(|known| known.replace(start..end).is_some()) {
                return Err(damaged(format!("it has two regions {kind}")));
            }
            taken.push(start..end);
        }
        taken.sort_unstable_by_key(|range| range.start);
        if taken.windows(2).any(|pair| pair[0].end > pair[1].start) {
            return Err(damaged("two of its regions are in the same place"));
        }
        let missing = |what| move || damaged(format!("it has no {what}"));
        Ok(Self {
            table: table.ok_or_else(missing("table of its blocks"))?,
            metadata: metadata.ok_or_else(missing("metadata"))?,
            taken,
        })
    }
}

/// What the disk is like.
#[derive(Clone, Copy, Debug)]
pub(super) struct Shape {
    pub(super) disk: u64,
    pub(super) block: u64,
    pub(super) sector: u32,
    pub(super) physical: u32,
    /// All blocks have their place in the file for good.
    pub(super) fixed: bool,
    /// What isn't in this file is in the one it is made on.
    pub(super) child: bool,
}

/// A part of a request, within one block.
#[derive(Clone, Copy, Debug)]
pub(super) struct Piece {
    pub(super) block: u64,
    pub(super) within: u64,
    pub(super) len: u64,
}

impl Shape {
    pub(super) fn blocks(&self) -> u64 {
        self.disk.div_ceil(self.block)
    }

    /// How many blocks share a block of the sector bitmap. Its place in the table is behind theirs.
    pub(super) fn chunk(&self) -> u64 {
        BITMAP_SECTORS * u64::from(self.sector) / self.block
    }

    /// How much of a block is the disk's. The last one may go on past the disk's end.
    pub(super) fn used(&self, block: u64) -> u64 {
        self.block.min(self.disk - block * self.block)
    }

    /// The parts of `len` bytes at `offset`, which are the disk's.
    pub(super) fn pieces(&self, offset: u64, len: u64) -> impl Iterator<Item = Piece> + use<> {
        let (size, end) = (self.block, offset + len);
        let mut at = offset;
        std::iter::from_fn(move || {
            let piece = Piece { block: at / size, within: at % size, len: (size - at % size).min(end - at) };
            at += piece.len;
            (piece.len != 0).then_some(piece)
        })
    }
}

/// Where a disk made on another one looks for that.
#[derive(Debug)]
pub(super) struct Locator {
    /// What the other one's headers say of its data for as long as nobody has written to it.
    pub(super) linkage: Guid,
    /// `relative_path`, `volume_path` and `absolute_win32_path`, those that are there.
    pub(super) paths: Vec<String>,
}

/// How many names with their texts say where the other disk is. Windows writes five of them.
const MOST_TEXTS: usize = 256;

impl Locator {
    fn parse(item: &[u8]) -> io::Result<Self> {
        let broken = || damaged("it doesn't say which disk it is made on");
        if item.len() < 20 {
            return Err(broken());
        }
        let kind = Guid::at(item, 0);
        if kind != VHDX_PARENT {
            return Err(unknown(format!("it is made on a disk of the kind {kind}")));
        }
        let text = |at: u32, len: u16| {
            let bytes = item.get(at as usize..at as usize + usize::from(len))?;
            let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|unit| le16(unit, 0)).collect();
            String::from_utf16(&units).ok()
        };
        let count = usize::from(le16(item, 18));
        // Many of them can name the same bytes of the file, so a small file could take a lot of memory.
        let mut left = LONGEST_ITEM as usize;
        let mut values = BTreeMap::new();
        for index in 0..count {
            let entry = item.get(20 + index * 12..32 + index * 12).ok_or_else(broken)?;
            let size = usize::from(le16(entry, 8)) + usize::from(le16(entry, 10));
            left = left.checked_sub(size).filter(|_| count <= MOST_TEXTS).ok_or_else(broken)?;
            let key = text(le32(entry, 0), le16(entry, 8)).ok_or_else(broken)?;
            let value = text(le32(entry, 4), le16(entry, 10)).ok_or_else(broken)?;
            values.insert(key, value);
        }
        let linkage = values.get("parent_linkage").and_then(|guid| Guid::parse(guid)).ok_or_else(broken)?;
        // In the order the specification has them looked at.
        let paths = ["relative_path", "volume_path", "absolute_win32_path"];
        let paths: Vec<String> = paths.iter().filter_map(|key| values.remove(*key)).collect();
        if paths.is_empty() { Err(broken()) } else { Ok(Self { linkage, paths }) }
    }
}

/// Reads what the disk is like, and which one it is made on.
pub(super) fn read_metadata(view: &View, regions: &Regions) -> io::Result<(Shape, Option<Locator>)> {
    let region = &regions.metadata;
    let mut list = vec![0; LIST];
    view.read(region.start, &mut list)?;
    let count = usize::from(le16(&list, 10));
    if &list[..8] != b"metadata" || count > MOST_ENTRIES {
        return Err(damaged("the list of its metadata is broken"));
    }
    let known = [FILE_PARAMETERS, DISK_SIZE, DISK_ID, LOGICAL_SECTOR, PHYSICAL_SECTOR, PARENT_LOCATOR];
    let mut items: [Option<Vec<u8>>; 6] = Default::default();
    for entry in list[ENTRY..].as_chunks::<ENTRY>().0.iter().take(count) {
        let (kind, at, length) = (Guid::at(entry, 0), le32(entry, 16), le32(entry, 20));
        let (users, required) = (le32(entry, 24) & 1 != 0, le32(entry, 24) & 4 != 0);
        let end = region.start + u64::from(at) + u64::from(length);
        if length > LONGEST_ITEM || end > region.end || length != 0 && at < LIST as u32 {
            return Err(damaged(format!("its metadata {kind} is at {at}, {length} bytes long")));
        }
        let Some(index) = known.iter().position(|known| *known == kind && !users) else {
            if required {
                return Err(unknown(format!("it needs metadata {kind}")));
            }
            continue;
        };
        let mut item = vec![0; length as usize];
        view.read(region.start + u64::from(at), &mut item)?;
        if items[index].replace(item).is_some() {
            return Err(damaged(format!("it has the metadata {kind} twice")));
        }
    }
    let [parameters, size, _, logical, physical, locator] = items;
    let exact = |item: Option<Vec<u8>>, len: usize, what: &str| {
        item.filter(|item| item.len() == len).ok_or_else(|| damaged(format!("it doesn't say {what}")))
    };
    let parameters = exact(parameters, 8, "how large its blocks are")?;
    let (block, flags) = (u64::from(le32(&parameters, 0)), le32(&parameters, 4));
    if flags & !3 != 0 {
        return Err(unknown(format!("it has the properties {flags:#x}")));
    }
    let sector = le32(&exact(logical, 4, "how large its sectors are")?, 0);
    let physical = le32(&exact(physical, 4, "how large its physical sectors are")?, 0);
    let disk = le64(&exact(size, 8, "how large the disk is")?, 0);
    if !(MIB..=256 * MIB).contains(&block) || !block.is_power_of_two() {
        return Err(damaged(format!("its blocks have {block} bytes")));
    }
    if ![512, 4096].contains(&sector) || ![512, 4096].contains(&physical) {
        return Err(damaged(format!("its sectors have {sector} bytes, and physically {physical}")));
    }
    if disk == 0 || disk > LARGEST_DISK || !disk.is_multiple_of(u64::from(sector)) {
        return Err(damaged(format!("the disk has {disk} bytes")));
    }
    let (fixed, child) = (flags & 1 != 0, flags & 2 != 0);
    let locator = match locator {
        Some(item) if child => Some(Locator::parse(&item)?),
        None if child => return Err(damaged("it doesn't say which disk it is made on")),
        _ => None,
    };
    Ok((Shape { disk, block, sector, physical, fixed, child }, locator))
}
