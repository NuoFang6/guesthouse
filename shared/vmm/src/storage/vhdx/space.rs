// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What of the file is free. Everything in a VHDX file is in whole MiB of it, so a bit for each of them is enough,
//! and the file of a disk of 64 TiB needs 8 MiB for them.

use std::ops::Range;

use super::bits::MIB;

const WORD: u64 = u64::BITS as u64;

#[derive(Debug, Default)]
pub(super) struct Space {
    /// A bit for each MiB, set if something is there. Behind the last word nothing is.
    used: Vec<u64>,
    /// In MiB. No place for a block begins before it.
    first: u64,
    /// Behind this nothing ever was, so it reads as zeros.
    new: u64,
}

impl Space {
    /// The file is `len` bytes long.
    pub(super) fn of_a_file(self, len: u64) -> Self {
        Self { new: len, ..self }
    }

    fn is_used(&self, number: u64) -> bool {
        self.used.get((number / WORD) as usize).is_some_and(|word| word >> (number % WORD) & 1 != 0)
    }

    pub(super) fn is_free(&self, place: &Range<u64>) -> bool {
        !(place.start / MIB..place.end.div_ceil(MIB)).any(|number| self.is_used(number))
    }

    /// Puts something at `place`. The caller has seen that it's no further than such a file can reach.
    pub(super) fn fill(&mut self, place: &Range<u64>) {
        for number in place.start / MIB..place.end.div_ceil(MIB) {
            let word = (number / WORD) as usize;
            if word >= self.used.len() {
                self.used.resize(word + 1, 0);
            }
            self.used[word] |= 1 << (number % WORD);
        }
    }

    /// A place for a block of `len` bytes, and how many of them, from its start, may not be zeros. All blocks are
    /// of the same length.
    pub(super) fn take(&mut self, len: u64) -> (u64, u64) {
        let count = len / MIB;
        let (mut start, mut number) = (self.first, self.first);
        while number - start < count && number / WORD < self.used.len() as u64 {
            // Most of a file is full, and is passed over in big steps.
            if number.is_multiple_of(WORD) && self.used[(number / WORD) as usize] == u64::MAX {
                number += WORD;
                start = number;
                continue;
            }
            number += 1;
            if self.is_used(number - 1) {
                start = number;
            }
        }
        self.first = start + count;
        let (at, end) = (start * MIB, (start + count) * MIB);
        self.fill(&(at..end));
        let old = self.new.clamp(at, end) - at;
        self.new = self.new.max(end);
        (at, old)
    }

    pub(super) fn give_back(&mut self, at: u64, len: u64) {
        let (start, count) = (at / MIB, len / MIB);
        for number in start..start + count {
            self.used[(number / WORD) as usize] &= !(1 << (number % WORD));
        }
        // What was free before it may have been too short by itself.
        self.first = self.first.min((start + 1).saturating_sub(count));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const M: u64 = MIB;

    fn space(taken: &[Range<u64>], len: u64) -> Space {
        let mut space = Space::default().of_a_file(len);
        taken.iter().for_each(|place| space.fill(place));
        space
    }

    #[test]
    fn free_space_is_used_before_the_file_grows_and_only_what_is_new_is_known_to_be_zeros() {
        // A hole of two, one of one, and half a MiB at the end that nothing is in.
        let taken = [0..4 * M, 6 * M..8 * M, 9 * M..10 * M];
        let mut two = space(&taken, 10 * M + M / 2);
        assert_eq!(two.take(2 * M), (4 * M, 2 * M));
        assert_eq!(two.take(2 * M), (10 * M, M / 2), "from the end on, where only the first half is old");
        assert_eq!(two.take(2 * M), (12 * M, 0));
        two.give_back(10 * M, 2 * M);
        two.give_back(4 * M, 2 * M);
        assert_eq!(two.take(2 * M), (4 * M, 2 * M));
        assert_eq!(two.take(2 * M), (10 * M, 2 * M), "no longer new");
        assert_eq!(two.take(2 * M), (14 * M, 0));
        let mut one = space(&taken, 10 * M + M / 2);
        let places = [(4 * M, M), (5 * M, M), (8 * M, M), (10 * M, M / 2), (11 * M, 0)];
        assert_eq!([(); 5].map(|()| one.take(M)), places);
        // Behind a hole that is too short a block is given up, and both together are enough.
        let mut joined = space(&[0..3 * M, 4 * M..6 * M, 6 * M..8 * M], 8 * M);
        assert_eq!(joined.take(2 * M), (8 * M, 0));
        joined.give_back(4 * M, 2 * M);
        assert_eq!(joined.take(2 * M), (3 * M, 2 * M));
        assert_eq!(joined.take(2 * M), (10 * M, 0));
    }

    #[test]
    fn places_never_overlap() {
        // Against a plain list, in blocks of 1 to 64 MiB, over several words.
        for count in [1, 2, 3, 64] {
            let mut space = space(&[0..4 * M, 9 * M..10 * M, 70 * M..135 * M], 140 * M);
            let mut taken = vec![(0, 4 * M), (9 * M, M), (70 * M, 65 * M)];
            let mut state = count;
            for _ in 0..400 {
                state = state * 48_271 % 2_147_483_647;
                if state % 5 < 2 && taken.len() > 3 {
                    let (at, len) = taken.swap_remove(3 + state as usize % (taken.len() - 3));
                    space.give_back(at, len);
                    assert!(space.is_free(&(at..at + len)));
                    continue;
                }
                let (at, len) = (space.take(count * M).0, count * M);
                assert!(!space.is_free(&(at..at + len)));
                let clash = taken.iter().find(|(other, long)| *other < at + len && at < other + long);
                assert_eq!(clash, None, "with {at}, {len} bytes long");
                // It is the first that fits: one MiB further down something is in the way.
                let before = (0..at / M).find(|start| {
                    let place = start * M..start * M + len;
                    !taken.iter().any(|(other, long)| *other < place.end && place.start < other + long)
                });
                assert_eq!(before, None, "free, but {at} was taken");
                taken.push((at, len));
            }
        }
    }
}
