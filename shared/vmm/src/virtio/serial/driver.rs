// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A guest's driver of the device, as the tests have it: its rings in memory of theirs, and the doorbells.

#[cfg(target_os = "linux")]
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use tempfile::TempDir;

use super::control::{DEVICE_READY, PORT_ADD, PORT_NAME, PORT_OPEN, PORT_READY};
use super::*;
use crate::gic::FakeIrqSink;
use crate::mem::GuestMemory;
#[cfg(windows)]
use crate::os::pipe_tests::{Client, new_name};
use crate::pci::PciDevice;
use crate::virtio::queue::{VRING_DESC_F_WRITE, read_u16_le, write_u16_le};
use crate::virtio::{VIRTIO_F_VERSION_1, VirtioPciDevice};

pub(super) const PATIENCE: Duration = Duration::from_secs(10);
pub(super) const PAGE: u64 = 4096;
pub(super) const SIZE: u16 = 16;
/// Per queue: descriptors, available ring, used ring, and what the parts point to.
pub(super) const QUEUE_SPAN: u64 = 20 * PAGE;
pub(super) const BUFFERS: u64 = 3 * PAGE;
pub(super) const RAM: u64 = 64 * QUEUE_SPAN;

pub(super) struct Driver {
    pub(super) mem: Arc<GuestMemory>,
    pub(super) pci: VirtioPciDevice,
    pub(super) device: Arc<VirtioSerialDevice>,
    pub(super) names: Vec<String>,
    /// Or pipes, on Windows.
    pub(super) sockets: Vec<PathBuf>,
    /// Per queue: how much was offered, and how much of what came back was seen.
    pub(super) rings: Vec<(u16, u16)>,
    /// The queue whose ring has its index at the end of memory, and its entries after that.
    pub(super) unreadable: Option<usize>,
    #[cfg(target_os = "linux")]
    _folder: TempDir,
}

pub(super) fn until(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + PATIENCE;
    while !done() {
        assert!(Instant::now() < end, "{what}");
        thread::sleep(Duration::from_millis(1));
    }
}

pub(super) fn queues(id: usize) -> (usize, usize) {
    (2 * id + 2, 2 * id + 3)
}

impl Driver {
    pub(super) fn new(names: &[&str]) -> Self {
        #[cfg(target_os = "linux")]
        let folder = TempDir::new().unwrap();
        #[cfg(target_os = "linux")]
        let sockets: Vec<PathBuf> = names.iter().map(|name| folder.path().join(name)).collect();
        #[cfg(windows)]
        let sockets: Vec<PathBuf> = names.iter().map(|_| new_name().into()).collect();
        let ports = names.iter().zip(&sockets);
        let ports =
            ports.map(|(name, socket)| SerialPortSpec { name: (*name).into(), socket: socket.clone() });
        let config = VirtioSerialConfig { controller: true, ports: ports.collect() };
        let device = Arc::new(VirtioSerialDevice::bind(&config).unwrap());
        device.start_worker().unwrap();
        let mem = Arc::new(GuestMemory::new(RAM as usize).unwrap());
        let bdf = PciBdf::new(0, 29, 0);
        let pci = VirtioPciDevice::new(bdf, device.clone(), mem.clone(), Arc::new(FakeIrqSink::new()));
        let rings = vec![(0, 0); usize::from(device.num_queues())];
        Self {
            mem,
            pci,
            device,
            names: names.iter().map(|name| (*name).into()).collect(),
            sockets,
            rings,
            unreadable: None,
            #[cfg(target_os = "linux")]
            _folder: folder,
        }
    }

    /// A driver that has every port set up.
    pub(super) fn started(names: &[&str]) -> Self {
        let mut driver = Self::new(names);
        driver.start(VIRTIO_CONSOLE_F_MULTIPORT);
        driver.set_up();
        driver
    }

    pub(super) fn base(&self, q: usize) -> u64 {
        self.mem.base_ipa() + q as u64 * QUEUE_SPAN
    }

    pub(super) fn end(&self) -> u64 {
        self.mem.base_ipa() + RAM
    }

    pub(super) fn start(&mut self, features: u64) {
        let features = features | VIRTIO_F_VERSION_1;
        let common = |offset, size, value| self.pci.bar_write(4, offset, size, value);
        common(0x14, 1, 0);
        for (select, word) in [(0, features & 0xffff_ffff), (1, features >> 32)] {
            common(0x08, 4, select);
            common(0x0c, 4, word);
        }
        for q in 0..self.rings.len() {
            self.mem.write_bytes(self.base(q), &[0; BUFFERS as usize]).unwrap();
            common(0x16, 2, q as u64);
            common(0x18, 2, SIZE.into());
            common(0x20, 8, self.base(q));
            common(0x28, 8, if self.unreadable == Some(q) { self.end() - 4 } else { self.base(q) + PAGE });
            common(0x30, 8, self.base(q) + 2 * PAGE);
            common(0x1c, 2, 1);
        }
        common(0x14, 1, 0x0f);
        self.rings.fill((0, 0));
        for _ in 0..SIZE {
            self.offer_buffer(CONTROL_TO_GUEST, 256);
        }
    }

    pub(super) fn set_up(&mut self) {
        self.say(0, DEVICE_READY, 1);
        for id in 1..=self.sockets.len() as u32 {
            assert_eq!(self.heard(), (id, PORT_ADD, 1, vec![]));
        }
        for id in 1..=self.sockets.len() as u32 {
            self.say(id, PORT_READY, 1);
            let mut name = self.names[id as usize - 1].clone().into_bytes();
            name.push(0);
            assert_eq!(self.heard(), (id, PORT_NAME, 1, name));
        }
    }

    pub(super) fn write_part(&self, q: usize, slot: u16, addr: u64, len: u32, flags: u16, next: u16) {
        let mut raw = [0u8; 16];
        raw[..8].copy_from_slice(&addr.to_le_bytes());
        raw[8..12].copy_from_slice(&len.to_le_bytes());
        raw[12..14].copy_from_slice(&flags.to_le_bytes());
        raw[14..].copy_from_slice(&next.to_le_bytes());
        self.mem.write_bytes(self.base(q) + 16 * u64::from(slot), &raw).unwrap();
    }

    /// Offers the chain that begins with the part `head`.
    pub(super) fn offer(&mut self, q: usize, head: u16) {
        let ring = self.base(q) + PAGE;
        let offered = self.rings[q].0;
        self.mem.write_bytes(ring + 4 + 2 * u64::from(offered % SIZE), &head.to_le_bytes()).unwrap();
        self.rings[q].0 = offered.wrapping_add(1);
        write_u16_le(&self.mem, ring + 2, self.rings[q].0).unwrap();
        self.pci.bar_write(4, 0x1000 + 4 * q as u64, 2, q as u64);
    }

    pub(super) fn buffer(&self, q: usize, slot: u16) -> u64 {
        self.base(q) + BUFFERS + u64::from(slot) * PAGE
    }

    pub(super) fn offer_buffer(&mut self, q: usize, len: u32) {
        let slot = self.rings[q].0 % SIZE;
        self.write_part(q, slot, self.buffer(q, slot), len, VRING_DESC_F_WRITE, 0);
        self.offer(q, slot);
    }

    pub(super) fn offer_words(&mut self, q: usize, words: &[u8]) {
        let slot = self.rings[q].0 % SIZE;
        self.mem.write_bytes(self.buffer(q, slot), words).unwrap();
        self.write_part(q, slot, self.buffer(q, slot), words.len() as u32, 0, 0);
        self.offer(q, slot);
    }

    pub(super) fn used(&self, q: usize) -> u16 {
        read_u16_le(&self.mem, self.base(q) + 2 * PAGE + 2).unwrap()
    }

    /// The next chain that came back: its first part and the bytes the device wrote.
    pub(super) fn taken(&mut self, q: usize) -> (u16, u32) {
        let seen = self.rings[q].1;
        until("a chain comes back", || self.used(q) != seen);
        self.rings[q].1 = seen.wrapping_add(1);
        let entry = self.base(q) + 2 * PAGE + 4 + 8 * u64::from(seen % SIZE);
        (self.mem.read_u32_le(entry).unwrap() as u16, self.mem.read_u32_le(entry + 4).unwrap())
    }

    pub(super) fn received(&mut self, q: usize) -> Vec<u8> {
        let (slot, len) = self.taken(q);
        let mut bytes = vec![0; len as usize];
        self.mem.read_bytes(self.buffer(q, slot), &mut bytes).unwrap();
        bytes
    }

    pub(super) fn say(&mut self, port: u32, event: u16, value: u16) {
        let words = [&port.to_le_bytes()[..], &event.to_le_bytes(), &value.to_le_bytes()].concat();
        self.offer_words(CONTROL_FROM_GUEST, &words);
        self.taken(CONTROL_FROM_GUEST);
    }

    pub(super) fn heard(&mut self) -> (u32, u16, u16, Vec<u8>) {
        let bytes = self.received(CONTROL_TO_GUEST);
        self.offer_buffer(CONTROL_TO_GUEST, 256);
        let word = |at: usize| u16::from_le_bytes([bytes[at], bytes[at + 1]]);
        (u32::from(word(0)) | u32::from(word(2)) << 16, word(4), word(6), bytes[8..].to_vec())
    }

    #[cfg(target_os = "linux")]
    pub(super) fn connect(&mut self, id: usize) -> UnixStream {
        let client = UnixStream::connect(&self.sockets[id - 1]).unwrap();
        client.set_read_timeout(Some(PATIENCE)).unwrap();
        // Or a test that has failed waits for its writers for ever.
        client.set_write_timeout(Some(PATIENCE)).unwrap();
        assert_eq!(self.heard(), (id as u32, PORT_OPEN, 1, vec![]));
        client
    }

    #[cfg(windows)]
    pub(super) fn connect(&mut self, id: usize) -> Client {
        let client = Client::connect(self.sockets[id - 1].as_os_str());
        assert_eq!(self.heard(), (id as u32, PORT_OPEN, 1, vec![]));
        client
    }

    /// Writes `words` at the port, waiting for the device to take one chain after the other.
    pub(super) fn write_all(&mut self, id: usize, words: &[u8]) {
        let (_, tx) = queues(id);
        for part in words.chunks(PAGE as usize) {
            self.offer_words(tx, part);
            if self.rings[tx].0.wrapping_sub(self.rings[tx].1) == SIZE {
                self.taken(tx);
            }
        }
        while self.rings[tx].0 != self.rings[tx].1 {
            self.taken(tx);
        }
    }
}
