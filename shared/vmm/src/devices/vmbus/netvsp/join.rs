// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Segments of one TCP connection that follow each other, as one long one. A guest does nearly as much for a short
//! packet as for a long one, and with every second one it signals this PC, which costs more than the packet did.
//!
//! What is joined says the same as its segments did: they differ in nothing but their place in the stream, their
//! data and what depends on those. Every checksum is looked at before, as the guest can't do that afterwards.

use super::ETHERNET_HEADER;

const IPV4: u16 = 0x0800;
const IPV6: u16 = 0x86dd;
const TCP: u8 = 6;
const UDP: u8 = 17;
const ICMPV6: u8 = 58;
const IPV4_HEADER: usize = 20;
const IPV6_HEADER: usize = 40;
const TCP_HEADER: usize = 20;
/// The only options that a segment may have here: twice nothing and the time, as everybody writes them. What others
/// say is for the guest to see with each.
const TIME: [u8; 4] = [1, 1, 8, 10];
const TIME_LEN: usize = 12;
/// Addresses, IPv6 and TCP with the time.
const LONGEST_HEADERS: usize = ETHERNET_HEADER + IPV6_HEADER + TCP_HEADER + TIME_LEN;
const ACK: u8 = 0x10;
const PSH: u8 = 0x08;
/// The most that the length in an IP header can say.
const LONGEST: usize = u16::MAX as usize;

fn short(bytes: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([bytes[at], bytes[at + 1]])
}

fn put(bytes: &mut [u8], at: usize, value: u16) {
    bytes[at..at + 2].copy_from_slice(&value.to_be_bytes());
}

/// The sum of the 16-bit words that every checksum here is made of, with a zero behind an odd end.
fn sum(bytes: &[u8]) -> u16 {
    let (words, rest) = bytes.as_chunks::<2>();
    // A frame is much too short for this to run over.
    let words: u32 = words.iter().map(|word| u32::from(u16::from_be_bytes(*word))).sum();
    fold(words + rest.first().map_or(0, |last| u32::from(*last) << 8))
}

fn fold(mut sum: u32) -> u16 {
    while sum > 0xffff {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    sum as u16
}

fn add(a: u16, b: u16) -> u16 {
    fold(u32::from(a) + u32::from(b))
}

/// What a frame is to those that are being joined.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Segment(Segment),
    /// It stays as it is, and belongs behind what is being joined of its connection.
    Part {
        ipv6: bool,
    },
    /// It stays as it is, and may be of any connection.
    Alone,
    /// It has nothing to do with any TCP connection.
    Other,
}

/// Where the parts of a frame are that is nothing but the next data of a TCP connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Segment {
    pub ipv6: bool,
    /// Where TCP's header starts, and where the data does.
    tcp: usize,
    pub data: usize,
    /// The sender has no more for now, so nobody is to wait with this.
    pub push: bool,
    sum: u16,
}

pub(super) fn kind(frame: &[u8]) -> Kind {
    let Some((ethernet, ip)) = frame.split_at_checked(ETHERNET_HEADER) else { return Kind::Other };
    let ipv6 = match short(ethernet, 12) {
        IPV4 => false,
        IPV6 => true,
        _ => return Kind::Other,
    };
    let header = if ipv6 { IPV6_HEADER } else { IPV4_HEADER };
    if ip.len() < header {
        return Kind::Alone;
    }
    let said = if ipv6 {
        if ip[0] >> 4 != 6 {
            return Kind::Alone;
        }
        match ip[6] {
            TCP => {}
            UDP | ICMPV6 => return Kind::Other,
            _ => return Kind::Alone,
        }
        header + usize::from(short(ip, 4))
    } else {
        const PART_OF_A_PACKET: u16 = 0x3fff;
        // One with options, or a part of a packet, of which this doesn't look at what it carries.
        if ip[0] != 0x45 || short(ip, 6) & PART_OF_A_PACKET != 0 {
            return Kind::Alone;
        }
        if ip[9] != TCP {
            return Kind::Other;
        }
        usize::from(short(ip, 2))
    };
    let tcp = &ip[header..];
    if tcp.len() < TCP_HEADER {
        return Kind::Alone;
    }
    // From here on it's known whose it is.
    let part = Kind::Part { ipv6 };
    if said != ip.len() || !ipv6 && sum(&ip[..header]) != 0xffff {
        return part;
    }
    let data = usize::from(tcp[12] >> 4) * 4;
    // Whatever begins or ends a connection, is urgent, or speaks of congestion is for the guest to see as it is.
    if data < TCP_HEADER || data >= tcp.len() || tcp[12] & 0x0f != 0 || tcp[13] & !PSH != ACK {
        return part;
    }
    let options = &tcp[TCP_HEADER..data];
    if !options.is_empty() && !(options.len() == TIME_LEN && options.starts_with(&TIME)) {
        return part;
    }
    let of_the_data = sum(&tcp[data..]);
    let whole = add(add(pseudo(ip, ipv6, tcp.len()), sum(&tcp[..data])), of_the_data);
    if whole != 0xffff {
        return part;
    }
    let tcp_at = ETHERNET_HEADER + header;
    let push = tcp[13] & PSH != 0;
    Kind::Segment(Segment { ipv6, tcp: tcp_at, data: tcp_at + data, push, sum: of_the_data })
}

/// The sum of what TCP's checksum has of the IP header.
fn pseudo(ip: &[u8], ipv6: bool, len: usize) -> u16 {
    let addresses = if ipv6 { &ip[8..40] } else { &ip[12..20] };
    // The length is of 32 bits with IPv6, though it never needs them here.
    add(sum(addresses), fold(u32::from(TCP) + len as u32))
}

/// The headers without what may differ between two segments that are joined.
fn common(frame: &[u8], segment: &Segment) -> [u8; LONGEST_HEADERS] {
    let mut headers = [0; LONGEST_HEADERS];
    headers[..segment.data].copy_from_slice(&frame[..segment.data]);
    let (ip, tcp) = (ETHERNET_HEADER, segment.tcp);
    if segment.ipv6 {
        put(&mut headers, ip + 4, 0);
    } else {
        // The length, the number of the packet and the checksum.
        for at in [2, 4, 10] {
            put(&mut headers, ip + at, 0);
        }
    }
    headers[tcp + 4..tcp + 8].fill(0);
    headers[tcp + 13] &= !PSH;
    put(&mut headers, tcp + 16, 0);
    headers
}

/// Segments that are being joined. Only the first is kept here, as the data of the others needs no header.
pub(super) struct Join {
    /// The first frame. Its headers become those of the whole.
    pub first: Vec<u8>,
    segment: Segment,
    common: [u8; LONGEST_HEADERS],
    /// The number in the stream that the next one starts at.
    next: u32,
    /// How much data each has but the last, and how much there is in all.
    each: usize,
    data: usize,
    sum: u16,
    push: bool,
    ended: bool,
}

impl Join {
    pub fn new(frame: &[u8], segment: Segment) -> Self {
        let data = frame.len() - segment.data;
        let number = [0, 1, 2, 3].map(|n| frame[segment.tcp + 4 + n]);
        Self {
            first: frame.to_vec(),
            segment,
            common: common(frame, &segment),
            next: u32::from_be_bytes(number).wrapping_add(data as u32),
            each: data,
            data,
            sum: segment.sum,
            push: segment.push,
            ended: segment.push,
        }
    }

    /// Whether this frame is of the same connection, and so must not get ahead of these.
    pub fn is_of(&self, frame: &[u8], ipv6: bool) -> bool {
        let addresses = if self.segment.ipv6 { 22..54 } else { 26..34 };
        let ports = self.segment.tcp..self.segment.tcp + 4;
        self.segment.ipv6 == ipv6
            && self.first[addresses.clone()] == frame[addresses]
            && self.first[ports.clone()] == frame[ports]
    }

    pub fn ipv6(&self) -> bool {
        self.segment.ipv6
    }

    /// Whether nothing is to come behind these any more.
    pub fn ended(&self) -> bool {
        self.ended
    }

    /// Whether this frame has what comes next, and nothing else that is new.
    pub fn takes(&self, frame: &[u8], segment: &Segment) -> bool {
        let number = [0, 1, 2, 3].map(|n| frame[segment.tcp + 4 + n]);
        let data = frame.len() - segment.data;
        let whole = self.segment.data - ETHERNET_HEADER + self.data + data;
        !self.ended
            && segment.data == self.segment.data
            && u32::from_be_bytes(number) == self.next
            && data <= self.each
            && whole <= LONGEST
            && common(frame, segment) == self.common
    }

    /// Adds a segment that this [takes](Self::takes).
    pub fn add(&mut self, frame: &[u8], segment: &Segment) {
        let data = frame.len() - segment.data;
        // Behind an odd number of bytes, the high and the low ones of the words change places.
        let sum = if self.data.is_multiple_of(2) { segment.sum } else { segment.sum.swap_bytes() };
        self.sum = add(self.sum, sum);
        self.data += data;
        self.next = self.next.wrapping_add(data as u32);
        self.push = segment.push;
        // A shorter one is the last, as with every other card that does this.
        let whole = self.segment.data - ETHERNET_HEADER + self.data;
        self.ended = segment.push || data < self.each || whole + self.each > LONGEST;
    }

    /// Makes the headers of the first frame those of the whole.
    pub fn finish(&mut self) {
        let Segment { ipv6, tcp, data, .. } = self.segment;
        let len = data - tcp + self.data;
        let ip = &mut self.first[ETHERNET_HEADER..];
        if ipv6 {
            put(ip, 4, len as u16);
        } else {
            put(ip, 2, (IPV4_HEADER + len) as u16);
            put(ip, 10, 0);
            let checksum = !sum(&ip[..IPV4_HEADER]);
            put(ip, 10, checksum);
        }
        let pseudo = pseudo(ip, ipv6, len);
        let headers = &mut self.first[tcp..data];
        headers[13] = ACK | if self.push { PSH } else { 0 };
        put(headers, 16, 0);
        let checksum = !add(add(pseudo, sum(headers)), self.sum);
        put(headers, 16, checksum);
    }
}
