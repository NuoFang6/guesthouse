// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What a driver does that keeps to the protocol.

use std::slice;

use super::*;

/// The header of a packet whose data is in the guest's pages: each run of them with its length, the offset in its
/// first page, and the pages.
fn pages(runs: &[(u64, u32)]) -> Vec<u8> {
    let mut extra = words(&[0, runs.len() as u32]);
    for &(start, len) in runs {
        extra.extend(words(&[len, (start % PAGE) as u32]));
        for page in start / PAGE..(start + u64::from(len)).div_ceil(PAGE) {
            extra.extend(page.to_le_bytes());
        }
    }
    extra
}

fn rndis_message(section: u32, len: u32) -> Vec<u8> {
    words(&[107, 0, section, len, 0, 0, 0])
}

#[test]
fn a_driver_of_every_version_comes_up_and_frames_go_both_ways_whole() {
    for version in VERSIONS {
        let rig = Rig::new(1500);
        let guest = &rig.guest;
        guest.negotiate(version, 1514);
        // Nothing arrives before the driver listens, and nothing is kept for later.
        assert_eq!(rig.net.deliver(&frame(60, 0)), Delivery::Dropped);
        guest.start();

        for (n, len) in [60, 61, 1513, 1514].into_iter().enumerate() {
            let out = frame(len, n as u8);
            // In a section, in pages that it may start anywhere in, and in both.
            let message = Guest::frame_message(&out);
            let done = guest.rndis_in(3, &message);
            assert_eq!(rig.sent(), slice::from_ref(&out), "{version:x}");
            assert_eq!(at(&guest.completed(done), 4), 1);

            let start = ELSEWHERE + PAGE - 21;
            guest.mem.write_bytes(start, &message).unwrap();
            let runs = pages(&[(start, message.len() as u32)]);
            let done = guest.send(DIRECT, &runs, &rndis_message(u32::MAX, 0));
            assert_eq!(rig.sent(), slice::from_ref(&out), "{version:x}");
            guest.completed(done);

            let (head, data) = message.split_at(44 + 5);
            let (first, second) = data.split_at(30);
            guest.mem.write_bytes(SEND + 6144, head).unwrap();
            guest.mem.write_bytes(ELSEWHERE + 3, first).unwrap();
            guest.mem.write_bytes(ELSEWHERE + 5 * PAGE, second).unwrap();
            let runs = pages(&[(ELSEWHERE + 3, 30), (ELSEWHERE + 5 * PAGE, second.len() as u32)]);
            let done = guest.send(DIRECT, &runs, &rndis_message(1, head.len() as u32));
            assert_eq!(rig.sent(), [out], "{version:x}");
            let done = guest.completed(done);
            let longer = if version == NEWEST { 40 } else { 32 };
            assert_eq!(done.len(), longer, "a message of version {version:x}");

            let back = frame(len, 0x80 | n as u8);
            assert_eq!(rig.net.deliver(&back), Delivery::Sent);
            assert_eq!(Guest::frame_in(&guest.received()), back, "{version:x}");
        }
        assert_eq!(rig.broken(), None);
    }
}

#[test]
fn a_driver_from_the_future_is_told_to_try_an_older_version() {
    let rig = Rig::new(1500);
    for version in [0x7_0000, 0x6_0002, 0x3_0001, 0, u32::MAX] {
        let answer = rig.guest.ask(&[1, version, version]);
        assert_eq!([0, 4, 8, 12].map(|offset| at(&answer, offset)), [2, u32::MAX, 34, 0], "{version:x}");
    }
    rig.guest.negotiate(NEWEST, 1514);
    rig.guest.start();
}

/// What `hv_netvsc` asks for while it starts, and what it can't do without.
#[test]
fn linux_gets_what_it_checks() {
    let rig = Rig::new(1500);
    let guest = &rig.guest;
    guest.negotiate(NEWEST, 1514);
    guest.start();
    assert_eq!(guest.query(0x1_0106), Ok(words(&[1500])), "the MTU");
    assert_eq!(guest.query(0x101_0101), Ok(MAC.to_vec()));
    let offloads = guest.query(0xfc01_020d).unwrap();
    assert_eq!((offloads[..4].to_vec(), offloads.len()), (vec![0xa7, 3, 156, 0], 156));
    assert_eq!(offloads[4..36], words(&[2, 0, 2, 0, 2, 0, 2, 0]), "Ethernet, of which nothing is done");
    assert!(offloads[36..].iter().all(|byte| *byte == 0), "nor is anything else offered");

    // It's told of the ones there are now, of its own accord after the answer.
    assert_eq!(guest.set(0xfc01_020c, &[0x80, 3, 28, 0, 1, 1, 1, 1]), 0);
    let now = guest.received();
    assert_eq!([0, 8, 12, 16].map(|offset| at(&now, offset)), [7, 0x4002_0006, 156, 12]);
    assert_eq!(now[20..], offloads);

    assert_eq!(guest.query(0x1_0114), Ok(words(&[0])), "the cable is in");
    assert_eq!(guest.query(0x1_0107), Ok(words(&[100_000_000])), "in units of 100 bits a second");
    let scale = guest.query(0x1_0203).unwrap();
    assert_eq!((scale.len(), at(&scale, 12)), (18, 1), "one queue");
    let more_queues = guest.ask(&[133, 1, 3]);
    assert_eq!([0, 4, 8].map(|offset| at(&more_queues, offset)), [133, 2, 0]);
    assert_eq!(rig.broken(), None);
}

/// A driver of an NDIS before 6.30 gets the same as the later ones.
#[test]
fn an_older_driver_hears_of_the_offloads_in_the_same_form() {
    let answer = |version| {
        let rig = Rig::new(1500);
        rig.guest.negotiate(version, 1514);
        rig.guest.start();
        [0xfc01_020d, 0xfc01_020b].map(|oid| rig.guest.query(oid).unwrap())
    };
    let old = answer(0x4_0000);
    assert_eq!(old[0][..8], [0xa7, 3, 156, 0, 2, 0, 0, 0]);
    assert_eq!(old, answer(NEWEST));
}

#[test]
fn every_question_of_the_list_has_an_answer_that_fits() {
    for (version, count) in [(NEWEST, 43), (0x4_0000, 41)] {
        let rig = Rig::new(1500);
        rig.guest.negotiate(version, 1514);
        rig.guest.start();
        let list = rig.guest.query(0x1_0101).unwrap();
        assert_eq!(list.len(), 4 * count);
        // Those that can only be set, and those that OpenVMM has no answer to either.
        let without =
            [0x1_0112, 0x1_0118, 0x101_0103, 0x1_021b, 0x1_0208, 0x2_0219, 0x2_021a, 0xfc01_020c, 0x1_0204];
        for oid in list.as_chunks::<4>().0.iter().map(|oid| u32::from_le_bytes(*oid)) {
            let answer = rig.guest.query(oid);
            assert_eq!(answer.is_err(), without.contains(&oid), "{oid:x}: {answer:x?}");
        }
        assert_eq!(rig.guest.query(0x1_010e), Ok(words(&[0xb])), "the filter it has set");
        assert_eq!(rig.guest.query(0x2_0216).unwrap().len(), 512);
        assert_eq!(rig.guest.query(0xdead_beef), Err(0xc000_00bb));
        assert_eq!(rig.guest.set(0xdead_beef, &[0; 4]), 0xc000_00bb);
        assert_eq!(rig.guest.set(0x1_010e, &[]), 0xc001_0015, "a filter without a value");
        assert_eq!(rig.broken(), None);
    }
}

#[test]
fn only_its_own_address_is_a_setting_the_card_refuses() {
    let rig = Rig::up();
    let parameter = |name: &str| {
        let name: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let len = name.len() as u32;
        let mut value = words(&[20, len, 2, 20 + len, 2]);
        value.extend(name);
        value.extend([b'0', 0]);
        rig.guest.set(0x1_021b, &value)
    };
    assert_eq!(parameter("*TCPChecksumOffloadIPv4"), 0);
    assert_eq!(parameter("NetworkAddress"), 0xc000_00bb);
    for (offset, len) in [(20, 4), (u32::MAX, 2), (4, u32::MAX)] {
        assert_eq!(rig.guest.set(0x1_021b, &words(&[offset, len, 2, 0, 0])), 0xc001_0015);
    }
    assert_eq!(rig.broken(), None);
}

#[test]
fn frames_that_come_together_are_sent_in_their_order_and_completed_once() {
    let rig = Rig::up();
    let frames: Vec<_> = (0..8).map(|n| frame(60 + 8 * n, n as u8)).collect();
    let message: Vec<u8> = frames.iter().flat_map(|frame| Guest::frame_message(frame)).collect();
    let done = rig.guest.rndis_in(0, &message);
    assert_eq!(rig.sent(), frames);
    rig.guest.completed(done);
    assert_eq!(rig.guest.read(), None);
}

/// Nothing gets lost where the network is slower than the guest.
#[test]
fn a_frame_without_room_waits_and_so_does_what_comes_after_it() {
    let rig = Rig::up();
    let frames: Vec<_> = (0..4).map(|n| frame(100, n)).collect();
    let both: Vec<u8> = frames[..2].iter().flat_map(|frame| Guest::frame_message(frame)).collect();
    rig.net.room.set(1);
    let first = rig.guest.rndis_in(0, &both);
    let second = rig.guest.rndis_in(1, &Guest::frame_message(&frames[2]));
    let third = rig.guest.rndis_in(2, &Guest::frame_message(&frames[3]));
    assert_eq!(rig.sent(), frames[..1]);
    for _ in 0..3 {
        assert_eq!((rig.sent().len(), rig.guest.read()), (0, None));
    }
    rig.net.room.set(2);
    assert_eq!(rig.sent(), frames[1..3]);
    rig.guest.completed(first);
    rig.guest.completed(second);
    assert_eq!(rig.guest.read(), None);
    rig.net.room.set(9);
    assert_eq!(rig.sent(), frames[3..]);
    rig.guest.completed(third);
}

#[test]
fn a_guest_that_reads_nothing_gets_no_more_than_it_has_places_for() {
    let rig = Rig::up();
    let places = RECEIVE_LEN as usize / 1808;
    let mut told = Vec::new();
    for n in 0..places - 16 {
        assert_eq!(rig.net.deliver(&frame(700, n as u8)), Delivery::Sent);
        told.push(rig.guest.next());
    }
    assert_eq!(rig.net.deliver(&frame(700, 0xff)), Delivery::NoRoom);
    // It still gets answers, and can have the frames stopped.
    assert_eq!(rig.guest.query(0x1_0114), Ok(words(&[0])));
    for (n, packet) in told.iter().enumerate() {
        assert_eq!(Guest::frame_in(&rig.guest.look(packet)), frame(700, n as u8), "none was written over");
    }
    // Any one of them makes room for the next, in its place.
    let back = &told[5];
    rig.guest.give_back(back.transaction);
    assert_eq!(rig.broken(), None);
    assert_eq!(rig.net.deliver(&frame(700, 0xff)), Delivery::Sent);
    let next = rig.guest.next();
    assert_eq!(next.extra, back.extra);
    assert_eq!(Guest::frame_in(&rig.guest.look(&next)), frame(700, 0xff));
    assert_eq!(rig.net.deliver(&frame(700, 0xff)), Delivery::NoRoom);
}

/// Completions and frames wait for room in the ring to the guest, and the card asks to hear when there is some.
#[test]
fn a_full_ring_to_the_guest_loses_nothing() {
    let rig = Rig::up();
    let guest = &rig.guest;
    // As if it hadn't read for long: 100 bytes are free.
    let write = guest.index(TO_GUEST, 0);
    let read = guest.index(TO_GUEST, 4);
    guest.mem.write_u32_le(TO_GUEST + 4, (write + 104) % RING as u32).unwrap();
    let sent = [frame(80, 1), frame(80, 2)];
    let first = guest.rndis_in(0, &Guest::frame_message(&sent[0]));
    let second = guest.rndis_in(1, &Guest::frame_message(&sent[1]));
    // One completion is 64 bytes.
    assert_eq!(rig.sent(), sent);
    assert_eq!(rig.net.deliver(&frame(80, 3)), Delivery::NoRoom);
    assert_ne!(guest.index(TO_GUEST, 12), 0, "it waits for a signal");
    let third = guest.rndis_in(2, &Guest::frame_message(&sent[0]));
    assert!(rig.sent().is_empty(), "the next message stays where it is");

    guest.mem.write_u32_le(TO_GUEST + 4, read).unwrap();
    assert_eq!(rig.sent(), sent[..1]);
    assert_eq!(rig.net.deliver(&frame(80, 3)), Delivery::Sent);
    for transaction in [first, second, third] {
        guest.completed(transaction);
    }
    assert_eq!(Guest::frame_in(&guest.received()), frame(80, 3));
}

/// Its processor takes no interrupt for a moment, which is no fault of the driver's.
#[test]
fn a_signal_that_is_not_delivered_is_not_held_against_the_driver() {
    let rig = Rig::up();
    rig.guest.synic.masked.store(true, Ordering::Relaxed);
    assert_eq!(rig.net.deliver(&frame(60, 1)), Delivery::Sent);
    assert_eq!(Guest::frame_in(&rig.guest.received()), frame(60, 1));
    let done = rig.guest.rndis_in(2, &Guest::frame_message(&frame(60, 2)));
    assert_eq!(rig.broken(), None);
    rig.guest.completed(done);
    rig.guest.synic.masked.store(false, Ordering::Relaxed);
    assert_eq!(rig.guest.query(0x1_0114), Ok(words(&[0])));
    assert_eq!(rig.sent(), [frame(60, 2)]);
}

/// The other path is a card that is passed through. A driver may ask for it, but the frames stay here.
#[test]
fn a_driver_that_asks_for_another_path_stays_on_this_one() {
    let rig = Rig::up();
    for (path, n) in [(1, 1), (0, 2), (1, 3)] {
        assert!(rig.guest.ask(&[129, path]).is_empty());
        assert_eq!(rig.net.deliver(&frame(60, n)), Delivery::Sent);
        assert_eq!(Guest::frame_in(&rig.guest.received()), frame(60, n));
        let done = rig.guest.rndis_in(0, &Guest::frame_message(&frame(60, n)));
        rig.guest.completed(done);
        assert_eq!(rig.sent(), [frame(60, n)]);
    }
    assert_eq!(rig.broken(), None);
}

#[test]
fn the_longest_frame_is_the_one_both_sides_take() {
    // The network's MTU, what the guest chooses, the longest frame, and the size of a place.
    for (mtu, chosen, longest, place) in [
        (1500, 1514, 1514, 1808),
        (1500, 9014, 1514, 9312),
        (9000, 9014, 9014, 9312),
        (9000, 1514, 1514, 1808),
        // No card has these, so it's the usual one.
        (9000, 1513, 1514, 1808),
        (9000, 9217, 1514, 1808),
        (9000, u32::MAX, 1514, 1808),
        (1400, 1514, 1414, 1808),
    ] {
        let rig = Rig::new(mtu);
        let guest = &rig.guest;
        guest.negotiate(NEWEST, chosen);
        guest.start();
        assert_eq!(guest.query(0x1_0106), Ok(words(&[longest - 14])), "{mtu} and {chosen}");
        let too_long = rig.net.deliver(&frame(longest as usize + 1, 1));
        assert_eq!(too_long, Delivery::TooLong(longest as usize));
        assert_eq!(rig.net.deliver(&frame(longest as usize, 1)), Delivery::Sent);
        let whole = guest.received();
        assert_eq!((whole.len(), Guest::frame_in(&whole)), (place, &frame(longest as usize, 1)[..]));
    }
}

#[test]
fn a_priority_is_no_vlan() {
    let rig = Rig::up();
    let tagged = |tag: u32| {
        let out = frame(60, tag as u8);
        let mut rest = words(&[16, 6, 12, tag]);
        rest.extend(&out);
        let message = Guest::request(1, &[36 + 16, 60, 0, 0, 0, 36, 16, 0, 0], &rest);
        rig.guest.completed(rig.guest.rndis_in(0, &message));
        rig.sent() == [out]
    };
    assert!(tagged(0) && tagged(5), "priority 5 on no VLAN");
    assert!(!tagged(7 << 4), "VLAN 7");
    assert_eq!(rig.broken(), None);
}

#[test]
fn a_driver_that_goes_and_comes_back_finds_a_new_card() {
    let rig = Rig::up();
    let guest = &rig.guest;
    for round in 0..3 {
        // It has read a frame, and completes it only after it has taken the buffer back.
        assert_eq!(rig.net.deliver(&frame(99, round)), Delivery::Sent);
        let late = guest.next();
        guest.completed(guest.rndis_in(0, &Guest::request(3, &[1], &[])));
        assert_eq!(rig.net.deliver(&frame(60, 1)), Delivery::Dropped, "a halted card has no frames");
        guest.write(INBAND, 0, 0, &[], &words(&[103, RECEIVE_ID, 0, 0, 0, 0, 0]));
        guest.write(INBAND, 0, 0, &[], &words(&[106, 0, 0, 0, 0, 0, 0]));
        guest.give_back(late.transaction);
        assert_eq!(rig.broken(), None);
        assert_eq!(guest.read(), None, "nobody asked to hear of that");
        guest.close();
        assert!(!rig.net.session.borrow().is_open());
        guest.take_back(RECEIVE_LIST);
        guest.take_back(SEND_LIST);

        guest.open();
        rig.reopened();
        guest.negotiate(VERSIONS[usize::from(round)], 1514);
        guest.start();
        let out = frame(1000, round);
        guest.rndis_in(4, &Guest::frame_message(&out));
        assert_eq!(rig.sent(), [out]);
        guest.next();
    }
}

/// The memory is the guest's again before its message about that has been read.
#[test]
fn a_buffer_that_is_gone_early_ends_the_frames_and_nothing_else() {
    let rig = Rig::up();
    rig.guest.take_back(RECEIVE_LIST);
    rig.guest.mem.write_bytes(RECEIVE, &[0x5a; RECEIVE_LEN as usize]).unwrap();
    assert_eq!(rig.net.deliver(&frame(60, 1)), Delivery::Dropped);
    let mut kept = vec![0; RECEIVE_LEN as usize];
    rig.guest.mem.read_bytes(RECEIVE, &mut kept).unwrap();
    assert!(kept.iter().all(|byte| *byte == 0x5a));
    rig.guest.write(INBAND, 0, 0, &[], &words(&[103, RECEIVE_ID, 0, 0, 0, 0, 0]));
    assert_eq!(rig.broken(), None);
}

#[test]
fn the_driver_hears_when_the_cable_is_pulled() {
    let rig = Rig::up();
    for (link, status, answer) in [(false, 0x4001_000c, 1), (true, 0x4001_000b, 0)] {
        for _ in 0..2 {
            rig.net.session.borrow_mut().set_link(link).unwrap();
        }
        let told = rig.guest.received();
        assert_eq!([0, 4, 8, 12, 16].map(|offset| at(&told, offset)), [7, 20, status, 0, 0]);
        assert_eq!(rig.guest.read(), None, "it's told once");
        assert_eq!(rig.guest.query(0x1_0114), Ok(words(&[answer])));
        assert_eq!(at(&rig.guest.query(0x1_0207).unwrap(), 4), 1 + answer);
    }
}
