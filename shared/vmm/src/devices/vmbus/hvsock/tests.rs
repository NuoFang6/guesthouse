// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A socket's end between a guest's ring and the program's pipes, both of them the test's own.

use std::sync::mpsc;
use std::time::Duration;

use guesthouse_folders::link::Frame;
use guesthouse_folders::windows::pair;

use super::*;
use crate::devices::vmbus::{InMemoryVmbusChannel, NoopSynicBackend};
use crate::mem::GuestMemory;

const LIMIT: Duration = Duration::from_secs(20);

struct Between {
    _bridge: Arc<VmbusBridge>,
    socket: Arc<HvSocket>,
    /// What the program hears, and how it answers.
    heard: mpsc::Receiver<(Frame, Vec<u8>)>,
    to: Option<io::PipeWriter>,
}

impl Between {
    fn new() -> Self {
        Self::with(|_, ours| HvSocket::new(service_of(564), ours))
    }

    /// One whose program calls the guest. The guest hasn't found the bus, so it's never offered anything here.
    fn calling() -> Self {
        Self::with(|bridge, ours| {
            let socket = HvSocket::calling(service_of(22), ours);
            socket.is_on(bridge.register_device(socket.clone()).unwrap());
            socket
        })
    }

    /// Until the call with this number is the one that the guest may take, or none is.
    fn wants(&self, number: Option<u32>) {
        let end = std::time::Instant::now() + LIMIT;
        while self.socket.shared.lock().wanted != number {
            assert!(std::time::Instant::now() < end);
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn with(make: impl FnOnce(&VmbusBridge, Ends) -> Arc<HvSocket>) -> Self {
        let mem = Arc::new(GuestMemory::new_shm(0, 1 << 20).unwrap());
        let bridge = VmbusBridge::new(mem, Arc::new(NoopSynicBackend), 7, 0, 0).unwrap();
        let (ours, Ends { from, to }) = pair().unwrap();
        let socket = make(&bridge, ours);
        socket.start(&bridge).unwrap();
        let (tell, heard) = mpsc::channel();
        thread::spawn(move || {
            let mut data = Vec::new();
            while let Ok(Some(frame)) = link::read(&from, &mut data) {
                if tell.send((frame, data.clone())).is_err() {
                    break;
                }
            }
        });
        Self { _bridge: bridge, socket, heard, to: Some(to) }
    }

    fn opened(&self, room: usize) -> Arc<InMemoryVmbusChannel> {
        let channel = InMemoryVmbusChannel::new(2, room);
        self.socket.on_open(channel.handle(), &[0; 120]).unwrap();
        channel
    }

    fn closed(&self, channel: &InMemoryVmbusChannel) {
        channel.set_open(false);
        self.socket.on_close();
    }

    fn hears(&self, kind: Kind, connection: u32, data: &[u8]) {
        let (frame, heard) = self.heard.recv_timeout(LIMIT).unwrap();
        assert_eq!(frame, Frame { kind, connection });
        assert!(heard == data, "{} bytes, and not {}", heard.len(), data.len());
    }

    fn answers(&self, kind: Kind, connection: u32, data: &[u8]) {
        link::write(self.to.as_ref().unwrap(), kind, connection, data).unwrap();
    }
}

fn packet(payload: Vec<u8>) -> VmbusPacket {
    VmbusPacket { kind: VmbusPacketKind::Inband, flags: 0, transaction_id: 0, ranges: Vec::new(), payload }
}

/// The guest writes `data`, in a ring where packets are rounded up.
fn writes(between: &Between, channel: &Arc<InMemoryVmbusChannel>, data: &[u8]) {
    let mut payload = packet_of(data);
    payload.resize(payload.len().next_multiple_of(8), 0xee);
    channel.push_from_guest(packet(payload));
    between.socket.on_notify(&channel.handle());
}

/// The next packet for the guest, which takes it out of its ring.
fn reads(between: &Between, channel: &InMemoryVmbusChannel) -> Vec<u8> {
    let end = std::time::Instant::now() + LIMIT;
    while std::time::Instant::now() < end {
        if let Some(packet) = channel.pop_to_guest() {
            let channel = between.socket.shared.lock().channel.clone();
            if let Some(channel) = channel {
                between.socket.on_notify(&channel);
            }
            return bytes_in(&packet).unwrap().to_vec();
        }
        thread::sleep(Duration::from_millis(1));
    }
    panic!("nothing came");
}

#[test]
fn a_ports_service_is_the_one_that_linux_knows() {
    assert_eq!(VmbusGuid::parse("00000234-facb-11e6-bd58-64006a7986d3"), Ok(service_of(564)));
}

#[test]
fn bytes_go_both_ways_as_they_are() {
    let between = Between::new();
    let channel = between.opened(1 << 20);
    between.hears(Kind::Open, 1, b"");
    for text in ["a", "of nine b", &"long".repeat(1000)] {
        writes(&between, &channel, text.as_bytes());
        between.hears(Kind::Data, 1, text.as_bytes());
        between.answers(Kind::Data, 1, text.as_bytes());
        assert_eq!(reads(&between, &channel), text.as_bytes());
    }
}

/// More than there is room for in the ring, which the guest reads bit by bit.
#[test]
fn an_answer_waits_until_the_guest_has_room() {
    let between = Between::new();
    let channel = between.opened(MOST + HEADER);
    between.hears(Kind::Open, 1, b"");
    let much: Vec<u8> = (0..60_000u32).map(|n| (n % 251) as u8).collect();
    between.answers(Kind::Data, 1, &much);
    let mut read = Vec::new();
    while read.len() < much.len() {
        let part = reads(&between, &channel);
        assert!(!part.is_empty() && part.len() <= MOST);
        read.extend(part);
    }
    assert!(read == much);
}

#[test]
fn a_guest_that_has_said_all_or_nonsense_is_through() {
    let gpa = VmbusPacket { kind: VmbusPacketKind::GpaDirect, ..packet(packet_of(b"x")) };
    let mut other_type = packet_of(b"x");
    other_type[0] = 2;
    let mut too_long = packet_of(b"x");
    too_long[4] = 2;
    let ends = [packet(packet_of(b"")), packet(vec![1, 0, 0, 0]), packet(other_type), packet(too_long), gpa];
    let between = Between::new();
    for (end, number) in ends.into_iter().zip(1..) {
        let channel = between.opened(1 << 20);
        between.hears(Kind::Open, number, b"");
        channel.push_from_guest(end);
        between.socket.on_notify(&channel.handle());
        between.hears(Kind::Close, number, b"");
        between.closed(&channel);
    }
}

#[test]
fn what_is_left_of_one_connection_is_not_the_nexts() {
    let between = Between::new();
    // One that waits for room as it ends.
    let first = between.opened(MOST + HEADER);
    between.hears(Kind::Open, 1, b"");
    between.answers(Kind::Data, 1, &[1; 40_000]);
    reads(&between, &first);
    between.closed(&first);
    between.hears(Kind::Close, 1, b"");
    let second = between.opened(1 << 20);
    between.hears(Kind::Open, 2, b"");
    between.answers(Kind::Data, 1, b"late");
    between.answers(Kind::Close, 1, b"");
    between.answers(Kind::Data, 2, b"new");
    assert_eq!(reads(&between, &second), b"new");
    // The program's last word is that there comes no more.
    between.answers(Kind::Close, 2, b"");
    assert_eq!(reads(&between, &second), b"");
}

#[test]
fn nobody_is_there_once_the_program_is_gone() {
    let mut between = Between::new();
    assert!(between.socket.is_socket() && between.socket.is_ready());
    between.to = None;
    let end = std::time::Instant::now() + LIMIT;
    while between.socket.is_ready() {
        assert!(std::time::Instant::now() < end);
        thread::sleep(Duration::from_millis(1));
    }
    let channel = InMemoryVmbusChannel::new(2, 100);
    assert!(between.socket.on_open(channel.handle(), &[0; 120]).is_err());
}

#[test]
fn a_program_that_calls_the_guest_hears_when_it_is_taken() {
    let between = Between::calling();
    assert!(!between.socket.is_ready(), "the guest can't ask for it");
    let nobody = InMemoryVmbusChannel::new(2, 100);
    assert!(between.socket.on_open(nobody.handle(), &[0; 120]).is_err(), "nobody has called");
    for number in [5, 9] {
        between.answers(Kind::Open, number, b"");
        between.wants(Some(number));
        let channel = between.opened(1 << 20);
        between.hears(Kind::Open, number, b"");
        // Said again just as it was taken.
        between.answers(Kind::Open, number, b"");
        between.answers(Kind::Data, number, b"hello");
        assert_eq!(reads(&between, &channel), b"hello");
        writes(&between, &channel, b"and back");
        between.hears(Kind::Data, number, b"and back");
        between.answers(Kind::Close, number, b"");
        assert_eq!(reads(&between, &channel), b"");
        between.closed(&channel);
        between.hears(Kind::Close, number, b"");
        // It's over, and isn't called for once more.
        between.answers(Kind::Open, number, b"");
        between.answers(Kind::Open, number + 1, b"");
        between.wants(Some(number + 1));
        between.answers(Kind::Close, number + 1, b"");
        between.wants(None);
        assert!(between.socket.on_open(nobody.handle(), &[0; 120]).is_err(), "it was called off");
    }
}

#[test]
fn a_call_ends_with_its_program() {
    let mut between = Between::calling();
    between.answers(Kind::Open, 1, b"");
    between.wants(Some(1));
    between.to = None;
    between.wants(None);
    let channel = InMemoryVmbusChannel::new(2, 100);
    assert!(between.socket.on_open(channel.handle(), &[0; 120]).is_err());
}
