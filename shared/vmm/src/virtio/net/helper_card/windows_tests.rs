// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The card between a guest's driver on its PCI registers and a net helper of its own, which is this test
//! program started again. What the guest talks to is that helper's gateway and a socket of the test's.

use std::cell::Cell;
use std::net::{Ipv4Addr, UdpSocket};
use std::os::windows::io::AsHandle;
use std::process::{ChildStderr, Command, Stdio};
use std::sync::atomic::AtomicU32;
use std::time::{Duration, Instant};

use kosm_bus_host::NetHostFwd;
use kosm_bus_host::fd::RawFd;
use kosm_bus_host::net::{
    NetHelperProgram, NetHelperSetup, StartedNetHelper, run_net_helper, start_bridged_helper,
};

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Threading::TerminateProcess;

use super::test_guest::*;
use super::*;
use crate::error::VmmError;
use crate::traits::{IrqChip, MsiMessage};
use crate::virtio::queue::{VRING_DESC_F_NEXT, VRING_DESC_F_WRITE};

#[path = "../../../../../../mac/kosm-bus-host/src/net/switch_port/stand_in.rs"]
pub(crate) mod stand_in;

/// Stands before what the child is to be, where the harness sees only the name of a test to leave out.
const CHILD: &str = "--skip=as-a-";
const GUEST_IP: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 15);
const GATEWAY_IP: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 2);
const GUEST_PORT: u16 = 7;
/// Ethernet, IPv4 and UDP.
const HEADERS: usize = 14 + 20 + 8;

/// Not a test by itself, but what the others start as the helper.
#[test]
fn the_helper_itself() {
    match std::env::args().find_map(|argument| argument.strip_prefix(CHILD).map(str::to_owned)).as_deref() {
        Some("helper") => {
            // The harness has begun a line, and would complain at its end that nobody reads any more.
            println!();
            std::process::exit(run_net_helper().is_err().into())
        }
        // It says that it is ready, and then never does anything, not even when its owner has gone.
        Some("silent") => {
            println!("\nguesthouse-net-helper: ready");
            thread::sleep(Duration::from_secs(60));
            std::process::exit(0);
        }
        _ => {}
    }
}

/// This test program as a net helper.
pub(crate) fn helper(what: &str) -> NetHelperProgram {
    let test = "virtio::net::helper_card::tests::the_helper_itself";
    // With more threads, the harness says so after a minute, and ends as nobody reads that.
    let mut arguments: Vec<_> = ["--exact", test, "--nocapture", "--test-threads=1"].map(Into::into).into();
    arguments.push(format!("{CHILD}{what}").into());
    NetHelperProgram { path: std::env::current_exe().unwrap(), arguments }
}

fn setup() -> NetHelperSetup {
    let host_fwds = vec![NetHostFwd { host_port: 0, guest_port: GUEST_PORT, udp: true }];
    NetHelperSetup { mac: MAC, mtu: 1500, host_loopback: false, host_only: false, host_fwds }
}

struct Rig {
    guest: Guest,
    /// Its datagrams come to the guest's [`GUEST_PORT`].
    peer: UdpSocket,
    offered: Cell<u16>,
}

impl Rig {
    fn new() -> Self {
        let card = HelperNetCard::spawn(&setup()).unwrap();
        let peer = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        peer.connect((Ipv4Addr::LOCALHOST, card.bound_ports()[0].0)).unwrap();
        peer.set_read_timeout(Some(PATIENCE)).unwrap();
        Self { guest: Guest::new(card), peer, offered: Cell::new(0) }
    }

    /// Brings a driver up, and has the gateway answer it: what is sent before that isn't for this driver.
    fn driver_up_and_heard(&self) {
        self.guest.driver_up();
        self.offered.set(0);
        self.guest.send(1, &who_has_the_gateway());
        let answer = self.next_frame(|frame| frame[12..14] == [8, 6]);
        assert_eq!(answer[20..22], [0, 2], "an answer");
        assert_eq!((&answer[..6], &answer[28..32]), (&MAC[..], &GATEWAY_IP.octets()[..]));
        self.guest.wait_used(TX_QUEUE, 1);
    }

    /// Gives the card a buffer in three pieces, so that the header and the frame both cross from one to the
    /// next, until `wanted` takes the frame that came.
    fn next_frame(&self, wanted: impl Fn(&[u8]) -> bool) -> Vec<u8> {
        let pieces = [
            (0, BUFFERS + BUFFER, 5, 3),
            (3, BUFFERS + 2 * BUFFER, 27, 1),
            (1, BUFFERS + 3 * BUFFER, 2000, 0),
        ];
        loop {
            for (at, addr, len, next) in pieces {
                let more = if next == 0 { 0 } else { VRING_DESC_F_NEXT };
                self.guest.describe(RINGS[0], at, (addr, len, VRING_DESC_F_WRITE | more, next));
            }
            self.offered.set(self.offered.get() + 1);
            self.guest.offer(RX_QUEUE, self.offered.get(), 0);
            self.guest.wait_used(RX_QUEUE, self.offered.get());
            let mut got = vec![0u8; self.guest.used_len(RX_QUEUE, self.offered.get()) as usize];
            let (first, rest) = got.split_at_mut(5);
            let (second, third) = rest.split_at_mut(27);
            for (piece, (_, addr, ..)) in [first, second, third].into_iter().zip(pieces) {
                self.guest.mem.read_bytes(addr, piece).unwrap();
            }
            assert_eq!(got[..12], [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0]);
            if wanted(&got[12..]) {
                return got.split_off(12);
            }
        }
    }

    /// The next datagram for the guest, with its headers.
    fn next_datagram(&self) -> Vec<u8> {
        self.next_frame(|frame| frame[23] == 17 && frame[36..38] == GUEST_PORT.to_be_bytes())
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
fn frames_go_both_ways_whole_and_a_reset_card_works_again() {
    let rig = Rig::new();
    assert_eq!(rig.guest.link(), 1);
    for round in 1..=3u8 {
        rig.driver_up_and_heard();
        // As much as a frame can have.
        let data: Vec<u8> = (0..1472u32).map(|n| (n as u8) ^ round).collect();
        for count in 2..=4 {
            rig.peer.send(&data).unwrap();
            let frame = rig.next_datagram();
            assert_eq!(frame.len(), 1514);
            assert!(frame[HEADERS..] == data);
            rig.guest.send(count, &back(frame));
            let mut answer = [0; 2048];
            let len = rig.peer.recv(&mut answer).unwrap();
            assert!(answer[..len] == data);
        }
    }
}

/// Starts the helper of a guest that is bridged, in its jail, as whoever starts the VMM does.
pub(crate) fn on_a_switch(mac: [u8; 6]) -> (StartedNetHelper, stand_in::StandIn) {
    // One jail for each, as for machines.
    static MACHINES: AtomicU32 = AtomicU32::new(0);
    let machine =
        u128::from_be_bytes(*b"gh_vmm_test_brdg") + u128::from(MACHINES.fetch_add(1, Ordering::Relaxed));
    let (port, network) = stand_in::stand_in();
    (start_bridged_helper(&helper("helper"), mac, 1500, port.as_handle(), machine).unwrap(), network)
}

/// On the network itself, where the guest is heard as its own card and as no other.
#[test]
fn a_bridged_guest_s_frames_go_both_ways_whole() {
    let (StartedNetHelper { helper: _helper, for_vmm, .. }, network) = on_a_switch(MAC);
    let guest = Guest::new(HelperNetCard::adopt(for_vmm, MAC, 1500).unwrap());
    let peer = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let rig = Rig { guest, peer, offered: Cell::new(0) };
    let another = [2, 0, 0, 0, 0, 9];
    let frame = |to: [u8; 6], from: [u8; 6], data: &[u8]| [&to[..], &from, &[8, 0], data].concat();
    for round in 1..=3u8 {
        rig.guest.driver_up();
        rig.offered.set(0);
        let data: Vec<u8> = (0..1500u32).map(|n| (n as u8) ^ round).collect();
        rig.guest.send(1, &frame(another, another, &data));
        rig.guest.wait_used(TX_QUEUE, 1);
        let mine = frame(another, MAC, &data);
        rig.guest.send(2, &mine);
        assert!(network.next(|_| true) == mine, "it came out changed, or as another card's");
        let for_it = frame(MAC, another, &data);
        network.send(&[&frame(another, another, b"not for it"), &for_it]);
        assert!(rig.next_frame(|_| true) == for_it);
    }
    drop(network);
    let end = Instant::now() + PATIENCE;
    while rig.guest.link() != 0 {
        assert!(Instant::now() < end, "the link stays up without a network");
        thread::sleep(Duration::from_millis(1));
    }
}

/// What came for a driver that had no buffer for it isn't for the one after it.
#[test]
fn nothing_from_before_a_reset_reaches_the_next_driver() {
    let rig = Rig::new();
    rig.driver_up_and_heard();
    // The card itself holds the first one, and the others wait in the helper's ring.
    for _ in 0..3 {
        rig.peer.send(b"old").unwrap();
    }
    thread::sleep(Duration::from_millis(100));
    rig.guest.driver_up();
    rig.offered.set(0);
    // The helper takes a moment over the reset, and what comes before that is lost as well.
    thread::sleep(Duration::from_millis(300));
    rig.peer.send(b"new").unwrap();
    assert_eq!(rig.next_datagram()[HEADERS..], *b"new");
}

/// A ring that contradicts itself stops that queue, without a thread that spins on it, until a reset.
#[test]
fn a_broken_ring_stops_its_queue_until_the_card_is_reset() {
    let rig = Rig::new();
    for (count, (what, break_it)) in (1..).zip(WAYS_TO_BREAK_A_RING) {
        rig.guest.driver_up();
        rig.offered.set(0);
        break_it(&rig.guest, BUFFERS + 0x8000);
        // Until it has noticed, the thread may still be busy with the reset.
        let end = Instant::now() + PATIENCE;
        while rig.guest.card.shared.complaints.load(Ordering::Relaxed) != count {
            assert!(Instant::now() < end, "{what}: the card didn't notice");
            thread::sleep(Duration::from_millis(1));
        }
        thread::sleep(Duration::from_millis(50));
        let asleep = rig.guest.thread_time();
        thread::sleep(Duration::from_millis(200));
        assert!(rig.guest.thread_time() - asleep < 50, "{what}: the card's thread spins");
        assert_eq!(rig.guest.used(TX_QUEUE), 0, "{what}");

        // Receiving goes on beside it, and a reset puts all of it right.
        rig.peer.send(what.as_bytes()).unwrap();
        assert_eq!(rig.next_datagram()[HEADERS..], *what.as_bytes());
        rig.driver_up_and_heard();
    }
}

#[test]
fn a_helper_that_goes_takes_the_link_down_and_the_guest_can_still_reset() {
    let rig = Rig::new();
    rig.driver_up_and_heard();
    end_the_helper(&rig.guest.card);
    let end = Instant::now() + PATIENCE;
    while rig.guest.link() != 0 {
        assert!(Instant::now() < end, "the link stays up");
        thread::sleep(Duration::from_millis(1));
    }
    // What is sent now goes nowhere, and the guest gets its buffers back.
    for count in 2..=4 {
        rig.guest.send(count, &[1; 60]);
        rig.guest.wait_used(TX_QUEUE, count);
    }
    rig.guest.driver_up();
    rig.guest.send(1, &[1; 60]);
    rig.guest.wait_used(TX_QUEUE, 1);
    let before = rig.guest.thread_time();
    thread::sleep(Duration::from_millis(200));
    assert!(rig.guest.thread_time() - before < 50, "the card's thread spins on the helper's end");
}

fn guest_with_a_silent_helper() -> Guest {
    let silent = NetHelperSetup { host_fwds: Vec::new(), ..setup() };
    Guest::new(HelperNetCard::spawn_as(&helper("silent"), &silent).unwrap())
}

/// A vCPU that resets the card, or sends by it, doesn't wait for a helper that says nothing, and neither
/// does the end of the machine.
#[test]
fn a_silent_helper_holds_up_neither_a_vcpu_nor_the_end() {
    let guest = guest_with_a_silent_helper();
    let begin = Instant::now();
    for _ in 0..20 {
        guest.driver_up();
        guest.offer_index(TX_QUEUE, 1);
    }
    assert!(begin.elapsed() < Duration::from_millis(500), "{:?}", begin.elapsed());
    // The card's thread waits for the helper's side of the reset by now.
    thread::sleep(Duration::from_millis(100));
    let begin = Instant::now();
    drop(guest);
    assert!(begin.elapsed() < Duration::from_secs(1), "{:?}", begin.elapsed());
}

/// The driver came up on a card whose helper never did its part of the reset.
#[test]
fn a_helper_that_ends_during_a_reset_is_missed_at_once() {
    let guest = guest_with_a_silent_helper();
    guest.driver_up();
    thread::sleep(Duration::from_millis(100));
    let before = guest.thread_time();
    thread::sleep(Duration::from_millis(500));
    assert!(guest.thread_time() - before < 50, "the card's thread spins while it waits");
    assert_eq!(guest.link(), 1);
    let begin = Instant::now();
    end_the_helper(&guest.card);
    while guest.link() != 0 {
        assert!(begin.elapsed() < Duration::from_secs(1), "nobody noticed");
        thread::sleep(Duration::from_millis(1));
    }
}

/// An interrupt controller that fails the card's thread, and nobody else.
struct Fails;

impl IrqChip for Fails {
    fn set_irq_line(&self, _: u32, _: bool) -> Result<(), VmmError> {
        assert_ne!(thread::current().name(), Some("virtio-net"), "as the test wants it");
        Ok(())
    }

    fn send_msi_message(&self, _: MsiMessage) -> Result<(), VmmError> {
        Ok(())
    }
}

/// The program itself ends with a panic. Without that, nobody may wait for a thread that is no more.
#[test]
fn a_thread_that_panicked_holds_up_neither_a_reset_nor_the_end() {
    let guest = Guest::with_irq(HelperNetCard::spawn(&setup()).unwrap(), Arc::new(Fails));
    guest.driver_up();
    guest.send(1, &[1; 60]);
    let end = Instant::now() + PATIENCE;
    while !guest.card.thread.lock().unwrap().as_ref().unwrap().is_finished() {
        assert!(Instant::now() < end, "the thread is still there");
        thread::sleep(Duration::from_millis(1));
    }
    let (done, is_done) = std::sync::mpsc::channel();
    thread::spawn(move || {
        guest.driver_up();
        drop(guest);
        done.send(())
    });
    is_done.recv_timeout(PATIENCE).expect("the reset still waits");
}

/// Runs one of this program's ignored tests in a process of its own, whose log nobody reads.
pub(crate) fn run_without_a_log(test: &str) {
    run_alone(test, drop);
}

/// As [`run_without_a_log`], but it returns the log.
pub(crate) fn log_of(test: &str) -> String {
    let read = |log| thread::spawn(|| std::io::read_to_string(log).unwrap());
    run_alone(test, read).join().unwrap()
}

// The other process is this very program.
#[allow(clippy::disallowed_methods)]
fn run_alone<T>(test: &str, with_its_log: impl FnOnce(ChildStderr) -> T) -> T {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--ignored", "--nocapture", "--test-threads=1"])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let log = with_its_log(child.stderr.take().unwrap());
    let end = Instant::now() + 6 * PATIENCE;
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() > end {
            child.kill().unwrap();
            break child.wait().unwrap();
        }
        thread::sleep(Duration::from_millis(5));
    };
    assert!(status.success(), "{test}: {status}");
    log
}

#[test]
fn a_card_whose_complaints_nobody_reads_goes_on() {
    run_without_a_log("virtio::net::helper_card::tests::complaints_that_nobody_reads");
}

/// Not a test of its own: the process that the one above starts.
#[test]
#[ignore = "for another test, which starts it without a log"]
fn complaints_that_nobody_reads() {
    let rig = Rig::new();
    for (_, break_it) in WAYS_TO_BREAK_A_RING {
        rig.driver_up_and_heard();
        rig.guest.driver_up();
        break_it(&rig.guest, BUFFERS + 0x8000);
        thread::sleep(Duration::from_millis(50));
    }
    rig.driver_up_and_heard();
    end_the_helper(&rig.guest.card);
    let end = Instant::now() + PATIENCE;
    while rig.guest.link() != 0 {
        assert!(Instant::now() < end, "the link stays up");
        thread::sleep(Duration::from_millis(1));
    }
    rig.guest.driver_up();
    rig.guest.send(1, &[1; 60]);
    rig.guest.wait_used(TX_QUEUE, 1);
}

/// Ends it as a crash would.
fn end_the_helper(card: &HelperNetCard) {
    let Some(RawFd::Handle(process)) = card.shared.bridge.helper_process() else { panic!("there is one") };
    // SAFETY: the process is the helper this test started, and the card holds the handle.
    assert_ne!(unsafe { TerminateProcess(process as HANDLE, 9) }, 0);
}
