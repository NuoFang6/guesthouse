// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A network that sends everything, most of it well meant, to a guest that believes nothing of what it gets. Each run
//! has the same frames, unless `FUZZ_SEED` picks others. `FUZZ_ROUNDS` runs more of them.

use std::collections::{HashMap, HashSet};

use super::join::*;
use super::*;
use crate::random::{Random, setting};

mod wake;

const LONGEST: usize = 1514;

/// Which others a frame has to keep its order with.
#[derive(Debug, PartialEq, Eq, Hash)]
enum Order {
    /// Those like it, which are no TCP.
    Other,
    /// All that may be TCP, as nobody can say which connection it's of.
    Any,
    /// Its connection, by addresses and ports.
    Of(Vec<u8>),
}

fn order(frame: &[u8]) -> Order {
    let ip = frame.get(14..).unwrap_or_default();
    let (header, addresses, protocol, plain) = match frame.get(12..14) {
        Some([8, 0]) if ip.len() >= 20 => {
            (20, 12..20, ip[9], ip[0] == 0x45 && ip[6] & 0x3f == 0 && ip[7] == 0)
        }
        Some([0x86, 0xdd]) if ip.len() >= 40 => {
            (40, 8..40, ip[6], ip[0] >> 4 == 6 && [6, 17, 58].contains(&ip[6]))
        }
        Some([8, 0] | [0x86, 0xdd]) => return Order::Any,
        _ => return Order::Other,
    };
    if !plain || protocol == 6 && ip.len() < header + 20 {
        return Order::Any;
    }
    if protocol != 6 {
        return Order::Other;
    }
    Order::Of([&ip[addresses], &ip[header..header + 4]].concat())
}

/// The headers without what may differ between segments that are joined.
fn common(frame: &[u8]) -> Vec<u8> {
    let (tcp, data, _) = parts(frame);
    let mut headers = frame[..data].to_vec();
    let of_ip: &[usize] = if tcp == 34 { &[16, 17, 18, 19, 24, 25] } else { &[18, 19] };
    let of_tcp = [4, 5, 6, 7, 13, 16, 17].map(|offset| tcp + offset);
    of_ip.iter().chain(&of_tcp).for_each(|offset| headers[*offset] = 0);
    headers
}

/// A packet that the guest has, with where it is and what was there.
struct Lent {
    transaction: u64,
    places: Vec<(u32, Vec<u8>)>,
}

struct Wary {
    rig: Rig,
    /// What it hasn't got yet, numbered in the order it was sent.
    sent: HashMap<Order, VecDeque<(usize, Vec<u8>)>>,
    count: usize,
    lent: Vec<Lent>,
    in_use: HashSet<u32>,
    /// Whether joined segments are on, for IPv4 and for IPv6.
    on: [bool; 2],
    joined: usize,
}

impl Wary {
    fn new() -> Self {
        let (sent, lent, in_use) = Default::default();
        Self { rig: joining(), sent, count: 0, lent, in_use, on: [true; 2], joined: 0 }
    }

    fn sent(&mut self, frame: &[u8]) {
        self.count += 1;
        self.sent.entry(order(frame)).or_default().push_back((self.count, frame.to_vec()));
    }

    /// Reads a packet, if there is one, and keeps its places.
    fn read(&mut self) -> bool {
        let Some(packet) = self.rig.guest.read() else { return false };
        self.take(&packet);
        true
    }

    fn take(&mut self, packet: &Packet) {
        let (whole, count) = self.rig.guest.put_together(packet);
        let ranges = packet.extra[8..].as_chunks::<8>().0.iter();
        let places: Vec<_> =
            ranges.map(|range| (at(range, 4), self.look(at(range, 4), at(range, 0)))).collect();
        for (place, _) in &places {
            assert!(self.in_use.insert(*place), "a place that is the guest's is used again");
        }
        self.lent.push(Lent { transaction: packet.transaction, places });
        self.check(&whole, count);
    }

    fn look(&self, place: u32, len: u32) -> Vec<u8> {
        let mut bytes = vec![0; len as usize];
        self.rig.guest.mem.read_bytes(RECEIVE + u64::from(place), &mut bytes).unwrap();
        bytes
    }

    fn check(&mut self, whole: &[u8], count: usize) {
        let order = order(whole);
        let waiting = self.sent.get_mut(&order).filter(|waiting| waiting.len() >= count);
        let segments: Vec<_> = waiting.expect("nobody sent this").drain(..count).collect();
        let last = segments[count - 1].0;
        let behind = |of: &VecDeque<(usize, Vec<u8>)>| of.front().is_none_or(|(number, _)| *number > last);
        let in_order = match order {
            Order::Other => true,
            Order::Any => self.sent.iter().all(|(order, sent)| *order == Order::Other || behind(sent)),
            Order::Of(_) => self.sent.get(&Order::Any).is_none_or(behind),
        };
        assert!(in_order, "it got ahead of what may be of its connection");
        let first = &segments[0].1;
        if count == 1 {
            assert_eq!(whole, first);
            return;
        }

        self.joined += 1;
        let (tcp, begins, _) = parts(first);
        assert!(self.on[usize::from(tcp == 54)], "joined segments are off");
        assert!(
            begins == tcp + 20 || begins == tcp + 32 && first[tcp + 20..][..4] == TIME[..4],
            "other options"
        );
        let number = |frame: &[u8]| u32::from_be_bytes(frame[tcp + 4..tcp + 8].try_into().unwrap());
        let mut all: Vec<u8> = Vec::new();
        for (n, (_, segment)) in segments.iter().enumerate() {
            let (last, len) = (n + 1 == count, data(segment).len());
            assert_eq!(common(segment), common(first));
            assert_eq!(number(segment), number(first).wrapping_add(all.len() as u32), "a gap");
            assert!(
                len == data(first).len() || last && (1..data(first).len()).contains(&len),
                "a short one between"
            );
            assert!(segment[tcp + 13] == ACK || last && segment[tcp + 13] == ACK | PSH, "flags between");
            all.extend(data(segment));
        }
        assert_eq!(data(whole), all);
        assert_eq!((common(whole), number(whole)), (common(first), number(first)));
        assert_eq!(whole[tcp + 13], segments[count - 1].1[tcp + 13]);
        assert!(tcp == 54 || whole[18..20] == first[18..20], "the number of the first packet");
    }

    fn give_back(&mut self, n: usize) {
        let Lent { transaction, places } = self.lent.swap_remove(n);
        for (place, was) in places {
            assert!(self.look(place, was.len() as u32) == was, "written while it was the guest's");
            self.in_use.remove(&place);
        }
        self.rig.guest.give_back(transaction);
    }

    /// Reads all there is and gives everything back, until nothing waits any more.
    fn empty(&mut self) {
        loop {
            let done = self.rig.flush();
            while self.read() {}
            while !self.lent.is_empty() {
                self.give_back(0);
            }
            assert_eq!(self.rig.broken(), None);
            if done {
                return;
            }
        }
    }
}

/// A connection, which is what its next segment is, and how much data its segments have.
type Stream = (Tcp, usize);

fn any_frame(random: &mut Random, streams: &mut [Stream]) -> Vec<u8> {
    if random.below(50) == 0 {
        let mut frame = some_data(24 + random.below(200), random.next() as u8);
        frame[12..14].copy_from_slice(&[[8, 6], [8, 0], [0x86, 0xdd], [0x81, 0]][random.below(4)]);
        if random.below(2) == 0 {
            (frame[14], frame[20], frame[21]) = (0x45, 0x40, 0);
            frame[23] = [1, 6, 17, 47][random.below(4)];
        }
        return frame;
    }
    // Half of them are of one connection.
    let n = if random.below(2) == 0 { 0 } else { random.below(streams.len()) };
    let (stream, size) = &mut streams[n];
    match random.below(200) {
        0 => stream.ack = stream.ack.wrapping_add(random.below(3000) as u32),
        1 => stream.window = random.next() as u16,
        2 => stream.options = TIME.to_vec(),
        3 => stream.options = SEEN.to_vec(),
        4 => stream.options = some_data(4 * random.below(11), random.next() as u8),
        5 => stream.options.clear(),
        6..=8 => *size = 1 + random.below(90),
        9 => *size = 1 + random.below(1390),
        _ => {}
    }
    let mut segment = Tcp { data: some_data(*size, random.next() as u8), ..stream.clone() };
    let mut goes_on = true;
    match random.below(70) {
        0 | 1 => segment.flags |= PSH,
        2 => segment.data.truncate(random.below(*size)),
        3 => segment.data.push(1),
        4 => segment.number = segment.number.wrapping_add(random.below(300) as u32),
        5 => {
            segment.number = segment.number.wrapping_sub(random.below(400) as u32);
            goes_on = false;
        }
        6 => segment.flags = random.next() as u8,
        7 => segment.data.clear(),
        _ => {}
    }
    if goes_on {
        stream.number = segment.number.wrapping_add(segment.data.len() as u32);
    }
    let mut frame = segment.frame();
    match random.below(100) {
        0 => random.spoil(&mut frame),
        1 | 2 => {
            // A header that says something else, with checksums that are right.
            let offset = 14 + random.below(parts(&frame).1 - 14);
            frame[offset] = random.next() as u8;
            right(&mut frame);
        }
        3 => drop(frame.splice(12..12, [0x81, 0, 0, 1])),
        4 => frame.extend([0; 6]),
        _ => {}
    }
    frame.truncate(LONGEST);
    frame
}

fn streams(random: &mut Random) -> Vec<Stream> {
    let stream = |port: usize| {
        // The numbers of some start again from 0 on the way.
        let number = if random.below(2) == 0 { random.next() as u32 } else { u32::MAX - 20_000 };
        (Tcp { port: port as u16, ..Tcp::new(port % 3 == 2, number, Vec::new()) }, 100)
    };
    (1..=10).map(stream).collect()
}

/// Says how many joined packets there were.
fn run(random: &mut Random, frames: usize) -> usize {
    let mut guest = Wary::new();
    let before = room(&guest.rig);
    let mut streams = streams(random);
    let mut held: Option<Vec<u8>> = None;
    // Where the guest had read to, while its ring looks nearly full.
    let mut squeezed = None;
    while guest.count < frames {
        assert_eq!(guest.rig.broken(), None);
        // As the card's thread does it.
        if guest.rig.flush() {
            for _ in 0..random.below(64) {
                let frame = held.take().unwrap_or_else(|| {
                    let frame = any_frame(random, &mut streams);
                    guest.sent(&frame);
                    frame
                });
                match guest.rig.net.deliver(&frame) {
                    Delivery::Sent => {}
                    Delivery::NoRoom => {
                        held = Some(frame);
                        break;
                    }
                    other => panic!("{other:?}"),
                }
            }
            guest.rig.flush();
        }
        if let Some(read) = squeezed {
            if random.below(3) == 0 {
                has_read_to(&guest.rig.guest, read);
                squeezed = None;
            }
            continue;
        }
        for _ in 0..[0, 1, 5, 1000][random.below(4)] {
            if !guest.read() {
                break;
            }
        }
        for _ in 0..[0, 3, 10, 1000][random.below(4)].min(guest.lent.len()) {
            guest.give_back(random.below(guest.lent.len()));
        }
        match random.below(100) {
            0..=4 if guest.rig.guest.index(TO_GUEST, 0) == guest.rig.guest.index(TO_GUEST, 4) => {
                squeezed = Some(leave_room(&guest.rig.guest, 8 * (1 + random.below(100) as u32)));
            }
            5 => {
                guest.empty();
                guest.on = [random.below(4) != 0, random.below(4) != 0];
                let [ipv4, ipv6] = guest.on.map(|on| 1 + u8::from(on));
                switch(&guest.rig, ipv4, ipv6);
            }
            _ => {}
        }
    }
    if let Some(read) = squeezed {
        has_read_to(&guest.rig.guest, read);
    }
    guest.empty();
    if let Some(frame) = held {
        assert_eq!(guest.rig.net.deliver(&frame), Delivery::Sent);
        guest.empty();
    }
    assert!(guest.sent.values().all(VecDeque::is_empty), "all has come");
    assert_eq!(room(&guest.rig), before, "no place is lost");
    guest.joined
}

#[test]
fn whatever_the_network_sends_the_guest_gets_it_whole_and_in_order() {
    let mut random = Random(setting("FUZZ_SEED", 0x5eed_0f5e));
    for round in 0..setting("FUZZ_ROUNDS", 8) {
        let seed = random.next();
        println!("round {round}, seed {seed:#x}");
        let joined = run(&mut Random(seed), 4000);
        assert!(joined > 50, "only {joined} packets were joined");
    }
}
