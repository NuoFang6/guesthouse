// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1

use super::*;
use std::io::Write as _;
use std::net::TcpListener;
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

/// Past the test harness, which keeps what a test that passes says to itself.
fn say(what: &str) {
    let _ = writeln!(std::io::stdout(), "TCP TRIAL: {what}");
}

/// What Windows says about one side of a connection.
fn say_of(side: &str, socket: SOCKET) {
    let (version, mut info, mut returned) = (0u32, TCP_INFO_v0::default(), 0u32);
    // SAFETY: `version` is readable and `info` writable for the sizes given, and without an overlapped structure
    // the request is over when the call returns.
    let failed = unsafe {
        WSAIoctl(
            socket,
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
    let (mut buffer, mut len) = (0i32, size_of::<i32>() as i32);
    // SAFETY: `buffer` is writable for `len` bytes.
    unsafe { getsockopt(socket, SOL_SOCKET, SO_RCVBUF, (&raw mut buffer).cast(), &raw mut len) };
    say(&format!(
        "  {side}: may send {}, lets the other send {}, receive buffer {} (getsockopt {buffer}), on their way {}, \
         congestion window {}, segment {}, sent {}, received {}{}",
        info.SndWnd,
        info.RcvWnd,
        info.RcvBuf,
        info.BytesInFlight,
        info.Cwnd,
        info.Mss,
        info.BytesOut,
        info.BytesIn,
        if failed == 0 { "" } else { " (Windows doesn't say)" }
    ));
}

/// Only says how Windows deals with a receive buffer, for each size and for none, with and without a reader. The
/// test above finds much less kept on Windows Server than on Windows 11, and this is to show why.
#[test]
fn what_windows_makes_of_a_receive_buffer() {
    for settings in ["global", "supplemental"] {
        let told =
            std::process::Command::new("netsh").args(["int", "tcp", "show", settings]).output().unwrap();
        String::from_utf8_lossy(&told.stdout).lines().filter(|line| line.contains(':')).for_each(say);
    }
    for (kind, among_the_first) in [("4 MiB", Some(true)), ("1 MiB", Some(false)), ("no size set", None)] {
        for reads in [false, true] {
            say(&format!("{kind}, {}", if reads { "with a reader" } else { "nobody reads" }));
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let address = listener.local_addr().unwrap();
            let guest = match among_the_first {
                Some(first) => {
                    let target = TcpTarget::V4(Ipv4Addr::LOCALHOST, address.port());
                    open_tcp_client(target, None, first).unwrap().0
                }
                None => {
                    let guest = open(AF_INET, SOCK_STREAM, IPPROTO_TCP).unwrap();
                    let (to, len) = winsock_address(address);
                    // It waits for nothing: the server, which accepts it below, does.
                    // SAFETY: `to` is readable for `len` bytes.
                    unsafe { connect(raw(guest.as_raw_fd()), (&raw const to).cast(), len) };
                    guest
                }
            };
            let (mut server, _) = listener.accept().unwrap();
            let sides = [("server", server.as_raw_socket() as SOCKET), ("guest", raw(guest.as_raw_fd()))];
            say(" at the start");
            sides.iter().for_each(|(side, socket)| say_of(side, *socket));
            server.set_write_timeout(Some(Duration::from_secs(2))).unwrap();
            let (started, mut sent, mut buffer) = (Instant::now(), 0, vec![0u8; 1 << 20]);
            while sent < 32 << 20 {
                let Ok(more) = server.write(&[0; 64 * 1024]) else { break };
                sent += more;
                let mut left = if reads { more } else { 0 };
                while left > 0 && started.elapsed() < Duration::from_secs(10) {
                    // SAFETY: `buffer` is writable for its length.
                    let got =
                        unsafe { recv(raw(guest.as_raw_fd()), buffer.as_mut_ptr(), buffer.len() as i32, 0) };
                    left -= usize::try_from(got).unwrap_or(0);
                }
                if [1, 4, 32].contains(&(sent >> 16)) {
                    say(&format!(" after {sent} bytes"));
                    sides.iter().for_each(|(side, socket)| say_of(side, *socket));
                }
            }
            say(&format!(" at the end, {sent} bytes in {} ms", started.elapsed().as_millis()));
            sides.iter().for_each(|(side, socket)| say_of(side, *socket));
        }
    }
}
