// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The card against a stand-in for the guest's driver, which has the real bus between it and the card, and real
//! rings in the guest's memory. It writes every message itself, from numbers of its own.

mod broken;
#[cfg(windows)]
mod helper;
mod join;
mod protocol;
mod random;

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::session::{Card, Delivery, Remark, Session};
use super::*;
use crate::devices::vmbus::{
    HypercallInfo, SynicBackend, SynicMsrUpdate, VmbusBridge, VmbusChannelHandle, VmbusDevice,
    VmbusExitHandler,
};
use crate::error::VmmError;
use crate::mem::GuestMemory;
use crate::os::RawObject;

const MAC: [u8; 6] = [0x52, 0x54, 0x00, 0xaa, 0xbb, 0xcc];
const PATIENCE: Duration = Duration::from_secs(5);

const PAGE: u64 = 4096;
const POST: u64 = PAGE;
/// Each ring has a control page and this much data.
const RING: usize = 16 * PAGE as usize;
const TO_HOST: u64 = 0x10 * PAGE;
const TO_GUEST: u64 = TO_HOST + PAGE + RING as u64;
const RECEIVE: u64 = 0x100 * PAGE;
const RECEIVE_LEN: u64 = 16 * PAGE;
const SEND: u64 = 0x200 * PAGE;
/// Five sections, and a bit more.
const SEND_LEN: u64 = 8 * PAGE;
const ELSEWHERE: u64 = 0x300 * PAGE;

const RING_LIST: u32 = 0x100;
const RECEIVE_LIST: u32 = 0x101;
const SEND_LIST: u32 = 0x102;
/// What Linux calls its receive buffer.
const RECEIVE_ID: u32 = 0xcafe;

const INBAND: u16 = 6;
const TRANSFER_PAGES: u16 = 7;
const DIRECT: u16 = 9;
const COMPLETION: u16 = 11;

/// The versions, the newest first, as a driver tries them.
const VERSIONS: [u32; 6] = [0x6_0001, 0x6_0000, 0x5_0000, 0x4_0000, 0x3_0002, 2];
const NEWEST: u32 = VERSIONS[0];

#[derive(Default)]
struct Synic {
    messages: Mutex<VecDeque<Vec<u8>>>,
    /// The guest takes no interrupt for its events.
    masked: AtomicBool,
}

impl SynicBackend for Synic {
    fn num_vcpus(&self) -> Option<u32> {
        Some(1)
    }

    fn post_message(&self, _: u32, _: u8, _: u32, bytes: &[u8]) -> Result<(), VmmError> {
        self.messages.lock().unwrap().push_back(bytes.to_vec());
        Ok(())
    }

    fn signal_event_flag(&self, _: u32, _: u8, _: u16) -> Result<(), VmmError> {
        if self.masked.load(Ordering::Relaxed) { Err(VmmError::NoDevice) } else { Ok(()) }
    }

    fn register_eventfd(&self, _: u32, _: RawObject) -> Result<(), VmmError> {
        Err(VmmError::unsupported("the bus tells the card itself"))
    }

    fn unregister_eventfd(&self, _: u32, _: RawObject) -> Result<(), VmmError> {
        Ok(())
    }

    fn on_synic_msr(&self, _: SynicMsrUpdate) {}
}

fn words(fields: &[u32]) -> Vec<u8> {
    fields.iter().flat_map(|field| field.to_le_bytes()).collect()
}

fn at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

/// A packet that came to the guest.
#[derive(Debug, PartialEq, Eq)]
struct Packet {
    kind: u16,
    flags: u16,
    transaction: u64,
    /// What its header has after the fixed part.
    extra: Vec<u8>,
    payload: Vec<u8>,
}

struct Guest {
    bridge: Arc<VmbusBridge>,
    mem: Arc<GuestMemory>,
    synic: Arc<Synic>,
    transaction: Cell<u64>,
    /// Gives the card its turn, where it has no thread for that.
    turn: Box<dyn Fn()>,
}

impl Guest {
    fn memory() -> Arc<GuestMemory> {
        Arc::new(GuestMemory::new_shm(0, 8 << 20).unwrap())
    }

    /// Finds the card on the bus and opens its channel.
    fn new(mem: Arc<GuestMemory>, card: Arc<dyn VmbusDevice>, turn: Box<dyn Fn()>) -> Self {
        let synic = Arc::new(Synic::default());
        let bridge = VmbusBridge::new(mem.clone(), synic.clone(), 7, 768 << 30, 16 << 30).unwrap();
        bridge.register_device(card).unwrap();
        let guest = Self { bridge, mem, synic, transaction: Cell::new(0x1000), turn };
        guest.find_card();
        guest.open();
        guest
    }

    fn find_card(&self) {
        self.post(&[14, 0, 0x5_0003, 0, 2, 0, 0x3000, 0, 0x4000, 0]);
        self.reply(15);
        self.post(&[3, 0]);
        let offer = self.reply(1);
        let class =
            [0x63, 0x51, 0x61, 0xf8, 0x3e, 0xdf, 0xc5, 0x46, 0x91, 0x3f, 0xf2, 0xd2, 0xf9, 0x65, 0xed, 0x0e];
        assert_eq!(offer[8..24], class);
        assert_eq!(offer[34..40], MAC, "its instance has its address");
        self.reply(4);
    }

    fn hypercall(&self, input: u64, param: u64) {
        let params = [param, 0];
        let call = HypercallInfo { vcpu_idx: 0, input, params, longmode: true, signal_event_inlined: false };
        assert_eq!(self.bridge.on_hypercall(call), 0);
    }

    fn post(&self, message: &[u32]) {
        let mut post = words(&[1, 0, 1, 4 * message.len() as u32]);
        post.extend(words(message));
        self.mem.write_bytes(POST, &post).unwrap();
        self.hypercall(0x5c, POST);
    }

    fn reply(&self, kind: u32) -> Vec<u8> {
        let reply = self.synic.messages.lock().unwrap().pop_front().expect("a reply of the bus");
        assert_eq!(at(&reply, 0), kind);
        reply
    }

    /// Lends the host these pages, in as many messages as it takes.
    fn lend(&self, list: u32, start: u64, len: u64) {
        let pages: Vec<u32> =
            (start / PAGE..(start + len) / PAGE).flat_map(|page| [page as u32, 0]).collect();
        let (first, rest) = pages.split_at(pages.len().min(2 * 26));
        let mut header = vec![8, 0, 1, list, 1 << 16 | (8 + 4 * pages.len() as u32), len as u32, 0];
        header.extend(first);
        self.post(&header);
        for part in rest.chunks(2 * 28) {
            let mut body = vec![9, 0, 0, list];
            body.extend(part);
            self.post(&body);
        }
        assert_eq!(at(&self.reply(10), 16), 0, "the pages are taken");
    }

    fn take_back(&self, list: u32) {
        self.post(&[11, 0, 1, list]);
        assert_eq!(at(&self.reply(12), 8), list);
    }

    fn open(&self) {
        let rings = 2 * (PAGE + RING as u64);
        self.mem.write_bytes(TO_HOST, &vec![0; rings as usize]).unwrap();
        self.lend(RING_LIST, TO_HOST, rings);
        let mut open = vec![5, 0, 1, 1, RING_LIST, 0, 1 + RING as u32 / PAGE as u32];
        open.extend([0; 30]);
        self.post(&open);
        assert_eq!(at(&self.reply(6), 16), 0, "the channel is open");
    }

    fn close(&self) {
        self.post(&[7, 0, 1]);
        self.take_back(RING_LIST);
    }

    fn index(&self, ring: u64, field: u64) -> u32 {
        self.mem.read_u32_le(ring + field).unwrap()
    }

    /// Writes a packet, and signals unless the host has said that it looks anyway.
    fn write(&self, kind: u16, flags: u16, transaction: u64, extra: &[u8], payload: &[u8]) {
        let header = 16 + extra.len();
        let len = (header + payload.len()).next_multiple_of(8);
        let mut packet = Vec::new();
        for field in [kind, (header / 8) as u16, (len / 8) as u16, flags] {
            packet.extend(field.to_le_bytes());
        }
        packet.extend(transaction.to_le_bytes());
        packet.extend(extra);
        packet.extend(payload);
        packet.resize(len, 0);
        let start = self.index(TO_HOST, 0);
        packet.extend((u64::from(start) << 32).to_le_bytes());
        let used = (RING as u32 + start - self.index(TO_HOST, 4)) % RING as u32;
        assert!(packet.len() < RING - used as usize, "the ring to the host is full");
        for (n, word) in packet.as_chunks::<4>().0.iter().enumerate() {
            let place = (start as usize + 4 * n) % RING;
            self.mem.write_bytes(TO_HOST + PAGE + place as u64, word).unwrap();
        }
        self.mem.write_u32_le(TO_HOST, ((start as usize + packet.len()) % RING) as u32).unwrap();
        if self.index(TO_HOST, 8) == 0 {
            self.signal();
        }
    }

    fn signal(&self) {
        self.hypercall(0x1_005d, 1);
    }

    /// Writes a message that the host has to complete, and says by which number it does.
    fn send(&self, kind: u16, extra: &[u8], payload: &[u8]) -> u64 {
        let transaction = self.transaction.get();
        self.transaction.set(transaction + 1);
        self.write(kind, 1, transaction, extra, payload);
        transaction
    }

    fn read(&self) -> Option<Packet> {
        let start = self.index(TO_GUEST, 4);
        if start == self.index(TO_GUEST, 0) {
            return None;
        }
        let copy = |offset: usize, len: usize| -> Vec<u8> {
            let mut bytes = vec![0; len];
            for (n, byte) in bytes.iter_mut().enumerate() {
                let place = (start as usize + offset + n) % RING;
                self.mem.read_bytes(TO_GUEST + PAGE + place as u64, std::slice::from_mut(byte)).unwrap();
            }
            bytes
        };
        let fixed = copy(0, 16);
        let field = |at: usize| u16::from_le_bytes([fixed[at], fixed[at + 1]]);
        let (header, len) = (8 * usize::from(field(2)), 8 * usize::from(field(4)));
        let packet = Packet {
            kind: field(0),
            flags: field(6),
            transaction: u64::from_le_bytes(fixed[8..16].try_into().unwrap()),
            extra: copy(16, header - 16),
            payload: copy(header, len - header),
        };
        self.mem.write_u32_le(TO_GUEST + 4, ((start as usize + len + 8) % RING) as u32).unwrap();
        Some(packet)
    }

    /// The next packet, which may take the card a moment.
    fn next(&self) -> Packet {
        let end = Instant::now() + PATIENCE;
        loop {
            (self.turn)();
            if let Some(packet) = self.read() {
                return packet;
            }
            assert!(Instant::now() < end, "the card says nothing");
        }
    }

    /// The host's completion of what was sent as `transaction`.
    fn completed(&self, transaction: u64) -> Vec<u8> {
        let packet = self.next();
        assert_eq!((packet.kind, packet.transaction), (COMPLETION, transaction), "{packet:x?}");
        packet.payload
    }

    fn ask(&self, fields: &[u32]) -> Vec<u8> {
        let mut message = words(fields);
        message.resize(message.len().max(40), 0);
        self.completed(self.send(INBAND, &[], &message))
    }

    /// Up to where RNDIS begins, with an MTU and both buffers.
    fn negotiate(&self, version: u32, longest_frame: u32) {
        self.negotiate_as(version, longest_frame, 1 << 3);
    }

    /// The same for a driver that says it can do these things.
    fn negotiate_as(&self, version: u32, longest_frame: u32, can: u32) {
        let answer = self.ask(&[1, version, version]);
        assert_eq!((at(&answer, 0), at(&answer, 12)), (2, 1), "version {version:x} is taken");
        if version >= 0x3_0002 {
            assert!(self.ask(&[125, longest_frame, 0, can, 0]).is_empty());
        }
        let minor = if version >= 0x5_0000 { 30 } else { 1 };
        assert!(self.ask(&[100, 6, minor]).is_empty());
        self.lend(RECEIVE_LIST, RECEIVE, RECEIVE_LEN);
        self.lend(SEND_LIST, SEND, SEND_LEN);
        let receive = self.ask(&[101, RECEIVE_LIST, RECEIVE_ID]);
        assert_eq!((at(&receive, 0), at(&receive, 4), at(&receive, 8)), (102, 1, 1));
        let send = self.ask(&[104, SEND_LIST, 0]);
        assert_eq!((at(&send, 0), at(&send, 4), at(&send, 8)), (105, 1, 6144));
    }

    /// Sends an RNDIS message by a section of the send buffer, as every driver sends what is short.
    fn rndis_in(&self, section: u32, message: &[u8]) -> u64 {
        self.mem.write_bytes(SEND + 6144 * u64::from(section), message).unwrap();
        self.send(INBAND, &[], &words(&[107, 1, section, message.len() as u32, 0, 0, 0]))
    }

    /// An RNDIS message with these fields behind its header.
    fn request(kind: u32, fields: &[u32], rest: &[u8]) -> Vec<u8> {
        let mut message = words(&[kind, (8 + 4 * fields.len() + rest.len()) as u32]);
        message.extend(words(fields));
        message.extend(rest);
        message
    }

    /// What the host has written into the receive buffer, which gets its place back.
    fn received(&self) -> Vec<u8> {
        let packet = self.next();
        let bytes = self.look(&packet);
        self.give_back(packet.transaction);
        bytes
    }

    fn look(&self, packet: &Packet) -> Vec<u8> {
        assert_eq!((packet.kind, packet.flags), (TRANSFER_PAGES, 1), "{packet:x?}");
        assert_eq!((at(&packet.extra, 0), at(&packet.extra, 4)), (RECEIVE_ID, 1));
        assert_eq!(packet.extra.len(), 16);
        assert_eq!((at(&packet.payload, 0), at(&packet.payload, 8)), (107, u32::MAX));
        let (len, offset) = (at(&packet.extra, 8), at(&packet.extra, 12));
        assert!(u64::from(offset) + u64::from(len) <= RECEIVE_LEN);
        let mut bytes = vec![0; len as usize];
        self.mem.read_bytes(RECEIVE + u64::from(offset), &mut bytes).unwrap();
        assert_eq!(at(&bytes, 4), len, "the message is as long as its place is said to be");
        bytes
    }

    fn give_back(&self, transaction: u64) {
        self.write(COMPLETION, 0, transaction, &[], &words(&[108, 1]));
    }

    /// Asks by RNDIS and gets the answer, both of which have the number `id`.
    fn control(&self, message: &[u8]) -> Vec<u8> {
        let done = self.completed(self.rndis_in(0, message));
        assert_eq!((at(&done, 0), at(&done, 4)), (108, 1));
        let answer = self.received();
        assert_eq!(at(&answer, 0), at(message, 0) | 0x8000_0000);
        assert_eq!(at(&answer, 8), at(message, 8), "it answers this question");
        answer
    }

    fn query(&self, oid: u32) -> Result<Vec<u8>, u32> {
        let answer = self.control(&Self::request(4, &[77, oid, 0, 20, 0], &[]));
        let (status, len, offset) = (at(&answer, 12), at(&answer, 16) as usize, at(&answer, 20) as usize);
        let value = answer[8 + offset..].to_vec();
        assert_eq!(value.len(), len);
        if status == 0 { Ok(value) } else { Err(status) }
    }

    fn set(&self, oid: u32, value: &[u8]) -> u32 {
        at(&self.control(&Self::request(5, &[78, oid, value.len() as u32, 20, 0], value)), 12)
    }

    fn start(&self) {
        let answer = self.control(&Self::request(2, &[76, 1, 0, 0x4000], &[]));
        assert_eq!([12, 16, 20].map(|offset| at(&answer, offset)), [0, 1, 0], "RNDIS 1.0");
        assert_eq!(self.set(0x1_010e, &words(&[0xb])), 0);
    }

    /// The message of a frame, with nothing said about it.
    fn frame_message(frame: &[u8]) -> Vec<u8> {
        Self::request(1, &[36, frame.len() as u32, 0, 0, 0, 36, 0, 0, 0], frame)
    }

    /// The frame in what the host has written.
    fn frame_in(message: &[u8]) -> &[u8] {
        assert_eq!(at(message, 0), 1);
        let (offset, len) = (at(message, 8) as usize, at(message, 12) as usize);
        assert_eq!([16, 20, 24, 28, 32, 36, 40].map(|offset| at(message, offset)), [0; 7]);
        &message[8 + offset..][..len]
    }
}

/// Keeps the channel for a [`Session`] that the test itself serves.
#[derive(Default)]
struct Door(Mutex<Option<VmbusChannelHandle>>);

impl VmbusDevice for Door {
    fn name(&self) -> &'static str {
        "a card without a thread"
    }

    fn config(&self) -> VmbusChannelConfig {
        offer(MAC)
    }

    fn on_open(&self, channel: VmbusChannelHandle, _: &[u8; 120]) -> Result<(), VmmError> {
        *self.0.lock().unwrap() = Some(channel);
        Ok(())
    }

    fn on_close(&self) {
        *self.0.lock().unwrap() = None;
    }

    fn on_notify(&self, _: &VmbusChannelHandle) {}
}

/// The network's side of a session.
struct Net {
    session: RefCell<Session>,
    sent: RefCell<Vec<Vec<u8>>>,
    /// For how many frames there is room.
    room: Cell<usize>,
    broken: Cell<Option<&'static str>>,
}

impl Net {
    fn turn(&self) {
        let mut send = |frame: &[u8]| {
            let room = self.room.get();
            if room > 0 {
                self.room.set(room - 1);
                self.sent.borrow_mut().push(frame.to_vec());
            }
            room > 0
        };
        if self.broken.get().is_none()
            && let Err(Broken(what)) = self.session.borrow_mut().serve_guest(64, &mut send)
        {
            self.broken.set(Some(what));
        }
    }

    fn deliver(&self, frame: &[u8]) -> Delivery {
        self.session.borrow_mut().deliver(frame).unwrap()
    }
}

/// A guest whose card has no thread and no net helper.
struct Rig {
    guest: Guest,
    net: Rc<Net>,
    door: Arc<Door>,
    mtu: u16,
}

impl Rig {
    fn new(mtu: u16) -> Self {
        let (mem, door) = (Guest::memory(), Arc::new(Door::default()));
        let guest = Guest::new(mem, door.clone(), Box::new(|| {}));
        let net = Rc::new(Net {
            session: RefCell::new(Self::session(&guest, &door, mtu)),
            sent: RefCell::default(),
            room: Cell::new(usize::MAX),
            broken: Cell::new(None),
        });
        let served = net.clone();
        let guest = Guest { turn: Box::new(move || served.turn()), ..guest };
        Self { guest, net, door, mtu }
    }

    fn session(guest: &Guest, door: &Door, mtu: u16) -> Session {
        let channel = door.0.lock().unwrap().clone().expect("an open channel");
        Session::new(Card { mem: guest.mem.clone(), mac: MAC, mtu }, channel, true)
    }

    /// The guest has opened the channel again.
    fn reopened(&self) {
        *self.net.session.borrow_mut() = Self::session(&self.guest, &self.door, self.mtu);
        self.net.broken.set(None);
    }

    /// A card that is up, with the usual MTU.
    fn up() -> Self {
        let rig = Self::new(1500);
        rig.guest.negotiate(NEWEST, 1514);
        rig.guest.start();
        rig
    }

    fn sent(&self) -> Vec<Vec<u8>> {
        self.net.turn();
        self.net.sent.take()
    }

    /// What the card has against the guest, which is nothing before this turn.
    fn broken(&self) -> Option<&'static str> {
        assert_eq!(self.net.broken.get(), None);
        self.net.turn();
        self.net.broken.get()
    }
}

/// A frame of this length that no other is like.
fn frame(len: usize, seed: u8) -> Vec<u8> {
    let mut frame: Vec<u8> = (0..len).map(|n| (n as u8).wrapping_mul(7) ^ (n >> 8) as u8 ^ seed).collect();
    frame[..6].copy_from_slice(&MAC);
    frame
}
