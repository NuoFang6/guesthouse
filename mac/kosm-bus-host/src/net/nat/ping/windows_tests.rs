// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Pings on an engine that no thread runs. All of them stay in this PC, see [`SILENT`].

use super::*;
use crate::net::dhcp_dns::GUEST_IPV4;
use crate::net::nat::tags::split_tag;
use crate::net::tests::{TempDir, prepare_test_engine};
use crate::os_poll::Event;
use guesthouse_kosm_bus_proto::net_rx_ring_offset;
use std::sync::atomic::Ordering;
use std::time::Instant;
use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// The broadcast address of the loopback network. Windows sends what is for it nowhere else, and doesn't
/// answer a ping of it.
const SILENT: Ipv4Addr = Ipv4Addr::new(127, 255, 255, 255);

fn ping(engine: &mut NetEngine, to: Ipv4Addr, len: usize) {
    let mut request = vec![0x5a; ICMP_HEADER + len];
    request[..ICMP_HEADER].copy_from_slice(&[8, 0, 0, 0, 0x12, 0x34, 0, 1]);
    engine.forward_guest_icmp_v4(GUEST_IPV4, to, &request);
}

/// Takes the answers that come, until none is under way or `patience` is over.
fn take_answers(engine: &mut NetEngine, patience: Duration) {
    let end = Instant::now() + patience;
    while !engine.icmp_by_id.is_empty() && Instant::now() < end {
        let mut events = [Event::default(); 16];
        let count = engine.kq.wait(&mut events, Some(end - Instant::now())).unwrap();
        for event in &events[..count] {
            let (kind, id) = split_tag(event.tag);
            assert_eq!(kind, TAG_ICMP_PING);
            engine.read_icmp_ping(id);
        }
    }
}

/// The memory this process has for itself, in MiB.
fn own_memory() -> usize {
    // SAFETY: all zeros are a valid value of these numbers.
    let mut counters: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    let size = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    // SAFETY: `counters` is writable and has the size given, and the handle is a constant.
    assert_ne!(unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &raw mut counters, size) }, 0);
    counters.PagefileUsage >> 20
}

/// 3000 of these are 340 MiB of requests and answers.
#[test]
fn answered_pings_leave_no_memory_behind() {
    const LEN: usize = 60_000;
    // More than the guest's MTU here.
    const PIECES: u64 = 2;
    let dir = TempDir::new("ping_memory");
    let (shm, _, mut engine, _) = prepare_test_engine(&dir, 1);
    let ring = shm.ring_hdr_at(net_rx_ring_offset(0).unwrap() as usize);
    let before = own_memory();
    for _ in 0..30 {
        // What the guest would have taken is thrown away with that.
        engine.perform_reset();
        for count in 1..=100 {
            ping(&mut engine, Ipv4Addr::LOCALHOST, LEN);
            take_answers(&mut engine, Duration::from_secs(10));
            assert_eq!(ring.head.load(Ordering::Acquire), count * PIECES, "an answer for each");
        }
    }
    let grown = own_memory().saturating_sub(before);
    // Other tests run beside this one, and take some.
    assert!(grown < 150, "{grown} MiB more than before");
}

/// Windows can't be made to give up a request, and closing its handle waits until the time is up.
#[test]
fn a_reset_with_unanswered_pings_waits_for_none_of_them() {
    let dir = TempDir::new("ping_reset");
    let (shm, _, mut engine, _) = prepare_test_engine(&dir, 1);
    let ring = shm.ring_hdr_at(net_rx_ring_offset(0).unwrap() as usize);
    for _ in 0..2 * MOST_IN_FLIGHT {
        ping(&mut engine, SILENT, 60_000);
    }
    assert_eq!(engine.icmp_by_id.len(), MOST_IN_FLIGHT);
    let sent = Instant::now();
    engine.perform_reset();
    let took = sent.elapsed();
    assert!(took < Duration::from_secs(1), "the reset took {took:?}");
    assert!(engine.icmp_by_id.is_empty());

    // Windows still writes to their memory, so they count until it is done. With one that answers the test
    // sees that this is so, and that it ends.
    assert_eq!(engine.pings_given_up.left().len(), MOST_IN_FLIGHT);
    ping(&mut engine, Ipv4Addr::LOCALHOST, 100);
    assert!(engine.icmp_by_id.is_empty(), "a guest gets round the limit with resets");
    while !engine.pings_given_up.left().is_empty() {
        assert!(sent.elapsed() < 4 * PATIENCE, "they are never over");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(ring.head.load(Ordering::Acquire), 0, "nobody hears of them");
    ping(&mut engine, Ipv4Addr::LOCALHOST, 100);
    take_answers(&mut engine, Duration::from_secs(10));
    assert_eq!(ring.head.load(Ordering::Acquire), 1);
}
