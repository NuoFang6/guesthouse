// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Segments of TCP that a driver gets as one packet, which it puts together again as Linux' does.

use super::super::join::{self, Join, Kind};
use super::*;

/// What a driver says of itself: that it knows VLANs, and that it takes joined segments.
const TAKES_JOINED: u32 = 1 << 3 | 1 << 7;
pub(super) const ACK: u8 = 0x10;
pub(super) const PSH: u8 = 0x08;
/// TCP's option with the time, behind two that say nothing.
pub(super) const TIME: [u8; 12] = [1, 1, 8, 10, 0, 0, 0, 7, 0, 0, 0, 9];
pub(super) const SEEN: [u8; 12] = [1, 1, 5, 10, 0, 0, 9, 0, 0, 0, 9, 9];

/// A segment that is on its way to the guest.
#[derive(Clone)]
pub(super) struct Tcp {
    pub ipv6: bool,
    pub port: u16,
    pub number: u32,
    pub ack: u32,
    pub flags: u8,
    pub window: u16,
    /// Of whole words.
    pub options: Vec<u8>,
    pub data: Vec<u8>,
}

impl Tcp {
    pub fn new(ipv6: bool, number: u32, data: Vec<u8>) -> Self {
        Self { ipv6, port: 80, number, ack: 7, flags: ACK, window: 500, options: Vec::new(), data }
    }

    pub fn frame(&self) -> Vec<u8> {
        let mut tcp = Vec::new();
        tcp.extend(self.port.to_be_bytes());
        tcp.extend(5555u16.to_be_bytes());
        tcp.extend(self.number.to_be_bytes());
        tcp.extend(self.ack.to_be_bytes());
        tcp.extend([(5 + self.options.len() / 4) as u8 * 16, self.flags]);
        tcp.extend(self.window.to_be_bytes());
        tcp.extend([0; 4]);
        tcp.extend(&self.options);
        tcp.extend(&self.data);
        let len = tcp.len() as u16;

        let mut frame = [MAC, [2; 6]].concat();
        if self.ipv6 {
            frame.extend([0x86, 0xdd, 0x60, 0, 0, 0]);
            frame.extend(len.to_be_bytes());
            frame.extend([6, 64]);
            frame.extend([[0xfd; 16], [0xfe; 16]].concat());
        } else {
            frame.extend([8, 0, 0x45, 0]);
            frame.extend((20 + len).to_be_bytes());
            // Every packet has a number of its own.
            frame.extend((self.number as u16).to_be_bytes());
            frame.extend([0x40, 0, 64, 6, 0, 0, 10, 0, 2, 2, 10, 0, 2, 15]);
        }
        frame.extend(tcp);
        right(&mut frame);
        frame
    }
}

/// How far the 16-bit words are from a right checksum, which is 0 for one.
fn wrong_by(parts: &[&[u8]]) -> u16 {
    let mut sum = 0u64;
    for (n, byte) in parts.concat().into_iter().enumerate() {
        sum += u64::from(byte) << (if n % 2 == 0 { 8 } else { 0 });
    }
    while sum > 0xffff {
        sum = (sum >> 16) + (sum & 0xffff);
    }
    !sum as u16
}

/// Where the parts of a frame are: TCP's header, its data and the addresses.
pub(super) fn parts(frame: &[u8]) -> (usize, usize, std::ops::Range<usize>) {
    let (tcp, addresses) = if frame[12] == 8 { (34, 26..34) } else { (54, 22..54) };
    (tcp, tcp + usize::from(frame[tcp + 12] >> 4) * 4, addresses)
}

fn of_tcp(frame: &[u8]) -> u16 {
    let (tcp, _, addresses) = parts(frame);
    let len = (frame.len() - tcp) as u32;
    wrong_by(&[&frame[addresses], &len.to_be_bytes(), &[0, 0, 0, 6], &frame[tcp..]])
}

/// Gives a frame the checksums it should have.
pub(super) fn right(frame: &mut [u8]) {
    let (tcp, ..) = parts(frame);
    if frame[12] == 8 {
        frame[24..26].fill(0);
        let sum = wrong_by(&[&frame[14..34]]);
        frame[24..26].copy_from_slice(&sum.to_be_bytes());
    }
    frame[tcp + 16..tcp + 18].fill(0);
    let sum = of_tcp(frame);
    frame[tcp + 16..tcp + 18].copy_from_slice(&sum.to_be_bytes());
}

/// The data of a frame whose lengths and checksums are all right.
pub(super) fn data(frame: &[u8]) -> &[u8] {
    let length = |at: usize| usize::from(u16::from_be_bytes([frame[at], frame[at + 1]]));
    if frame[12] == 8 {
        assert_eq!(length(16), frame.len() - 14, "IPv4's length");
        assert_eq!(wrong_by(&[&frame[14..34]]), 0, "IPv4's checksum");
    } else {
        assert_eq!(length(18), frame.len() - 54, "IPv6's length");
    }
    assert_eq!(of_tcp(frame), 0, "TCP's checksum");
    &frame[parts(frame).1..]
}

pub(super) fn some_data(len: usize, seed: u8) -> Vec<u8> {
    (0..len).map(|n| (n as u8).wrapping_mul(31) ^ (n >> 8) as u8 ^ seed).collect()
}

/// Segments with this much data each, one behind the other from `number` on.
fn stream(ipv6: bool, number: u32, lens: &[usize]) -> Vec<Tcp> {
    let mut number = number;
    let one = |(n, len): (usize, &usize)| {
        let segment = Tcp::new(ipv6, number, some_data(*len, n as u8));
        number = number.wrapping_add(*len as u32);
        segment
    };
    lens.iter().enumerate().map(one).collect()
}

fn all_data(segments: &[Tcp]) -> Vec<u8> {
    segments.iter().flat_map(|segment| segment.data.clone()).collect()
}

/// The driver's setting of its offloads, with those for joined segments: 1 is off, 2 is on, and 0 is as before.
pub(super) fn switch(rig: &Rig, ipv4: u8, ipv6: u8) -> Vec<u8> {
    assert_eq!(rig.guest.set(0xfc01_020c, &offloads(ipv4, ipv6)), 0);
    rig.guest.received()[20..].to_vec()
}

pub(super) fn offloads(ipv4: u8, ipv6: u8) -> Vec<u8> {
    let mut parameters = vec![0x80, 3, 28, 0];
    parameters.resize(28, 0);
    parameters[22..24].copy_from_slice(&[ipv4, ipv6]);
    parameters
}

/// Makes the ring to the guest look as if it had only so much room. Says where the guest had read to.
pub(super) fn leave_room(guest: &Guest, free: u32) -> u32 {
    let read = guest.index(TO_GUEST, 4);
    guest.mem.write_u32_le(TO_GUEST + 4, (guest.index(TO_GUEST, 0) + free) % RING as u32).unwrap();
    read
}

pub(super) fn has_read_to(guest: &Guest, read: u32) {
    guest.mem.write_u32_le(TO_GUEST + 4, read).unwrap();
}

/// A card that is up, whose driver takes joined segments.
pub(super) fn joining() -> Rig {
    let rig = Rig::new(1500);
    rig.guest.negotiate_as(NEWEST, 1514, TAKES_JOINED);
    rig.guest.start();
    switch(&rig, 2, 2);
    rig
}

impl Rig {
    fn deliver(&self, segments: &[Tcp]) {
        for segment in segments {
            assert_eq!(self.net.deliver(&segment.frame()), Delivery::Sent);
        }
    }

    pub(super) fn flush(&self) -> bool {
        self.net.session.borrow_mut().flush().unwrap()
    }
}

impl Guest {
    /// The frame of a packet, and how many pieces it came in.
    pub(super) fn put_together(&self, packet: &Packet) -> (Vec<u8>, usize) {
        let count = at(&packet.extra, 4) as usize;
        if count == 1 {
            return (Self::frame_in(&self.look(packet)).to_vec(), 1);
        }
        assert_eq!((packet.kind, packet.flags, at(&packet.extra, 0)), (TRANSFER_PAGES, 1, RECEIVE_ID));
        assert_eq!(packet.extra.len(), 8 + 8 * count);
        assert_eq!((at(&packet.payload, 0), at(&packet.payload, 8)), (107, u32::MAX));
        let (mut frame, mut number, mut places) = (Vec::new(), None, Vec::new());
        for (n, range) in packet.extra[8..].as_chunks::<8>().0.iter().enumerate() {
            let (len, offset) = (at(range, 0), at(range, 4));
            assert!(u64::from(offset) + u64::from(len) <= RECEIVE_LEN);
            places.push(offset);
            let mut message = vec![0; len as usize];
            self.mem.read_bytes(RECEIVE + u64::from(offset), &mut message).unwrap();
            assert_eq!((at(&message, 0), at(&message, 4)), (1, len));
            assert_eq!([16, 20, 24, 36, 40].map(|offset| at(&message, offset)), [0; 5]);

            let (first, last) = (n == 0, n + 1 == count);
            let infos = &message[8 + at(&message, 28) as usize..][..at(&message, 32) as usize];
            assert_eq!([0, 4, 8].map(|offset| at(infos, offset)), [16, 0x8000_0001, 12]);
            let which = at(infos, 12);
            assert_eq!(which & 0xff, 1, "the version of the information");
            assert_eq!(which >> 8 & 0xff, 1 | u32::from(first) << 1 | u32::from(last) << 2, "piece {n}");
            assert_eq!(*number.get_or_insert(which >> 16), which >> 16, "all are of the same packet");
            let (from, len) = (8 + at(&message, 8) as usize, at(&message, 12) as usize);
            assert!(from >= 44 + infos.len());
            frame.extend(&message[from..][..len]);
            if first {
                let ipv4 = u32::from(frame[12] == 8);
                assert_eq!(words(&[16, 0, 12, 1 << 3 | ipv4 << 5]), infos[16..], "its checksums are right");
            } else {
                assert_eq!(infos.len(), 16);
            }
        }
        places.sort_unstable();
        places.dedup();
        assert_eq!(places.len(), count, "each piece has a place of its own");
        (frame, count)
    }

    /// The next frame, whose places the card gets back.
    fn joined(&self) -> (Vec<u8>, usize) {
        let packet = self.next();
        let frame = self.put_together(&packet);
        self.give_back(packet.transaction);
        frame
    }
}

/// How many short frames the guest has places for, which it gets and gives back again.
pub(super) fn room(rig: &Rig) -> usize {
    let mut told = Vec::new();
    while rig.net.deliver(&frame(60, 1)) == Delivery::Sent {
        told.push(rig.guest.next().transaction);
    }
    told.iter().for_each(|transaction| rig.guest.give_back(*transaction));
    assert_eq!(rig.broken(), None);
    told.len()
}

#[test]
fn segments_that_follow_each_other_arrive_as_one_that_is_right() {
    let rig = joining();
    let before = room(&rig);
    // The last is shorter, all are odd, and the numbers start again from 0 in between.
    for lens in [&[1460, 1460, 1460, 1460, 9][..], &[1001, 1001, 1001, 1001], &[1, 1, 1], &[1460, 1460]] {
        for ipv6 in [false, true] {
            let lens: Vec<_> = lens.iter().map(|len| (*len).min(if ipv6 { 1440 } else { 1460 })).collect();
            let segments = stream(ipv6, u32::MAX - 1500, &lens);
            rig.deliver(&segments);
            assert!(rig.flush());
            let (whole, pieces) = rig.guest.joined();
            assert_eq!(pieces, lens.len());
            assert_eq!(data(&whole), all_data(&segments), "{lens:?}");
            let first = segments[0].frame();
            let tcp = parts(&first).0;
            assert_eq!(whole[..14], first[..14]);
            assert_eq!(whole[tcp..tcp + 16], first[tcp..tcp + 16], "ports, numbers, flags and window");
            assert_eq!(rig.guest.read(), None, "that was all of it");
        }
    }
    assert_eq!(rig.broken(), None);
    assert_eq!(room(&rig), before, "one completion gives every place back");
}

/// Whoever sends has no more for now, and the guest is to know that it has been told so.
#[test]
fn the_end_of_what_was_sent_waits_for_nothing() {
    let rig = joining();
    let mut segments = stream(false, 1, &[1460, 1460, 1460]);
    segments[2].flags |= PSH;
    rig.deliver(&segments);
    let (whole, pieces) = rig.guest.joined();
    assert_eq!((pieces, data(&whole)), (3, &all_data(&segments)[..]));
    assert_eq!(whole[34 + 13], ACK | PSH);

    // A lone one goes as it is, and so does one that nothing came behind.
    rig.deliver(&segments[2..]);
    assert_eq!(rig.guest.joined(), (segments[2].frame(), 1));
    rig.deliver(&segments[..1]);
    assert_eq!(rig.guest.read(), None);
    assert!(rig.flush());
    assert_eq!(rig.guest.joined(), (segments[0].frame(), 1));
}

#[test]
fn what_differs_in_anything_else_stays_apart_and_as_it_was() {
    type Change = fn(&mut Tcp);
    let changes: [(&str, Change); 13] = [
        ("a gap", |next| next.number += 1),
        ("the same again", |next| next.number -= 1000),
        ("an older one", |next| next.number -= 1),
        ("another answer", |next| next.ack += 1),
        ("another window", |next| next.window += 1),
        ("more data than the first", |next| next.data.push(0)),
        ("options", |next| next.options = vec![1; 4]),
        ("the end", |next| next.flags |= 1),
        ("a beginning", |next| next.flags |= 2),
        ("a reset", |next| next.flags |= 4),
        ("urgent data", |next| next.flags |= 0x20),
        ("congestion", |next| next.flags |= 0x40),
        ("a smaller window for congestion", |next| next.flags |= 0x80),
    ];
    let rig = joining();
    let apart = |what: &str, first: Vec<u8>, next: Vec<u8>| {
        for frame in [&first, &next] {
            assert_eq!(rig.net.deliver(frame), Delivery::Sent, "{what}");
        }
        assert!(rig.flush());
        assert_eq!(rig.guest.joined(), (first, 1), "{what}");
        assert_eq!(rig.guest.joined(), (next, 1), "{what}");
        assert_eq!(rig.guest.read(), None, "{what}");
    };
    for ipv6 in [false, true] {
        for (what, change) in changes {
            let [first, mut next] = stream(ipv6, 5000, &[1000, 1000]).try_into().ok().unwrap();
            change(&mut next);
            apart(what, first.frame(), next.frame());
        }
        // The same in the headers before TCP's: a class, a lifetime, and for IPv4 a part of a packet, or the leave to
        // make parts of it.
        let bytes: &[(usize, u8)] =
            if ipv6 { &[(15, 0x10), (21, 63)] } else { &[(15, 1), (22, 63), (20, 0x20), (21, 1), (20, 0)] };
        for (offset, value) in bytes {
            let [first, next] = stream(ipv6, 5000, &[1000, 1000]).map_frames();
            let mut next = next;
            next[*offset] = *value;
            right(&mut next);
            apart("the IP header", first, next);
        }
        // One whose checksum is wrong is for the guest to throw away.
        let offsets: &[usize] = if ipv6 { &[60, 200] } else { &[24, 60, 200] };
        for offset in offsets {
            let [first, mut next] = stream(ipv6, 5000, &[1000, 1000]).map_frames();
            next[*offset] ^= 1;
            apart("a wrong checksum", first.clone(), next.clone());
            let [_, behind] = stream(ipv6, 5000, &[1000, 1000]).map_frames();
            let mut first = first;
            first[*offset] ^= 1;
            apart("a wrong checksum before it", first, behind);
        }
    }
    assert_eq!(rig.broken(), None);
}

trait Frames {
    fn map_frames(self) -> [Vec<u8>; 2];
}

impl Frames for Vec<Tcp> {
    fn map_frames(self) -> [Vec<u8>; 2] {
        [self[0].frame(), self[1].frame()]
    }
}

#[test]
fn connections_that_take_turns_are_joined_each_on_its_own() {
    let rig = joining();
    let of = |port: u16, ipv6: bool| {
        let mut segments = stream(ipv6, u32::from(port) * 1000, &[500, 500, 500]);
        segments.iter_mut().for_each(|segment| segment.port = port);
        segments
    };
    let all = [of(1, false), of(2, false), of(3, true)];
    for n in 0..3 {
        for segments in &all {
            rig.deliver(&segments[n..=n]);
        }
        // What is no TCP needs not wait, and holds nothing up.
        assert_eq!(rig.net.deliver(&frame(60, n as u8)), Delivery::Sent);
        assert_eq!(rig.guest.joined(), (frame(60, n as u8), 1));
    }
    assert!(rig.flush());
    for segments in &all {
        let (whole, pieces) = rig.guest.joined();
        assert_eq!((pieces, data(&whole)), (3, &all_data(segments)[..]));
        assert_eq!(whole[parts(&whole).0 + 1], segments[0].port as u8);
    }

    assert_eq!(rig.broken(), None);

    // With more of them than it keeps apart, the oldest goes first.
    for port in 1..=9 {
        rig.deliver(&of(port, false)[..2]);
    }
    let (whole, pieces) = rig.guest.joined();
    assert_eq!((pieces, whole[35]), (2, 1));
    assert_eq!(rig.guest.read(), None);
    assert!(rig.flush());
    for port in 2..=9 {
        let (whole, pieces) = rig.guest.joined();
        assert_eq!((pieces, whole[35]), (2, port));
    }
    assert_eq!(rig.broken(), None);
}

/// Whatever a frame says of itself, it's looked at only as far as it goes, and it arrives as it was sent.
#[test]
fn a_frame_of_nonsense_passes_as_it_is() {
    let rig = joining();
    // Both of these are wrong in the same way, and so would fit each other.
    let [mut one, mut other] = stream(true, 5000, &[100, 100]).map_frames();
    (one[14], other[14]) = (0x40, 0x40);
    assert_eq!([join::kind(&one), join::kind(&other)], [Kind::Alone, Kind::Alone]);
    for ipv6 in [false, true] {
        let [first, next] = stream(ipv6, 5000, &[100, 100]).map_frames();
        let headers = parts(&next).1;
        let cut = (14..next.len()).map(|len| next[..len].to_vec());
        let changed = (0..headers).flat_map(|offset| {
            [0, 1, 0x0f, 0x45, 0x50, 0x60, 0x80, 0xf0, 0xff].map(|value| {
                let mut frame = next.clone();
                frame[offset] = value;
                frame
            })
        });
        for frame in cut.chain(changed).filter(|frame| *frame != next) {
            for frame in [&first, &frame] {
                assert_eq!(rig.net.deliver(frame), Delivery::Sent);
            }
            assert!(rig.flush());
            // One that is no TCP any more may get ahead.
            let mut got = [rig.guest.joined().0, rig.guest.joined().0];
            let mut sent = [first.clone(), frame];
            got.sort();
            sent.sort();
            assert_eq!(got, sent);
        }
    }
    assert_eq!(rig.guest.read(), None);
    assert_eq!(rig.broken(), None);
}

/// A connection's end may not get ahead of its data, or the guest never sees the rest.
#[test]
fn nothing_of_a_connection_gets_ahead_of_its_data() {
    let rig = joining();
    let segments = stream(false, 1, &[1460, 1460]);
    let mut reset = Tcp::new(false, 2921, Vec::new());
    reset.flags = 4;
    rig.deliver(&segments);
    assert_eq!(rig.net.deliver(&reset.frame()), Delivery::Sent);
    assert_eq!(data(&rig.guest.joined().0), all_data(&segments));
    assert_eq!(rig.guest.joined(), (reset.frame(), 1));
}

/// A guest that sends by one connection while it gets by another acknowledges by the first all the time.
#[test]
fn what_comes_of_another_connection_ends_no_joining() {
    let rig = joining();
    let segments = stream(false, 1, &[1000; 12]);
    let other = Tcp { port: 81, ..Tcp::new(false, 5, Vec::new()) };
    let same = Tcp { number: 12001, ..Tcp::new(false, 5, Vec::new()) };
    for some in segments.chunks(4) {
        rig.deliver(some);
        rig.deliver(std::slice::from_ref(&other));
        assert_eq!(rig.guest.joined(), (other.frame(), 1));
    }
    assert_eq!(rig.guest.read(), None);
    rig.deliver(std::slice::from_ref(&same));
    let (whole, pieces) = rig.guest.joined();
    assert_eq!((pieces, data(&whole)), (12, &all_data(&segments)[..]));
    assert_eq!(rig.guest.joined(), (same.frame(), 1));
    assert_eq!(rig.broken(), None);
}

/// The guest has to see all others with each segment, also where all segments say the same.
#[test]
fn of_tcp_s_options_only_the_time_is_in_joined_segments() {
    let rig = joining();
    let signed = [&[1, 1, 19, 18][..], &[7; 16]].concat();
    let and_more = [&TIME[..], &[1; 4]].concat();
    let time_first = [&TIME[2..], &[1, 1]].concat();
    let unknown = vec![200, 4, 1, 2];
    let too_long = vec![8, 200, 0, 0];
    for (options, joins) in [
        (Vec::new(), true),
        (TIME.to_vec(), true),
        (SEEN.to_vec(), false),
        (signed, false),
        (and_more, false),
        (time_first, false),
        (unknown, false),
        (too_long, false),
    ] {
        for ipv6 in [false, true] {
            let mut segments = stream(ipv6, 1, &[1000; 3]);
            segments.iter_mut().for_each(|segment| segment.options = options.clone());
            rig.deliver(&segments);
            assert!(rig.flush());
            if joins {
                let (whole, pieces) = rig.guest.joined();
                assert_eq!((pieces, data(&whole)), (3, &all_data(&segments)[..]), "{options:?}");
                continue;
            }
            for segment in &segments {
                assert_eq!(rig.guest.joined(), (segment.frame(), 1), "{options:?}");
            }
        }
    }
    assert_eq!(rig.broken(), None);
}

/// No IP packet is longer than 64 KB, and none has more pieces than there are for one.
#[test]
fn a_long_stream_is_cut_where_a_packet_has_to_end() {
    for (ipv6, len) in [(false, 1460), (true, 1440), (false, 8960), (false, 536)] {
        let mut frames = stream(ipv6, 9, &[len; 130]).into_iter().map(|segment| segment.frame());
        let mut next = || {
            let frame = frames.next().expect("it ends before");
            let Kind::Segment(segment) = join::kind(&frame) else { panic!("a segment") };
            (frame, segment)
        };
        let (frame, segment) = next();
        let mut join = Join::new(&frame, segment);
        let mut count = 1;
        while !join.ended() {
            let (frame, segment) = next();
            assert!(join.takes(&frame, &segment));
            join.add(&frame, &segment);
            count += 1;
        }
        let headers = if ipv6 { 60 } else { 40 };
        assert!(headers + count * len <= 65535 && headers + (count + 1) * len > 65535, "{count} of {len}");
        let (frame, segment) = next();
        assert!(!join.takes(&frame, &segment));
        join.finish();
        assert_eq!(join.first.len(), frame.len(), "its data is where it was");
    }
}

#[test]
fn a_guest_without_places_gets_what_has_been_joined_and_then_the_rest() {
    let rig = joining();
    let places = room(&rig);
    let segments = stream(false, 1, &vec![1000; places + 5]);
    rig.deliver(&segments[..places]);
    assert_eq!(rig.guest.read(), None);
    let next = segments[places].frame();
    assert_eq!(rig.net.deliver(&next), Delivery::NoRoom);
    let packet = rig.guest.next();
    let (whole, pieces) = rig.guest.put_together(&packet);
    assert_eq!((pieces, data(&whole)), (places, &all_data(&segments[..places])[..]));
    // It still gets answers.
    assert_eq!(rig.guest.query(0x1_0114), Ok(words(&[0])));
    assert_eq!(rig.net.deliver(&next), Delivery::NoRoom);
    rig.guest.give_back(packet.transaction);
    assert_eq!(rig.broken(), None);
    rig.deliver(&segments[places..]);
    assert!(rig.flush());
    assert_eq!(data(&rig.guest.joined().0), all_data(&segments[places..]));
}

#[test]
fn joined_segments_wait_for_room_in_the_ring() {
    let rig = joining();
    let guest = &rig.guest;
    let before = room(&rig);
    let segments = stream(true, 1, &[1400, 1400, 1400]);
    let read = leave_room(guest, 40);
    rig.deliver(&segments);
    assert!(!rig.flush() && !rig.flush());
    assert_ne!(guest.index(TO_GUEST, 12), 0, "it waits for a signal");
    has_read_to(guest, read);
    assert!(rig.flush());
    let (whole, pieces) = guest.joined();
    assert_eq!((pieces, data(&whole)), (3, &all_data(&segments)[..]));

    // A driver that stops while some wait doesn't get them later, and has all of its places.
    let read = leave_room(guest, 40);
    rig.deliver(&segments);
    assert!(!rig.flush());
    has_read_to(guest, read);
    assert_eq!(guest.set(0x1_010e, &words(&[0])), 0);
    assert!(rig.flush());
    assert_eq!(guest.set(0x1_010e, &words(&[0xb])), 0);
    assert!(rig.flush());
    assert_eq!(guest.read(), None);
    assert_eq!(rig.broken(), None);
    assert_eq!(room(&rig), before);
}

/// It may be about to pass on what it gets, and then can't use them any more.
#[test]
fn a_driver_that_switches_them_off_gets_the_last_before_it_is_told_so() {
    let rig = joining();
    let guest = &rig.guest;
    let segments = stream(false, 1, &[1000; 3]);
    let read = leave_room(guest, 40);
    rig.deliver(&segments);
    assert!(!rig.flush());
    let set = guest.rndis_in(0, &Guest::request(5, &[78, 0xfc01_020c, 28, 20, 0], &offloads(1, 1)));
    rig.net.turn();
    has_read_to(guest, read);
    guest.completed(set);
    let (whole, pieces) = guest.joined();
    assert_eq!((pieces, data(&whole)), (3, &all_data(&segments)[..]));
    assert_eq!(at(&guest.received(), 0), 0x8000_0005, "it is set");
    assert_eq!(guest.received()[20 + 144..][..2], [0; 2], "none are on");
    rig.deliver(&segments);
    for segment in &segments {
        assert_eq!(guest.joined(), (segment.frame(), 1));
    }
    assert_eq!(rig.broken(), None);
}

#[test]
fn a_driver_that_starts_again_has_to_switch_them_on_again() {
    let rig = joining();
    let guest = &rig.guest;
    let segments = stream(false, 1, &[1000; 2]);
    guest.completed(guest.rndis_in(0, &Guest::request(3, &[79], &[])));
    guest.start();
    assert_eq!(guest.query(0xfc01_020b).unwrap()[144..146], [0; 2]);
    rig.deliver(&segments);
    for segment in &segments {
        assert_eq!(guest.joined(), (segment.frame(), 1));
    }
    switch(&rig, 2, 2);
    rig.deliver(&segments);
    assert!(rig.flush());
    assert_eq!(guest.joined().1, 2);
    assert_eq!(rig.broken(), None);
}

/// The memory may be the guest's again at any time.
#[test]
fn a_buffer_that_goes_takes_what_was_being_joined_along() {
    for before_the_second in [true, false] {
        let rig = joining();
        let segments = stream(false, 1, &[1000, 1000]);
        rig.deliver(&segments[..1]);
        if !before_the_second {
            rig.deliver(&segments[1..]);
        }
        rig.guest.take_back(RECEIVE_LIST);
        rig.guest.mem.write_bytes(RECEIVE, &[0x5a; RECEIVE_LEN as usize]).unwrap();
        if before_the_second {
            assert_eq!(rig.net.deliver(&segments[1].frame()), Delivery::Dropped);
        }
        assert!(rig.flush());
        assert_eq!(rig.guest.read(), None);
        let mut kept = vec![0; RECEIVE_LEN as usize];
        rig.guest.mem.read_bytes(RECEIVE, &mut kept).unwrap();
        assert!(kept.iter().all(|byte| *byte == 0x5a));
        rig.guest.write(INBAND, 0, 0, &[], &words(&[103, RECEIVE_ID, 0, 0, 0, 0, 0]));
        assert_eq!(rig.broken(), None);
    }
}

#[test]
fn only_a_driver_that_has_switched_joined_segments_on_gets_them() {
    let joins = |rig: &Rig, ipv6: bool| {
        let segments = stream(ipv6, 1, &[1000, 1000]);
        rig.deliver(&segments);
        assert!(rig.flush());
        let (frame, pieces) = rig.guest.joined();
        if pieces == 1 {
            assert_eq!(frame, segments[0].frame());
            assert_eq!(rig.guest.joined(), (segments[1].frame(), 1));
        }
        pieces == 2
    };
    // What it offers, and what is on.
    let offers =
        |rig: &Rig| [0xfc01_020d, 0xfc01_020b].map(|oid| rig.guest.query(oid).unwrap()[144..146].to_vec());
    for version in VERSIONS {
        for says in [0, 1 << 3, TAKES_JOINED] {
            let rig = Rig::new(1500);
            rig.guest.negotiate_as(version, 1514, says);
            rig.guest.start();
            let takes = version == NEWEST && says == TAKES_JOINED;
            // Windows says nothing more if they are off in its settings.
            assert_eq!(offers(&rig), [[u8::from(takes); 2], [0; 2]], "{version:x} and {says:x}");
            assert_eq!([false, true].map(|ipv6| joins(&rig, ipv6)), [false; 2], "{version:x} and {says:x}");
            switch(&rig, 2, 2);
            assert_eq!(offers(&rig), [[u8::from(takes); 2]; 2], "{version:x} and {says:x}");
            assert_eq!([false, true].map(|ipv6| joins(&rig, ipv6)), [takes; 2], "{version:x} and {says:x}");
        }
    }

    // It may switch them off and on, or say nothing of them.
    let rig = joining();
    for (ipv4, ipv6, on) in [
        (1, 0, [false, true]),
        (0, 1, [false; 2]),
        (0, 0, [false; 2]),
        (2, 0, [true, false]),
        (2, 2, [true; 2]),
    ] {
        assert_eq!(switch(&rig, ipv4, ipv6)[144..146], on.map(u8::from), "it's told what is on now");
        assert_eq!(offers(&rig), [[1; 2], on.map(u8::from)]);
        assert_eq!([false, true].map(|ipv6| joins(&rig, ipv6)), on);
    }
    // One for an older NDIS has nothing about them.
    assert_eq!(rig.guest.set(0xfc01_020c, &[0x80, 1, 20, 0, 1, 1, 1, 1]), 0);
    rig.guest.received();
    assert!(joins(&rig, false) && joins(&rig, true));
    assert_eq!(rig.broken(), None);
}
