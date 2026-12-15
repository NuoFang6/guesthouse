//! The driver's record of a drawing program (`guest/drivers/windows-pvg/kosm_monitor_feed.h`), read from a copy
//! of its bytes: the head, the notes, and the ring of the times at which pictures were shown. The
//! `Reader` follows one record from look to look and hands out the frame times that are new.

use super::model::{Api, FeedFacts, Machine, Note, NoteKind};

pub const MAGIC: u32 = 0x4445_464b;
pub const SIZE: usize = 10496;
/// The head's bytes: everything before the notes.
pub const HEAD: usize = 256;
const RING_AT: usize = 2304;
const NOTES_AT: usize = 256;
const NOTE_SIZE: usize = 64;
const FRAMES_AT: usize = 128;
/// The record's API numbers, 1 to this.
pub const API_LAST: u32 = 5;

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().expect("four bytes"))
}

fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().expect("eight bytes"))
}

/// A field of text: up to its first 0, what prints.
fn text_at(bytes: &[u8], at: usize, room: usize) -> String {
    let field = &bytes[at..at + room];
    let end = field.iter().position(|b| *b == 0).unwrap_or(room);
    field[..end].iter().filter(|b| (0x20..0x7f).contains(*b)).map(|b| char::from(*b)).collect()
}

pub fn api_of(number: u32) -> Option<Api> {
    Some(match number {
        1 => Api::Vulkan,
        2 => Api::Direct3D11,
        3 => Api::Direct3D12,
        4 => Api::OpenGl,
        5 => Api::Direct3D9,
        _ => return None,
    })
}

/// The pictures counted in a record's head.
pub fn frames_of(head: &[u8]) -> Option<u64> {
    (head.len() >= HEAD && u32_at(head, 0) == MAGIC).then(|| u64_at(head, FRAMES_AT))
}

/// A copy of a record, as far as this reader knows its fields.
#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    pub pid: u32,
    pub facts: FeedFacts,
    pub clock_hz: u64,
    ring: Vec<u64>,
}

impl Record {
    /// `None` for bytes that are no whole record of a version this reader knows.
    pub fn parse(bytes: &[u8]) -> Option<Record> {
        if bytes.len() < SIZE || u32_at(bytes, 0) != MAGIC || u32_at(bytes, 4) == 0 {
            return None;
        }
        let ring_len = u32_at(bytes, 12) as usize;
        let notes_len = u32_at(bytes, 28) as usize;
        let clock_hz = u64_at(bytes, 32);
        if u32_at(bytes, 8) as usize > bytes.len()
            || ring_len == 0
            || RING_AT + ring_len * 8 > bytes.len()
            || NOTES_AT + notes_len * NOTE_SIZE > RING_AT
            || clock_hz == 0
        {
            return None;
        }
        let machine = match u32_at(bytes, 24) {
            2 if cfg!(not(target_arch = "x86_64")) => Machine::X86_64,
            3 => Machine::X86,
            4 => Machine::Arm64Ec,
            _ => Machine::Native,
        };
        let notes = (0..(u32_at(bytes, 124) as usize).min(notes_len))
            .filter_map(|i| {
                let at = NOTES_AT + i * NOTE_SIZE;
                let kind = match u32_at(bytes, at) {
                    1 => NoteKind::Unimplemented,
                    2 => NoteKind::Refused,
                    3 => NoteKind::Fallback,
                    _ => return None,
                };
                Some(Note { kind, name: text_at(bytes, at + 8, 56), count: u32_at(bytes, at + 4) })
            })
            .collect();
        Some(Record {
            pid: u32_at(bytes, 16),
            facts: FeedFacts {
                api: api_of(u32_at(bytes, 20))?,
                driver: text_at(bytes, 48, 32),
                detail: text_at(bytes, 80, 32),
                machine,
                width: u32_at(bytes, 112),
                height: u32_at(bytes, 116),
                frames: u64_at(bytes, FRAMES_AT),
                notes,
            },
            clock_hz,
            ring: (0..ring_len).map(|i| u64_at(bytes, RING_AT + i * 8)).collect(),
        })
    }

    /// The time picture `n` was shown at, in the record's ticks.
    fn shown(&self, n: u64) -> u64 {
        self.ring[(n % self.ring.len() as u64) as usize]
    }
}

/// What a look at a record brought.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Fresh {
    /// Milliseconds between pictures shown since the last look, oldest first, and how long before
    /// the newest picture each of them ended, in milliseconds.
    pub times_ms: Vec<(f32, f32)>,
    /// Pictures shown since the last look that could not be timed.
    pub missed: u64,
}

/// Follows one record from look to look.
#[derive(Clone, Debug, Default)]
pub struct Reader {
    /// The pictures counted at the last look, and the time of the last one.
    seen: Option<(u64, u64)>,
}

impl Reader {
    /// The frame times since the last look. `before` and `after` are the record's counts of
    /// pictures read just before and just after `record`'s bytes were copied: what the driver wrote
    /// meanwhile may be half in the copy, so only the pictures both counts vouch for are taken.
    pub fn take(&mut self, record: &Record, before: u64, after: u64) -> Fresh {
        let ring = record.ring.len() as u64;
        // Pictures below `whole_from` may have been written over while the copy was made.
        let whole_from = (after + 1).saturating_sub(ring);
        let mut fresh = Fresh::default();
        let (mut next, mut last) = match self.seen {
            // The count went back: another process's record under the same name.
            Some((count, _)) if count > before => (before, None),
            Some((count, last)) => (count, Some(last)),
            // The first look takes no history: only what is shown from now on.
            None => (before, None),
        };
        if before == 0 {
            self.seen = None;
            return fresh;
        }
        if next < whole_from {
            fresh.missed = whole_from - next;
            next = whole_from;
            last = None;
        }
        if last.is_none() && next > whole_from && next > 0 {
            last = Some(record.shown(next - 1));
        }
        let newest = record.shown(before - 1);
        let ms = |ticks: u64| (ticks as f64 * 1000.0 / record.clock_hz as f64) as f32;
        for n in next..before {
            let at = record.shown(n);
            if let Some(earlier) = last {
                // A time that runs backwards is a slot written while it was copied.
                if at >= earlier && newest >= at {
                    fresh.times_ms.push((ms(at - earlier), ms(newest - at)));
                } else {
                    fresh.missed += 1;
                }
            }
            last = Some(at);
        }
        self.seen = Some((before, newest));
        fresh
    }
}

/// A record's bytes for tests here and in the collector: `shown` are the times of all pictures so
/// far, in nanoseconds.
#[cfg(test)]
pub fn record_bytes(pid: u32, api: u32, shown: &[u64]) -> Vec<u8> {
    let mut bytes = vec![0u8; SIZE];
    let mut put32 = |at: usize, value: u32| bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
    put32(0, MAGIC);
    put32(4, 1);
    put32(8, SIZE as u32);
    put32(12, 1024);
    put32(16, pid);
    put32(20, api);
    put32(24, 1);
    put32(28, 32);
    put32(112, 1280);
    put32(116, 720);
    bytes[32..40].copy_from_slice(&1_000_000_000u64.to_le_bytes());
    bytes[48..58].copy_from_slice(b"test 1.2.3");
    bytes[FRAMES_AT..FRAMES_AT + 8].copy_from_slice(&(shown.len() as u64).to_le_bytes());
    for (n, at) in shown.iter().enumerate() {
        let slot = RING_AT + (n % 1024) * 8;
        bytes[slot..slot + 8].copy_from_slice(&at.to_le_bytes());
    }
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;

    fn look(reader: &mut Reader, shown: &[u64]) -> Fresh {
        let record = Record::parse(&record_bytes(7, 3, shown)).unwrap();
        reader.take(&record, shown.len() as u64, shown.len() as u64)
    }

    #[test]
    fn a_record_parses() {
        let mut bytes = record_bytes(7, 3, &[MS, 2 * MS]);
        bytes[124] = 1;
        bytes[256] = 2;
        bytes[260] = 9;
        bytes[264..272].copy_from_slice(b"CopyTile");
        let record = Record::parse(&bytes).unwrap();
        assert_eq!(record.pid, 7);
        assert_eq!(record.facts.api, Api::Direct3D12);
        assert_eq!(record.facts.driver, "test 1.2.3");
        assert_eq!((record.facts.width, record.facts.height, record.facts.frames), (1280, 720, 2));
        assert_eq!(
            record.facts.notes,
            vec![Note { kind: NoteKind::Refused, name: "CopyTile".into(), count: 9 }]
        );
        assert_eq!(frames_of(&bytes[..HEAD]), Some(2));
        assert!(Record::parse(&bytes[..SIZE - 1]).is_none());
        bytes[0] = 0;
        assert!(Record::parse(&bytes).is_none());
        assert!(frames_of(&bytes[..HEAD]).is_none());
    }

    /// `tests/kosm/check-monitor-feed.sh` runs this on a record the drivers' own writer wrote.
    #[test]
    #[ignore = "needs the file tests/kosm/check-monitor-feed.sh makes"]
    fn the_drivers_writer_is_read() {
        let bytes = std::fs::read(std::env::var("KOSM_FEED_FILE").unwrap()).unwrap();
        let pid: u32 = std::env::var("KOSM_FEED_PID").unwrap().parse().unwrap();
        assert_eq!(bytes.len(), SIZE);
        let record = Record::parse(&bytes).unwrap();
        assert_eq!(record.pid, pid);
        assert_eq!(record.clock_hz, 1_000_000_000);
        let facts = &record.facts;
        assert_eq!(
            (facts.api, facts.driver.as_str(), facts.detail.as_str()),
            (Api::Vulkan, "check 1.2.3", "Vulkan 1.4")
        );
        assert_eq!((facts.width, facts.height, facts.frames), (1280, 720, 3));
        assert_eq!(
            facts.notes,
            vec![
                Note { kind: NoteKind::Unimplemented, name: "CreateSamplerFeedback".into(), count: 2 },
                Note { kind: NoteKind::Refused, name: "D3D12_FEATURE_OPTIONS7".into(), count: 1 },
            ]
        );
        let mut reader = Reader::default();
        assert_eq!(reader.take(&record, 1, 1), Fresh::default());
        let fresh = reader.take(&record, 3, 3);
        assert_eq!(fresh.times_ms, vec![(10.0, 30.0), (30.0, 0.0)]);
    }

    #[test]
    fn frame_times_follow_from_look_to_look() {
        let mut reader = Reader::default();
        let mut shown: Vec<u64> = (0..5).map(|n| n * 10 * MS).collect();
        // The first look is where the monitor begins.
        assert_eq!(look(&mut reader, &shown), Fresh::default());
        shown.extend([55 * MS, 65 * MS, 95 * MS]);
        let fresh = look(&mut reader, &shown);
        assert_eq!(fresh.missed, 0);
        let times: Vec<f32> = fresh.times_ms.iter().map(|(time, _)| *time).collect();
        assert_eq!(times, vec![15.0, 10.0, 30.0]);
        let ago: Vec<f32> = fresh.times_ms.iter().map(|(_, ago)| *ago).collect();
        assert_eq!(ago, vec![40.0, 30.0, 0.0]);
        // Nothing new, nothing taken.
        assert_eq!(look(&mut reader, &shown), Fresh::default());
    }

    #[test]
    fn a_ring_that_went_round_is_counted_as_missed() {
        let mut reader = Reader::default();
        let mut shown: Vec<u64> = vec![0, MS];
        look(&mut reader, &shown);
        shown.extend((2..3000).map(|n| n * MS));
        let fresh = look(&mut reader, &shown);
        // 3000 pictures, the ring holds the last 1024 of which the oldest may be half written.
        assert_eq!(fresh.missed, 3000 - 1023 - 2);
        assert_eq!(fresh.times_ms.len(), 1022);
        assert!(fresh.times_ms.iter().all(|(time, _)| *time == 1.0));
    }

    #[test]
    fn another_process_under_the_same_name_starts_over() {
        let mut reader = Reader::default();
        look(&mut reader, &[0, MS, 2 * MS, 3 * MS]);
        let fresh = look(&mut reader, &[100 * MS, 105 * MS]);
        assert_eq!(fresh, Fresh::default());
        let fresh = look(&mut reader, &[100 * MS, 105 * MS, 112 * MS]);
        assert_eq!(fresh.times_ms, vec![(7.0, 0.0)]);
    }
}
