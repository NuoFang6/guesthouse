// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1

use super::*;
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
        let (fd, _) = open_tcp_client(target, None).unwrap();
        while connect_result(fd.as_raw_fd()).is_ok() {
            assert!(started.elapsed() < Duration::from_secs(1), "{ip} hasn't refused yet");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}
