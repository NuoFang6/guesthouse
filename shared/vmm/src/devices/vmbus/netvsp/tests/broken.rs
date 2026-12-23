// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What a driver may do that doesn't keep to the protocol, and that it costs nobody but itself.

use super::*;

type Breaks = fn(&Guest);

/// Sends this RNDIS message in the first section.
fn rndis(guest: &Guest, message: &[u8]) {
    guest.rndis_in(0, message);
}

fn nvsp(guest: &Guest, fields: &[u32]) {
    let mut message = words(fields);
    message.resize(message.len().max(28), 0);
    guest.send(INBAND, &[], &message);
}

/// A frame of 60 bytes with these fields before it.
fn with_fields(fields: [u32; 9]) -> Vec<u8> {
    Guest::request(1, &fields, &frame(60, 1))
}

/// A frame of 60 bytes, behind `info` that is said about it.
fn with_info(info: &[u32], len: u32) -> Vec<u8> {
    let mut rest = words(info);
    rest.extend(frame(60, 1));
    let data = 36 + 4 * info.len() as u32;
    Guest::request(1, &[data, 60, 0, 0, 0, 36, len, 0, 0], &rest)
}

const NO_PLACE: &str = "sent an NVSP message that has no place here";
const SHORT: &str = "sent an NVSP message that is too short";
const WRONG_LENGTH: &str = "sent an RNDIS message whose length is wrong";
const NOT_IN_IT: &str = "sent a frame that is not in its RNDIS message";
const BAD_INFO: &str = "sent a frame with broken information about it";
const NO_CARD: &str = "sent a frame with what no Ethernet card has";
const NO_SUCH_SECTION: &str = "sent a section that its send buffer does not have";
const NOT_SENT: &str = "completed what it was not sent";
const RING_OUT: &str = "broke the ring it sends by";

/// What a driver can do on a card that is up.
const ON_A_CARD_THAT_IS_UP: [(&str, &str, Breaks); 29] = [
    ("no message at all", SHORT, |g| g.write(INBAND, 1, 1, &[], &[])),
    ("a kind and nothing more", SHORT, |g| g.write(INBAND, 1, 1, &[], &words(&[107]))),
    ("a kind that nobody knows", NO_PLACE, |g| nvsp(g, &[999])),
    ("an answer as a question", NO_PLACE, |g| nvsp(g, &[102, 1, 1])),
    ("a second INIT", NO_PLACE, |g| nvsp(g, &[1, NEWEST, NEWEST])),
    ("a second NDIS version", "named its NDIS version twice", |g| nvsp(g, &[100, 6, 30])),
    ("another MTU", "changed its MTU too late", |g| nvsp(g, &[125, 9014, 0, 0, 0])),
    ("a second receive buffer", "named a second receive buffer", |g| nvsp(g, &[101, SEND_LIST, 1])),
    ("a second send buffer", "named a second send buffer", |g| nvsp(g, &[104, RECEIVE_LIST, 1])),
    ("a section after the last", NO_SUCH_SECTION, |g| nvsp(g, &[107, 0, 5, 6144])),
    ("a section far out", NO_SUCH_SECTION, |g| nvsp(g, &[107, 0, u32::MAX - 1, 8])),
    ("more than a section", "sent more than a section of its send buffer holds", |g| {
        nvsp(g, &[107, 0, 0, 6145]);
    }),
    ("a section of a buffer it took back", "sent a section of a buffer that is not there", |g| {
        nvsp(g, &[106, 0]);
        nvsp(g, &[107, 0, 0, 64]);
    }),
    ("a section of memory it took back", NO_SUCH_SECTION, |g| {
        g.take_back(SEND_LIST);
        nvsp(g, &[107, 0, 0, 64]);
    }),
    ("a message with nothing in it", WRONG_LENGTH, |g| nvsp(g, &[107, 0, u32::MAX, 0])),
    ("a message shorter than its header", WRONG_LENGTH, |g| rndis(g, &words(&[8]))),
    ("a length without the header", WRONG_LENGTH, |g| rndis(g, &words(&[8, 7, 0, 0]))),
    ("a length of nothing", WRONG_LENGTH, |g| rndis(g, &words(&[8, 0, 0, 0]))),
    ("a length past the end", WRONG_LENGTH, |g| rndis(g, &words(&[8, 17, 0, 0]))),
    ("a length far out", WRONG_LENGTH, |g| rndis(g, &words(&[8, u32::MAX, 0, 0]))),
    ("an RNDIS message nobody knows", "sent an RNDIS message of an unknown kind", |g| {
        rndis(g, &Guest::request(6, &[0], &[]));
    }),
    ("a question that is cut off", "sent an RNDIS message that is too short", |g| {
        rndis(g, &Guest::request(4, &[1], &[]));
    }),
    ("a value past the end", "set a value that is not in its RNDIS message", |g| {
        rndis(g, &Guest::request(5, &[1, 0x1_010e, 4, 21, 0], &[0; 4]));
    }),
    ("a value far out", "set a value that is not in its RNDIS message", |g| {
        rndis(g, &Guest::request(5, &[1, 0x1_010e, u32::MAX, u32::MAX, 0], &[0; 4]));
    }),
    ("a place it doesn't have", NOT_SENT, |g| g.give_back(3)),
    ("a place there isn't", NOT_SENT, |g| g.give_back(u64::MAX)),
    ("the wrong completion", "completed something with the wrong message", |g| {
        g.write(COMPLETION, 0, 0, &[], &words(&[105, 1]));
    }),
    ("an index outside its ring", RING_OUT, |g| {
        g.mem.write_u32_le(TO_HOST, RING as u32).unwrap();
        g.signal();
    }),
    ("a packet of the host's kind", RING_OUT, |g| g.write(TRANSFER_PAGES, 1, 1, &[0; 16], &[0; 28])),
];

#[test]
fn a_driver_that_breaks_the_protocol_gets_nothing_more_until_it_opens_the_channel_again() {
    for (what, against, break_it) in ON_A_CARD_THAT_IS_UP {
        let rig = Rig::up();
        break_it(&rig.guest);
        // The card gets this too, and doesn't look at it any more.
        assert_eq!(rig.broken(), Some(against), "{what}");
        assert!(rig.net.sent.borrow().is_empty(), "{what}");

        rig.guest.close();
        for list in [RECEIVE_LIST, SEND_LIST] {
            rig.guest.take_back(list);
        }
        rig.guest.open();
        rig.reopened();
        rig.guest.negotiate(NEWEST, 1514);
        rig.guest.start();
        let done = rig.guest.rndis_in(0, &Guest::frame_message(&frame(60, 9)));
        assert_eq!(rig.sent(), [frame(60, 9)], "{what}");
        rig.guest.completed(done);
    }
}

/// One mistake in a frame doesn't cost a driver its network: it hears that these weren't sent, and goes on.
#[test]
fn frames_that_make_no_sense_are_refused_and_the_next_are_sent() {
    let behind_a_good_one = |message: &[u8]| [&Guest::frame_message(&frame(60, 1)), message].concat();
    let cut_off = Guest::request(1, &[36, 60, 0, 0], &[]);
    let broken = [
        ("no length", WRONG_LENGTH, words(&[1])),
        ("a length without the header", WRONG_LENGTH, words(&[1, 7, 0, 0])),
        ("a length of nothing", WRONG_LENGTH, words(&[1, 0, 0, 0])),
        ("a length past the end", WRONG_LENGTH, words(&[1, 17, 0, 0])),
        ("a length far out", WRONG_LENGTH, words(&[1, u32::MAX, 0, 0])),
        ("a frame that is cut off", "sent a frame whose RNDIS message is too short", cut_off),
        ("a frame past the end", NOT_IN_IT, with_fields([37, 60, 0, 0, 0, 0, 0, 0, 0])),
        ("a frame far out", NOT_IN_IT, with_fields([u32::MAX, u32::MAX, 0, 0, 0, 0, 0, 0, 0])),
        ("a frame of nothing", NOT_IN_IT, with_fields([36, 0, 0, 0, 0, 0, 0, 0, 0])),
        ("data out of band", NO_CARD, with_fields([36, 60, 0, 0, 1, 0, 0, 0, 0])),
        ("a connection", NO_CARD, with_fields([36, 60, 0, 0, 0, 0, 0, 9, 0])),
        ("information past the end", BAD_INFO, with_fields([36, 60, 0, 0, 0, 90, 16, 0, 0])),
        ("information that never ends", BAD_INFO, with_info(&[0, 6, 12, 0], 16)),
        ("information longer than all of it", BAD_INFO, with_info(&[17, 6, 12, 0], 16)),
        ("a tag past its information", BAD_INFO, with_info(&[16, 6, 13, 0], 16)),
        (
            "another message behind a frame",
            "sent another RNDIS message behind a frame",
            behind_a_good_one(&Guest::request(8, &[1], &[])),
        ),
        ("nothing behind a frame", NOT_IN_IT, behind_a_good_one(&Guest::frame_message(&[]))),
    ];
    let rig = Rig::up();
    let refused = |what: &str, message: &[u8]| {
        let done = rig.guest.rndis_in(0, message);
        assert!(rig.sent().is_empty(), "{what}");
        let done = rig.guest.completed(done);
        assert_eq!((at(&done, 0), at(&done, 4)), (108, 2), "{what}");
    };
    for (what, against, message) in &broken {
        refused(what, message);
        assert_eq!(rig.net.session.borrow_mut().take_remark(), Some(Remark::Refused(against)), "{what}");
        let done = rig.guest.rndis_in(0, &Guest::frame_message(&frame(60, 9)));
        assert_eq!(rig.sent(), [frame(60, 9)], "{what}");
        assert_eq!(at(&rig.guest.completed(done), 4), 1, "{what}");
        assert_eq!(rig.net.session.borrow_mut().take_remark(), None, "{what}");
    }
    // Nor does it run out of anything if there's no end to them, or if it doesn't ask for what became of them.
    for n in 0..1000 {
        refused("one of many", &broken[n % broken.len()].2);
        rig.guest.mem.write_bytes(SEND, &words(&[1, 0])).unwrap();
        rig.guest.write(INBAND, 0, 0, &[], &words(&[107, 0, 0, 8, 0, 0, 0]));
    }
    assert_eq!(rig.broken(), None);
    assert_eq!(rig.guest.read(), None);
}

#[test]
fn what_comes_too_early_is_refused() {
    let early: [(&str, &str, Breaks); 9] = [
        ("a buffer before a version", NO_PLACE, |g| nvsp(g, &[101, RECEIVE_LIST, 1])),
        ("a frame before a version", NO_PLACE, |g| nvsp(g, &[107, 0, 0, 64])),
        ("a buffer before the MTU", "named its receive buffer before its MTU", |g| {
            nvsp(g, &[1, NEWEST, NEWEST]);
            nvsp(g, &[101, RECEIVE_LIST, 1]);
        }),
        ("an MTU in the first version", NO_PLACE, |g| {
            nvsp(g, &[1, 2, 2]);
            nvsp(g, &[125, 1514, 0, 0, 0]);
        }),
        ("subchannels in the fourth", NO_PLACE, |g| {
            nvsp(g, &[1, 0x4_0000, 0x4_0000]);
            nvsp(g, &[133, 1, 1]);
        }),
        ("RNDIS without a receive buffer", "sent an RNDIS message before it was ready for one", |g| {
            nvsp(g, &[1, NEWEST, NEWEST]);
            nvsp(g, &[100, 6, 30]);
            nvsp(g, &[107, 1, u32::MAX, 0]);
        }),
        ("RNDIS without an NDIS version", "sent an RNDIS message before it was ready for one", |g| {
            g.lend(RECEIVE_LIST, RECEIVE, RECEIVE_LEN);
            nvsp(g, &[1, 2, 2]);
            nvsp(g, &[101, RECEIVE_LIST, 1]);
            nvsp(g, &[107, 1, u32::MAX, 0]);
        }),
        ("a section without a send buffer", "sent a section of a buffer that is not there", |g| {
            g.lend(RECEIVE_LIST, RECEIVE, RECEIVE_LEN);
            nvsp(g, &[1, 2, 2]);
            nvsp(g, &[100, 6, 30]);
            nvsp(g, &[101, RECEIVE_LIST, 1]);
            nvsp(g, &[107, 1, 0, 64]);
        }),
        ("a completion before a buffer", NOT_SENT, |g| g.give_back(0)),
    ];
    for (what, against, break_it) in early {
        let rig = Rig::new(1500);
        break_it(&rig.guest);
        assert_eq!(rig.broken(), Some(against), "{what}");
    }
}

/// The guest may try again with another one.
#[test]
fn a_buffer_that_is_not_there_or_too_small_is_refused_with_a_status() {
    let rig = Rig::new(1500);
    let guest = &rig.guest;
    guest.ask(&[1, NEWEST, NEWEST]);
    guest.ask(&[125, 9216, 0, 0, 0]);
    guest.ask(&[100, 6, 30]);
    let status = |fields: &[u32]| at(&guest.ask(fields), 4);
    assert_eq!(status(&[101, 0xbad, 1]), 2);
    // Two pages, where one of these frames needs more.
    guest.lend(0x200, ELSEWHERE, 2 * PAGE);
    assert_eq!(status(&[101, 0x200, 1]), 2);
    assert_eq!(status(&[104, 0xbad, 1]), 2);
    guest.lend(RECEIVE_LIST, RECEIVE, RECEIVE_LEN);
    assert_eq!(status(&[101, RECEIVE_LIST, 1]), 1);
    assert_eq!(status(&[104, 0x200, 1]), 1);
    assert_eq!(rig.broken(), None);
}

#[test]
fn a_message_that_is_too_long_or_not_in_memory_is_not_copied() {
    let message = words(&[107, 0, u32::MAX, 0, 0, 0, 0]);
    let direct = |guest: &Guest, len: u32, offset: u32, pages: std::ops::Range<u64>| {
        let mut extra = words(&[0, 1, len, offset]);
        extra.extend(pages.flat_map(u64::to_le_bytes));
        guest.send(DIRECT, &extra, &message);
    };
    let first = ELSEWHERE / PAGE;
    let rig = Rig::up();
    direct(&rig.guest, (128 << 10) + 1, 0, first..first + 33);
    assert_eq!(rig.broken(), Some("sent an RNDIS message that is too long"));
    let rig = Rig::up();
    direct(&rig.guest, 64, 0, 0xffff_ffff..0x1_0000_0000);
    assert_eq!(rig.broken(), Some(RING_OUT));
}

/// It can't make the host keep more and more for it.
#[test]
fn a_driver_that_asks_on_without_reading_the_answers_is_left_alone() {
    let rig = Rig::up();
    let places = RECEIVE_LEN as usize / 1808;
    for n in 0..places + 64 {
        assert_eq!(rig.broken(), None, "after {n} questions");
        rig.guest.rndis_in(0, &Guest::request(8, &[n as u32], &[]));
        // It reads what comes, and gives no place back.
        rig.net.turn();
        while rig.guest.read().is_some() {}
    }
    assert_eq!(rig.net.broken.get(), None);
    rig.guest.rndis_in(0, &Guest::request(8, &[0], &[]));
    assert_eq!(rig.broken(), Some("asked for more than it takes answers to"));
}
