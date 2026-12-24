// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Name lookups while servers are silent, out of reach, or others than before. The servers are sockets of
//! this process.

use super::super::tests_v6::Nat;
use super::*;
use crate::net::dhcp_dns::{ETH_HLEN, GUEST_IPV4};
use std::net::UdpSocket;
use std::sync::Arc;

const GUEST_PORT: u16 = 40_000;
/// Where the DNS message begins in a frame.
const MESSAGE: usize = ETH_HLEN + 20 + 8;
const SERVER_FAILURE: u8 = 2;

fn server_at(address: &str) -> (UdpSocket, SocketAddr) {
    let socket = UdpSocket::bind(address).unwrap();
    socket.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let address = socket.local_addr().unwrap();
    (socket, address)
}

fn server() -> (UdpSocket, SocketAddr) {
    server_at("127.0.0.1:0")
}

/// Every system refuses to send there without being told that it is meant, as it does for a server behind a VPN
/// that has gone.
fn out_of_reach() -> SocketAddr {
    "255.255.255.255:53".parse().unwrap()
}

fn query(tx_id: u16) -> Vec<u8> {
    let mut query = tx_id.to_be_bytes().to_vec();
    query.extend_from_slice(&[1, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
    query.extend_from_slice(b"\x05guest\x04test\x00\x00\x01\x00\x01");
    query
}

fn ask(nat: &mut Nat, tx_id: u16) {
    let mac = nat.engine.guest_mac;
    let frame =
        build_ipv4_udp_frame(mac, GW_MAC, GUEST_IPV4, DNS_IPV4, GUEST_PORT, DNS_PORT, 1, &query(tx_id));
    nat.engine.process_guest_frame(&frame.unwrap());
}

/// What a server is asked next, and by whom.
fn asked(server: &UdpSocket) -> (u16, SocketAddr) {
    let mut data = [0; 512];
    let (len, from) = server.recv_from(&mut data).expect("a question");
    let tx_id = u16::from_be_bytes([data[0], data[1]]);
    assert_eq!(data[..len], query(tx_id));
    (tx_id, from)
}

fn answer(server: &UdpSocket, (tx_id, to): (u16, SocketAddr), mark: u8) {
    let mut answer = query(tx_id);
    answer[2] |= 0x80;
    answer.push(mark);
    server.send_to(&answer, to).unwrap();
}

/// The messages the guest gets, once there is one.
fn answers(nat: &mut Nat) -> Vec<Vec<u8>> {
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        let ids: Vec<usize> = nat.engine.dns_pending.keys().copied().collect();
        for id in ids {
            nat.engine.read_dns_udp(id);
        }
        let messages: Vec<_> = nat.answers().iter().map(|frame| frame[MESSAGE..].to_vec()).collect();
        if !messages.is_empty() || Instant::now() > end {
            return messages;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Lets a second go by without an answer.
fn wait(nat: &mut Nat) {
    let long =
        |at: ConnectionInstant| at.checked_sub(DNS_PATIENCE).expect("this PC has been on for a second");
    nat.engine.dns_pending.values_mut().for_each(|e| e.created = long(e.created));
    nat.engine.dns_silent.values_mut().for_each(|s| s.last = long(s.last));
    nat.engine.pass_on_dns();
}

fn nat(servers: &[SocketAddr]) -> Nat {
    let mut nat = Nat::new(false);
    nat.engine.apply_test_overrides(Vec::new(), Some(servers.to_vec()));
    nat
}

#[test]
fn another_server_is_asked_when_one_is_silent_and_the_guest_gets_one_answer() {
    let [(first, a), (second, b)] = [(); 2].map(|()| server());
    for the_first_wakes_up in [false, true] {
        let mut nat = nat(&[a, b]);
        ask(&mut nat, 7);
        let question = asked(&first);
        nat.engine.pass_on_dns();
        assert_eq!(nat.engine.dns_pending.len(), 1, "it has had no time to answer");
        wait(&mut nat);
        let passed_on = asked(&second);
        let mark = if the_first_wakes_up {
            answer(&first, question, 1);
            1
        } else {
            answer(&second, passed_on, 2);
            2
        };
        let got = answers(&mut nat);
        assert_eq!(got.len(), 1);
        assert_eq!((got[0][1], got[0].last()), (7, Some(&mark)));
        assert!(nat.engine.dns_pending.is_empty(), "a server is still waited for");
    }
}

#[test]
fn a_question_that_needs_one_more_place_does_not_take_its_own() {
    let [(first, a), (_second, b)] = [(); 2].map(|()| server());
    let mut nat = nat(&[a, b]);
    nat.engine.budget.max_dns = 2;
    ask(&mut nat, 8);
    let question = asked(&first);
    ask(&mut nat, 9);
    let ours = nat.engine.dns_pending.values_mut().find(|e| e.tx_id == 8).unwrap();
    ours.created = ours.created.checked_sub(DNS_PATIENCE).unwrap();
    nat.engine.pass_on_dns();
    assert!(nat.engine.dns_pending.values().all(|e| e.tx_id == 8));
    // The first server wakes up after all.
    answer(&first, question, 1);
    assert_eq!(answers(&mut nat)[0].last(), Some(&1));
}

/// The guest's own address is an IPv4 one all the same.
#[test]
fn a_pc_with_only_ipv6_name_servers_has_them_asked() {
    let (server, address) = server_at("[::1]:0");
    let mut nat = nat(&[address]);
    ask(&mut nat, 14);
    let question = asked(&server);
    answer(&server, question, 3);
    let got = answers(&mut nat);
    assert_eq!((got.len(), got[0].last()), (1, Some(&3)));
}

#[test]
fn a_server_that_stays_silent_is_asked_last_for_a_while() {
    let [(first, a), (second, b)] = [(); 2].map(|()| server());
    let mut nat = nat(&[a, b]);
    // Two that are lost together are one loss, and the first server stays the first.
    for tx_ids in [[1, 2], [3, 4]] {
        for tx_id in tx_ids {
            ask(&mut nat, tx_id);
            assert_eq!(asked(&first).0, tx_id);
        }
        wait(&mut nat);
        for _ in tx_ids {
            answer(&second, asked(&second), 0);
        }
        while !nat.engine.dns_pending.is_empty() {
            assert!(!answers(&mut nat).is_empty());
        }
    }
    ask(&mut nat, 5);
    assert_eq!(asked(&second).0, 5);
    // For DNS over TCP too.
    assert_eq!(nat.engine.upstream_dns_addr(), Some(b));

    // It gets another chance, and an answer makes up for everything.
    let Some(long_ago) = ConnectionInstant::now().checked_sub(SILENT_FOR) else { return };
    nat.engine.dns_silent.values_mut().for_each(|s| s.last = long_ago);
    ask(&mut nat, 6);
    let question = asked(&first);
    assert_eq!(question.0, 6);
    answer(&first, question, 0);
    assert_eq!(answers(&mut nat).len(), 1);
    assert!(nat.engine.dns_silent.is_empty());
}

#[test]
fn a_server_out_of_reach_costs_no_time_and_without_another_one_the_guest_is_told() {
    let (second, b) = server();
    let mut with_another = nat(&[out_of_reach(), b]);
    ask(&mut with_another, 8);
    assert_eq!(asked(&second).0, 8);

    // The second is a PC that is in no network just now.
    for servers in [&[out_of_reach()][..], &[]] {
        let mut nat = nat(servers);
        ask(&mut nat, 9);
        let got = answers(&mut nat);
        assert_eq!(got.len(), 1);
        assert_eq!((got[0][1], got[0][3] & 0x0f), (9, SERVER_FAILURE));
        assert!(nat.engine.dns_pending.is_empty());
    }

    // The one that has the question may still answer it.
    let mut nat = nat(&[b, out_of_reach()]);
    ask(&mut nat, 10);
    let question = asked(&second);
    wait(&mut nat);
    answer(&second, question, 0);
    let got = answers(&mut nat);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0][3] & 0x0f, 0, "the guest was told that nobody knows");
}

#[test]
fn a_question_goes_to_the_servers_of_the_network_the_pc_is_in_by_then() {
    let [(old, a), (new, b)] = [(); 2].map(|()| server());
    let mut nat = nat(&[a]);
    ask(&mut nat, 11);
    asked(&old);
    nat.engine.upstream_dns = vec![b];
    wait(&mut nat);
    let question = asked(&new);
    answer(&new, question, 0);
    assert_eq!(answers(&mut nat).len(), 1);
}

/// The servers in use are ones of a network that the PC has left.
#[test]
fn the_pc_is_asked_for_its_servers_again() {
    let Some(before) = Instant::now().checked_sub(DNS_REFRESH_INTERVAL) else { return };
    let (_old, gone) = server();
    let mut nat = nat(&[gone]);
    nat.engine.dns_in_file = vec![gone];
    nat.engine.last_dns_refresh = Some(Instant::now());
    nat.engine.upstream_dns_addr();
    assert_eq!(nat.engine.upstream_dns, [gone], "it is asked all the time");
    nat.engine.last_dns_refresh = Some(before);
    nat.engine.upstream_dns_addr();
    assert_eq!(nat.engine.upstream_dns, discover_upstream_dns());
}

#[test]
fn a_question_goes_to_few_servers() {
    let servers: Vec<_> = (0..=MOST_SERVERS).map(|_| server()).collect();
    let addresses: Vec<_> = servers.iter().map(|(_, address)| *address).collect();
    let mut nat = nat(&addresses);
    ask(&mut nat, 12);
    for _ in &servers {
        wait(&mut nat);
    }
    assert_eq!(nat.engine.dns_pending.len(), MOST_SERVERS);
}

/// Nothing else wakes the NAT.
#[test]
fn the_next_server_is_asked_in_time() {
    let [(_silent, a), (second, b)] = [(); 2].map(|()| server());
    let mut nat = nat(&[a, b]);
    ask(&mut nat, 13);
    let asked_at = Instant::now();
    let engine = nat.engine;
    let stop = Arc::clone(&engine.stop_pipe);
    let running = std::thread::spawn(move || drop(engine.run()));
    assert_eq!(asked(&second).0, 13);
    let took = asked_at.elapsed();
    stop.kick();
    running.join().unwrap();
    // The limit is for a busy PC.
    assert!(took >= DNS_PATIENCE / 2 && took < Duration::from_secs(8), "{took:?}");
}

#[test]
fn a_resolver_file_that_says_the_same_changes_no_server() {
    let servers = |text: &str| vec![text.parse::<SocketAddr>().unwrap()];
    let (system, stub) = (servers("192.0.2.53:53"), servers("127.0.0.1:53"));
    let (mut used, mut in_file) = (system.clone(), stub.clone());
    take_new_dns(&mut used, &mut in_file, stub);
    assert_eq!(used, system, "the file has a stub the sandbox was not made for");
    let new = servers("198.51.100.53:53");
    take_new_dns(&mut used, &mut in_file, new.clone());
    assert_eq!((used, in_file), (new.clone(), new));
}

/// The network of a PC can come up while the helper starts.
#[cfg(windows)]
#[test]
fn servers_that_windows_names_right_after_the_first_ones_are_taken() {
    let first = vec!["192.0.2.53:53".parse::<SocketAddr>().unwrap()];
    assert_eq!(dns_in_file(&first), first);
}
