// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What the NAT keeps for the guest gets older only while the PC is awake. The tests move the clock that stands
//! still in a sleep. By the other one all of this would still be new.

use super::tests_v6::Nat;
use super::*;
use crate::net::dhcp_dns::{DNS_IPV4, GW_IPV4, GW_IPV6_ULA, build_ipv4_udp_frame};
use std::net::{TcpListener, UdpSocket};

const QUERY: &[u8] = b"\x00\x01\x01\x00\x00\x01\x00\x00\x00\x00\x00\x00\x01a\x00\x00\x01\x00\x01";
const SECOND: Duration = Duration::from_secs(1);

fn send(nat: &mut Nat, to: Ipv4Addr, from_port: u16, port: u16) {
    let mac = nat.engine.guest_mac;
    let frame = build_ipv4_udp_frame(mac, GW_MAC, GUEST_IPV4, to, from_port, port, 1, QUERY).unwrap();
    nat.engine.process_guest_frame(&frame);
}

#[test]
fn flows_lookups_and_forwards_get_older_only_while_the_pc_is_awake() {
    let silent = UdpSocket::bind("127.0.0.1:0").unwrap();
    let to = silent.local_addr().unwrap();
    let mut nat = Nat::new(true);
    nat.engine.apply_test_overrides(Vec::new(), Some(vec![to]));
    let forwards = PreboundHostFwds::bind(&[NetHostFwd { host_port: 0, guest_port: 53, udp: true }]).unwrap();
    let forward = forwards.bound_ports()[0].0;
    nat.engine.hostfwd_udp = forwards.udp;

    send(&mut nat, GW_IPV4, 20_000, to.port());
    send(&mut nat, DNS_IPV4, 20_001, 53);
    silent.send_to(b"data", ("127.0.0.1", forward)).unwrap();
    let late = Instant::now() + 10 * SECOND;
    while nat.engine.hostfwd_udp[0].sessions.is_empty() {
        assert!(Instant::now() < late, "the forward's datagram never came");
        nat.engine.read_hostfwd_udp(0);
        std::thread::sleep(Duration::from_millis(1));
    }

    let left = |nat: &mut Nat| {
        nat.engine.reap_expired_dgrams();
        let engine = &nat.engine;
        (engine.udp_by_id.len(), engine.hostfwd_udp[0].sessions.len(), engine.dns_pending.len())
    };
    assert_eq!(left(&mut nat), (1, 1, 1));
    // The next look at them is due by the same clock.
    awake::go_on(DNS_IDLE_TIMEOUT);
    assert_eq!(nat.engine.compute_wait_timeout(), Some(Duration::ZERO));
    assert_eq!(left(&mut nat), (1, 1, 0));
    awake::go_on(UDP_IDLE_TIMEOUT - DNS_IDLE_TIMEOUT - 30 * SECOND);
    assert_eq!(left(&mut nat), (1, 1, 0));
    awake::go_on(30 * SECOND);
    assert_eq!(left(&mut nat), (0, 0, 0));
}

#[test]
fn a_connection_that_is_being_made_is_given_up_only_while_the_pc_is_awake() {
    let listener = TcpListener::bind("[::1]:0").unwrap();
    let mut nat = Nat::new(true);
    nat.tcp_pkt(GW_IPV6_ULA, listener.local_addr().unwrap().port(), 41_000, 100, 0x02);
    let is_pending = |nat: &Nat| nat.engine.tcp_conns.values().any(|conn| conn.pending_syn.is_some());
    assert!(is_pending(&nat));
    nat.engine.reap_closed_tcp();
    assert!(is_pending(&nat));
    awake::go_on(tcp::TCP_CONNECT_TIMEOUT_V6);
    nat.engine.reap_closed_tcp();
    assert!(!is_pending(&nat), "its time is counted by another clock");
}
