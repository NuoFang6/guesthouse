// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Random numbers for tests, the same ones in each run.

/// Numbers in an order that looks random, from Marsaglia's xorshift64.
pub(crate) struct Random(pub u64);

/// A number out of the environment, or this one.
pub(crate) fn setting(name: &str, default: u64) -> u64 {
    std::env::var(name).map_or(default, |value| value.parse().unwrap())
}

impl Random {
    pub(crate) fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    /// A number below `end`.
    pub(crate) fn below(&mut self, end: usize) -> usize {
        (self.next() % end as u64) as usize
    }

    /// Change a few bytes, numbers or the length.
    pub(crate) fn spoil(&mut self, bytes: &mut Vec<u8>) {
        for _ in 0..self.below(4) {
            let at = self.below(bytes.len().max(1));
            match self.below(8) {
                0 => bytes.truncate(at),
                1 => bytes.extend((0..self.below(40)).map(|_| 0xff)),
                2..=4 => bytes.iter_mut().skip(at).take(1).for_each(|byte| *byte ^= 1 << self.below(8)),
                5 => bytes.iter_mut().skip(at).take(1).for_each(|byte| *byte = self.next() as u8),
                _ => {
                    let edges = [0, 1, 2, 0x7f, 0x80, 0xffff, 0x1_0000, u64::MAX, u64::MAX - 40, 1 << 63];
                    let number = edges[self.below(edges.len())].to_le_bytes();
                    let size = [2, 4, 8][self.below(3)];
                    bytes
                        .iter_mut()
                        .skip(at / 4 * 4)
                        .zip(&number[..size])
                        .for_each(|(byte, new)| *byte = *new);
                }
            }
        }
    }
}
