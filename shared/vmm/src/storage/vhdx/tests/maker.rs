// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Makes VHDX files of every kind, byte by byte and apart from the code that is tested.

use super::super::bits::{Guid, checksum};

const MIB: usize = 1 << 20;
pub(super) const LOG: usize = MIB;
pub(super) const METADATA: usize = 2 * MIB;
pub(super) const TABLE: usize = 3 * MIB;
/// Where the metadata's own values begin in their region.
pub(super) const VALUES: usize = 64 << 10;
const FIRST_BLOCK: usize = 4 * MIB;

pub(super) const ABSENT: u64 = 0;
pub(super) const UNDEFINED: u64 = 1;
pub(super) const ZERO: u64 = 2;
pub(super) const UNMAPPED: u64 = 3;
pub(super) const PRESENT: u64 = 6;
pub(super) const PARTIAL: u64 = 7;

pub(super) struct Maker {
    pub(super) disk: usize,
    pub(super) block: usize,
    pub(super) sector: usize,
    pub(super) fixed: bool,
    pub(super) data_guid: Guid,
    /// What the parent's headers say of its data, and the paths it is looked for at.
    pub(super) parent: Option<(Guid, Vec<(&'static str, String)>)>,
    /// The blocks that are in the table, by their number: the state, and what is in the file for it.
    pub(super) blocks: Vec<(usize, u64, Option<Vec<u8>>)>,
    /// For each chunk the numbers of the sectors that are here, from the chunk's start.
    pub(super) sectors: Vec<Vec<usize>>,
}

impl Maker {
    pub(super) fn dynamic(disk: usize, block: usize, sector: usize) -> Self {
        Self {
            disk,
            block,
            sector,
            fixed: false,
            data_guid: Guid::random().unwrap(),
            parent: None,
            blocks: Vec::new(),
            sectors: Vec::new(),
        }
    }

    pub(super) fn fixed(contents: &[u8], block: usize, sector: usize) -> Self {
        let blocks = contents.chunks(block).enumerate();
        let blocks = blocks.map(|(number, data)| (number, PRESENT, Some(data.to_vec()))).collect();
        Self { fixed: true, blocks, ..Self::dynamic(contents.len(), block, sector) }
    }

    fn chunk(&self) -> usize {
        (self.sector << 23) / self.block
    }

    pub(super) fn slot(&self, block: usize) -> usize {
        block + block / self.chunk()
    }

    pub(super) fn build(&self) -> Vec<u8> {
        let mut file = vec![0; FIRST_BLOCK];
        file[..8].copy_from_slice(b"vhdxfile");
        for (at, sequence) in [(64 << 10, 7u64), (128 << 10, 8)] {
            let header = &mut file[at..at + 4096];
            header[..4].copy_from_slice(b"head");
            header[8..16].copy_from_slice(&sequence.to_le_bytes());
            header[16..32].copy_from_slice(&Guid::new(0x11).0);
            header[32..48].copy_from_slice(&self.data_guid.0);
            header[66] = 1;
            header[68..72].copy_from_slice(&(MIB as u32).to_le_bytes());
            header[72..80].copy_from_slice(&(LOG as u64).to_le_bytes());
            seal(header);
        }
        for at in [192 << 10, 256 << 10] {
            let list = &mut file[at..at + (64 << 10)];
            list[..4].copy_from_slice(b"regi");
            list[8] = 2;
            for (index, (kind, at)) in [
                (0x2dc27766_f623_4200_9d64_115e9bfd4a08, TABLE),
                (0x8b7ca206_4790_4b9a_b8fe_575f050f886e, METADATA),
            ]
            .into_iter()
            .enumerate()
            {
                let entry = &mut list[16 + index * 32..][..32];
                entry[..16].copy_from_slice(&Guid::new(kind).0);
                entry[16..24].copy_from_slice(&(at as u64).to_le_bytes());
                entry[24..28].copy_from_slice(&(MIB as u32).to_le_bytes());
                entry[28] = 1;
            }
            seal(list);
        }
        self.put_metadata(&mut file[METADATA..TABLE]);

        let mut entries = vec![(0, 0); 0];
        for (number, state, data) in &self.blocks {
            let at = match data {
                Some(data) => append(&mut file, data, self.block),
                None => 0,
            };
            entries.push((self.slot(*number), at as u64 | state));
        }
        for (chunk, sectors) in self.sectors.iter().enumerate() {
            let mut bits = vec![0; MIB];
            sectors.iter().for_each(|sector| bits[sector / 8] |= 1 << (sector % 8));
            let at = append(&mut file, &bits, MIB) as u64;
            entries.push((chunk * (self.chunk() + 1) + self.chunk(), at | PRESENT));
        }
        for (slot, entry) in entries {
            file[TABLE + slot * 8..][..8].copy_from_slice(&entry.to_le_bytes());
        }
        file
    }

    fn put_metadata(&self, region: &mut [u8]) {
        let flags = u32::from(self.fixed) | u32::from(self.parent.is_some()) << 1;
        let mut values = vec![
            (
                0xcaa16737_fa36_4d43_b3b6_33f0aa44e76b,
                4,
                [self.block as u32, flags].map(u32::to_le_bytes).concat(),
            ),
            (0x2fa54224_cd1b_4876_b211_5dbed83bf4b8, 6, (self.disk as u64).to_le_bytes().to_vec()),
            (0x8141bf1d_a96f_4709_ba47_f233a8faab5f, 6, (self.sector as u32).to_le_bytes().to_vec()),
            (0xcda348c7_445d_4471_9cc9_e9885251c556, 6, 4096u32.to_le_bytes().to_vec()),
            (0xbeca12ab_b2e6_4523_93ef_c309e000c746, 6, vec![0x77; 16]),
        ];
        if let Some((linkage, paths)) = &self.parent {
            values.push((0xa8d35f2d_b30b_454d_abf7_d3d84834ab0c, 4, locator(*linkage, paths)));
        }
        region[..8].copy_from_slice(b"metadata");
        region[10] = values.len() as u8;
        let mut at = VALUES;
        for (index, (kind, flags, value)) in values.into_iter().enumerate() {
            let entry = &mut region[32 + index * 32..][..32];
            entry[..16].copy_from_slice(&Guid::new(kind).0);
            entry[16..20].copy_from_slice(&(at as u32).to_le_bytes());
            entry[20..24].copy_from_slice(&(value.len() as u32).to_le_bytes());
            entry[24] = flags;
            region[at..at + value.len()].copy_from_slice(&value);
            at += value.len();
        }
    }
}

fn locator(linkage: Guid, paths: &[(&'static str, String)]) -> Vec<u8> {
    let mut pairs = vec![("parent_linkage", linkage.to_string())];
    pairs.extend(paths.iter().cloned());
    let mut item = Guid::new(0xb04aefb7_d19e_4a81_b789_25b8e9445913).0.to_vec();
    item.extend([[0; 2], (pairs.len() as u16).to_le_bytes()].concat());
    let mut texts = Vec::new();
    let start = 20 + pairs.len() * 12;
    for (key, value) in &pairs {
        let [key, value] = [*key, value.as_str()]
            .map(|text| text.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>());
        let at = (start + texts.len()) as u32;
        item.extend([at, at + key.len() as u32].map(u32::to_le_bytes).concat());
        item.extend([key.len() as u16, value.len() as u16].map(u16::to_le_bytes).concat());
        texts.extend([key, value].concat());
    }
    item.extend(texts);
    item
}

fn append(file: &mut Vec<u8>, data: &[u8], room: usize) -> usize {
    let at = file.len();
    file.extend_from_slice(data);
    file.resize(at + room, 0);
    at
}

/// Gives a header or a list of regions its checksum.
pub(super) fn seal(bytes: &mut [u8]) {
    let sum = checksum(bytes, 4);
    bytes[4..8].copy_from_slice(&sum.to_le_bytes());
}
