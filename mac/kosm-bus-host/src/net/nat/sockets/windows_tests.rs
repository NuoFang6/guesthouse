// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1

use super::*;
use std::io::Write as _;
use std::net::TcpListener;
use std::time::{Duration, Instant};

/// Answers are compared with who was asked.
#[test]
fn an_address_is_the_same_after_winsock_had_it() {
    for address in ["192.0.2.1:53", "[2001:db8::1]:53", "[fe80::1%7]:53"] {
        let address: SocketAddr = address.parse().unwrap();
        assert_eq!(std_address(&winsock_address(address).0), Some(address));
    }
}

/// Left to itself Windows asks again for two seconds, though the refusal came at once.
#[test]
fn a_port_of_this_pc_where_nobody_listens_refuses_at_once() {
    for ip in [IpAddr::from(Ipv4Addr::LOCALHOST), Ipv6Addr::LOCALHOST.into()] {
        let port = TcpListener::bind((ip, 0)).unwrap().local_addr().unwrap().port();
        let target = match ip {
            IpAddr::V4(ip) => TcpTarget::V4(ip, port),
            IpAddr::V6(ip) => TcpTarget::V6(SocketAddrV6::new(ip, port, 0, 0)),
        };
        let started = Instant::now();
        let (fd, _) = open_tcp_client(target, None, false).unwrap();
        while connect_result(fd.as_raw_fd()).is_ok() {
            assert!(started.elapsed() < Duration::from_secs(1), "{ip} hasn't refused yet");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// What a server sends while nobody reads, up to where Windows takes no more.
fn kept_for_nobody(among_the_first: bool) -> usize {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let target = TcpTarget::V4(Ipv4Addr::LOCALHOST, listener.local_addr().unwrap().port());
    let (_unread, _) = open_tcp_client(target, None, among_the_first).unwrap();
    let (mut server, _) = listener.accept().unwrap();
    server.set_write_timeout(Some(Duration::from_millis(500))).unwrap();
    let mut sent = 0;
    while let Ok(more) = server.write(&[0; 64 * 1024]) {
        sent += more;
        assert!(sent < 64 << 20, "it never ends");
    }
    sent
}

/// A far server is only fast if much may be on its way, and a guest that doesn't read still can't have all it wants.
#[test]
fn one_of_the_first_connections_has_room_for_more_and_not_for_all() {
    let (first, later) = (kept_for_nobody(true), kept_for_nobody(false));
    println!("{first} bytes are kept for one of the first, {later} for a later one");
    assert!(later < 3 << 20 && (3 << 20..12 << 20).contains(&first), "{first} and {later}");
}
