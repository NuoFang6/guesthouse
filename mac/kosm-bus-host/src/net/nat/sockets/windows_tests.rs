// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1

use super::*;
use std::io::Write as _;
use std::net::{TcpListener, TcpStream};
use std::os::windows::io::AsRawSocket;
use std::time::{Duration, Instant};
use windows_sys::Win32::Networking::WinSock::{SIO_TCP_INFO, TCP_INFO_v0};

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

/// How much Windows lets this side of a connection send now, which is what the other side still has room for.
fn may_send(stream: &TcpStream) -> u32 {
    let (version, mut info, mut returned) = (0u32, TCP_INFO_v0::default(), 0u32);
    // SAFETY: `version` is readable and `info` writable for the sizes given, and without an overlapped structure
    // the request is over when the call returns.
    let failed = unsafe {
        WSAIoctl(
            stream.as_raw_socket() as SOCKET,
            SIO_TCP_INFO,
            (&raw const version).cast(),
            size_of::<u32>() as u32,
            (&raw mut info).cast(),
            size_of::<TCP_INFO_v0>() as u32,
            &raw mut returned,
            null_mut(),
            None,
        )
    };
    assert_eq!(failed, 0, "{}", io::Error::last_os_error());
    info.SndWnd
}

/// What a server may send at first, and what it got rid of when nobody reads and it may send nothing more. A
/// pause says nothing about the end: a Windows Server 2025 took about 200 ms on average for each 64 KB.
fn room_for_nobody(among_the_first: bool) -> (u32, usize) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let target = TcpTarget::V4(Ipv4Addr::LOCALHOST, listener.local_addr().unwrap().port());
    let (_unread, _) = open_tcp_client(target, None, among_the_first).unwrap();
    let (mut server, _) = listener.accept().unwrap();
    server.set_nonblocking(true).unwrap();
    let (at_first, started, mut sent) = (may_send(&server), Instant::now(), 0);
    loop {
        match server.write(&[0; 64 * 1024]) {
            Ok(more) => sent += more,
            Err(error) if error.kind() != io::ErrorKind::WouldBlock => panic!("{error} after {sent} bytes"),
            Err(_) if may_send(&server) == 0 => break,
            Err(_) => std::thread::sleep(Duration::from_millis(5)),
        }
        assert!(sent < 64 << 20, "it never ends");
        assert!(started.elapsed() < Duration::from_secs(120), "{sent} bytes, and it may still send");
    }
    println!("{at_first} bytes at first, {sent} in all, after {} ms", started.elapsed().as_millis());
    (at_first, sent)
}

/// A far server is only fast if much may be on its way, and a guest that doesn't read still can't have all it wants.
#[test]
fn one_of_the_first_connections_has_room_for_more_and_not_for_all() {
    let first = std::thread::spawn(|| room_for_nobody(true));
    let (later, first) = (room_for_nobody(false), first.join().unwrap());
    assert_eq!((first.0, later.0), (4 << 20, 1 << 20));
    assert!(later.1 < 3 << 20 && (3 << 20..12 << 20).contains(&first.1), "{first:?} and {later:?}");
}
