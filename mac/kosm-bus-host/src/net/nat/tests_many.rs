// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A guest that opens many connections, again and again: nothing of them may stay.

use super::tests_v6::{GUEST_V6, Nat};
use super::*;
use crate::net::dhcp_dns::{DNS_IPV4, GW_IPV4, GW_IPV6_ULA, build_ipv4_udp_frame, build_ipv6_udp_frame};
use std::net::{TcpListener, UdpSocket};

const EACH: u16 = 100;
const ROUNDS: u16 = 5;
const RST: u8 = 0x04;
const SYN: u8 = 0x02;

/// A name lookup of `a`.
const QUERY: &[u8] = b"\x00\x01\x01\x00\x00\x01\x00\x00\x00\x00\x00\x00\x01a\x00\x00\x01\x00\x01";

/// How many handles this process has. Other tests run in it at the same time.
#[cfg(windows)]
fn handles() -> usize {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
    let mut count = 0;
    // SAFETY: the handle is a constant, and `count` is writable.
    assert_ne!(unsafe { GetProcessHandleCount(GetCurrentProcess(), &raw mut count) }, 0);
    count as usize
}

#[cfg(unix)]
fn handles() -> usize {
    std::fs::read_dir("/dev/fd").map_or(0, Iterator::count)
}

fn open_many(nat: &mut Nat, round: u16, open: u16, refused: u16, silent: &UdpSocket) {
    let mac = nat.engine.guest_mac;
    let udp = silent.local_addr().unwrap().port();
    let from = 20_000 + round * 4 * EACH;
    for port in from..from + EACH {
        nat.tcp_pkt(GW_IPV6_ULA, open, port, 100, SYN);
        nat.tcp_pkt(GW_IPV6_ULA, refused, port + EACH, 100, SYN);
        let to_host = build_ipv4_udp_frame(mac, GW_MAC, GUEST_IPV4, GW_IPV4, port, udp, 1, b"data").unwrap();
        nat.engine.process_guest_frame(&to_host);
        let to_host = build_ipv6_udp_frame(mac, GW_MAC, GUEST_V6, GW_IPV6_ULA, port, udp, b"data").unwrap();
        nat.engine.process_guest_frame(&to_host);
        let lookup = build_ipv4_udp_frame(mac, GW_MAC, GUEST_IPV4, DNS_IPV4, port, 53, 1, QUERY).unwrap();
        nat.engine.process_guest_frame(&lookup);
    }
    nat.complete_pending();
    nat.answers();
}

/// The guest gives up half of its connections, and the other half is forgotten with all the rest.
fn let_go(nat: &mut Nat, open: u16) {
    let ports: Vec<u16> = nat.engine.tcp_tuples.keys().map(|tuple| tuple.guest_port).collect();
    for port in ports.iter().step_by(2) {
        nat.tcp_pkt(GW_IPV6_ULA, open, *port, 101, RST);
    }
    nat.answers();
    let long = Duration::from_secs(200);
    let long_ago = std::time::Instant::now().checked_sub(long).unwrap();
    let quiet_since = ConnectionInstant::now().checked_sub(long).unwrap();
    nat.engine.tcp_conns.values_mut().for_each(|conn| {
        conn.last_activity = quiet_since;
        if let Some(pending) = &mut conn.pending_syn {
            pending.deadline = long_ago;
        }
    });
    nat.engine.udp_by_id.values_mut().for_each(|entry| entry.last_used = long_ago);
    nat.engine.dns_pending.values_mut().for_each(|entry| entry.created = long_ago);
    nat.engine.reap_closed_tcp();
    nat.engine.reap_expired_dgrams();
    nat.answers();
}

#[test]
fn a_guest_with_many_connections_leaves_nothing_behind() {
    if std::time::Instant::now().checked_sub(Duration::from_secs(200)).is_none() {
        return;
    }
    let listener = TcpListener::bind("[::1]:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let open = listener.local_addr().unwrap().port();
    let refused = TcpListener::bind("[::1]:0").unwrap().local_addr().unwrap().port();
    let silent = UdpSocket::bind("127.0.0.1:0").unwrap();
    let mut nat = Nat::new(true);
    nat.engine.apply_test_overrides(Vec::new(), Some(vec![silent.local_addr().unwrap()]));

    let mut before = 0;
    for round in 0..ROUNDS {
        open_many(&mut nat, round, open, refused, &silent);
        let engine = &nat.engine;
        // Where a program may have few files open, the guest has fewer places.
        let many = (2 * usize::from(EACH)).min(engine.budget.total_sockets / 2);
        assert!(engine.total_nat_sockets() >= many, "it opened few");
        assert!(engine.total_nat_sockets() <= engine.budget.total_sockets);
        // The next ones need the places in its backlog.
        while listener.accept().is_ok() {}
        let_go(&mut nat, open);
        let engine = &nat.engine;
        assert_eq!(engine.total_nat_sockets(), 0, "in round {round}");
        assert!(engine.tcp_tuples.is_empty() && engine.udp_by_key.is_empty());
        assert_eq!((engine.tcp_buf_bytes, engine.sockets.iter().count()), (0, 0));
        if round == 0 {
            before = handles();
        }
    }
    // One for each connection would be more than a thousand.
    let grown = handles().saturating_sub(before);
    assert!(grown < 300, "{grown} handles more than before");
}

#[cfg(windows)]
#[test]
fn a_held_guest_does_not_lose_what_it_talks_to_without_a_connection() {
    let long = Duration::from_secs(200);
    let Some(long_ago) = std::time::Instant::now().checked_sub(long) else { return };
    let silent = UdpSocket::bind("127.0.0.1:0").unwrap();
    let to = silent.local_addr().unwrap();
    for held in [true, false] {
        let mut nat = Nat::new(true);
        nat.engine.apply_test_overrides(Vec::new(), Some(vec![to]));
        let mac = nat.engine.guest_mac;
        for (address, port) in [(GW_IPV4, to.port()), (DNS_IPV4, 53)] {
            let frame =
                build_ipv4_udp_frame(mac, GW_MAC, GUEST_IPV4, address, 20_000, port, 1, QUERY).unwrap();
            nat.engine.process_guest_frame(&frame);
        }
        let left = |nat: &Nat| (nat.engine.udp_by_id.len(), nat.engine.dns_pending.len());
        assert_eq!(left(&nat), (1, 1));
        nat.hold(held);
        nat.engine.udp_by_id.values_mut().for_each(|entry| entry.last_used = long_ago);
        nat.engine.dns_pending.values_mut().for_each(|entry| entry.created = long_ago);
        awake::go_on(long);
        if held {
            nat.engine.reap_expired_dgrams();
        }
        nat.hold(false);
        nat.engine.reap_expired_dgrams();
        assert_eq!(left(&nat), if held { (1, 1) } else { (0, 0) });
    }
}

#[test]
fn stopping_does_not_have_to_wait_for_the_guest_to_stop_sending() {
    use crate::net::tests::{TempDir, prepare_test_engine};
    use guesthouse_kosm_bus_proto::{KOSM_NET_RING_ENTRIES, net_tx_ring_offset};

    let dir = TempDir::new("stop");
    let (shm, _, engine, _) = prepare_test_engine(&dir, 1);
    let tx = shm.ring_hdr_at(net_tx_ring_offset(0).unwrap() as usize);
    // Even empty frames take several turns to drain. The stop is ready before the first.
    tx.head.store(u64::from(KOSM_NET_RING_ENTRIES), Ordering::Release);
    engine.stop_pipe.kick();
    engine.run();
    let taken = tx.tail.load(Ordering::Acquire);
    assert!(taken < u64::from(KOSM_NET_RING_ENTRIES), "took all {taken} frames");
}
