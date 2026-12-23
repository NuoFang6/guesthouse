// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What goes between a guest's clock and a sound device's: a ring of samples, and how fast it is emptied.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

pub(super) const RATE: usize = 48_000;
pub(super) const FRAME_BYTES: usize = 4;
/// About a third of a second. A power of two, for the ring's indexes.
const RING_FRAMES: usize = 1 << 14;
/// What is kept ready beyond a cycle, for a guest whose samples come unevenly.
const SPARE_FRAMES: usize = RATE / 50;
/// Between these it may move.
const LEAST_SPARE: usize = SPARE_FRAMES / 2;
const MOST_SPARE: usize = SPARE_FRAMES * 2;
/// In cycles.
const EVENED_OVER: usize = 32;
/// A frame less or more in a cycle shorter than this would be heard as another pitch.
const SHORTEST_STRETCH: usize = 256;
/// More than this ahead is a delay that is heard, so it is left out.
const MOST_AHEAD: usize = RATE / 10;

/// Frames of two 16-bit samples, from one thread to another without a lock, as one of them is the sound's
/// own and mustn't wait.
pub(super) struct Ring {
    frames: Box<[AtomicU32]>,
    written: AtomicUsize,
    read: AtomicUsize,
}

impl Ring {
    pub(super) fn new() -> Self {
        let frames = (0..RING_FRAMES).map(|_| AtomicU32::new(0)).collect();
        Self { frames, written: AtomicUsize::new(0), read: AtomicUsize::new(0) }
    }

    pub(super) fn waiting(&self) -> usize {
        self.written.load(Ordering::Acquire).wrapping_sub(self.read.load(Ordering::Acquire))
    }

    /// What finds no room is left out.
    pub(super) fn write(&self, samples: &[u8]) {
        let mut at = self.written.load(Ordering::Relaxed);
        let room = RING_FRAMES - self.waiting();
        for frame in samples.as_chunks::<FRAME_BYTES>().0.iter().take(room) {
            self.frames[at % RING_FRAMES].store(u32::from_ne_bytes(*frame), Ordering::Relaxed);
            at = at.wrapping_add(1);
        }
        self.written.store(at, Ordering::Release);
    }

    /// Fills as much of `samples` as there is, and returns how many frames that were.
    pub(super) fn read(&self, samples: &mut [u8]) -> usize {
        let count = self.waiting().min(samples.len() / FRAME_BYTES);
        self.read_as(&mut samples[..count * FRAME_BYTES], count);
        count
    }

    /// Fills `samples` with the next `count` frames, which are there. Where that isn't as many, they are
    /// drawn out or pressed together to fit.
    fn read_as(&self, samples: &mut [u8], count: usize) {
        let from = self.read.load(Ordering::Relaxed);
        let frame = |at: usize| {
            let frame =
                self.frames[from.wrapping_add(at) % RING_FRAMES].load(Ordering::Relaxed).to_ne_bytes();
            [[frame[0], frame[1]], [frame[2], frame[3]]].map(|sample| i32::from(i16::from_ne_bytes(sample)))
        };
        let places = samples.as_chunks_mut::<FRAME_BYTES>().0;
        let steps = places.len().saturating_sub(1).max(1);
        for (at, place) in places.iter_mut().enumerate() {
            let place_in = at * count.saturating_sub(1);
            let (before, past) = (place_in / steps, (place_in % steps) as i32);
            let mut found = frame(before);
            if past != 0 {
                let after = frame(before + 1);
                for (sample, after) in found.iter_mut().zip(after) {
                    *sample += (after - *sample) * past / steps as i32;
                }
            }
            let [left, right] = found.map(|sample| (sample as i16).to_ne_bytes());
            *place = [left[0], left[1], right[0], right[1]];
        }
        self.read.store(from.wrapping_add(count), Ordering::Release);
    }

    /// Whether something may have been left out at its end.
    #[cfg(windows)]
    pub(super) fn is_full(&self) -> bool {
        self.waiting() == RING_FRAMES
    }

    pub(super) fn skip(&self, frames: usize) {
        let frames = frames.min(self.waiting());
        self.read.fetch_add(frames, Ordering::AcqRel);
    }
}

/// How the speaker follows the guest, whose clock and the sound device's never go quite alike.
#[derive(Default)]
pub(super) struct Pace {
    is_flowing: AtomicBool,
    /// What a cycle leaves in the ring, evened out over the last ones.
    left: AtomicUsize,
}

impl Pace {
    /// Fills one cycle. The sound starts once there is a little more than the cycle, and after it has run
    /// dry it waits for that again, so a guest that is late is heard as one gap and not as many. A ring that
    /// slowly empties or fills is met with a frame less or more in a cycle, which can't be heard.
    pub(super) fn fill(&self, ring: &Ring, samples: &mut [u8]) {
        let frames = samples.len() / FRAME_BYTES;
        let wanted = frames + SPARE_FRAMES;
        let mut waiting = ring.waiting();
        if waiting > wanted + MOST_AHEAD {
            ring.skip(waiting - wanted);
            waiting = wanted;
        }
        if !self.is_flowing.load(Ordering::Relaxed) && waiting >= wanted {
            self.is_flowing.store(true, Ordering::Relaxed);
            self.left.store(SPARE_FRAMES * EVENED_OVER, Ordering::Relaxed);
        }
        if !self.is_flowing.load(Ordering::Relaxed) || waiting < frames + 1 {
            let got = if self.is_flowing.swap(false, Ordering::Relaxed) { ring.read(samples) } else { 0 };
            samples[got * FRAME_BYTES..].fill(0);
            return;
        }
        let sum = self.left.load(Ordering::Relaxed);
        let left = sum / EVENED_OVER;
        self.left.store(sum - left + (waiting - frames), Ordering::Relaxed);
        let count = match left {
            _ if frames < SHORTEST_STRETCH => frames,
            0..LEAST_SPARE => frames - 1,
            LEAST_SPARE..=MOST_SPARE => frames,
            _ => frames + 1,
        };
        ring.read_as(samples, count);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frames(from: u32, count: u32) -> Vec<u8> {
        (from..from + count).flat_map(u32::to_ne_bytes).collect()
    }

    #[test]
    fn a_ring_gives_back_what_it_took_in_order_and_leaves_out_what_has_no_room() {
        let ring = Ring::new();
        let mut out = vec![0; 4000];
        for round in 0..50 {
            ring.write(&frames(round * 1000, 1000));
            assert_eq!(ring.read(&mut out), 1000);
            assert_eq!(out, frames(round * 1000, 1000), "round {round}");
        }
        ring.write(&frames(0, RING_FRAMES as u32 + 500));
        assert_eq!(ring.waiting(), RING_FRAMES);
        ring.skip(RING_FRAMES - 10);
        assert_eq!(ring.read(&mut out), 10);
        assert_eq!(out[..40], frames(RING_FRAMES as u32 - 10, 10));
    }

    #[test]
    fn a_cycle_waits_for_enough_and_leaves_out_what_is_late() {
        let (ring, pace) = (Ring::new(), Pace::default());
        let mut cycle = vec![1; 1024 * FRAME_BYTES];
        ring.write(&frames(1, 1024));
        pace.fill(&ring, &mut cycle);
        assert!(cycle.iter().all(|byte| *byte == 0), "not yet enough");
        ring.write(&frames(1025, SPARE_FRAMES as u32));
        pace.fill(&ring, &mut cycle);
        assert_eq!(cycle, frames(1, 1024));
        // Dry: what there is, then silence until there is enough again.
        pace.fill(&ring, &mut cycle);
        assert_eq!(cycle[..SPARE_FRAMES * FRAME_BYTES], frames(1025, SPARE_FRAMES as u32));
        assert!(cycle[SPARE_FRAMES * FRAME_BYTES..].iter().all(|byte| *byte == 0));
        ring.write(&frames(1, 1024));
        pace.fill(&ring, &mut cycle);
        assert!(cycle.iter().all(|byte| *byte == 0));
        // Far ahead: only the newest is kept.
        ring.write(&frames(1025, 12_000));
        pace.fill(&ring, &mut cycle);
        assert_eq!(cycle, frames(13_025 - (1024 + SPARE_FRAMES as u32), 1024));
    }

    /// A minute of a tone from a guest whose clock is off by so many parts in a million, in the
    /// uneven steps it comes in. Returns the largest step between two frames that are heard.
    fn largest_step(off_by: i64) -> i32 {
        const CYCLE: usize = 1024;
        let (ring, pace) = (Ring::new(), Pace::default());
        let mut cycle = vec![0; CYCLE * FRAME_BYTES];
        let (mut written, mut last, mut largest) = (0i64, None, 0);
        for at in 1..=(60 * RATE / CYCLE) as i64 {
            let due = at * CYCLE as i64 * (1_000_000 + off_by) / 1_000_000;
            // Up to 5 ms of it are late.
            let due = due - (at * 97) % 240;
            let samples = (written..due).flat_map(|at| {
                let sample = ((at as f64 / 100.0).sin() * 10_000.0) as i16;
                [sample.to_ne_bytes(), sample.to_ne_bytes()].concat()
            });
            ring.write(&samples.collect::<Vec<_>>());
            written = due;
            pace.fill(&ring, &mut cycle);
            for frame in cycle.as_chunks::<FRAME_BYTES>().0 {
                let sample = i32::from(i16::from_ne_bytes([frame[0], frame[1]]));
                if let Some(last) = last {
                    largest = largest.max(i32::abs(sample - last));
                }
                // Only from the first sound on, as it starts with silence.
                last = if last.is_some() || sample != 0 { Some(sample) } else { None };
            }
        }
        largest
    }

    #[test]
    fn a_guest_whose_clock_is_a_little_off_is_heard_without_a_gap() {
        for off_by in [0, 500, -500] {
            let largest = largest_step(off_by);
            assert!(largest <= 102, "{off_by} parts in a million: a step of {largest}");
        }
    }
}
