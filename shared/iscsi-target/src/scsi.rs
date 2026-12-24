//! The SCSI commands a disk answers (SBC and SPC): what an initiator asks of a disk when it finds
//! one, and the reads and writes. Anything else is answered as a command the disk doesn't have.

/// The most a single read or write may move, past which it's refused as a bad field.
pub const MAX_TRANSFER: usize = 32 << 20;
/// The INQUIRY strings, padded with spaces to their fields.
const VENDOR: &[u8; 8] = b"ruxn    ";
const PRODUCT: &[u8; 16] = b"Guesthouse drive";
const REVISION: &[u8; 4] = b"0001";

/// Fixed-format sense data's three parts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sense {
    pub key: u8,
    pub asc: u8,
    pub ascq: u8,
}

pub const INVALID_OPCODE: Sense = Sense { key: 0x05, asc: 0x20, ascq: 0 };
pub const LBA_OUT_OF_RANGE: Sense = Sense { key: 0x05, asc: 0x21, ascq: 0 };
pub const INVALID_FIELD: Sense = Sense { key: 0x05, asc: 0x24, ascq: 0 };
pub const LUN_NOT_SUPPORTED: Sense = Sense { key: 0x05, asc: 0x25, ascq: 0 };
pub const WRITE_PROTECTED: Sense = Sense { key: 0x07, asc: 0x27, ascq: 0 };
pub const READ_ERROR: Sense = Sense { key: 0x03, asc: 0x11, ascq: 0 };
pub const WRITE_ERROR: Sense = Sense { key: 0x03, asc: 0x0C, ascq: 0 };

impl Sense {
    pub fn bytes(&self) -> [u8; 18] {
        let mut sense = [0u8; 18];
        sense[0] = 0x70;
        sense[2] = self.key;
        sense[7] = 10;
        sense[12] = self.asc;
        sense[13] = self.ascq;
        sense
    }
}

/// What the disk is, for the commands that describe it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskInfo {
    pub block_size: u32,
    pub blocks: u64,
    /// Logical blocks in a physical one, as a power of two.
    pub physical_exponent: u8,
    pub serial: String,
    /// Its name as a SCSI designator: an NAA "locally assigned" name, of which the low 60 bits count.
    pub id: u64,
}

/// What a command asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// These bytes, cut to what the initiator gave room for.
    Reply(Vec<u8>),
    Read {
        lba: u64,
        blocks: u32,
    },
    Write {
        lba: u64,
        blocks: u32,
    },
    /// Data the initiator sends that the disk takes and drops, as a mode page it can't change.
    Discard,
    Flush,
    Good,
    Check(Sense),
}

fn be(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0, |value, &byte| (value << 8) | byte as u64)
}

/// What the command in `cdb` asks of the disk `disk` describes.
pub fn decode(cdb: &[u8; 16], disk: &DiskInfo) -> Command {
    match cdb[0] {
        0x00 | 0x1B | 0x1E => Command::Good, // test unit ready, start stop unit, prevent removal
        0x03 => reply(no_sense(), be(&cdb[4..5])),
        0x12 => inquiry(cdb, disk),
        0x25 => reply(capacity10(disk), 8),
        0x9E if cdb[1] & 0x1F == 0x10 => reply(capacity16(disk), be(&cdb[10..14])),
        0x1A => mode_sense(cdb[2], false, be(&cdb[4..5])),
        0x5A => mode_sense(cdb[2], true, be(&cdb[7..9])),
        0x15 | 0x55 => Command::Discard, // mode select
        0xA0 => reply(report_luns(), be(&cdb[6..10])),
        0x35 | 0x91 => Command::Flush,
        0x2F | 0x8F if cdb[1] & 0x06 == 0 => Command::Good, // verify, with nothing to compare
        0x08 | 0x0A => {
            let lba = be(&cdb[1..4]) & 0x1F_FFFF;
            let blocks = if cdb[4] == 0 { 256 } else { cdb[4] as u64 };
            transfer(cdb[0] == 0x0A, lba, blocks, disk)
        }
        0x28 | 0x2A | 0x2E => transfer(cdb[0] != 0x28, be(&cdb[2..6]), be(&cdb[7..9]), disk),
        0xA8 | 0xAA => transfer(cdb[0] == 0xAA, be(&cdb[2..6]), be(&cdb[6..10]), disk),
        0x88 | 0x8A | 0x8E => transfer(cdb[0] != 0x88, be(&cdb[2..10]), be(&cdb[10..14]), disk),
        _ => Command::Check(INVALID_OPCODE),
    }
}

fn reply(mut data: Vec<u8>, room: u64) -> Command {
    data.truncate(room as usize);
    Command::Reply(data)
}

fn transfer(write: bool, lba: u64, blocks: u64, disk: &DiskInfo) -> Command {
    if blocks == 0 {
        return Command::Good;
    }
    if lba.checked_add(blocks).is_none_or(|end| end > disk.blocks) {
        return Command::Check(LBA_OUT_OF_RANGE);
    }
    if blocks * disk.block_size as u64 > MAX_TRANSFER as u64 {
        return Command::Check(INVALID_FIELD);
    }
    let blocks = blocks as u32;
    if write { Command::Write { lba, blocks } } else { Command::Read { lba, blocks } }
}

fn no_sense() -> Vec<u8> {
    Sense { key: 0, asc: 0, ascq: 0 }.bytes().to_vec()
}

fn inquiry(cdb: &[u8; 16], disk: &DiskInfo) -> Command {
    let room = be(&cdb[3..5]);
    if cdb[1] & 0x01 == 0 {
        if cdb[2] != 0 {
            return Command::Check(INVALID_FIELD);
        }
        let mut data = vec![0u8; 36];
        data[2] = 0x06; // SPC-4
        data[3] = 0x12; // HiSup, and response data format 2
        data[4] = 31;
        data[7] = 0x02; // command queueing
        data[8..16].copy_from_slice(VENDOR);
        data[16..32].copy_from_slice(PRODUCT);
        data[32..36].copy_from_slice(REVISION);
        return reply(data, room);
    }
    let page = match cdb[2] {
        0x00 => vec![0x00, 0x80, 0x83, 0xB0, 0xB1],
        0x80 => disk.serial.as_bytes().to_vec(),
        0x83 => designators(disk),
        0xB0 => block_limits(disk),
        0xB1 => characteristics(),
        _ => return Command::Check(INVALID_FIELD),
    };
    let mut data = vec![0x00, cdb[2]];
    data.extend((page.len() as u16).to_be_bytes());
    data.extend(page);
    reply(data, room)
}

/// The NAA identifier that a disk with `id` has, of which the low 60 bits count: one assigned locally.
pub fn naa(id: u64) -> [u8; 8] {
    ((0x3 << 60) | (id & 0x0FFF_FFFF_FFFF_FFFF)).to_be_bytes()
}

/// The disk's names: an NAA one, and a T10 vendor one with its serial number.
fn designators(disk: &DiskInfo) -> Vec<u8> {
    let mut data = vec![0x01, 0x03, 0x00, 0x08];
    data.extend(naa(disk.id));
    let mut vendor = VENDOR.to_vec();
    vendor.extend(disk.serial.as_bytes());
    data.extend([0x02, 0x01, 0x00, vendor.len() as u8]);
    data.extend(vendor);
    data
}

fn block_limits(disk: &DiskInfo) -> Vec<u8> {
    let mut page = vec![0u8; 0x3C];
    let granularity = 1u16 << disk.physical_exponent;
    page[2..4].copy_from_slice(&granularity.to_be_bytes());
    let most = (MAX_TRANSFER / disk.block_size as usize) as u32;
    page[4..8].copy_from_slice(&most.to_be_bytes());
    page
}

/// Block device characteristics: a disk that doesn't spin.
fn characteristics() -> Vec<u8> {
    let mut page = vec![0u8; 0x3C];
    page[0..2].copy_from_slice(&1u16.to_be_bytes());
    page
}

fn capacity10(disk: &DiskInfo) -> Vec<u8> {
    let last = u32::try_from(disk.blocks - 1).unwrap_or(u32::MAX);
    let mut data = last.to_be_bytes().to_vec();
    data.extend(disk.block_size.to_be_bytes());
    data
}

fn capacity16(disk: &DiskInfo) -> Vec<u8> {
    let mut data = vec![0u8; 32];
    data[0..8].copy_from_slice(&(disk.blocks - 1).to_be_bytes());
    data[8..12].copy_from_slice(&disk.block_size.to_be_bytes());
    data[13] = disk.physical_exponent & 0x0F;
    data
}

/// The caching page, with no write cache: every write is on the drive when it's answered.
fn caching_page() -> Vec<u8> {
    let mut page = vec![0u8; 20];
    page[0] = 0x08;
    page[1] = 0x12;
    page
}

fn control_page() -> Vec<u8> {
    let mut page = vec![0u8; 12];
    page[0] = 0x0A;
    page[1] = 0x0A;
    page
}

/// MODE SENSE (6), or (10) when `long`, of the page in `field`'s low six bits. Nothing on any
/// page can be changed, so the changeable values are all zeros.
fn mode_sense(field: u8, long: bool, room: u64) -> Command {
    let mut pages = match field & 0x3F {
        0x08 => caching_page(),
        0x0A => control_page(),
        0x3F => [caching_page(), control_page()].concat(),
        _ => return Command::Check(INVALID_FIELD),
    };
    if field >> 6 == 1 {
        for (at, byte) in pages.iter_mut().enumerate() {
            // Each page's code and length stay; with two pages, the second starts at 20.
            if !matches!(at, 0 | 1 | 20 | 21) {
                *byte = 0;
            }
        }
    }
    let mut data = if long {
        let length = (pages.len() + 6) as u16;
        let mut header = length.to_be_bytes().to_vec();
        header.extend([0u8; 6]);
        header
    } else {
        vec![(pages.len() + 3) as u8, 0, 0, 0]
    };
    data.extend(pages);
    reply(data, room)
}

fn report_luns() -> Vec<u8> {
    let mut data = vec![0, 0, 0, 8, 0, 0, 0, 0];
    data.extend([0u8; 8]);
    data
}

#[cfg(test)]
mod tests;
