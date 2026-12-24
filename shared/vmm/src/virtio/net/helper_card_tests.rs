// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The card between a guest's driver on its PCI registers and a real net helper, whose network is one
//! socket of the test's.

use std::io::{Read, Write};
use std::ops::Deref;
use std::os::unix::net::UnixDatagram;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use kosm_bus_host::{BoundNetHelper, NetConfig, NetHelperConfig};

use super::test_guest::*;
use super::*;
use crate::gic::FakeIrqSink;
use crate::layout::{RAM_BASE, host_page_size};
use crate::pci::bus::PciBdf;
use crate::virtio::pci::VirtioPciDevice;
use crate::virtio::queue::{VRING_DESC_F_NEXT, VRING_DESC_F_WRITE};

struct Rig {
    lan: UnixDatagram,
    stop: kosm_bus_host::NetHelperStopHandle,
    helper: Option<JoinHandle<()>>,
    guest: Guest,
    _folder: tempfile::TempDir,
}

impl Deref for Rig {
    type Target = Guest;

    fn deref(&self) -> &Guest {
        &self.guest
    }
}

impl Rig {
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let socket: PathBuf = folder.path().join("net.sock");
        let (tap, lan) = UnixDatagram::pair().unwrap();
        lan.set_read_timeout(Some(PATIENCE)).unwrap();
        let net = NetConfig { num_queues: 1, ..NetConfig::default() };
        let config = NetHelperConfig { socket_path: socket.clone(), net, bridge_interface: None };
        let helper = BoundNetHelper::bind_with_tap(config, tap.into()).unwrap();
        let stop = helper.stop_handle();
        let helper = Some(thread::spawn(move || helper.run().unwrap()));
        let card = HelperNetCard::connect(folder.path(), &socket, MAC, 1500, false).unwrap();
        Self { lan, stop, helper, guest: Guest::new(card), _folder: folder }
    }

    /// [`Self::driver_up`], and the card serves it: what reaches the helper before that isn't this driver's.
    fn driver_up_and_heard(&self) {
        self.driver_up();
        self.send(1, &[0; 60]);
        self.lan_hears(&[0; 60]);
        self.wait_used(TX_QUEUE, 1);
    }

    fn lan_hears(&self, frame: &[u8]) {
        let mut buffer = [0u8; 2048];
        let len = self.lan.recv(&mut buffer).unwrap();
        assert_eq!(&buffer[..len], frame);
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.stop.stop();
        if let Some(helper) = self.helper.take() {
            let _ = helper.join();
        }
    }
}

#[test]
fn frames_go_both_ways_whole_and_a_reset_card_works_again() {
    let rig = Rig::new();
    assert_eq!(rig.link(), 1);
    for round in 1..=3u8 {
        rig.driver_up();
        rig.send(1, &[round; 60]);
        rig.lan_hears(&[round; 60]);
        rig.wait_used(TX_QUEUE, 1);

        // Split so that the header and the frame both cross from one descriptor to the next.
        rig.describe(RINGS[0], 0, (BUFFERS, 5, VRING_DESC_F_WRITE | VRING_DESC_F_NEXT, 3));
        rig.describe(RINGS[0], 3, (BUFFERS + BUFFER, 27, VRING_DESC_F_WRITE | VRING_DESC_F_NEXT, 1));
        rig.describe(RINGS[0], 1, (BUFFERS + 2 * BUFFER, 2000, VRING_DESC_F_WRITE, 0));
        rig.offer(RX_QUEUE, 1, 0);
        let frame: Vec<u8> = (0..1514u32).map(|n| (n as u8) ^ round).collect();
        rig.lan.send(&frame).unwrap();
        rig.wait_used(RX_QUEUE, 1);
        assert_eq!(rig.used_len(RX_QUEUE, 1), 12 + 1514);
        let mut got = vec![0u8; 12 + 1514];
        rig.mem.read_bytes(BUFFERS, &mut got[..5]).unwrap();
        rig.mem.read_bytes(BUFFERS + BUFFER, &mut got[5..32]).unwrap();
        rig.mem.read_bytes(BUFFERS + 2 * BUFFER, &mut got[32..]).unwrap();
        assert_eq!(got[..12], [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0]);
        assert_eq!(got[12..], frame);
    }
}

#[test]
fn the_card_offers_nothing_the_helper_does_not_do() {
    let rig = Rig::new();
    let known = VIRTIO_COMMON_FEATURES | VIRTIO_NET_F_MAC | VIRTIO_NET_F_STATUS;
    assert_eq!(rig.card.device_features(), known);
    let mut mac = [0u8; 6];
    rig.card.read_config(0, &mut mac);
    assert_eq!(mac, MAC);
    let mut beyond = [0xff; 4];
    rig.card.read_config(u64::MAX - 1, &mut beyond);
    assert_eq!(beyond, [0; 4]);
}

/// A frame bigger than the guest's buffer is lost as a whole, and the buffer is there for the next one.
#[test]
fn a_frame_is_never_cut_short_and_no_buffer_is_lost_with_it() {
    let rig = Rig::new();
    rig.driver_up_and_heard();
    rig.describe(RINGS[0], 0, (BUFFERS, 12 + 100, VRING_DESC_F_WRITE, 0));
    // Not for the card to write, so it's no room either.
    rig.describe(RINGS[0], 1, (BUFFERS + BUFFER, 4096, 0, 0));
    rig.offer(RX_QUEUE, 1, 0);
    rig.lan.send(&[1; 101]).unwrap();
    rig.lan.send(&[2; 100]).unwrap();
    rig.wait_used(RX_QUEUE, 1);
    assert_eq!(rig.used_len(RX_QUEUE, 1), 112);
    let mut first = [0u8; 1];
    rig.mem.read_bytes(BUFFERS + 12, &mut first).unwrap();
    assert_eq!(first, [2]);
}

#[test]
fn a_frame_waits_for_a_buffer_and_the_guest_is_not_asked_twice() {
    let rig = Rig::new();
    rig.driver_up_and_heard();
    for n in 1..=5u8 {
        rig.lan.send(&[n; 80]).unwrap();
    }
    thread::sleep(Duration::from_millis(20));
    for n in 0..5u16 {
        rig.describe(RINGS[0], n, (BUFFERS + BUFFER * u64::from(n), 2048, VRING_DESC_F_WRITE, 0));
        rig.offer(RX_QUEUE, n + 1, n);
        rig.wait_used(RX_QUEUE, n + 1);
        let mut first = [0u8; 1];
        rig.mem.read_bytes(BUFFERS + BUFFER * u64::from(n) + 12, &mut first).unwrap();
        assert_eq!(u16::from(first[0]), n + 1);
    }
}

/// Buffers outside the guest's memory, frames of no length a frame has, and buffers the wrong way round
/// send nothing, and the card goes on with the next.
#[test]
fn a_chain_with_a_bad_buffer_is_answered_and_sends_nothing() {
    let rig = Rig::new();
    rig.driver_up();
    let bad = [
        (RAM_END - 20, 64, 0),
        (u64::MAX - 8, 64, 0),
        (BUFFERS, u32::MAX, 0),
        (BUFFERS, 0, 0),
        (BUFFERS, 12, 0),
        (BUFFERS, 12 + 13, 0),
        (BUFFERS, 64, VRING_DESC_F_WRITE),
    ];
    for (count, (addr, len, flags)) in (1..).zip(bad) {
        rig.describe(RINGS[1], 0, (addr, len, flags, 0));
        rig.offer(TX_QUEUE, count, 0);
        rig.wait_used(TX_QUEUE, count);
    }
    let next = bad.len() as u16 + 1;
    rig.send(next, &[9; 60]);
    rig.lan_hears(&[9; 60]);

    // The same for what the card would write.
    rig.describe(RINGS[0], 0, (RAM_END - 20, 2048, VRING_DESC_F_WRITE, 0));
    rig.offer(RX_QUEUE, 1, 0);
    rig.lan.send(&[1; 60]).unwrap();
    rig.wait_used(RX_QUEUE, 1);
    assert_eq!(rig.used_len(RX_QUEUE, 1), 0);
}

/// A ring that contradicts itself stops that queue, without a thread that spins on it, until a reset.
#[test]
fn a_broken_ring_stops_its_queue_until_the_card_is_reset() {
    let rig = Rig::new();
    let table = BUFFERS + 0x8000;
    for (count, (what, break_it)) in (1..).zip(WAYS_TO_BREAK_A_RING) {
        rig.driver_up();
        break_it(&rig, table);
        // Until it has noticed, the thread may still be busy with the reset.
        let end = Instant::now() + PATIENCE;
        while rig.card.shared.complaints.load(Ordering::Relaxed) != count {
            assert!(Instant::now() < end, "{what}: the card didn't notice");
            thread::sleep(Duration::from_millis(1));
        }
        thread::sleep(Duration::from_millis(10));
        let asleep = rig.thread_time();
        thread::sleep(Duration::from_millis(100));
        assert!(rig.thread_time() - asleep < 5, "{what}: the card's thread spins");
        assert_eq!(rig.used(TX_QUEUE), 0, "{what}");

        // Receiving goes on beside it, and a reset puts all of it right.
        rig.describe(RINGS[0], 0, (BUFFERS + BUFFER, 2048, VRING_DESC_F_WRITE, 0));
        rig.offer(RX_QUEUE, 1, 0);
        rig.lan.send(&[3; 60]).unwrap();
        rig.wait_used(RX_QUEUE, 1);
        rig.driver_up();
        rig.send(1, &[4; 60]);
        rig.lan_hears(&[4; 60]);
    }
}

/// Rings whose entries lie outside memory while their index doesn't are broken too, and no reason to spin.
#[test]
fn a_ring_that_leaves_memory_is_left_alone() {
    let rig = Rig::new();
    rig.driver_up();
    let mut mem_ring = Virtqueue::new(QUEUE_SIZE);
    mem_ring.ready = true;
    mem_ring.avail_ring = RAM_END - 4;
    rig.mem.write_bytes(RAM_END - 2, &1u16.to_le_bytes()).unwrap();
    let mut descs = Vec::new();
    assert_eq!(rig.card.shared.take_chain(&mut mem_ring, &rig.mem, &mut descs, "send"), None);
    assert!(!mem_ring.ready);
    mem_ring.ready = true;
    mem_ring.avail_ring = u64::MAX;
    assert_eq!(rig.card.shared.take_chain(&mut mem_ring, &rig.mem, &mut descs, "send"), None);
}

#[test]
fn a_helper_that_goes_takes_the_link_down_and_the_guest_can_still_reset() {
    let mut rig = Rig::new();
    rig.driver_up();
    rig.stop.stop();
    rig.helper.take().unwrap().join().unwrap();
    let end = Instant::now() + PATIENCE;
    while rig.link() != 0 {
        assert!(Instant::now() < end, "the link stays up");
        thread::sleep(Duration::from_millis(1));
    }
    // What is sent now goes nowhere, and the guest gets its buffers back.
    for count in 1..=3 {
        rig.send(count, &[1; 60]);
        rig.wait_used(TX_QUEUE, count);
    }
    rig.driver_up();
    rig.send(1, &[1; 60]);
    rig.wait_used(TX_QUEUE, 1);
    let before = rig.thread_time();
    thread::sleep(Duration::from_millis(100));
    assert!(rig.thread_time() - before < 5, "the card's thread spins on the helper's end");
}

/// A vCPU that resets the card, or sends by it, doesn't wait for a helper that says nothing.
#[test]
fn a_silent_helper_holds_up_no_vcpu() {
    use std::os::unix::net::UnixListener;

    let folder = tempfile::tempdir().unwrap();
    let socket = folder.path().join("net.sock");
    // One that greets the card and then never speaks again.
    let mute = UnixListener::bind(&socket).unwrap();
    let greet = thread::spawn(move || {
        let (mut peer, _) = mute.accept().unwrap();
        let mut hello = [0u8; 32];
        peer.read_exact(&mut hello).unwrap();
        let mut reply = [0u8; 32];
        reply[..6].copy_from_slice(&hello[..6]);
        reply[6] = 1;
        reply[12] = 1;
        peer.write_all(&reply).unwrap();
        peer
    });
    let card = HelperNetCard::connect(folder.path(), &socket, MAC, 1500, false).unwrap();
    let _peer = greet.join().unwrap();
    card.start_worker().unwrap();
    let mem = Arc::new(GuestMemory::new_shm(RAM_BASE, host_page_size()).unwrap());
    let card = Arc::new(card);
    let device = VirtioPciDevice::new(PciBdf::new(0, 1, 0), card.clone(), mem, Arc::new(FakeIrqSink::new()));
    let begin = Instant::now();
    for _ in 0..20 {
        use crate::pci::bus::PciDevice;
        for status in [READY_FOR_FEATURES, DRIVER_OK, 0] {
            device.bar_write(4, STATUS, 1, status);
            device.bar_write(4, 0x1000, 2, 0);
        }
    }
    assert!(begin.elapsed() < Duration::from_millis(500), "{:?}", begin.elapsed());
}
