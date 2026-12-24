// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The whole card: the stand-in for the guest's driver on one side, and on the other a net helper of its own,
//! whose network is this PC.

use std::net::{Ipv4Addr, UdpSocket};
use std::thread;

use kosm_bus_host::NetHostFwd;
use kosm_bus_host::fd::RawFd;
use kosm_bus_host::net::{NetHelperSetup, StartedNetHelper};
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Threading::TerminateProcess;

use super::super::card::HyperVNetCard;
use super::*;
use crate::devices::vmbus::{VmbusChannelTransport, VmbusPacket, VmbusPacketKind};
use crate::virtio::net::helper_card::test_guest::thread_time;
use crate::virtio::net::helper_card::tests::{helper, log_of, on_a_switch, run_without_a_log};

const GUEST_IP: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 15);
const GATEWAY_IP: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 2);
const GUEST_PORT: u16 = 7;
/// Ethernet, IPv4 and UDP.
const HEADERS: usize = 14 + 20 + 8;

fn setup(host_fwds: Vec<NetHostFwd>) -> NetHelperSetup {
    NetHelperSetup { mac: MAC, mtu: 1500, host_loopback: false, host_only: false, host_fwds }
}

fn on_the_bus(card: &Arc<HyperVNetCard>, mem: Arc<GuestMemory>) -> Guest {
    card.start_worker().unwrap();
    Guest::new(mem, card.clone(), Box::new(|| thread::sleep(Duration::from_millis(1))))
}

struct Lan {
    guest: Guest,
    card: Arc<HyperVNetCard>,
    /// Its datagrams come to the guest's [`GUEST_PORT`].
    peer: UdpSocket,
}

impl Lan {
    fn new() -> Self {
        Self::with_mtu(1500)
    }

    fn with_mtu(mtu: u32) -> Self {
        let mem = Guest::memory();
        let forward = NetHostFwd { host_port: 0, guest_port: GUEST_PORT, udp: true };
        let setup = NetHelperSetup { mtu, ..setup(vec![forward]) };
        let card = Arc::new(HyperVNetCard::spawn(mem.clone(), &setup).unwrap());
        let peer = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        peer.connect((Ipv4Addr::LOCALHOST, card.bound_ports()[0].0)).unwrap();
        peer.set_read_timeout(Some(PATIENCE)).unwrap();
        Self { guest: on_the_bus(&card, mem), card, peer }
    }

    /// Brings the driver up, and has the gateway answer it: what is sent before that isn't for this driver.
    fn driver_up_and_heard(&self) {
        self.guest.negotiate(NEWEST, 1514);
        self.guest.start();
        self.send(&who_has_the_gateway());
        let answer = self.next_frame(|frame| frame[12..14] == [8, 6]);
        assert_eq!(answer[20..22], [0, 2], "an answer");
        assert_eq!((&answer[..6], &answer[28..32]), (&MAC[..], &GATEWAY_IP.octets()[..]));
    }

    fn send(&self, frame: &[u8]) {
        self.guest.completed(self.guest.rndis_in(2, &Guest::frame_message(frame)));
    }

    fn next_frame(&self, wanted: impl Fn(&[u8]) -> bool) -> Vec<u8> {
        loop {
            let message = self.guest.received();
            let frame = Guest::frame_in(&message);
            if wanted(frame) {
                return frame.to_vec();
            }
        }
    }

    /// The next datagram for the guest, with its headers.
    fn next_datagram(&self) -> Vec<u8> {
        self.next_frame(|frame| frame[23] == 17 && frame[36..38] == GUEST_PORT.to_be_bytes())
    }

    /// Closes the channel without a word before, as a driver does that is torn out.
    fn driver_gone(&self) {
        self.guest.close();
        for list in [RECEIVE_LIST, SEND_LIST] {
            self.guest.take_back(list);
        }
    }

    fn thread_time(&self) -> u64 {
        thread_time(self.card.thread.lock().unwrap().as_ref().unwrap())
    }

    fn sleeps(&self, what: &str) {
        thread::sleep(Duration::from_millis(50));
        let before = self.thread_time();
        thread::sleep(Duration::from_millis(200));
        assert!(self.thread_time() - before < 50, "{what}: the card's thread spins");
    }
}

fn who_has_the_gateway() -> Vec<u8> {
    let mut frame = vec![0xff; 6];
    frame.extend(MAC);
    // An Ethernet address for an IPv4 one is asked for.
    frame.extend([8, 6, 0, 1, 8, 0, 6, 4, 0, 1]);
    frame.extend(MAC);
    frame.extend(GUEST_IP.octets());
    frame.extend([0; 6]);
    frame.extend(GATEWAY_IP.octets());
    frame
}

/// The same datagram back to where it came from. No checksum changes with that.
fn back(mut frame: Vec<u8>) -> Vec<u8> {
    for (one, other, len) in [(0, 6, 6), (26, 30, 4), (34, 36, 2)] {
        let (before, after) = frame.split_at_mut(other);
        before[one..one + len].swap_with_slice(&mut after[..len]);
    }
    frame
}

#[test]
fn frames_go_both_ways_whole_and_so_they_do_for_the_next_driver() {
    let lan = Lan::new();
    for round in 1..=4u8 {
        lan.driver_up_and_heard();
        // As much as a frame can have.
        let data: Vec<u8> = (0..1472u32).map(|n| (n as u8) ^ round).collect();
        for _ in 0..3 {
            lan.peer.send(&data).unwrap();
            let frame = lan.next_datagram();
            assert_eq!(frame.len(), 1514);
            assert!(frame[HEADERS..] == data);
            lan.send(&back(frame));
            let mut answer = [0; 2048];
            let len = lan.peer.recv(&mut answer).unwrap();
            assert!(answer[..len] == data);
        }
        lan.sleeps("a card with nothing to do");
        if round % 2 == 0 {
            lan.driver_gone();
        } else {
            // The machine starts again, and nothing is left of the bus the guest knew.
            lan.guest.bridge.reset();
            lan.guest.find_card();
        }
        lan.guest.open();
    }
}

/// On the network itself, where the guest is heard as its own card and as no other.
#[test]
fn a_bridged_guest_s_frames_go_both_ways_whole() {
    let (StartedNetHelper { helper: _helper, for_vmm, .. }, network) = on_a_switch(MAC);
    let mem = Guest::memory();
    let card = Arc::new(HyperVNetCard::adopt(for_vmm, mem.clone(), MAC, 1500).unwrap());
    let peer = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let lan = Lan { guest: on_the_bus(&card, mem), card, peer };
    let another = [2, 0, 0, 0, 0, 9];
    let frame = |to: [u8; 6], from: [u8; 6], data: &[u8]| [&to[..], &from, &[8, 0], data].concat();
    for round in 1..=3u8 {
        lan.guest.negotiate(NEWEST, 1514);
        lan.guest.start();
        let data: Vec<u8> = (0..1500u32).map(|n| (n as u8) ^ round).collect();
        lan.send(&frame(another, another, &data));
        let mine = frame(another, MAC, &data);
        lan.send(&mine);
        assert!(network.next(|_| true) == mine, "it came out changed, or as another card's");
        let for_it = frame(MAC, another, &data);
        network.send(&[&frame(another, another, b"not for it"), &for_it]);
        assert!(lan.next_frame(|_| true) == for_it);
        lan.sleeps("a card with nothing to do");
        lan.driver_gone();
        lan.guest.open();
    }
}

/// More at once than there are places, and then more than the guest's ring to the host has room for.
#[test]
fn a_crowd_of_frames_passes_a_guest_that_is_slow() {
    let lan = Lan::new();
    lan.driver_up_and_heard();
    let sent = 200u32;
    for n in 0..sent {
        lan.peer.send(&n.to_le_bytes()).unwrap();
    }
    // Every one of them is there, or was lost before it came to the card: UDP on this PC keeps the order.
    let mut last = None;
    while last != Some(sent - 1) {
        let n = at(&lan.next_datagram(), HEADERS);
        assert!(last.is_none_or(|last| n > last), "{n} comes after {last:?}");
        last = Some(n);
    }
    lan.sleeps("after the crowd");
}

#[test]
fn nothing_from_before_reaches_the_next_driver() {
    let lan = Lan::new();
    lan.driver_up_and_heard();
    for _ in 0..3 {
        lan.peer.send(b"old").unwrap();
    }
    thread::sleep(Duration::from_millis(100));
    lan.driver_gone();
    lan.guest.open();
    lan.guest.negotiate(NEWEST, 1514);
    lan.guest.start();
    // The helper takes a moment over the reset, and what comes before that is lost as well.
    thread::sleep(Duration::from_millis(300));
    lan.peer.send(b"new").unwrap();
    assert_eq!(lan.next_datagram()[HEADERS..], *b"new");
}

/// The guest may use its memory for anything as soon as it's told that the channel is closed.
#[test]
fn nothing_is_written_after_the_end_of_a_channel() {
    let lan = Lan::new();
    type Ends = fn(&Guest);
    let ends: [(&str, Ends); 3] = [
        ("a closed channel", |guest| guest.post(&[7, 0, 1])),
        ("a buffer that is taken back", |guest| guest.take_back(RECEIVE_LIST)),
        ("a restart", |guest| guest.bridge.reset()),
    ];
    for (what, end) in ends {
        lan.driver_up_and_heard();
        let stop = AtomicBool::new(false);
        thread::scope(|scope| {
            scope.spawn(|| {
                while !stop.load(Ordering::Relaxed) {
                    let _ = lan.peer.send(b"on and on");
                    thread::yield_now();
                }
            });
            thread::sleep(Duration::from_millis(30));
            end(&lan.guest);
            let mark = vec![0x5a; RECEIVE_LEN as usize];
            lan.guest.mem.write_bytes(RECEIVE, &mark).unwrap();
            thread::sleep(Duration::from_millis(100));
            let mut kept = vec![0; mark.len()];
            lan.guest.mem.read_bytes(RECEIVE, &mut kept).unwrap();
            stop.store(true, Ordering::Relaxed);
            assert!(kept == mark, "{what}");
        });
        lan.guest.bridge.reset();
        lan.guest.synic.messages.lock().unwrap().clear();
        lan.guest.find_card();
        lan.guest.open();
    }
}

#[test]
fn a_driver_that_breaks_the_protocol_leaves_the_card_asleep_until_the_next() {
    let lan = Lan::new();
    for _ in 0..3 {
        lan.driver_up_and_heard();
        lan.guest.write(INBAND, 1, 1, &[], &words(&[999, 0, 0, 0]));
        lan.sleeps("a driver that broke the protocol");
        lan.peer.send(b"for nobody").unwrap();
        lan.guest.signal();
        lan.sleeps("a frame for a driver that broke the protocol");
        assert_eq!(lan.guest.read(), None);
        lan.driver_gone();
        lan.guest.open();
    }
    lan.driver_up_and_heard();
}

#[test]
fn a_helper_that_goes_takes_the_link_down_and_the_driver_goes_on() {
    let lan = Lan::new();
    lan.driver_up_and_heard();
    end_the_helper(&lan.card);
    let told = lan.guest.received();
    assert_eq!((at(&told, 0), at(&told, 8)), (7, 0x4001_000c), "the cable is out");
    // What is sent now goes nowhere, and is complete.
    for _ in 0..3 {
        lan.send(&[1; 60]);
    }
    lan.driver_gone();
    lan.guest.open();
    lan.guest.negotiate(NEWEST, 1514);
    lan.guest.start();
    assert_eq!(lan.guest.query(0x1_0114), Ok(words(&[1])), "the next driver finds it out");
    lan.sleeps("a card without a helper");
}

/// A vCPU that opens and closes the channel doesn't wait for a helper that says nothing, and neither does the
/// end of the machine.
#[test]
fn a_silent_helper_holds_up_neither_a_vcpu_nor_the_end() {
    let mem = Guest::memory();
    let card = HyperVNetCard::spawn_as(&helper("silent"), mem.clone(), &setup(Vec::new())).unwrap();
    let card = Arc::new(card);
    let begin = Instant::now();
    let guest = on_the_bus(&card, mem);
    for _ in 0..20 {
        guest.close();
        guest.open();
    }
    assert!(begin.elapsed() < Duration::from_millis(500), "{:?}", begin.elapsed());
    // The card's thread waits for the helper's side of the reset by now.
    thread::sleep(Duration::from_millis(100));
    let begin = Instant::now();
    drop(guest);
    drop(card);
    assert!(begin.elapsed() < Duration::from_secs(1), "{:?}", begin.elapsed());
}

/// A channel that fails whoever reads from it.
struct Fails;

impl VmbusChannelTransport for Fails {
    fn channel_id(&self) -> u32 {
        1
    }

    fn connection_id(&self) -> u32 {
        1
    }

    fn open_id(&self) -> u32 {
        1
    }

    fn is_open(&self) -> bool {
        true
    }

    fn can_send(&self, _: usize) -> bool {
        false
    }

    fn send_packet(&self, _: VmbusPacketKind, _: u16, _: u64, _: &[u8]) -> Result<bool, VmmError> {
        Ok(false)
    }

    fn try_recv_packet(&self) -> Result<Option<VmbusPacket>, VmmError> {
        panic!("as the test wants it")
    }

    fn notify_guest(&self) -> Result<(), VmmError> {
        Ok(())
    }

    fn set_host_interrupt_mask(&self, _: bool) {}
}

/// The program itself ends with a panic. Without that, nobody may wait for a thread that is no more.
#[test]
fn a_thread_that_panicked_holds_up_neither_a_close_nor_the_end() {
    let card = HyperVNetCard::spawn(Guest::memory(), &setup(Vec::new())).unwrap();
    card.start_worker().unwrap();
    card.on_open(VmbusChannelHandle::from_transport(Arc::new(Fails)), &[0; 120]).unwrap();
    let end = Instant::now() + PATIENCE;
    while !card.thread.lock().unwrap().as_ref().unwrap().is_finished() {
        assert!(Instant::now() < end, "the thread is still there");
        thread::sleep(Duration::from_millis(1));
    }
    let (done, is_done) = std::sync::mpsc::channel();
    thread::spawn(move || {
        card.on_close();
        drop(card);
        done.send(())
    });
    is_done.recv_timeout(PATIENCE).expect("the close still waits");
}

#[test]
fn a_card_whose_complaints_nobody_reads_goes_on() {
    run_without_a_log("devices::vmbus::netvsp::tests::helper::complaints_that_nobody_reads");
}

/// Not a test of its own: the process that the one above starts.
#[test]
#[ignore = "for another test, which starts it without a log"]
fn complaints_that_nobody_reads() {
    let lan = Lan::new();
    for _ in 0..3 {
        lan.driver_up_and_heard();
        lan.guest.write(INBAND, 1, 1, &[], &words(&[999, 0, 0, 0]));
        thread::sleep(Duration::from_millis(50));
        lan.driver_gone();
        lan.guest.open();
    }
    lan.driver_up_and_heard();
    end_the_helper(&lan.card);
    assert_eq!(at(&lan.guest.received(), 8), 0x4001_000c, "the cable is out");
    lan.send(&[1; 60]);
}

/// A guest can go on with these for as long as it likes, and must not fill the log with it.
#[test]
fn the_log_hears_once_of_what_goes_on_and_on() {
    let log = log_of("devices::vmbus::netvsp::tests::helper::what_goes_on_and_on");
    assert_eq!(log.matches("refuses frames of its driver").count(), 1, "{log}");
    assert_eq!(log.matches("drops a frame of 3042 bytes").count(), 1, "{log}");
    assert_eq!(log.matches("drops").count(), 1, "{log}");
}

/// Not a test of its own: the process that the one above starts.
#[test]
#[ignore = "for another test, which reads its log"]
fn what_goes_on_and_on() {
    let lan = Lan::new();
    for _ in 0..3 {
        lan.driver_up_and_heard();
        for _ in 0..100 {
            let refused = lan.guest.completed(lan.guest.rndis_in(2, &words(&[1, 0])));
            assert_eq!(at(&refused, 4), 2);
        }
        lan.driver_gone();
        lan.guest.open();
    }
    lan.driver_up_and_heard();
    drop(lan);

    // The network has longer frames than the driver asked for.
    let lan = Lan::with_mtu(9000);
    lan.driver_up_and_heard();
    for len in [3000, 2000, 4000] {
        lan.peer.send(&vec![1; len]).unwrap();
        lan.peer.send(b"short").unwrap();
        assert_eq!(lan.next_datagram()[HEADERS..], *b"short");
    }
}

/// Ends it as a crash would.
fn end_the_helper(card: &HyperVNetCard) {
    let Some(RawFd::Handle(process)) = card.shared.bridge.helper_process() else { panic!("there is one") };
    // SAFETY: the process is the helper this test started, and the card holds the handle.
    assert_ne!(unsafe { TerminateProcess(process as HANDLE, 9) }, 0);
}
