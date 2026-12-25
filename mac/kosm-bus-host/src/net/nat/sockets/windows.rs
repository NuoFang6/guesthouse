// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The NAT's sockets on Windows. None of this needs elevation. What listens does so on `127.0.0.1`, which the
//! firewall doesn't ask about, but for the forwards that whoever starts the helper opens to other devices.

use crate::fd::{AsRawFd, OwnedFd, RawFd};
use crate::net::reach::OutboundInterface;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6};
use std::os::windows::io::{FromRawSocket, OwnedSocket, RawSocket};
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::OnceLock;
use windows_sys::Win32::Networking::WinSock::{
    AF_INET, AF_INET6, FIONBIO, FROM_PROTOCOL_INFO, INVALID_SOCKET, IPPROTO_TCP, IPPROTO_UDP, SD_SEND,
    SIO_TCP_INITIAL_RTO, SIO_UDP_CONNRESET, SO_ERROR, SO_EXCLUSIVEADDRUSE, SO_RCVBUF, SO_SNDBUF, SOCK_DGRAM,
    SOCK_STREAM, SOCKADDR_IN, SOCKADDR_IN6, SOCKADDR_INET, SOCKET, SOCKET_ERROR, SOL_SOCKET,
    TCP_INITIAL_RTO_NO_SYN_RETRANSMISSIONS, TCP_INITIAL_RTO_PARAMETERS, TCP_NODELAY,
    WSA_FLAG_NO_HANDLE_INHERIT, WSA_FLAG_OVERLAPPED, WSADATA, WSADuplicateSocketW, WSAECONNRESET,
    WSAENETRESET, WSAEWOULDBLOCK, WSAGetLastError, WSAIoctl, WSAPROTOCOL_INFOW, WSASocketW, WSAStartup,
    accept, bind, connect, getsockname, getsockopt, ioctlsocket, listen, recv, recvfrom, send, sendto,
    setsockopt, shutdown,
};

/// As on the other hosts (1 MiB).
const HOST_SOCK_BUF_BYTES: i32 = 1024 * 1024;
/// How much of an answer may be on its way to a connection that is opened while there are few. A server never has
/// more on its way than this, so one that is 140 ms away sends 7 MB/s at most into 1 MiB, and 30 into this.
/// Windows keeps about twice as much for a guest that reads nothing, so only a few connections have it.
const FIRST_RECEIVE_BYTES: i32 = 4 * 1024 * 1024;
const WINSOCK_2_2: u16 = 0x0202;

/// Windows has no user's number to compare, and a forward to a Unix socket isn't there.
pub(super) type PeerUid = u32;

pub(super) enum TcpTarget {
    V4(Ipv4Addr, u16),
    V6(SocketAddrV6),
    Unix(PathBuf),
}

fn last_error() -> io::Error {
    // SAFETY: it only reads this thread's last error.
    io::Error::from_raw_os_error(unsafe { WSAGetLastError() })
}

/// `n` is what a call returned that gives a count, or `SOCKET_ERROR`.
fn counted(n: i32) -> io::Result<usize> {
    if n == SOCKET_ERROR { Err(last_error()) } else { Ok(n as usize) }
}

fn started() -> io::Result<()> {
    static RESULT: OnceLock<i32> = OnceLock::new();
    let result = *RESULT.get_or_init(|| {
        // SAFETY: a structure of numbers, text and a pointer nobody uses, filled in by the call.
        let mut data: WSADATA = unsafe { std::mem::zeroed() };
        // SAFETY: `data` is writable.
        unsafe { WSAStartup(WINSOCK_2_2, &raw mut data) }
    });
    if result == 0 { Ok(()) } else { Err(io::Error::from_raw_os_error(result)) }
}

fn raw(fd: RawFd) -> SOCKET {
    match fd {
        RawFd::Socket(socket) => socket,
        RawFd::Handle(_) => INVALID_SOCKET,
    }
}

/// Takes a socket that a call has just returned, or the error it left.
fn owned(socket: SOCKET) -> io::Result<OwnedFd> {
    if socket == INVALID_SOCKET {
        return Err(last_error());
    }
    // SAFETY: a new socket that nothing else owns.
    Ok(OwnedFd::Socket(unsafe { OwnedSocket::from_raw_socket(socket as RawSocket) }))
}

/// A new socket that doesn't block and that no other program inherits.
fn open(family: u16, kind: i32, protocol: i32) -> io::Result<OwnedFd> {
    started()?;
    let flags = WSA_FLAG_OVERLAPPED | WSA_FLAG_NO_HANDLE_INHERIT;
    // SAFETY: no provider is asked for by name, so there is no memory to read.
    let fd = owned(unsafe { WSASocketW(family.into(), kind, protocol, null(), 0, flags) })?;
    set_nonblocking(fd.as_raw_fd())?;
    Ok(fd)
}

/// The length of what Winsock says of a socket for another process, which is numbers and text.
const SHARED: usize = size_of::<WSAPROTOCOL_INFOW>();

/// What the process with this id gets the socket with, once, in hexadecimal digits.
pub(super) fn shared_with(fd: RawFd, process: u32) -> io::Result<String> {
    // SAFETY: a structure of numbers and text, filled in by the call.
    let mut info: WSAPROTOCOL_INFOW = unsafe { std::mem::zeroed() };
    // SAFETY: `info` is writable, and Winsock checks the socket and the process.
    counted(unsafe { WSADuplicateSocketW(raw(fd), process, &raw mut info) })?;
    // SAFETY: the structure has no gaps, and was all zeros before the call.
    let bytes = unsafe { std::slice::from_raw_parts((&raw const info).cast::<u8>(), SHARED) };
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// Takes a socket that another process shared with this one.
pub(super) fn take_shared(digits: &str) -> io::Result<OwnedFd> {
    let wrong = || io::Error::new(io::ErrorKind::InvalidData, "this describes no socket");
    let byte = |pair: &[u8]| u8::from_str_radix(str::from_utf8(pair).ok()?, 16).ok();
    let bytes: Vec<u8> = digits.as_bytes().chunks(2).map(byte).collect::<Option<_>>().ok_or_else(wrong)?;
    if bytes.len() != SHARED {
        return Err(wrong());
    }
    // SAFETY: as many bytes as the structure has, and every value of its numbers is a valid one.
    let info = unsafe { bytes.as_ptr().cast::<WSAPROTOCOL_INFOW>().read_unaligned() };
    started()?;
    let flags = WSA_FLAG_OVERLAPPED | WSA_FLAG_NO_HANDLE_INHERIT;
    // SAFETY: `info` is readable, and Winsock takes it only from the process that shared the socket.
    let fd = owned(unsafe {
        WSASocketW(FROM_PROTOCOL_INFO, FROM_PROTOCOL_INFO, FROM_PROTOCOL_INFO, &raw const info, 0, flags)
    })?;
    set_nonblocking(fd.as_raw_fd())?;
    Ok(fd)
}

fn set_nonblocking(fd: RawFd) -> io::Result<()> {
    let mut on = 1u32;
    // SAFETY: `on` is the number this request reads.
    counted(unsafe { ioctlsocket(raw(fd), FIONBIO, &raw mut on) }).map(drop)
}

fn set_option(fd: RawFd, level: i32, option: i32, value: i32) -> io::Result<()> {
    // SAFETY: each option used here reads one 32-bit number, which outlives the call.
    counted(unsafe { setsockopt(raw(fd), level, option, (&raw const value).cast(), size_of::<i32>() as i32) })
        .map(drop)
}

/// The address as Winsock takes it, and how much of that counts.
fn winsock_address(address: SocketAddr) -> (SOCKADDR_INET, i32) {
    // SAFETY: a union of two structures of numbers, for which all zeros are fine.
    let mut raw: SOCKADDR_INET = unsafe { std::mem::zeroed() };
    match address {
        SocketAddr::V4(v4) => {
            raw.Ipv4.sin_family = AF_INET;
            raw.Ipv4.sin_port = v4.port().to_be();
            raw.Ipv4.sin_addr.S_un.S_addr = u32::from_ne_bytes(v4.ip().octets());
            (raw, size_of::<SOCKADDR_IN>() as i32)
        }
        SocketAddr::V6(v6) => {
            raw.Ipv6.sin6_family = AF_INET6;
            raw.Ipv6.sin6_port = v6.port().to_be();
            raw.Ipv6.sin6_addr.u.Byte = v6.ip().octets();
            raw.Ipv6.Anonymous.sin6_scope_id = v6.scope_id();
            (raw, size_of::<SOCKADDR_IN6>() as i32)
        }
    }
}

fn std_address(raw: &SOCKADDR_INET) -> Option<SocketAddr> {
    // SAFETY: the family is at the same place in both, and says which of them Winsock wrote. Every value of
    // their numbers is valid.
    unsafe {
        match raw.si_family {
            AF_INET => {
                let ip = Ipv4Addr::from(raw.Ipv4.sin_addr.S_un.S_addr.to_ne_bytes());
                Some(SocketAddr::new(IpAddr::V4(ip), u16::from_be(raw.Ipv4.sin_port)))
            }
            AF_INET6 => {
                let ip = Ipv6Addr::from(raw.Ipv6.sin6_addr.u.Byte);
                // An address that is the same everywhere is compared without its interface.
                let scope = if ip.is_unicast_link_local() { raw.Ipv6.Anonymous.sin6_scope_id } else { 0 };
                Some(SocketAddrV6::new(ip, u16::from_be(raw.Ipv6.sin6_port), 0, scope).into())
            }
            _ => None,
        }
    }
}

pub(super) fn configure_tcp_stream_fd(fd: RawFd) -> io::Result<()> {
    set_nonblocking(fd)?;
    let _ = set_option(fd, IPPROTO_TCP, TCP_NODELAY, 1);
    let _ = set_option(fd, SOL_SOCKET, SO_SNDBUF, HOST_SOCK_BUF_BYTES);
    let _ = set_option(fd, SOL_SOCKET, SO_RCVBUF, HOST_SOCK_BUF_BYTES);
    Ok(())
}

/// Every socket that sends a guest's traffic to a network is opened here. With an `only_through` there is
/// none, as Windows can't hold a socket to an interface.
fn open_outbound(
    family: u16,
    kind: i32,
    protocol: i32,
    only_through: Option<&OutboundInterface>,
) -> io::Result<OwnedFd> {
    let fd = open(family, kind, protocol)?;
    if let Some(interface) = only_through {
        interface.bind(fd.as_raw_fd())?;
    }
    Ok(fd)
}

/// The second value says that the connection isn't there yet. With `among_the_first` more may be on its way to it.
pub(super) fn open_tcp_client(
    target: TcpTarget,
    only_through: Option<&OutboundInterface>,
    among_the_first: bool,
) -> io::Result<(OwnedFd, bool)> {
    let (family, address) = match target {
        TcpTarget::V4(ip, port) => (AF_INET, SocketAddr::new(ip.into(), port)),
        TcpTarget::V6(address) => (AF_INET6, address.into()),
        TcpTarget::Unix(path) => {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!("no connection to a Unix socket on Windows: {}", path.display()),
            ));
        }
    };
    let fd = open_outbound(family, SOCK_STREAM, IPPROTO_TCP, only_through)?;
    configure_tcp_stream_fd(fd.as_raw_fd())?;
    if among_the_first {
        // Before it connects, as the two sides then settle how much can be told of at all.
        let _ = set_option(fd.as_raw_fd(), SOL_SOCKET, SO_RCVBUF, FIRST_RECEIVE_BYTES);
    }
    if address.ip().is_loopback() {
        let _ = take_the_first_refusal(fd.as_raw_fd());
    }
    let (address, len) = winsock_address(address);
    // SAFETY: `address` is readable for `len` bytes.
    if unsafe { connect(raw(fd.as_raw_fd()), (&raw const address).cast(), len) } != SOCKET_ERROR {
        return Ok((fd, false));
    }
    let err = last_error();
    if err.raw_os_error() == Some(WSAEWOULDBLOCK) { Ok((fd, true)) } else { Err(err) }
}

/// Windows asks again for two seconds where a port refused a connection, even one of this PC, and the guest
/// waits that long to hear of it. That it can be told not to, and how, comes from Microsoft's OpenVMM
/// (`disable_connection_retries` in `net_consomme`, MIT, see THIRD-PARTY.md).
fn take_the_first_refusal(fd: RawFd) -> io::Result<()> {
    let once = TCP_INITIAL_RTO_PARAMETERS {
        // As the system has it.
        Rtt: u16::MAX,
        // The header has it as a byte, `(UCHAR)-2`.
        MaxSynRetransmissions: TCP_INITIAL_RTO_NO_SYN_RETRANSMISSIONS as u8,
    };
    // SAFETY: this structure is what this request reads.
    unsafe { tell(fd, SIO_TCP_INITIAL_RTO, &once) }
}

/// Binds to `127.0.0.1` for this program alone. Without that option another program could take the port too,
/// and with it what is meant for the guest.
fn bind_alone(fd: RawFd, address: Ipv4Addr, port: u16) -> io::Result<u16> {
    set_option(fd, SOL_SOCKET, SO_EXCLUSIVEADDRUSE, 1)?;
    let (address, len) = winsock_address(SocketAddr::new(address.into(), port));
    // SAFETY: `address` is readable for `len` bytes.
    counted(unsafe { bind(raw(fd), (&raw const address).cast(), len) })?;
    let mut bound = address;
    let mut room = size_of::<SOCKADDR_INET>() as i32;
    // SAFETY: `bound` is writable for `room` bytes.
    counted(unsafe { getsockname(raw(fd), (&raw mut bound).cast(), &raw mut room) })?;
    std_address(&bound).map(|address| address.port()).ok_or_else(|| io::Error::other("no port was bound"))
}

pub(super) fn open_tcp_listener(host_port: u16) -> io::Result<(OwnedFd, u16)> {
    open_tcp_listener_at(Ipv4Addr::LOCALHOST, host_port)
}

pub(super) fn open_tcp_listener_at(address: Ipv4Addr, host_port: u16) -> io::Result<(OwnedFd, u16)> {
    let fd = open(AF_INET, SOCK_STREAM, IPPROTO_TCP)?;
    let port = bind_alone(fd.as_raw_fd(), address, host_port)?;
    // SAFETY: no memory is passed.
    counted(unsafe { listen(raw(fd.as_raw_fd()), 128) })?;
    Ok((fd, port))
}

pub(super) fn open_udp_bound(host_port: u16) -> io::Result<(OwnedFd, u16)> {
    let fd = open(AF_INET, SOCK_DGRAM, IPPROTO_UDP)?;
    ignore_unreachable_peers(fd.as_raw_fd())?;
    let port = bind_alone(fd.as_raw_fd(), Ipv4Addr::LOCALHOST, host_port)?;
    Ok((fd, port))
}

pub(super) fn open_udp_client(ipv6: bool, only_through: Option<&OutboundInterface>) -> io::Result<OwnedFd> {
    let family = if ipv6 { AF_INET6 } else { AF_INET };
    let fd = open_outbound(family, SOCK_DGRAM, IPPROTO_UDP, only_through)?;
    ignore_unreachable_peers(fd.as_raw_fd())?;
    Ok(fd)
}

/// Unless told otherwise, a UDP socket on Windows gives an error for a datagram it sent earlier to where
/// nobody listens, in place of the next one that arrives.
fn ignore_unreachable_peers(fd: RawFd) -> io::Result<()> {
    // SAFETY: a 32-bit number is what this request reads.
    unsafe { tell(fd, SIO_UDP_CONNRESET, &0u32) }
}

/// # Safety
///
/// `request` is one that reads a `T` and gives nothing back.
unsafe fn tell<T>(fd: RawFd, request: u32, what: &T) -> io::Result<()> {
    let mut returned = 0u32;
    // SAFETY: `what` is readable for its size, and without an overlapped structure the request is over when the
    // call returns.
    counted(unsafe {
        WSAIoctl(
            raw(fd),
            request,
            std::ptr::from_ref(what).cast(),
            size_of::<T>() as u32,
            null_mut(),
            0,
            &raw mut returned,
            null_mut(),
            None,
        )
    })
    .map(drop)
}

/// The next connection to `listener`. Whoever takes it configures it.
pub(super) fn accept_tcp(listener: RawFd) -> io::Result<OwnedFd> {
    // SAFETY: the peer's address isn't asked for.
    owned(unsafe { accept(raw(listener), null_mut(), null_mut()) })
}

/// How a connection that was still being made turned out.
pub(super) fn connect_result(fd: RawFd) -> io::Result<()> {
    let mut error = 0i32;
    let mut len = size_of::<i32>() as i32;
    // SAFETY: `error` is writable for `len` bytes.
    counted(unsafe { getsockopt(raw(fd), SOL_SOCKET, SO_ERROR, (&raw mut error).cast(), &raw mut len) })?;
    if error == 0 { Ok(()) } else { Err(io::Error::from_raw_os_error(error)) }
}

pub(super) fn send_some(fd: RawFd, data: &[u8]) -> io::Result<usize> {
    let len = i32::try_from(data.len()).unwrap_or(i32::MAX);
    // SAFETY: `data` is readable for at least `len` bytes.
    counted(unsafe { send(raw(fd), data.as_ptr(), len, 0) })
}

pub(super) fn recv_some(fd: RawFd, buf: &mut [u8]) -> io::Result<usize> {
    let len = i32::try_from(buf.len()).unwrap_or(i32::MAX);
    // SAFETY: `buf` is writable for at least `len` bytes.
    counted(unsafe { recv(raw(fd), buf.as_mut_ptr(), len, 0) })
}

/// Tells the peer that nothing more comes, and still reads.
pub(super) fn end_sending(fd: RawFd) {
    // SAFETY: no memory is passed.
    unsafe { shutdown(raw(fd), SD_SEND) };
}

pub(super) fn own_uid() -> PeerUid {
    0
}

pub(super) fn verify_peer_uid(_fd: RawFd, _expected: PeerUid) -> io::Result<()> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}

pub(super) fn sendto_addr(fd: RawFd, data: &[u8], addr: SocketAddr) -> io::Result<usize> {
    let (address, address_len) = winsock_address(addr);
    let len = i32::try_from(data.len()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    // SAFETY: `data` and `address` are readable for the lengths given.
    counted(unsafe { sendto(raw(fd), data.as_ptr(), len, 0, (&raw const address).cast(), address_len) })
}

pub(super) fn recvfrom_addr(fd: RawFd, buf: &mut [u8]) -> Option<(usize, SocketAddr)> {
    let len = i32::try_from(buf.len()).unwrap_or(i32::MAX);
    loop {
        // SAFETY: as in `winsock_address`.
        let mut from: SOCKADDR_INET = unsafe { std::mem::zeroed() };
        let mut room = size_of::<SOCKADDR_INET>() as i32;
        // SAFETY: `buf` and `from` are writable for the lengths given.
        let got = counted(unsafe {
            recvfrom(raw(fd), buf.as_mut_ptr(), len, 0, (&raw mut from).cast(), &raw mut room)
        });
        match got {
            Ok(got) => return std_address(&from).map(|from| (got, from)),
            // About a datagram that was sent, and not a sign that none is there to be read.
            Err(err) if matches!(err.raw_os_error(), Some(WSAECONNRESET | WSAENETRESET)) => {}
            Err(_) => return None,
        }
    }
}

#[cfg(test)]
#[path = "windows_tests.rs"]
mod tests;
