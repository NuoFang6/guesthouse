// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Forwards to a guest that has no connection to spare.

use super::*;
use crate::net::tests::{TempDir, prepare_test_engine};
use std::net::TcpStream;

/// The guest never answers, and each connection to it keeps its slot for a while.
#[test]
fn a_connection_that_has_to_wait_for_a_slot_keeps_nobody_awake_and_gets_one() {
    const SLOTS: u64 = 2;
    let dir = TempDir::new("forwards");
    let (_shm, stats, mut engine, _) = prepare_test_engine(&dir, 1);
    engine.budget = NatBudget { max_tcp: SLOTS as usize, ..NatBudget::from_total(16) };
    let forward = NetHostFwd { host_port: 0, guest_port: 80, udp: false };
    let forwards = PreboundHostFwds::bind(&[forward]).unwrap();
    let port = forwards.bound_ports()[0].0;
    engine.hostfwd_tcp = forwards.tcp;
    engine.kq.add_read(engine.hostfwd_tcp[0].fd.as_raw_fd(), make_tag(TAG_HOSTFWD_TCP, 0)).unwrap();
    let (stop, reset, doorbells) =
        (Arc::clone(&engine.stop_pipe), Arc::clone(&engine.reset_flag), Arc::clone(&engine.doorbells));
    let nat = std::thread::spawn(move || drop(engine.run()));

    let opened = |count: u64| {
        let end = Instant::now() + Duration::from_secs(10);
        while stats.tcp_conns_opened.load(Ordering::Relaxed) < count {
            assert!(Instant::now() < end, "connection {count} never got a slot");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let _clients: Vec<_> =
        (0..=SLOTS).map(|_| TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap()).collect();
    opened(SLOTS);
    std::thread::sleep(Duration::from_millis(200));
    let before = stats.smol_polls.load(Ordering::Relaxed);
    std::thread::sleep(Duration::from_millis(500));
    let turns = stats.smol_polls.load(Ordering::Relaxed) - before;
    assert!(turns < 50, "the NAT went round {turns} times for a connection it can't take");
    assert_eq!(stats.tcp_conns_opened.load(Ordering::Relaxed), SLOTS);

    // The guest restarts, which lets both slots go.
    reset.store(true, Ordering::Release);
    doorbells[0].as_ref().unwrap().kick();
    opened(SLOTS + 1);
    stop.kick();
    nat.join().unwrap();
}
