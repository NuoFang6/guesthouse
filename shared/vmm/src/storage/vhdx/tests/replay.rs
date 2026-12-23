// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What of a log is replayed.

use super::super::bits::{PAGE, checksum};
use super::super::log::{self, Replay, Writer};
use super::*;

const LONG: u64 = 1 << 30;
const PLACE: std::ops::Range<u64> = M as u64..2 * M as u64;
/// An entry with one page is two pages long.
const ENTRY: usize = 2 * PAGE;

/// Three entries, each of which changes a page of its own.
fn three() -> (Vec<u8>, bits::Guid) {
    let mut writer = Writer::new(PLACE).unwrap();
    let mut log = vec![0; M];
    for number in 0..3 {
        let to = (8 * M + number * PAGE) as u64;
        let (at, entry) = writer.entry(&[(to, [number as u8 + 1; PAGE])], LONG);
        assert_eq!((at, entry.len()), ((M + number * ENTRY) as u64, ENTRY));
        log[number * ENTRY..][..ENTRY].copy_from_slice(&entry);
    }
    (log, writer.guid)
}

fn seal(log: &mut [u8], number: usize) {
    let entry = &mut log[number * ENTRY..][..ENTRY];
    let sum = checksum(entry, 4);
    entry[4..8].copy_from_slice(&sum.to_le_bytes());
}

/// Which of the pages it changes, by what is in them.
fn replayed(log: &[u8], guid: bits::Guid) -> Vec<u8> {
    let Replay { pages, .. } = log::read(log, guid, LONG, &PLACE).unwrap();
    pages
        .values()
        .inspect(|page| assert!(page.iter().all(|byte| *byte == page[0])))
        .map(|page| page[0])
        .collect()
}

/// The newest entry names the oldest that is still needed. What is before that was in its place already, and may
/// have been changed since.
#[test]
fn a_log_is_replayed_from_the_entry_on_that_the_newest_one_names() {
    let (log, guid) = three();
    assert_eq!(replayed(&log, guid), [3], "each of ours names itself");
    for (first, wanted) in [(0, &[1, 2, 3][..]), (1, &[2, 3]), (2, &[3])] {
        let mut log = log.clone();
        log[2 * ENTRY + 12..][..4].copy_from_slice(&((first * ENTRY) as u32).to_le_bytes());
        seal(&mut log, 2);
        assert_eq!(replayed(&log, guid), wanted);
    }
    // What it needs is gone, so the entry before it counts.
    let mut lost = log;
    lost[2 * ENTRY + 12..][..4].copy_from_slice(&(100 * PAGE as u32).to_le_bytes());
    seal(&mut lost, 2);
    assert!(log::read(&lost, guid, LONG, &PLACE).is_err(), "no entry is left that stands by itself");
}

/// Each page has the number of its entry at its start and at its end.
#[test]
fn an_entry_with_a_page_of_another_one_is_not_replayed() {
    let (log, guid) = three();
    for at in [ENTRY - 4, PAGE + 4, PAGE, 64 + 24] {
        let mut log = log.clone();
        log[2 * ENTRY + at] ^= 1;
        seal(&mut log, 2);
        assert_eq!(replayed(&log, guid), [2], "changed at {at}");
    }
}
