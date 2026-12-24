// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A guest that sends all it may, to a program on the host that reads slowly or not at all.

use super::*;
use crate::net::dhcp_dns::{GUEST_IPV4, GW_IPV4, GW_IPV6_ULA, GW_MAC};
#[cfg(windows)]
use crate::net::nat::awake;
use crate::net::nat::tests_v6::{GUEST_V6, Nat};
use smoltcp::socket::tcp::{Socket, State};
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

const FIN: u8 = 0x01;
const SYN: u8 = 0x02;
const RST: u8 = 0x04;
const ACK: u8 = 0x10;
const GUEST_PORT: u16 = 40_000;
/// The scale of a buffer of 1 MiB, which a first connection gets.
const SCALE: u32 = 5;

/// What a segment has besides its ends.
#[derive(Clone, Copy)]
struct Tcp<'a> {
    seq: u32,
    ack: u32,
    flags: u8,
    window: u16,
    options: &'a [u8],
    data: &'a [u8],
}

const PLAIN: Tcp = Tcp { seq: 0, ack: 1, flags: ACK, window: 1000, options: &[], data: &[] };

/// A frame with right sums, from the guest or to it.
fn frame(v6: bool, from_guest: bool, host_port: u16, tcp: Tcp) -> Vec<u8> {
    let header = 20 + tcp.options.len();
    let len = header + tcp.data.len();
    let guest_mac = crate::NetConfig::default().mac;
    let (from_mac, to_mac) = if from_guest { (guest_mac, GW_MAC.0) } else { (GW_MAC.0, guest_mac) };
    let (from_port, to_port) = if from_guest { (GUEST_PORT, host_port) } else { (host_port, GUEST_PORT) };
    let mut frame = [to_mac, from_mac].concat();
    if v6 {
        let (from, to) = if from_guest { (GUEST_V6, GW_IPV6_ULA) } else { (GW_IPV6_ULA, GUEST_V6) };
        frame.extend(ETH_P_IPV6.to_be_bytes());
        frame.extend([0x60, 0, 0, 0]);
        frame.extend((len as u16).to_be_bytes());
        frame.extend([IPPROTO_TCP, 64]);
        frame.extend([from.octets(), to.octets()].concat());
    } else {
        let (from, to) = if from_guest { (GUEST_IPV4, GW_IPV4) } else { (GW_IPV4, GUEST_IPV4) };
        frame.extend(ETH_P_IP.to_be_bytes());
        frame.extend([0x45, 0]);
        frame.extend((20 + len as u16).to_be_bytes());
        frame.extend([0, 0, 0, 0, 64, IPPROTO_TCP, 0, 0]);
        frame.extend([from.octets(), to.octets()].concat());
        let sum = sum(&frame[ETH_HLEN..]);
        frame[ETH_HLEN + 10..ETH_HLEN + 12].copy_from_slice(&sum.to_be_bytes());
    }
    let begins = frame.len();
    frame.extend([from_port, to_port].map(u16::to_be_bytes).concat());
    frame.extend([tcp.seq, tcp.ack].map(u32::to_be_bytes).concat());
    frame.extend([(header as u8 / 4) << 4, tcp.flags]);
    frame.extend(tcp.window.to_be_bytes());
    frame.extend([0; 4]);
    frame.extend(tcp.options);
    frame.extend(tcp.data);
    let sum = tcp_sum(&frame);
    frame[begins + 16..begins + 18].copy_from_slice(&sum.to_be_bytes());
    frame
}

fn sum(bytes: &[u8]) -> u16 {
    let mut sum: u32 =
        bytes.chunks(2).map(|two| u32::from(two[0]) << 8 | u32::from(*two.get(1).unwrap_or(&0))).sum();
    while sum > 0xffff {
        sum = (sum >> 16) + (sum & 0xffff);
    }
    !(sum as u16)
}

/// The sum over a frame's TCP segment as it is, which is 0 with the right one in it.
fn tcp_sum(frame: &[u8]) -> u16 {
    let v6 = short(frame, 12) == ETH_P_IPV6;
    let (ends, begins) = if v6 { (ETH_HLEN + 8, ETH_HLEN + 40) } else { (ETH_HLEN + 12, ETH_HLEN + 20) };
    let tcp = &frame[begins..];
    let mut all = frame[ends..begins].to_vec();
    all.extend((tcp.len() as u32).to_be_bytes());
    all.extend([0, 0, 0, IPPROTO_TCP]);
    all.extend(tcp);
    sum(&all)
}

fn short(bytes: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([bytes[at], bytes[at + 1]])
}

fn number(bytes: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

/// The TCP segment in a frame.
fn segment(frame: &[u8]) -> Option<&[u8]> {
    match short(frame, 12) {
        ETH_P_IP if frame[ETH_HLEN + 9] == IPPROTO_TCP => Some(&frame[ETH_HLEN + 20..]),
        ETH_P_IPV6 if frame[ETH_HLEN + 6] == IPPROTO_TCP => Some(&frame[ETH_HLEN + 40..]),
        _ => None,
    }
}

/// Whether `a` comes after `b`. The numbers begin again at 0 behind the last one.
fn after(a: u32, b: u32) -> bool {
    a.wrapping_sub(b) as i32 > 0
}

#[test]
fn a_window_gets_one_step_smaller_and_nothing_else_changes() {
    for v6 in [false, true] {
        for window in [0, 1, 2, 0x100, 0x8000, 0xffff] {
            // Among so many numbers there are sums at both ends of their range.
            for seq in 0..if window == 1 { 70_000 } else { 100 } {
                let mut now = frame(v6, false, 80, Tcp { seq, window, data: b"data", ..PLAIN });
                let mut wrong = now.clone();
                keep_a_step_back(&mut now);
                assert_eq!(tcp_sum(&now), 0, "the sum is wrong for {seq} and {window}");
                let expected = Tcp { seq, window: window.saturating_sub(1), data: b"data", ..PLAIN };
                let mut expected = frame(v6, false, 80, expected);
                // 0 has two forms in such a sum.
                let at = now.len() - 4 - 4;
                expected[at..at + 2].copy_from_slice(&now[at..at + 2]);
                assert!(now == expected, "{seq}, {window}");
                if seq == 0 {
                    wrong[at] ^= 0x40;
                    keep_a_step_back(&mut wrong);
                    assert_ne!(tcp_sum(&wrong), 0, "a wrong sum is right now");
                }
            }
        }

        // What isn't TCP stays as it is, and so does a frame that ends too early.
        let whole = frame(v6, false, 80, PLAIN);
        let mut udp = whole.clone();
        udp[ETH_HLEN + if v6 { 6 } else { 9 }] = 17;
        let mut arp = whole.clone();
        arp[12..14].copy_from_slice(&[8, 6]);
        let short = (0..whole.len()).map(|len| whole[..len].to_vec());
        for before in short.chain([udp, arp]) {
            let mut now = before.clone();
            keep_a_step_back(&mut now);
            assert!(now == before, "{} bytes", before.len());
        }
    }
}

/// A guest with a connection to a program on the host, and what went over it.
struct Connection {
    nat: Nat,
    v6: bool,
    port: u16,
    program: TcpStream,
    /// The guest's first number, the one it sends next, and the host's next one.
    first: u32,
    sent: u32,
    got: u32,
    /// How far the host has everything, how far the guest may send, and the furthest that this ever was.
    acked: u32,
    end: u32,
    furthest: u32,
    received: Vec<u8>,
    /// Segments with data from before `got`.
    again: usize,
}

impl Connection {
    fn new(v6: bool) -> Self {
        let here: IpAddr = if v6 { Ipv6Addr::LOCALHOST.into() } else { Ipv4Addr::LOCALHOST.into() };
        let listener = TcpListener::bind((here, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut nat = Nat::new(true);
        // The numbers begin again at 0 on the way.
        let first = 0u32.wrapping_sub(1 << 20);
        let options = [2, 4, 5, 180, 1, 3, 3, 7];
        let syn = Tcp { seq: first.wrapping_sub(1), ack: 0, flags: SYN, options: &options, ..PLAIN };
        nat.engine.process_guest_frame(&frame(v6, true, port, syn));
        let late = Instant::now() + Duration::from_secs(30);
        let answer = loop {
            nat.complete_pending();
            if let Some(answer) = nat.answers().into_iter().find(|answer| segment(answer).is_some()) {
                break answer;
            }
            assert!(Instant::now() < late, "no answer to the SYN");
            thread::sleep(Duration::from_millis(1));
        };
        let answer = segment(&answer).unwrap();
        assert_eq!(answer[13], SYN | ACK);
        // A SYN's window has no scale yet.
        let end = first.wrapping_add(short(answer, 14).into());
        let program = listener.accept().unwrap().0;
        program.set_nonblocking(true).unwrap();
        let got = number(answer, 4).wrapping_add(1);
        let received = Vec::new();
        let mut this = Self {
            nat,
            v6,
            port,
            program,
            first,
            sent: first,
            got,
            acked: first,
            end,
            furthest: end,
            received,
            again: 0,
        };
        this.ack();
        this.turn();
        this
    }

    /// Says what it got, and how much room it has.
    fn say(&mut self, window: u16) {
        let tcp = Tcp { seq: self.sent, ack: self.got, window, ..PLAIN };
        self.nat.engine.process_guest_frame(&frame(self.v6, true, self.port, tcp));
    }

    fn send(&mut self, seq: u32, data: &[u8]) {
        let tcp = Tcp { seq, ack: self.got, window: 0x2000, data, ..PLAIN };
        self.nat.engine.process_guest_frame(&frame(self.v6, true, self.port, tcp));
    }

    fn ack(&mut self) {
        self.send(self.sent, &[]);
    }

    /// What the guest sends at these numbers.
    fn data(&self, from: u32, len: u32) -> Vec<u8> {
        let at = from.wrapping_sub(self.first);
        (at..at + len).map(|n| (n % 251) as u8).collect()
    }

    /// The guest has nothing more to send.
    fn finish(&mut self) {
        let tcp = Tcp { seq: self.sent, ack: self.got, flags: ACK | FIN, window: 0x2000, ..PLAIN };
        self.nat.engine.process_guest_frame(&frame(self.v6, true, self.port, tcp));
        self.sent = self.sent.wrapping_add(1);
    }

    fn send_new(&mut self, len: u32) {
        let data = self.data(self.sent, len);
        self.send(self.sent, &data);
        self.sent = self.sent.wrapping_add(len);
    }

    /// One round of the NAT, as its thread does it. Gives the number of segments that came from it.
    fn turn(&mut self) -> usize {
        let mut frames = self.nat.answers();
        for id in self.nat.engine.tcp_conns.keys().copied().collect::<Vec<_>>() {
            self.nat.engine.mark_tcp_ready(id);
        }
        self.nat.engine.pump_ready_tcp_conns();
        frames.extend(self.nat.answers());
        let mut count = 0;
        for tcp in frames.iter().filter_map(|frame| segment(frame)) {
            count += 1;
            if tcp[13] & RST != 0 {
                continue;
            }
            self.acked = number(tcp, 8);
            self.end = self.acked.wrapping_add(u32::from(short(tcp, 14)) << SCALE);
            if after(self.end, self.furthest) {
                self.furthest = self.end;
            }
            let data = &tcp[usize::from(tcp[12] >> 4) * 4..];
            self.again += usize::from(!data.is_empty() && after(self.got, number(tcp, 4)));
            if number(tcp, 4) == self.got {
                self.received.extend(data);
                self.got = self.got.wrapping_add(data.len() as u32);
            }
        }
        count
    }

    /// The guest sends all it was ever let send, until there is no more room. The program reads nothing.
    fn fill(&mut self) {
        let started = Instant::now();
        let mut since = started;
        // The host's own buffers take more for a moment after they were full.
        while since.elapsed() < Duration::from_millis(200) {
            assert!(started.elapsed() < Duration::from_secs(60), "it is never full");
            let room = self.furthest.wrapping_sub(self.sent);
            if room > 0 && self.end != self.acked {
                // Single bytes at last, so that the window ends wherever it can.
                self.send_new(if room > 100 { (room - 64).min(1400) } else { 1 });
                since = Instant::now();
            } else {
                thread::sleep(Duration::from_millis(1));
            }
            self.turn();
        }
        let rest = self.furthest.wrapping_sub(self.sent);
        assert!((1..32).contains(&rest), "{rest} bytes that it was let send once");
        self.send_new(rest);
        self.turn();
    }

    /// Nothing more fits into the guest's queue, nor behind it.
    fn fill_queue(&mut self) {
        let sink = &mut self.nat.engine.dev.tx_sink;
        while sink.has_space_for(1514) {
            sink.send_frame(&[0; 1514]);
        }
        (0..64).for_each(|_| sink.send_frame(&[0; 1514]));
    }

    fn socket(&mut self) -> &mut Socket<'static> {
        let handle = self.nat.engine.tcp_conns.values().next().unwrap().smol_handle;
        self.nat.engine.sockets.get_mut(handle)
    }

    fn read(&mut self, len: usize) -> Vec<u8> {
        let mut some = vec![0; len];
        match self.program.read(&mut some) {
            Ok(len) => some.truncate(len),
            Err(err) if err.kind() == ErrorKind::WouldBlock => some.clear(),
            Err(err) => panic!("{err}"),
        }
        some
    }
}

#[test]
fn a_guest_never_has_to_send_anything_again() {
    const SIZE: u32 = 6 << 20;
    for v6 in [false, true] {
        let mut connection = Connection::new(v6);
        connection.fill();
        assert_eq!(connection.acked, connection.sent, "the last bytes are cut off (IPv6: {v6})");

        // The program reads a bit, and the guest sends to the end again, in pieces of every size.
        let (mut read, mut n) = (Vec::new(), 1u32);
        let late = Instant::now() + Duration::from_secs(60);
        while read.len() < SIZE as usize {
            assert!(Instant::now() < late, "{} bytes came", read.len());
            n = n.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            read.extend(connection.read((n >> 8) as usize % 100_000));
            connection.turn();
            while after(connection.furthest, connection.sent) {
                let room = connection.furthest.wrapping_sub(connection.sent);
                n = n.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                connection.send_new((1 + (n >> 8) % 1400).min(room));
                connection.turn();
                assert_eq!(connection.acked, connection.sent, "something is cut off (IPv6: {v6})");
            }
            // And its ACKs are heard, wherever the window ends.
            assert_eq!(connection.socket().send_slice(b"answer").unwrap(), 6);
            connection.turn();
            assert_eq!(connection.socket().send_queue(), 6);
            connection.ack();
            connection.turn();
            assert_eq!(connection.socket().send_queue(), 0, "an ACK is dropped (IPv6: {v6})");
        }
        assert!(read == connection.data(connection.first, read.len() as u32), "it came changed");
    }
}

#[test]
fn what_a_guest_threw_away_comes_again_at_once() {
    const SIZE: usize = 100_000;
    let data: Vec<u8> = (0..SIZE).map(|n| (n % 241) as u8).collect();
    for (v6, window) in [(false, 5), (false, 0x2000), (true, 5), (true, 0x2000)] {
        let what = format!("IPv6: {v6}, window: {window}");
        let mut connection = Connection::new(v6);
        for kept in [1000, 0, SIZE - 1] {
            assert_eq!(connection.program.write(&data).unwrap(), SIZE);
            let start = connection.got;
            let late = Instant::now() + Duration::from_secs(30);
            while connection.received.len() < SIZE {
                assert!(Instant::now() < late, "{} bytes came ({what})", connection.received.len());
                connection.turn();
            }
            // Its memory is full. It keeps the first bytes only, and shuts its window.
            connection.received.truncate(kept);
            connection.got = start.wrapping_add(kept as u32);
            connection.say(0);
            for _ in 0..10 {
                assert_eq!(connection.turn(), 0, "a guest without room is sent something ({what})");
            }
            // From the word of new room on, each turn brings the next bytes, without any wait.
            while connection.received.len() < SIZE {
                connection.say(window);
                let before = connection.received.len();
                connection.turn();
                assert!(connection.received.len() > before, "nothing comes after {before} bytes ({what})");
            }
            assert!(connection.received == data, "it came changed ({what})");
            connection.ack();
            connection.turn();
            assert_eq!(connection.socket().send_queue(), 0, "it isn't done ({what})");
            assert_eq!(connection.turn(), 0, "something comes for nothing ({what})");
            connection.received.clear();
        }
    }
}

/// It takes only what comes next, and says nothing of what it throws away behind that.
#[test]
fn a_guest_that_stays_short_of_memory_misses_nothing_for_long() {
    const SIZE: usize = 8 << 20;
    let data: Vec<u8> = (0..SIZE).map(|n| (n % 241) as u8).collect();
    for v6 in [false, true] {
        let mut connection = Connection::new(v6);
        let (mut written, mut acked, mut rounds, mut most) = (0, 0, 0, 0);
        let late = Instant::now() + Duration::from_secs(60);
        for shut_at in [1 << 20, 2 << 20] {
            // It gets a buffer full, keeps the first bytes, and shuts its window.
            while connection.received.len() < shut_at {
                assert!(Instant::now() < late, "{} bytes came (IPv6: {v6})", connection.received.len());
                written += connection.program.write(&data[written..]).unwrap_or(0);
                connection.turn();
                if connection.received.len() < shut_at {
                    acked = connection.received.len();
                    connection.ack();
                }
            }
            while connection.turn() > 0 {}
            let kept = acked + 1000;
            assert!(kept < connection.received.len());
            connection.got = connection.got.wrapping_sub((connection.received.len() - kept) as u32);
            connection.received.truncate(kept);
            connection.say(0);
            connection.turn();
            let end = connection.received.len() + connection.socket().send_queue();
            connection.ack();
            while connection.received.len() < end {
                written += connection.program.write(&data[written..]).unwrap_or(0);
                let (before, again) = (connection.received.len(), connection.again);
                connection.turn();
                assert!(
                    connection.received.len() > before,
                    "nothing comes after {before} bytes (IPv6: {v6})"
                );
                // A guest would wait with its ACK if a single segment came only once.
                let is_answered_at_once =
                    connection.again > again || connection.received.len() - before > 1460;
                assert!(is_answered_at_once, "it comes once after {before} bytes (IPv6: {v6})");
                acked = connection.received.len();
                connection.ack();
                rounds += 1;
            }
        }
        // Its own window counts again.
        while connection.received.len() < SIZE {
            assert!(Instant::now() < late, "{} bytes came (IPv6: {v6})", connection.received.len());
            written += connection.program.write(&data[written..]).unwrap_or(0);
            let before = connection.received.len();
            connection.turn();
            most = most.max(connection.received.len() - before);
            connection.ack();
        }
        assert!(connection.received == data, "it came changed (IPv6: {v6})");
        assert!(rounds > 100, "nothing was missing (IPv6: {v6})");
        assert!(most > 100_000, "{most} bytes at once at most (IPv6: {v6})");
    }
}

/// Its queue is full just when it is to get again what it threw away.
#[test]
fn what_is_sent_again_waits_for_room_in_the_queue() {
    // It shuts its window (0), sends an ACK (a), data of its own (d) or its FIN (f), and the NAT has a turn (t).
    // It throws away what comes, and its queue is full again (x). It has more and more room (1, 2, 3).
    let kinds = [
        "0at",
        "aaaat",
        "0atttt",
        "aaaatttt",
        "0atdt",
        "aaaatdt",
        "0atdtdatdt",
        "aaaadt",
        "aadaaat",
        "0datdat",
        "aaaataaat",
        "aaaft",
        "aaaaft",
        "aaaatft",
        "0atft",
        "0axd123t",
        "0axd123tttt",
        "0axaaat",
    ];
    thread::scope(|scope| {
        for does in kinds {
            scope.spawn(move || {
                for (v6, is_idle) in [(false, false), (true, false), (false, true), (true, true)] {
                    it_gets_what_it_misses_after(does, v6, is_idle);
                }
            });
        }
    });
}

fn it_gets_what_it_misses_after(does: &str, v6: bool, is_idle: bool) {
    const SIZE: usize = 100_000;
    let data: Vec<u8> = (0..SIZE).map(|n| (n % 241) as u8).collect();
    let what = format!("IPv6: {v6}, it does {does}, idle before: {is_idle}");
    let mut connection = Connection::new(v6);
    for kept in [0, 1000] {
        // As an answer to being asked whether it's still there.
        for _ in 0..if is_idle { 5 } else { 0 } {
            connection.ack();
            connection.turn();
        }
        assert_eq!(connection.program.write(&data).unwrap(), SIZE);
        let start = connection.got;
        let late = Instant::now() + Duration::from_secs(10);
        while connection.received.len() < SIZE {
            assert!(Instant::now() < late, "{} bytes came ({what})", connection.received.len());
            connection.turn();
        }
        connection.received.truncate(kept);
        connection.got = start.wrapping_add(kept as u32);
        connection.fill_queue();
        for does in does.chars() {
            match does {
                '0' => connection.say(0),
                'a' => connection.ack(),
                'd' => connection.send_new(10),
                'f' => connection.finish(),
                'x' => {
                    while !connection.nat.answers().is_empty() {}
                    connection.fill_queue();
                }
                '1'..='9' => connection.say(0x2000 + does as u16),
                _ => {
                    let engine = &mut connection.nat.engine;
                    engine.dev.tx_sink.drain_deferred();
                    engine.repeat_what_was_refused();
                    engine.iface.poll(engine.smol_now(), &mut engine.dev, &mut engine.sockets);
                }
            }
        }
        // From now on it takes what comes.
        let started = Instant::now();
        while connection.received.len() < SIZE {
            let len = connection.received.len();
            assert!(started.elapsed() < Duration::from_secs(5), "{len} bytes came ({what}, {kept} kept)");
            if connection.turn() > 0 {
                connection.ack();
            } else {
                thread::sleep(Duration::from_millis(1));
            }
        }
        assert!(connection.received == data, "it came changed ({what})");
        connection.ack();
        connection.turn();
        assert_eq!(connection.socket().send_queue(), 0, "it isn't done ({what})");
        connection.received.clear();
        if does.contains('f') {
            break;
        }
    }
}

/// It says what it misses without end, and takes nothing.
#[test]
fn a_guest_that_takes_nothing_has_no_more_and_more_kept_for_it() {
    const SIZE: usize = 100_000;
    for v6 in [false, true] {
        let mut connection = Connection::new(v6);
        assert_eq!(connection.program.write(&[7; SIZE]).unwrap(), SIZE);
        let start = connection.got;
        while connection.received.len() < SIZE {
            connection.turn();
        }
        connection.got = start;
        let engine = &mut connection.nat.engine;
        while engine.dev.tx_sink.has_space_for(1514) {
            engine.dev.tx_sink.send_frame(&[0; 1514]);
        }
        for n in 0..20_000 {
            connection.say([0, 0x2000, 0x2000, 0x2000, 0x2000, 0x1000][n % 6]);
            if n % 7 == 0 {
                let engine = &mut connection.nat.engine;
                engine.dev.tx_sink.drain_deferred();
                engine.repeat_what_was_refused();
                engine.iface.poll(engine.smol_now(), &mut engine.dev, &mut engine.sockets);
                let sink = &engine.dev.tx_sink;
                assert!(sink.deferred.len() <= 64 && engine.dev.ingress.is_empty(), "IPv6: {v6}");
                // Nothing is due at once either, as it has to make room first.
                assert_ne!(engine.compute_wait_timeout(), Some(Duration::ZERO), "IPv6: {v6}");
            }
        }
    }
}

/// A program in it reads slowly. It has thrown nothing away.
#[test]
fn a_guest_that_was_only_full_gets_nothing_twice() {
    const STEP: u32 = 1 << 7;
    const ROOM: u32 = 0x2000 * STEP;
    let data: Vec<u8> = (0..3 * ROOM).map(|n| (n % 241) as u8).collect();
    for v6 in [false, true] {
        let mut connection = Connection::new(v6);
        let mut written = 0;
        let mut shut = 0;
        let mut acked = connection.got;
        let mut end = acked.wrapping_add(ROOM);
        // Until it is full, its window ends at the same place, and never before that.
        let mut say = |connection: &mut Connection, ack: u32| {
            let steps = end.wrapping_sub(ack).div_ceil(STEP);
            end = ack.wrapping_add(steps * STEP);
            let got = std::mem::replace(&mut connection.got, ack);
            connection.say(steps as u16);
            connection.got = got;
            if steps == 0 {
                end = end.wrapping_add(ROOM);
                shut += 1;
            }
        };
        let late = Instant::now() + Duration::from_secs(60);
        while connection.received.len() < data.len() {
            assert!(Instant::now() < late, "{} bytes came (IPv6: {v6})", connection.received.len());
            written += connection.program.write(&data[written..]).unwrap_or(0);
            connection.turn();
            // With much on the way, it has seen only half of it when it answers.
            let new = connection.got.wrapping_sub(acked);
            acked = acked.wrapping_add(if new > 10_000 { new / 2 } else { new });
            say(&mut connection, acked);
        }
        assert!(connection.received == data, "it came changed (IPv6: {v6})");
        assert!(shut > 1, "it was never full (IPv6: {v6})");
        assert_eq!(connection.again, 0, "segments that came again (IPv6: {v6})");
    }
}

#[test]
fn a_guest_that_never_heard_of_new_room_learns_of_it_when_it_asks() {
    let mut connection = Connection::new(false);
    connection.fill();
    assert_eq!(connection.end, connection.sent, "there is no room");
    let end = connection.end;
    // The program reads it all, and the word of that is lost.
    let late = Instant::now() + Duration::from_secs(30);
    while connection.socket().recv_queue() > 0 {
        assert!(Instant::now() < late, "the program doesn't get it");
        connection.read(1 << 20);
        connection.turn();
    }
    assert!(after(connection.end, end));
    connection.nat.engine.start_time -= Duration::from_secs(2);
    connection.end = end;
    // As Linux asks: from before the last byte, without data.
    connection.send(connection.sent.wrapping_sub(1), &[]);
    connection.turn();
    assert!(after(connection.end, end), "it isn't told");
}

#[test]
fn a_guest_is_heard_while_the_program_on_the_host_reads_nothing() {
    const SIZE: usize = 6 << 20;
    for v6 in [false, true] {
        let mut connection = Connection::new(v6);
        connection.fill();
        let mut program = connection.program.try_clone().unwrap();
        let data: Vec<u8> = (0..SIZE).map(|n| (n % 241) as u8).collect();
        let over = AtomicBool::new(false);
        thread::scope(|scope| {
            scope.spawn(|| {
                let mut rest = &data[..];
                while !rest.is_empty() && !over.load(Ordering::Acquire) {
                    match program.write(rest) {
                        Ok(len) => rest = &rest[len..],
                        Err(_) => thread::sleep(Duration::from_millis(1)),
                    }
                }
            });
            let mut moved = Instant::now();
            while connection.received.len() < SIZE && moved.elapsed() < Duration::from_secs(20) {
                let before = connection.received.len();
                connection.turn();
                if connection.received.len() > before {
                    moved = Instant::now();
                    connection.ack();
                } else {
                    thread::sleep(Duration::from_millis(1));
                }
            }
            over.store(true, Ordering::Release);
        });
        assert_eq!(connection.received.len(), SIZE, "the guest gets nothing more (IPv6: {v6})");
        assert!(connection.received == data, "it came changed");
    }
}

/// The other side of a sleep that counts as nothing: a guest or a program that is really gone is still found out.
#[cfg(windows)]
#[test]
fn a_guest_that_is_silent_while_the_pc_is_awake_loses_its_connection() {
    for v6 in [false, true] {
        let mut nat = Connection::new(v6).nat;
        for (seconds, left) in [(60, 1), (120, 0)] {
            crate::net::nat::awake::go_on(Duration::from_secs(seconds));
            nat.answers();
            nat.engine.reap_closed_tcp();
            assert_eq!(nat.engine.tcp_conns.len(), left, "after {seconds} s more (IPv6: {v6})");
        }
    }
}

#[test]
fn acks_without_end_cost_nothing_and_keep_no_connection_alive() {
    let mut connection = Connection::new(false);
    connection.fill();
    let mut answers = 0;
    for _ in 0..200 {
        for _ in 0..100 {
            connection.ack();
        }
        answers += connection.turn();
    }
    // Nothing is due but a sign of life once in a while.
    assert!(answers < 5, "{answers} answers to 20,000 ACKs");
    assert_eq!(connection.nat.engine.tcp_conns.len(), 1);

    // Nothing has moved for longer than a connection may keep the last place, and the ACKs go on.
    connection.nat.engine.budget.max_tcp = 1;
    let other = TcpListener::bind("[::1]:0").unwrap();
    let quiet = *connection.nat.engine.tcp_conns.keys().next().unwrap();
    if let Some(long_ago) = super::super::ConnectionInstant::now().checked_sub(Duration::from_secs(301)) {
        connection.nat.engine.tcp_conns.values_mut().for_each(|conn| conn.last_activity = long_ago);
        connection.ack();
        connection.nat.tcp_pkt(GW_IPV6_ULA, other.local_addr().unwrap().port(), 45_100, 100, 0x02);
        assert!(!connection.nat.engine.tcp_conns.contains_key(&quiet), "it is kept");
    }

    // The program ends without having read.
    let mut connection = Connection::new(false);
    connection.fill();
    let other = TcpListener::bind("127.0.0.1:0").unwrap();
    connection.program = TcpStream::connect(other.local_addr().unwrap()).unwrap();
    let late = Instant::now() + Duration::from_secs(30);
    while !connection.nat.engine.tcp_conns.is_empty() {
        assert!(Instant::now() < late, "it is kept without its program");
        connection.ack();
        connection.turn();
        thread::sleep(Duration::from_millis(1));
    }
}

/// The guest is slow, so there is always something that waits for room, here of others.
#[test]
fn a_connection_that_has_ended_waits_for_its_last_answer_only_while_nobody_needs_its_place() {
    let other = TcpListener::bind("[::1]:0").unwrap();
    for forward_waits in [false, true] {
        let mut connection = Connection::new(false);
        connection.program = TcpStream::connect(other.local_addr().unwrap()).unwrap();
        let late = Instant::now() + Duration::from_secs(30);
        while connection.socket().state() != State::FinWait1 {
            assert!(Instant::now() < late, "the end of the program never came");
            connection.turn();
            thread::sleep(Duration::from_millis(1));
        }
        connection.got = connection.got.wrapping_add(1);
        let fin = Tcp { seq: connection.sent, ack: connection.got, flags: FIN | ACK, ..PLAIN };
        connection.nat.engine.process_guest_frame(&frame(false, true, connection.port, fin));
        connection.turn();
        assert_eq!(connection.socket().state(), State::TimeWait);

        let engine = &mut connection.nat.engine;
        let ended = *engine.tcp_conns.keys().next().unwrap();
        engine.dev.tx_sink.kept_back = true;
        engine.reap_closed_tcp();
        assert!(engine.tcp_conns.contains_key(&ended), "its last answer may be lost");
        engine.budget.max_tcp = 1;
        if forward_waits {
            engine.forwards_paused = true;
            engine.reap_closed_tcp();
        } else {
            let port = other.local_addr().unwrap().port();
            connection.nat.tcp_pkt(GW_IPV6_ULA, port, 45_100, 100, SYN);
            assert_eq!(connection.nat.engine.tcp_conns.len(), 1, "the new one has no place");
        }
        assert!(!connection.nat.engine.tcp_conns.contains_key(&ended), "it is kept");
    }
}

/// Two minutes of silence end a connection, unless the guest can't say anything.
#[cfg(windows)]
#[test]
fn a_held_guest_keeps_its_connections_and_a_silent_one_does_not() {
    for (v6, held) in [(false, true), (true, true), (false, false)] {
        let connection = Connection::new(v6);
        let (mut nat, port) = (connection.nat, connection.port);
        nat.hold(held);
        let before = nat.engine.smol_now();
        awake::go_on(Duration::from_secs(3 * 3600));
        nat.answers();
        if held {
            assert_eq!(nat.engine.smol_now(), before, "its time went on");
            assert_eq!(nat.engine.compute_wait_timeout(), None);
            // One more has no place, and doesn't take the place of the one that is there.
            let places = std::mem::replace(&mut nat.engine.budget.max_tcp, 1);
            nat.tcp_pkt(GW_IPV6_ULA, port, 45_000, 100, SYN);
            assert!(nat.engine.tcp_tuples.keys().map(|tuple| tuple.guest_port).eq([GUEST_PORT]));
            nat.engine.budget.max_tcp = places;
        }
        nat.hold(false);
        nat.answers();
        nat.engine.reap_closed_tcp();
        assert_eq!(nat.engine.tcp_conns.len(), usize::from(held));
        // From then on its silence counts again.
        awake::go_on(Duration::from_secs(600));
        nat.answers();
        nat.engine.reap_closed_tcp();
        assert!(nat.engine.tcp_conns.is_empty());
    }
}
