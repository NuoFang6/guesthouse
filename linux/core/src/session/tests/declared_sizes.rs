use super::*;
use guesthouse_messages::wire::MAX_ANSWER_SIZE;

const TOO_MANY: u32 = MAX_ANSWER_SIZE as u32 + 1;

/// A message whose field at `at` asks for more than an answer can hold.
fn asking_too_much(command: Command, size: usize, at: usize) -> Vec<u8> {
    let mut request = message(command, size);
    set_u32(&mut request, at, TOO_MANY);
    request
}

#[test]
fn a_size_past_the_most_an_answer_can_hold_is_refused() {
    let requests = [
        ("adapter query", asking_too_much(Command::QueryAdapter, 0x30, HEADER_SIZE + 4)),
        ("caps", asking_too_much(Command::QueryDriverCaps, 0x30, HEADER_SIZE + 8)),
        ("escape", asking_too_much(Command::DriverEscape, 0x40, HEADER_SIZE + 16)),
        ("context", asking_too_much(Command::CreateContext, 0x34, 0x30)),
        ("queue", asking_too_much(Command::CreateHardwareQueue, 0x44, 0x40)),
        ("open", asking_too_much(Command::OpenResource, 0x28, 0x24)),
        ("standard", asking_too_much(Command::DescribeStandardAllocation, 0x40, HEADER_SIZE + 4)),
    ];
    for (name, request) in requests {
        let reply = send(&mut session(), &request);
        assert_eq!(reply, Status::UNSUCCESSFUL.0.to_le_bytes(), "{name}");
    }
}

#[test]
fn the_size_of_a_description_query_is_still_honoured_up_to_the_limit() {
    let mut request = message(Command::QueryAdapter, 0x30);
    set_u32(&mut request, HEADER_SIZE, AdapterQuery::DESCRIPTION);
    set_u32(&mut request, HEADER_SIZE + 4, MAX_ANSWER_SIZE as u32);
    assert_eq!(send(&mut session(), &request).len(), 4 + MAX_ANSWER_SIZE);
}

#[test]
fn a_guest_backed_surface_can_not_be_larger_than_the_guest() {
    let mut record = b"GPVS".to_vec();
    record.resize(32, 0);
    set_u32(&mut record, 12, u32::MAX);
    set_u32(&mut record, 20, u32::MAX);
    let reply = send(&mut session(), &create_message(0x20, &[record]));
    assert_eq!(status_of(&reply), Status::NO_MEMORY.0);
}

#[test]
fn a_video_surface_too_big_to_map_is_refused() {
    let mut record = b"GPVS".to_vec();
    record.resize(32, 0);
    set_u32(&mut record, 12, u32::MAX);
    set_u32(&mut record, 20, u32::MAX);
    let reply = send(&mut session(), &create_message(0, &[record]));
    assert_eq!(status_of(&reply), Status::NO_VIDEO_MEMORY.0);
}

/// The daemon's own record of a surface 64 pixels wide.
fn record(height: u32, pitch: u32) -> Vec<u8> {
    let mut record = b"GPVS".to_vec();
    record.resize(32, 0);
    set_u32(&mut record, 8, 64);
    set_u32(&mut record, 12, height);
    set_u32(&mut record, 20, pitch);
    record
}

#[test]
fn a_surface_with_no_size_gets_the_least_a_standard_one_has() {
    for (height, pitch) in [(0, 256), (64, 0)] {
        let mut session = session();
        let reply = send(&mut session, &create_message(0, &[private(0x2000), record(height, pitch)]));
        assert_eq!(status_of(&reply), SUCCESS, "{height} {pitch}");
        let mut sizes: Vec<u64> = session.allocations.values().map(|allocation| allocation.size).collect();
        sizes.sort_unstable();
        assert_eq!(sizes, [0x2000, 0x1_0000], "{height} {pitch}");
    }
}

#[test]
fn a_surface_with_no_size_grows_to_what_its_first_map_needs() {
    let mut session = session();
    let (_, surface) = allocate(&mut session, record(0, 256));
    let (address, status) = map(&mut session, surface, 0, 0, 0x20);
    assert_eq!(status, SUCCESS);
    assert_ne!(address, 0);
    assert_eq!(session.allocations[&surface].size, 0x2_0000);
    assert_eq!(session.allocations[&surface].mappings[0].length, 0x2_0000);
}

#[test]
fn the_guests_own_pages_are_at_least_one() {
    for (height, pitch) in [(0, 256), (64, 0)] {
        let mut session = session();
        let reply = send(&mut session, &create_message(0x20, &[private(0x2000), record(height, pitch)]));
        assert_eq!(status_of(&reply), Status::INVALID_PARAMETER.0, "{height} {pitch}");
        assert!(session.allocations.is_empty());
    }
}

#[test]
fn page_lists_stop_at_the_size_of_the_allocation() {
    let mut session = session();
    let reply = send(&mut session, &create_message(0x20, &[private(0x2000)]));
    let handle = u32_at(&reply, 0x10).unwrap();
    let mut request = message(Command::SetGuestPages, 0x28 + 3 * 8);
    set_u32(&mut request, HEADER_SIZE + 4, handle);
    set_u32(&mut request, HEADER_SIZE + 8, 3);
    assert_eq!(status_of(&send(&mut session, &request)), Status::INVALID_PARAMETER.0);
}
