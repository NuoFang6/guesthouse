// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The numbers, names and checksums a VHDX file is written in.

use std::fmt;
use std::io;

pub(super) const KIB: u64 = 1 << 10;
/// Everything in the file but its headers begins and ends at a multiple of this.
pub(super) const MIB: u64 = 1 << 20;
/// What the log updates at once. Headers and entries of the log are whole pages, too.
pub(super) const PAGE: usize = 4096;

pub(super) type Page = [u8; PAGE];

pub(super) fn le16(from: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([from[at], from[at + 1]])
}

pub(super) fn le32(from: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(std::array::from_fn(|i| from[at + i]))
}

pub(super) fn le64(from: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(std::array::from_fn(|i| from[at + i]))
}

/// The file says something that can't be so.
pub(super) fn damaged(what: impl fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("the VHDX file is damaged: {what}"))
}

/// The file may be in order, but it isn't one this program can serve.
pub(super) fn unknown(what: impl fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, format!("the VHDX file can't be used here: {what}"))
}

/// A GUID with its bytes in the order the file has them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Guid(pub(super) [u8; 16]);

impl Guid {
    pub(super) const ZERO: Self = Self([0; 16]);

    /// From the number its digits are when written out. The file turns the first three groups around.
    pub(super) const fn new(written: u128) -> Self {
        let b = written.to_be_bytes();
        Self([
            b[3], b[2], b[1], b[0], b[5], b[4], b[7], b[6], b[8], b[9], b[10], b[11], b[12], b[13], b[14],
            b[15],
        ])
    }

    pub(super) fn at(from: &[u8], at: usize) -> Self {
        Self(std::array::from_fn(|i| from[at + i]))
    }

    pub(super) fn random() -> io::Result<Self> {
        let mut bytes = [0; 16];
        crate::os::get_random_bytes(&mut bytes)?;
        // Version 4, variant 1.
        bytes[7] = bytes[7] & 0x0f | 0x40;
        bytes[8] = bytes[8] & 0x3f | 0x80;
        Ok(Self(bytes))
    }

    /// From `{01234567-89ab-cdef-0123-456789abcdef}`.
    pub(super) fn parse(text: &str) -> Option<Self> {
        let digits = text.strip_prefix('{')?.strip_suffix('}')?;
        let groups: Vec<&str> = digits.split('-').collect();
        let hex = |group: &&str| group.bytes().all(|digit| digit.is_ascii_hexdigit());
        if !groups.iter().map(|group| group.len()).eq([8, 4, 4, 4, 12]) || !groups.iter().all(hex) {
            return None;
        }
        u128::from_str_radix(&groups.concat(), 16).ok().map(Self::new)
    }
}

impl fmt::Display for Guid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let b = &self.0;
        write!(f, "{{{:08x}-{:04x}-{:04x}-{:02x}{:02x}-", le32(b, 0), le16(b, 4), le16(b, 6), b[8], b[9])?;
        b[10..].iter().try_for_each(|byte| write!(f, "{byte:02x}"))?;
        write!(f, "}}")
    }
}

/// CRC-32C, the one of Castagnoli. The first table is for a byte, and each other one for a byte with that many
/// more behind it, so that eight are done at once.
static CRC: [[u32; 256]; 8] = {
    let mut tables = [[0; 256]; 8];
    let mut byte = 0;
    while byte < 256 {
        let mut crc = byte as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 != 0 { crc >> 1 ^ 0x82f6_3b78 } else { crc >> 1 };
            bit += 1;
        }
        tables[0][byte] = crc;
        byte += 1;
    }
    let mut table = 1;
    while table < 8 {
        let mut byte = 0;
        while byte < 256 {
            let before = tables[table - 1][byte];
            tables[table][byte] = before >> 8 ^ tables[0][(before & 0xff) as usize];
            byte += 1;
        }
        table += 1;
    }
    tables
};

fn crc(crc: u32, bytes: &[u8]) -> u32 {
    let (eights, rest) = bytes.as_chunks::<8>();
    let crc = eights.iter().fold(crc, |crc, eight| {
        let all = (u64::from_le_bytes(*eight) ^ u64::from(crc)).to_le_bytes();
        CRC[7][all[0] as usize]
            ^ CRC[6][all[1] as usize]
            ^ CRC[5][all[2] as usize]
            ^ CRC[4][all[3] as usize]
            ^ CRC[3][all[4] as usize]
            ^ CRC[2][all[5] as usize]
            ^ CRC[1][all[6] as usize]
            ^ CRC[0][all[7] as usize]
    });
    rest.iter().fold(crc, |crc, byte| CRC[0][usize::from(crc as u8 ^ byte)] ^ crc >> 8)
}

/// The checksum of `of`, whose own place in it, the four bytes at `place`, counts as zero.
pub(super) fn checksum(of: &[u8], place: usize) -> u32 {
    !crc(crc(crc(!0, &of[..place]), &[0; 4]), &of[place + 4..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_guid_is_read_as_it_is_written() {
        let text = "{2dc27766-f623-4200-9d64-115e9bfd4a08}";
        let guid = Guid::new(0x2dc27766_f623_4200_9d64_115e9bfd4a08);
        assert_eq!(guid.0[..8], [0x66, 0x77, 0xc2, 0x2d, 0x23, 0xf6, 0x00, 0x42]);
        assert_eq!(Guid::parse(text), Some(guid));
        assert_eq!(guid.to_string(), text);
        for wrong in
            ["", "{}", "2dc27766-f623-4200-9d64-115e9bfd4a08", "{2dc27766-f623-4200-9d64-+15e9bfd4a08}"]
        {
            assert_eq!(Guid::parse(wrong), None, "{wrong}");
        }
        assert_ne!(Guid::random().unwrap(), Guid::random().unwrap());
    }

    #[test]
    fn the_checksum_is_crc_32c() {
        assert_eq!(!crc(!0, b"123456789"), 0xe306_9283, "the check value it is known by");
        let mut text: Vec<u8> = (0..200u8).map(|n| n.wrapping_mul(37)).collect();
        text[..4].fill(0);
        let bitwise = |bytes: &[u8]| {
            !bytes.iter().fold(!0u32, |crc, byte| {
                (0..8).fold(crc ^ u32::from(*byte), |crc, _| (crc >> 1) ^ ((crc & 1) * 0x82f6_3b78))
            })
        };
        let sum = bitwise(&text);
        assert_eq!(checksum(&text, 0), sum);
        text[..4].fill(7);
        assert_eq!(checksum(&text, 0), sum, "its own place counts as zero");
    }
}
