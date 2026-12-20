// SPDX-License-Identifier: GPL-2.0-or-later
//! Low-level bounded `smoltcp` virtual Ethernet phy, macOS `kqueue` wrapper, wake pipe, and
//! non-blocking IPv4 TCP connect helpers for `virtio-net`.

use std::collections::VecDeque;
use std::io;
use std::net::{Ipv4Addr, SocketAddrV4, TcpStream};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use kosm_bus_host::net::egress;
use smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::time::Instant as SmolInstant;

pub(super) const MAX_RX_FROM_GUEST_FRAMES: usize = 256;
pub(super) const MAX_RX_FROM_GUEST_BYTES: usize = 2 * 1024 * 1024;
pub(super) const MAX_TX_TO_GUEST_FRAMES: usize = 512;
pub(super) const MAX_TX_TO_GUEST_BYTES: usize = 2 * 1024 * 1024;

/// Read the first usable IPv4 nameserver from `/etc/resolv.conf` (fallback `1.1.1.1:53`).
pub(super) fn resolve_host_dns_server() -> SocketAddrV4 {
    egress::discover_upstream_dns_v4()
}

/// Enable `SO_NOSIGPIPE` on a BSD socket descriptor (macOS).
pub(super) fn set_sock_nosigpipe(fd: RawFd) {
    #[cfg(target_os = "macos")]
    unsafe {
        let one: libc::c_int = 1;
        let _ = libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_NOSIGPIPE,
            (&raw const one).cast(),
            core::mem::size_of::<libc::c_int>() as libc::socklen_t,
        );
    }
}

// ---------------------------------------------------------------------------
// Bounded Frame Queue & smoltcp Virtual Ethernet Phy
// ---------------------------------------------------------------------------

pub(super) struct BoundedFrameQueue {
    frames: VecDeque<Vec<u8>>,
    bytes: usize,
    max_frames: usize,
    max_bytes: usize,
    dropped: u64,
}

impl BoundedFrameQueue {
    fn new(max_frames: usize, max_bytes: usize) -> Self {
        Self {
            frames: VecDeque::with_capacity(64.min(max_frames)),
            bytes: 0,
            max_frames,
            max_bytes,
            dropped: 0,
        }
    }

    pub(super) fn push(&mut self, frame: Vec<u8>) -> bool {
        let len = frame.len();
        if self.frames.len() >= self.max_frames || self.bytes.saturating_add(len) > self.max_bytes {
            self.dropped = self.dropped.saturating_add(1);
            return false;
        }
        self.bytes += len;
        self.frames.push_back(frame);
        true
    }

    pub(super) fn pop(&mut self) -> Option<Vec<u8>> {
        let frame = self.frames.pop_front()?;
        self.bytes = self.bytes.saturating_sub(frame.len());
        Some(frame)
    }

    pub(super) fn drain_all(&mut self) -> Vec<Vec<u8>> {
        self.bytes = 0;
        self.frames.drain(..).collect()
    }

    pub(super) fn clear(&mut self) {
        self.bytes = 0;
        self.frames.clear();
    }

    #[inline]
    pub(super) fn len(&self) -> usize {
        self.frames.len()
    }

    #[inline]
    pub(super) fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    #[inline]
    pub(super) fn is_full(&self) -> bool {
        self.frames.len() >= self.max_frames || self.bytes >= self.max_bytes
    }

    #[inline]
    pub(super) fn dropped(&self) -> u64 {
        self.dropped
    }

    #[inline]
    pub(super) fn record_drop(&mut self) {
        self.dropped = self.dropped.saturating_add(1);
    }
}

pub(super) struct VirtioPhy {
    mtu: usize,
    pub(super) rx_from_guest: BoundedFrameQueue,
    pub(super) tx_to_guest: BoundedFrameQueue,
}

impl VirtioPhy {
    pub(super) fn new(mtu: u16) -> Self {
        Self {
            mtu: usize::from(mtu) + 14,
            rx_from_guest: BoundedFrameQueue::new(MAX_RX_FROM_GUEST_FRAMES, MAX_RX_FROM_GUEST_BYTES),
            tx_to_guest: BoundedFrameQueue::new(MAX_TX_TO_GUEST_FRAMES, MAX_TX_TO_GUEST_BYTES),
        }
    }
}

pub(super) struct VecRxToken(Vec<u8>);

impl RxToken for VecRxToken {
    fn consume<R, F>(self, f: F) -> R
    where
        F: FnOnce(&[u8]) -> R,
    {
        f(&self.0)
    }
}

pub(super) struct VecTxToken<'a>(&'a mut BoundedFrameQueue);

impl TxToken for VecTxToken<'_> {
    fn consume<R, F>(self, len: usize, f: F) -> R
    where
        F: FnOnce(&mut [u8]) -> R,
    {
        let mut buf = vec![0u8; len];
        let res = f(&mut buf);
        let _ = self.0.push(buf);
        res
    }
}

impl Device for VirtioPhy {
    type RxToken<'a> = VecRxToken;
    type TxToken<'a> = VecTxToken<'a>;

    fn receive(&mut self, _timestamp: SmolInstant) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        let pkt = self.rx_from_guest.pop()?;
        Some((VecRxToken(pkt), VecTxToken(&mut self.tx_to_guest)))
    }

    fn transmit(&mut self, _timestamp: SmolInstant) -> Option<Self::TxToken<'_>> {
        if self.tx_to_guest.is_full() {
            self.tx_to_guest.record_drop();
            return None;
        }
        Some(VecTxToken(&mut self.tx_to_guest))
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ethernet;
        caps.max_transmission_unit = self.mtu;
        caps
    }
}

// ---------------------------------------------------------------------------
// kqueue Helpers (macOS)
// ---------------------------------------------------------------------------

pub(super) struct KqueueFd(OwnedFd);

impl KqueueFd {
    pub(super) fn new() -> io::Result<Self> {
        // SAFETY: `kqueue()` takes no pointers and returns a new fd or -1.
        let fd = unsafe { libc::kqueue() };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `fd` is a newly created kqueue descriptor.
        let owned = unsafe { OwnedFd::from_raw_fd(fd) };
        let _ = unsafe { libc::fcntl(owned.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
        Ok(Self(owned))
    }

    pub(super) fn raw(&self) -> RawFd {
        self.0.as_raw_fd()
    }

    pub(super) fn add(&self, fd: RawFd, filter: i16, flags: u16) {
        let ev = libc::kevent {
            ident: fd as usize,
            filter,
            flags: libc::EV_ADD | flags,
            fflags: 0,
            data: 0,
            udata: core::ptr::null_mut(),
        };
        // SAFETY: single valid kevent entry, no output buffer.
        unsafe {
            libc::kevent(self.raw(), &ev, 1, core::ptr::null_mut(), 0, core::ptr::null());
        }
    }

    pub(super) fn del(&self, fd: RawFd, filter: i16) {
        let ev = libc::kevent {
            ident: fd as usize,
            filter,
            flags: libc::EV_DELETE,
            fflags: 0,
            data: 0,
            udata: core::ptr::null_mut(),
        };
        // SAFETY: single valid kevent delete entry.
        unsafe {
            libc::kevent(self.raw(), &ev, 1, core::ptr::null_mut(), 0, core::ptr::null());
        }
    }

    pub(super) fn wait(&self, events: &mut [libc::kevent], timeout: Option<Duration>) -> usize {
        let ts = timeout.map(|d| libc::timespec {
            tv_sec: d.as_secs() as libc::time_t,
            tv_nsec: d.subsec_nanos() as libc::c_long,
        });
        let ts_ptr = match &ts {
            Some(t) => t as *const libc::timespec,
            None => core::ptr::null(),
        };
        // SAFETY: `events` is a valid writable array and `ts_ptr` is either NULL or a valid timespec.
        let n = unsafe {
            libc::kevent(
                self.raw(),
                core::ptr::null(),
                0,
                events.as_mut_ptr(),
                events.len() as libc::c_int,
                ts_ptr,
            )
        };
        if n < 0 { 0 } else { n as usize }
    }
}

pub(super) struct WakePipe {
    read_fd: OwnedFd,
    write_fd: OwnedFd,
    notified: AtomicBool,
}

impl WakePipe {
    pub(super) fn new() -> io::Result<Self> {
        let mut fds = [0 as libc::c_int; 2];
        // SAFETY: `fds` is a valid 2-int array.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: both fds were returned by `pipe()`.
        let read_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        let write_fd = unsafe { OwnedFd::from_raw_fd(fds[1]) };
        for fd in [read_fd.as_raw_fd(), write_fd.as_raw_fd()] {
            unsafe {
                let flags = libc::fcntl(fd, libc::F_GETFL);
                libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
                libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            }
        }
        #[cfg(target_os = "macos")]
        unsafe {
            let _ = libc::fcntl(write_fd.as_raw_fd(), libc::F_SETNOSIGPIPE, 1);
        }
        Ok(Self { read_fd, write_fd, notified: AtomicBool::new(false) })
    }

    pub(super) fn read_raw(&self) -> RawFd {
        self.read_fd.as_raw_fd()
    }

    pub(super) fn wake(&self) {
        if !self.notified.swap(true, Ordering::AcqRel) {
            let byte = [1u8; 1];
            // SAFETY: non-blocking write of 1 byte to owned pipe end.
            let _ = unsafe { libc::write(self.write_fd.as_raw_fd(), byte.as_ptr().cast(), 1) };
        }
    }

    pub(super) fn drain(&self) {
        self.notified.store(false, Ordering::Release);
        let mut buf = [0u8; 64];
        loop {
            // SAFETY: non-blocking read into valid stack buffer.
            let n = unsafe { libc::read(self.read_fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                break;
            }
        }
    }
}

pub(super) enum ConnectStatus {
    Pending,
    Connected,
    Failed,
}

pub(super) fn connect_nonblocking_ipv4(ip: Ipv4Addr, port: u16) -> io::Result<(TcpStream, bool)> {
    // SAFETY: creating a standard IPv4 TCP socket.
    let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` is a newly created socket descriptor.
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };
    unsafe {
        let flags = libc::fcntl(owned.as_raw_fd(), libc::F_GETFL);
        libc::fcntl(owned.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK);
        libc::fcntl(owned.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC);
        let one: libc::c_int = 1;
        libc::setsockopt(
            owned.as_raw_fd(),
            libc::IPPROTO_TCP,
            libc::TCP_NODELAY,
            (&raw const one).cast(),
            core::mem::size_of::<libc::c_int>() as libc::socklen_t,
        );
    }
    set_sock_nosigpipe(owned.as_raw_fd());

    let mut addr: libc::sockaddr_in = unsafe { core::mem::zeroed() };
    #[cfg(target_os = "macos")]
    {
        addr.sin_len = core::mem::size_of::<libc::sockaddr_in>() as u8;
    }
    addr.sin_family = libc::AF_INET as libc::sa_family_t;
    addr.sin_port = port.to_be();
    addr.sin_addr = libc::in_addr { s_addr: u32::from_ne_bytes(ip.octets()) };

    // SAFETY: `addr` is a properly initialized IPv4 sockaddr_in.
    let rc = unsafe {
        libc::connect(
            owned.as_raw_fd(),
            (&raw const addr).cast::<libc::sockaddr>(),
            core::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
        )
    };
    let connecting = if rc == 0 {
        false
    } else {
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EINPROGRESS) {
            true
        } else {
            return Err(err);
        }
    };

    let stream = TcpStream::from(owned);
    Ok((stream, connecting))
}

pub(super) fn check_connect_status(fd: RawFd) -> ConnectStatus {
    let mut err: libc::c_int = 0;
    let mut len = core::mem::size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: `err` and `len` are valid writable locals.
    let rc =
        unsafe { libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_ERROR, (&raw mut err).cast(), &mut len) };
    if rc != 0 {
        return ConnectStatus::Failed;
    }
    match err {
        0 => {
            // Confirm peer address is actually connected (not still pending).
            let mut peer: libc::sockaddr_in = unsafe { core::mem::zeroed() };
            let mut plen = core::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t;
            let prc = unsafe { libc::getpeername(fd, (&raw mut peer).cast::<libc::sockaddr>(), &mut plen) };
            if prc == 0 {
                ConnectStatus::Connected
            } else {
                let pe = io::Error::last_os_error().raw_os_error();
                if pe == Some(libc::ENOTCONN) { ConnectStatus::Pending } else { ConnectStatus::Failed }
            }
        }
        libc::EINPROGRESS => ConnectStatus::Pending,
        _ => ConnectStatus::Failed,
    }
}
