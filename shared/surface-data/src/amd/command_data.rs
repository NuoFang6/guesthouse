//! A graphics submission's private data: a short header, then a list of records, each with an
//! opcode and its own length.
//!
//! The guest computes all of it and the kernel driver only checks it, so the check refuses what
//! the kernel would and nothing is written back. The compute runtime's AQL and SDMA submissions
//! have no private data of this kind.

use super::adapter::SUBMISSION_CHECKSUM_VERSION;
use super::bytes::{dword, index_xor_sum, qword};

const HEADER_SIZE: usize = 8;
const CLIENT: usize = 0x00;
const RECORD_COUNT: usize = 0x04;
/// Client ids run from one to this. Two is the D3D runtime's.
const LAST_CLIENT: u32 = 10;
/// With no records and nothing past the header, this client id marks an empty submission. A client
/// in range may send no records as well, on the terms of [`check`].
const EMPTY_SUBMISSION_CLIENT: u32 = 0xAA;

// A record, by offset from its start.
const OPCODE: usize = 0x00;
/// Bytes in the record, these eight of opcode and length included.
const LENGTH: usize = 0x04;
const RECORD_HEADER_SIZE: usize = 8;

/// A user-mode DMA buffer.
const DMA_BUFFER: u32 = 0;
const DMA_BUFFER_LENGTH: u32 = 0x40;
/// The buffer's GPU address, which must be set.
const DMA_BUFFER_ADDRESS: usize = 0x18;
/// The buffer's length in bytes: what the guest wrote, not the room the buffer has.
const DMA_BUFFER_BYTES: usize = 0x08;
/// What the buffer is, a bit each.
const DMA_BUFFER_FLAGS: usize = 0x0C;
/// The buffer is for the compute engine, in a submission to the graphics engine: the two engines run
/// the submission together. A task shader's dispatch is sent this way.
const DMA_BUFFER_FOR_COMPUTE: u32 = 1 << 10;
/// An indirect buffer.
const INDIRECT_BUFFER: u32 = 1;
const INDIRECT_BUFFER_LENGTH: u32 = 0x40;
/// Address mappings to change along with the submission.
const MAPPING_UPDATE: u32 = 3;
/// A size field inside the record, which must be [`MAPPING_UPDATE_INNER_SIZE`].
const MAPPING_UPDATE_INNER: usize = 0x08;
const MAPPING_UPDATE_INNER_SIZE: u32 = 0x40;
const MAPPING_UPDATE_COUNT: usize = 0x30;
const MAPPING_UPDATE_FIXED: u32 = 0x34;
/// Bytes per mapping.
const MAPPING_UPDATE_ENTRY: u32 = 20;
/// WDDM 2 command information.
const WDDM2_INFO: u32 = 4;
const WDDM2_INFO_LENGTH: u32 = 0x48;
/// The guest's checksum of the submission.
const CHECKSUM: u32 = 5;
const CHECKSUM_LENGTH: u32 = 0x40;
/// The guest's [`index_xor_sum`]. A zero fails the submission, whatever the version.
const CHECKSUM_VALUE: usize = 0x08;
/// Bytes the version-0 sum covers past the record's own [`CHECKSUM_LENGTH`], from the record's
/// start. The sum runs over a quarter of that many bytes plus [`CHECKSUM_LENGTH`], in dwords.
const CHECKSUM_COVERED: usize = 0x0C;
const CHECKSUM_VERSION: usize = 0x10;
/// A version 0 sum is over the submission's own bytes from the record on. One of version 1 is over
/// other data, and only has to be nonzero.
const CHECKSUM_OVER_BYTES: u32 = 0;
/// Work for several engines at once.
const GANG: u32 = 6;
const GANG_VERSION: usize = 0x08;
const GANG_VERSIONS: std::ops::RangeInclusive<u32> = 1..=2;
const GANG_COUNT: usize = 0x10;
/// The record's length with one member, and the length each further member adds.
const GANG_FIRST_LENGTH: u32 = 0x28;
const GANG_MEMBER: u32 = 0x10;
/// Tracking information from the user-mode driver.
const TRACKING: u32 = 8;
const TRACKING_LENGTH: u32 = 0x20;
/// Of any length.
const UNCHECKED: u32 = 9;

/// Why the kernel driver would refuse this submission, for the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Refused(pub &'static str);

/// What a valid submission holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Submission {
    pub client: u32,
    pub opcodes: Vec<u32>,
}

fn check_record(record: &[u8], opcode: u32) -> Result<(), Refused> {
    let length = record.len() as u32;
    let field = |at: usize| dword(record, at).ok_or(Refused("a record is too short for its fields"));
    let exact =
        |wanted: u32| if length == wanted { Ok(()) } else { Err(Refused("a record has the wrong length")) };
    match opcode {
        DMA_BUFFER => {
            exact(DMA_BUFFER_LENGTH)?;
            if qword(record, DMA_BUFFER_ADDRESS).ok_or(Refused("a record is too short for its fields"))? == 0
            {
                return Err(Refused("a DMA buffer has no address"));
            }
            Ok(())
        }
        INDIRECT_BUFFER => exact(INDIRECT_BUFFER_LENGTH),
        MAPPING_UPDATE => {
            if field(MAPPING_UPDATE_INNER)? != MAPPING_UPDATE_INNER_SIZE {
                return Err(Refused("a mapping update has the wrong inner size"));
            }
            let count = field(MAPPING_UPDATE_COUNT)?;
            let wanted = count
                .checked_mul(MAPPING_UPDATE_ENTRY)
                .and_then(|bytes| bytes.checked_add(MAPPING_UPDATE_FIXED));
            exact(wanted.ok_or(Refused("a record has the wrong length"))?)
        }
        WDDM2_INFO => exact(WDDM2_INFO_LENGTH),
        CHECKSUM => {
            exact(CHECKSUM_LENGTH)?;
            if field(CHECKSUM_VERSION)? > SUBMISSION_CHECKSUM_VERSION {
                return Err(Refused("the checksum version is unknown"));
            }
            Ok(())
        }
        GANG => {
            if !GANG_VERSIONS.contains(&field(GANG_VERSION)?) {
                return Err(Refused("the gang version is unknown"));
            }
            let count = field(GANG_COUNT)?;
            if count == 0 {
                return Err(Refused("a gang has no members"));
            }
            let wanted =
                (count - 1).checked_mul(GANG_MEMBER).and_then(|bytes| bytes.checked_add(GANG_FIRST_LENGTH));
            exact(wanted.ok_or(Refused("a record has the wrong length"))?)
        }
        TRACKING => exact(TRACKING_LENGTH),
        UNCHECKED => Ok(()),
        _ => Err(Refused("the opcode is unknown")),
    }
}

/// Checks a checksum record: a zero sum fails, and a version-0 sum is summed. `rest` is the submission from the checksum record to its end, and
/// the record itself has been checked.
fn check_sum(rest: &[u8]) -> Result<(), Refused> {
    let field = |at: usize| dword(rest, at).expect("inside a checked record");
    let stored = field(CHECKSUM_VALUE);
    if stored == 0 {
        return Err(Refused("the checksum is zero"));
    }
    if field(CHECKSUM_VERSION) != CHECKSUM_OVER_BYTES {
        return Ok(());
    }
    let covered = (field(CHECKSUM_COVERED) as usize).checked_add(CHECKSUM_LENGTH as usize);
    let covered = covered.filter(|&covered| covered <= rest.len());
    let covered = covered.ok_or(Refused("the checksum covers more than was sent"))?;
    if index_xor_sum(rest, covered / 4, CHECKSUM_VALUE) != stored {
        return Err(Refused("the checksum doesn't match"));
    }
    Ok(())
}

/// A command buffer a submission runs: its GPU address and its length in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandBuffer {
    pub address: u64,
    pub bytes: u32,
    /// For the compute engine, to run along with the submission's other buffers.
    pub compute: bool,
}

/// The command buffers a submission's DMA buffer records name, in order. The data must have passed
/// [`check`].
pub fn command_buffers(data: &[u8]) -> Vec<CommandBuffer> {
    let count = dword(data, RECORD_COUNT).unwrap_or(0);
    let mut buffers = Vec::new();
    let mut at = HEADER_SIZE;
    for _ in 0..count {
        let (Some(opcode), Some(length)) = (dword(data, at + OPCODE), dword(data, at + LENGTH)) else {
            break;
        };
        if opcode == DMA_BUFFER {
            let address = qword(data, at + DMA_BUFFER_ADDRESS).unwrap_or(0);
            let bytes = dword(data, at + DMA_BUFFER_BYTES).unwrap_or(0);
            let compute = dword(data, at + DMA_BUFFER_FLAGS).unwrap_or(0) & DMA_BUFFER_FOR_COMPUTE != 0;
            if address != 0 && bytes != 0 {
                buffers.push(CommandBuffer { address, bytes, compute });
            }
        }
        at += length as usize;
    }
    buffers
}

/// Counts of a submission's mappings and of its bytes in records 9, for the caller.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Unread {
    /// Address mappings, in all records that change them.
    pub mappings: u32,
    /// Bytes in all records with opcode 9.
    pub bytes: usize,
}

/// The data must have passed [`check`].
pub fn unread(data: &[u8]) -> Unread {
    let mut unread = Unread::default();
    let mut at = HEADER_SIZE;
    for _ in 0..dword(data, RECORD_COUNT).unwrap_or(0) {
        let (Some(opcode), Some(length)) = (dword(data, at + OPCODE), dword(data, at + LENGTH)) else {
            break;
        };
        match opcode {
            MAPPING_UPDATE => {
                let mappings = dword(data, at + MAPPING_UPDATE_COUNT).unwrap_or(0);
                unread.mappings = unread.mappings.saturating_add(mappings);
            }
            UNCHECKED => unread.bytes = unread.bytes.saturating_add(length as usize),
            _ => {}
        }
        at += length as usize;
    }
    unread
}

/// Checks a submission's private data as the kernel driver would. `dma_buffer` is the GPU address of
/// the DMA buffer the submission message names, or zero for none or when it isn't known.
///
/// A submission with no records is taken from any client in range when it names no DMA buffer and
/// has nothing past its header, as AMD's kernel driver takes it: a zero count fails only with a DMA
/// buffer, and the records then have to end exactly where the private data does. AMD's Vulkan driver
/// sends these, client 9, for a vkQueueSubmit with no command buffers and for an acquire that signals
/// only a fence. Nothing runs; the fence is completed as for any work that doesn't reach the GPU.
pub fn check(data: &[u8], dma_buffer: u64) -> Result<Submission, Refused> {
    let header = |at: usize| dword(data, at).ok_or(Refused("the header is cut short"));
    let client = header(CLIENT)?;
    let count = header(RECORD_COUNT)?;
    if client == EMPTY_SUBMISSION_CLIENT && count == 0 && data.len() == HEADER_SIZE {
        return Ok(Submission { client, opcodes: Vec::new() });
    }
    if !(1..=LAST_CLIENT).contains(&client) {
        return Err(Refused("the client id is out of range"));
    }
    if count == 0 {
        if dma_buffer != 0 {
            return Err(Refused("there are no records for the DMA buffer it names"));
        }
        if data.len() != HEADER_SIZE {
            return Err(Refused("there are no records, and bytes past the header"));
        }
        return Ok(Submission { client, opcodes: Vec::new() });
    }
    let mut opcodes = Vec::new();
    let mut at = HEADER_SIZE;
    for _ in 0..count {
        let field = |offset: usize| dword(data, at + offset).ok_or(Refused("a record runs past the end"));
        let opcode = field(OPCODE)?;
        let length = field(LENGTH)? as usize;
        let end = at.checked_add(length).filter(|&end| length >= RECORD_HEADER_SIZE && end <= data.len());
        let end = end.ok_or(Refused("a record runs past the end"))?;
        check_record(&data[at..end], opcode)?;
        if opcode == CHECKSUM {
            check_sum(&data[at..])?;
        }
        opcodes.push(opcode);
        at = end;
    }
    Ok(Submission { client, opcodes })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::amd::bytes::{put_dword, put_qword};

    fn record(opcode: u32, length: u32) -> Vec<u8> {
        let mut data = vec![0u8; length as usize];
        put_dword(&mut data, OPCODE, opcode);
        put_dword(&mut data, LENGTH, length);
        data
    }

    fn checksum() -> Vec<u8> {
        let mut data = record(CHECKSUM, CHECKSUM_LENGTH);
        put_dword(&mut data, CHECKSUM_VERSION, 1);
        put_dword(&mut data, CHECKSUM_VALUE, 0x1234);
        data
    }

    /// A submission led by a version-0 checksum over itself and every record after it.
    fn summed(client: u32, records: &[Vec<u8>]) -> Vec<u8> {
        let mut first = record(CHECKSUM, CHECKSUM_LENGTH);
        let after: usize = records.iter().map(Vec::len).sum();
        put_dword(&mut first, CHECKSUM_COVERED, after as u32);
        let mut all = vec![first];
        all.extend_from_slice(records);
        let mut data = submission(client, &all);
        let sum = index_xor_sum(&data[HEADER_SIZE..], (CHECKSUM_LENGTH as usize + after) / 4, CHECKSUM_VALUE);
        put_dword(&mut data, HEADER_SIZE + CHECKSUM_VALUE, sum);
        data
    }

    fn dma_buffer(address: u64) -> Vec<u8> {
        let mut data = record(DMA_BUFFER, DMA_BUFFER_LENGTH);
        put_qword(&mut data, DMA_BUFFER_ADDRESS, address);
        data
    }

    fn gang(count: u32) -> Vec<u8> {
        let mut data = record(GANG, GANG_FIRST_LENGTH + count.saturating_sub(1) * GANG_MEMBER);
        put_dword(&mut data, GANG_VERSION, 2);
        put_dword(&mut data, GANG_COUNT, count);
        data
    }

    fn mapping_update(count: u32) -> Vec<u8> {
        let mut data = record(MAPPING_UPDATE, MAPPING_UPDATE_FIXED + count * MAPPING_UPDATE_ENTRY);
        put_dword(&mut data, MAPPING_UPDATE_INNER, MAPPING_UPDATE_INNER_SIZE);
        put_dword(&mut data, MAPPING_UPDATE_COUNT, count);
        data
    }

    fn submission(client: u32, records: &[Vec<u8>]) -> Vec<u8> {
        let mut data = vec![0u8; HEADER_SIZE];
        put_dword(&mut data, CLIENT, client);
        put_dword(&mut data, RECORD_COUNT, records.len() as u32);
        records.iter().for_each(|record| data.extend_from_slice(record));
        data
    }

    fn refused(data: &[u8]) -> &'static str {
        check(data, 0).unwrap_err().0
    }

    fn sized_dma_buffer(address: u64, bytes: u32) -> Vec<u8> {
        let mut data = dma_buffer(address);
        put_dword(&mut data, DMA_BUFFER_BYTES, bytes);
        data
    }

    #[test]
    fn a_buffer_for_the_compute_engine_is_told_apart() {
        let mut for_compute = sized_dma_buffer(0x3_0000, 0x120);
        put_dword(&mut for_compute, DMA_BUFFER_FLAGS, DMA_BUFFER_FOR_COMPUTE | 4);
        let mut own = sized_dma_buffer(0x2_0000, 0x40);
        put_dword(&mut own, DMA_BUFFER_FLAGS, 4);
        let buffers = command_buffers(&submission(9, &[own, for_compute]));
        let compute: Vec<bool> = buffers.iter().map(|buffer| buffer.compute).collect();
        assert_eq!(compute, [false, true]);
    }

    #[test]
    fn the_command_buffers_are_the_dma_buffer_records_in_order() {
        let records = [
            checksum(),
            sized_dma_buffer(0x2_0000, 0x40),
            record(INDIRECT_BUFFER, 0x40),
            sized_dma_buffer(0x1_0000, 0x1C),
        ];
        let buffers = command_buffers(&submission(1, &records));
        let expected = [
            CommandBuffer { address: 0x2_0000, bytes: 0x40, compute: false },
            CommandBuffer { address: 0x1_0000, bytes: 0x1C, compute: false },
        ];
        assert_eq!(buffers, expected);
    }

    #[test]
    fn an_empty_dma_buffer_runs_nothing() {
        let buffers = command_buffers(&submission(1, &[sized_dma_buffer(0x2_0000, 0), dma_buffer(0)]));
        assert!(buffers.is_empty());
    }

    #[test]
    fn a_usual_submission_is_taken() {
        let records =
            [checksum(), dma_buffer(0x1_0000), record(INDIRECT_BUFFER, 0x40), record(WDDM2_INFO, 0x48)];
        let submission = check(&submission(1, &records), 0).unwrap();
        assert_eq!(submission.opcodes, [CHECKSUM, DMA_BUFFER, INDIRECT_BUFFER, WDDM2_INFO]);
    }

    #[test]
    fn a_version_0_checksum_is_checked_over_the_records_it_covers() {
        let data = summed(2, &[dma_buffer(0x1_0000), record(INDIRECT_BUFFER, 0x40)]);
        assert!(check(&data, 0).is_ok());
        let mut changed = data.clone();
        let last = changed.len() - 4;
        changed[last] ^= 1;
        assert_eq!(refused(&changed), "the checksum doesn't match");
        let mut too_far = data;
        let covered = dword(&too_far, HEADER_SIZE + CHECKSUM_COVERED).unwrap();
        put_dword(&mut too_far, HEADER_SIZE + CHECKSUM_COVERED, covered + 4);
        assert_eq!(refused(&too_far), "the checksum covers more than was sent");
    }

    #[test]
    fn a_zero_checksum_fails_and_a_version_1_one_is_not_summed() {
        let mut zero = summed(2, &[dma_buffer(0x1_0000)]);
        put_dword(&mut zero, HEADER_SIZE + CHECKSUM_VALUE, 0);
        assert_eq!(refused(&zero), "the checksum is zero");
        let mut gathered = summed(2, &[dma_buffer(0x1_0000)]);
        put_dword(&mut gathered, HEADER_SIZE + CHECKSUM_VERSION, 1);
        assert!(check(&gathered, 0).is_ok());
        put_dword(&mut gathered, HEADER_SIZE + CHECKSUM_VALUE, 0);
        assert_eq!(refused(&gathered), "the checksum is zero");
    }

    #[test]
    fn a_version_0_sum_covers_the_records_length_plus_its_own_as_dwords() {
        // 8 bytes after the record: (0x40 + 8) / 4 = 18 dwords, the last two being the next record's.
        let data = summed(2, &[record(UNCHECKED, 8)]);
        let mut changed = data.clone();
        let last = changed.len() - 1;
        changed[last] ^= 1;
        assert_eq!(refused(&changed), "the checksum doesn't match");
        // A byte past the covered length changes nothing.
        let mut past = summed(2, &[record(UNCHECKED, 8), record(UNCHECKED, 12)]);
        put_dword(&mut past, HEADER_SIZE + CHECKSUM_COVERED, 8);
        let sum = index_xor_sum(&past[HEADER_SIZE..], (CHECKSUM_LENGTH as usize + 8) / 4, CHECKSUM_VALUE);
        put_dword(&mut past, HEADER_SIZE + CHECKSUM_VALUE, sum);
        let tail = past.len() - 1;
        past[tail] ^= 1;
        assert!(check(&past, 0).is_ok());
    }

    #[test]
    fn the_checksum_version_is_bounded_by_what_the_adapter_block_publishes() {
        let mut newest = checksum();
        put_dword(&mut newest, CHECKSUM_VERSION, SUBMISSION_CHECKSUM_VERSION);
        assert!(check(&submission(1, &[newest.clone()]), 0).is_ok());
        put_dword(&mut newest, CHECKSUM_VERSION, SUBMISSION_CHECKSUM_VERSION + 1);
        assert_eq!(refused(&submission(1, &[newest])), "the checksum version is unknown");
    }

    #[test]
    fn a_mapping_update_takes_twenty_bytes_a_mapping() {
        assert_eq!(mapping_update(2).len(), 0x34 + 2 * 20);
        assert!(check(&submission(1, &[mapping_update(2)]), 0).is_ok());
        // Four bytes a mapping are refused.
        let mut narrow = record(MAPPING_UPDATE, 0x34 + 2 * 4);
        put_dword(&mut narrow, MAPPING_UPDATE_INNER, MAPPING_UPDATE_INNER_SIZE);
        put_dword(&mut narrow, MAPPING_UPDATE_COUNT, 2);
        assert_eq!(refused(&submission(1, &[narrow])), "a record has the wrong length");
    }

    #[test]
    fn mappings_and_bytes_in_records_9_are_counted_over_all_records() {
        let records = [mapping_update(3), record(UNCHECKED, 0x18), mapping_update(2), record(UNCHECKED, 8)];
        let data = submission(1, &records);
        assert!(check(&data, 0).is_ok());
        assert_eq!(unread(&data), Unread { mappings: 5, bytes: 0x20 });
        assert_eq!(unread(&submission(1, &[checksum(), dma_buffer(1)])), Unread::default());
        assert_eq!(unread(&[]), Unread::default());
    }

    #[test]
    fn every_known_record_is_taken() {
        let records = [
            checksum(),
            mapping_update(3),
            gang(1),
            gang(4),
            record(TRACKING, TRACKING_LENGTH),
            record(UNCHECKED, 0x18),
        ];
        assert!(check(&submission(10, &records), 0).is_ok());
    }

    #[test]
    fn the_empty_marker_is_taken_only_alone() {
        assert!(check(&submission(EMPTY_SUBMISSION_CLIENT, &[]), 0).unwrap().opcodes.is_empty());
        let mut padded = submission(EMPTY_SUBMISSION_CLIENT, &[]);
        padded.extend_from_slice(&[0; 4]);
        assert_eq!(refused(&padded), "the client id is out of range");
    }

    #[test]
    fn a_client_may_send_no_records_when_it_names_no_dma_buffer() {
        // AMD's Vulkan driver, client 9: an empty vkQueueSubmit, or an acquire with only a fence.
        for client in [1, 9, 10] {
            assert!(check(&submission(client, &[]), 0).unwrap().opcodes.is_empty());
        }
        assert_eq!(
            check(&submission(9, &[]), 0x4_0000_0000).unwrap_err().0,
            "there are no records for the DMA buffer it names"
        );
        let mut padded = submission(9, &[]);
        padded.extend_from_slice(&[0; 4]);
        assert_eq!(refused(&padded), "there are no records, and bytes past the header");
    }

    #[test]
    fn a_bad_header_is_refused() {
        assert_eq!(refused(&[1, 0, 0]), "the header is cut short");
        assert_eq!(refused(&submission(0, &[checksum()])), "the client id is out of range");
        assert_eq!(refused(&submission(11, &[checksum()])), "the client id is out of range");
        assert_eq!(refused(&submission(11, &[])), "the client id is out of range");
    }

    #[test]
    fn unknown_and_unused_opcodes_are_refused() {
        for opcode in [2, 7, 10, u32::MAX] {
            assert_eq!(refused(&submission(1, &[record(opcode, 0x10)])), "the opcode is unknown");
        }
    }

    #[test]
    fn records_must_have_their_lengths() {
        assert_eq!(refused(&submission(1, &[record(CHECKSUM, 0x48)])), "a record has the wrong length");
        assert_eq!(refused(&submission(1, &[record(TRACKING, 0x28)])), "a record has the wrong length");
        let mut short_gang = gang(3);
        short_gang.truncate(short_gang.len() - GANG_MEMBER as usize);
        let length = short_gang.len() as u32;
        put_dword(&mut short_gang, LENGTH, length);
        assert_eq!(refused(&submission(1, &[short_gang])), "a record has the wrong length");
        let mut long_update = mapping_update(1);
        put_dword(&mut long_update, MAPPING_UPDATE_COUNT, 2);
        assert_eq!(refused(&submission(1, &[long_update])), "a record has the wrong length");
    }

    #[test]
    fn record_fields_are_checked() {
        assert_eq!(refused(&submission(1, &[dma_buffer(0)])), "a DMA buffer has no address");
        assert!(check(&submission(1, &[dma_buffer(1 << 40)]), 0).is_ok());
        let mut version = checksum();
        put_dword(&mut version, CHECKSUM_VERSION, 2);
        assert_eq!(refused(&submission(1, &[version])), "the checksum version is unknown");
        let mut gang_version = gang(1);
        put_dword(&mut gang_version, GANG_VERSION, 3);
        assert_eq!(refused(&submission(1, &[gang_version])), "the gang version is unknown");
        let mut no_members = gang(1);
        put_dword(&mut no_members, GANG_COUNT, 0);
        assert_eq!(refused(&submission(1, &[no_members])), "a gang has no members");
        let mut inner = mapping_update(0);
        put_dword(&mut inner, MAPPING_UPDATE_INNER, 0x20);
        assert_eq!(refused(&submission(1, &[inner])), "a mapping update has the wrong inner size");
    }

    #[test]
    fn records_can_not_run_past_the_end_or_loop() {
        let mut data = submission(1, &[checksum()]);
        put_dword(&mut data, RECORD_COUNT, 2);
        assert_eq!(refused(&data), "a record runs past the end");
        let mut zero_length = submission(1, &[record(UNCHECKED, 0x10)]);
        put_dword(&mut zero_length, HEADER_SIZE + LENGTH, 0);
        assert_eq!(refused(&zero_length), "a record runs past the end");
        let mut huge = submission(1, &[record(UNCHECKED, 0x10)]);
        put_dword(&mut huge, HEADER_SIZE + LENGTH, u32::MAX);
        assert_eq!(refused(&huge), "a record runs past the end");
    }

    #[test]
    fn a_record_too_short_for_its_fields_is_refused_not_read_past() {
        let mut update = record(MAPPING_UPDATE, 0x10);
        put_dword(&mut update, MAPPING_UPDATE_INNER, MAPPING_UPDATE_INNER_SIZE);
        assert_eq!(refused(&submission(1, &[update])), "a record is too short for its fields");
        let mut gang = record(GANG, 0x10);
        put_dword(&mut gang, GANG_VERSION, 1);
        assert_eq!(refused(&submission(1, &[gang])), "a record is too short for its fields");
        assert_eq!(refused(&submission(1, &[record(DMA_BUFFER, 0x10)])), "a record has the wrong length");
    }
}
