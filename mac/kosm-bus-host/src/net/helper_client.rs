// SPDX-License-Identifier: GPL-2.0-or-later
//! VMM-side client (`NetHelperClient`) and quiescent `kosm-net-irq` thread talking to an
//! out-of-process `NetHelperServer` over `<run_dir>/net-sup.sock`.
//!
//! Performs zero `smoltcp` initialization, zero `AF_INET`/`AF_INET6` sockets, and zero
//! `/etc/resolv.conf` reads; once `HELLO` completes, the VMM can enter raw `(deny default)`
//! Seatbelt while continuing to kick doorbell pipes, receive coalesced MSI-X vectors over
//! `irq_pipe`, and send `RESET` / `PING` RPCs over the pre-connected Unix socket.

use super::helper_proto::{
    NET_REP_ERR, NET_REP_OK, NET_REQ_HELLO, NetHelperRep, NetHelperReq, recv_frame_timeout,
    reject_symlink_socket_path, send_frame_timeout, set_sock_nosigpipe,
};
use crate::HostCallbacks;
use crate::shm::{Kqueue, PipePair, set_cloexec, set_nonblock, verify_peer_uid};
use guesthouse_kosm_bus_proto::{
    KOSM_BUS_BAR4_NET_SIZE, KOSM_BUS_MSIX_NET_RX_BASE, KOSM_BUS_MSIX_NET_TX_BASE,
};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
const RPC_TIMEOUT: Duration = Duration::from_secs(3);

const TAG_IRQ_STOP: usize = 1;
const TAG_IRQ_PIPE: usize = 2;

/// Synchronous control-plane client connected to `<run_dir>/net-sup.sock`.
pub(super) struct NetHelperClient {
    sock: OwnedFd,
    next_seq: u64,
}

impl NetHelperClient {
    /// Connects to `sock_path` (rejecting symlinks and foreign peer UIDs), transfers the
    /// `HELLO` request and `2 + 2 * num_queues` `SCM_RIGHTS` FDs, and waits for `OK`.
    pub(super) fn connect_and_hello(
        sock_path: &Path,
        num_queues: u16,
        mtu: u32,
        mac: [u8; 6],
        host_loopback: bool,
        hello_fds: &[RawFd],
    ) -> io::Result<Self> {
        Self::connect_and_hello_with_flags(sock_path, num_queues, mtu, mac, host_loopback, 0, hello_fds)
    }

    pub(super) fn connect_and_hello_with_flags(
        sock_path: &Path,
        num_queues: u16,
        mtu: u32,
        mac: [u8; 6],
        host_loopback: bool,
        flags: u8,
        hello_fds: &[RawFd],
    ) -> io::Result<Self> {
        reject_symlink_socket_path(sock_path, false)?;

        let path_bytes = sock_path.as_os_str().as_bytes();
        // SAFETY: zeroed `sockaddr_un` used only to measure `sun_path` capacity.
        let addr_cap = unsafe { std::mem::zeroed::<libc::sockaddr_un>() }.sun_path.len();
        if path_bytes.is_empty() || path_bytes.len() >= addr_cap || path_bytes.contains(&0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid net helper socket path {}", sock_path.display()),
            ));
        }

        // SAFETY: creating an AF_UNIX SOCK_STREAM socket.
        let raw_fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
        if raw_fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw_fd` was returned by `socket`.
        let sock = unsafe { OwnedFd::from_raw_fd(raw_fd) };
        set_cloexec(sock.as_raw_fd())?;
        set_sock_nosigpipe(sock.as_raw_fd())?;

        // SAFETY: zeroed `sockaddr_un` populated with `AF_UNIX` and NUL-terminated path.
        let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
        addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
        for (dst, &src) in addr.sun_path.iter_mut().zip(path_bytes.iter()) {
            *dst = src as libc::c_char;
        }
        let addr_len =
            (std::mem::offset_of!(libc::sockaddr_un, sun_path) + path_bytes.len() + 1) as libc::socklen_t;
        loop {
            // SAFETY: `addr` is initialized for `addr_len` bytes.
            let rc = unsafe {
                libc::connect(sock.as_raw_fd(), (&addr as *const libc::sockaddr_un).cast(), addr_len)
            };
            if rc == 0 {
                break;
            }
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(err);
        }

        // Verify peer effective UID BEFORE sending SHM and pipe descriptors.
        // SAFETY: `geteuid` is always safe to call.
        let my_uid = unsafe { libc::geteuid() };
        verify_peer_uid(sock.as_raw_fd(), my_uid)?;
        set_nonblock(sock.as_raw_fd())?;

        let hello_req = NetHelperReq::hello_with_flags(
            num_queues,
            mtu,
            mac,
            host_loopback,
            flags,
            KOSM_BUS_BAR4_NET_SIZE,
        );
        send_frame_timeout(sock.as_raw_fd(), &hello_req.to_bytes(), hello_fds, HELLO_TIMEOUT)?;

        let (raw_rep, fds) = recv_frame_timeout(sock.as_raw_fd(), 0, HELLO_TIMEOUT)?;
        if !fds.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "net helper HELLO reply carried unexpected FDs",
            ));
        }
        let rep = NetHelperRep::from_bytes(&raw_rep);
        if !rep.has_valid_header() || rep.op != NET_REQ_HELLO {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid net helper HELLO reply header"));
        }
        match rep.status {
            NET_REP_OK => Ok(Self { sock, next_seq: 1 }),
            NET_REP_ERR => {
                let code = if rep.errno > 0 { rep.errno } else { libc::EIO };
                Err(io::Error::from_raw_os_error(code))
            }
            other => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unexpected net helper HELLO reply status {other}"),
            )),
        }
    }

    /// Sends a `RESET` RPC to the helper and waits for `OK`.
    pub(super) fn send_reset(&mut self) -> io::Result<()> {
        let seq = self.alloc_seq();
        self.rpc(NetHelperReq::reset(seq), seq)
    }

    /// Sends a `PING` health-check RPC to the helper and waits for `OK`.
    pub(super) fn ping(&mut self) -> io::Result<()> {
        let seq = self.alloc_seq();
        self.rpc(NetHelperReq::ping(seq), seq)
    }

    #[inline]
    fn alloc_seq(&mut self) -> u64 {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1).max(1);
        seq
    }

    fn rpc(&mut self, req: NetHelperReq, expected_seq: u64) -> io::Result<()> {
        send_frame_timeout(self.sock.as_raw_fd(), &req.to_bytes(), &[], RPC_TIMEOUT)?;
        let (raw_rep, fds) = recv_frame_timeout(self.sock.as_raw_fd(), 0, RPC_TIMEOUT)?;
        if !fds.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "net helper RPC reply carried unexpected FDs",
            ));
        }
        let rep = NetHelperRep::from_bytes(&raw_rep);
        if !rep.has_valid_header() || rep.op != req.op || rep.seq != expected_seq {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "mismatched net helper RPC reply"));
        }
        match rep.status {
            NET_REP_OK => Ok(()),
            NET_REP_ERR => {
                let code = if rep.errno > 0 { rep.errno } else { libc::EIO };
                Err(io::Error::from_raw_os_error(code))
            }
            other => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unexpected net helper RPC reply status {other}"),
            )),
        }
    }
}

/// Spawns the single quiescent `"kosm-net-irq"` thread blocking in `kevent` on `irq_rd` and
/// `stop_pipe`, coalescing 1-byte vector ticks and invoking `callbacks.raise_msix(vec)` only
/// for valid Kosm-Net RX/TX MSI-X vectors.
pub(super) fn spawn_irq_thread(
    irq_rd: OwnedFd,
    stop_pipe: Arc<PipePair>,
    num_queues: u16,
    callbacks: Arc<HostCallbacks>,
) -> io::Result<JoinHandle<()>> {
    set_cloexec(irq_rd.as_raw_fd())?;
    set_nonblock(irq_rd.as_raw_fd())?;

    let kq = Kqueue::new()?;
    kq.add_read(stop_pipe.read_fd(), TAG_IRQ_STOP)?;
    kq.add_read(irq_rd.as_raw_fd(), TAG_IRQ_PIPE)?;

    let rx_base = u32::from(KOSM_BUS_MSIX_NET_RX_BASE);
    let tx_base = u32::from(KOSM_BUS_MSIX_NET_TX_BASE);
    let nq = u32::from(num_queues);

    thread::Builder::new().name("kosm-net-irq".to_owned()).spawn(move || {
        // SAFETY: zeroed `kevent` output slots are valid for `kevent`.
        let mut events = [unsafe { std::mem::zeroed::<libc::kevent>() }; 4];
        let mut buf = [0u8; 64];

        while let Ok(n) = kq.wait(&mut events) {
            let mut should_stop = false;
            for ev in &events[..n] {
                match ev.udata as usize {
                    TAG_IRQ_STOP => {
                        stop_pipe.drain();
                        should_stop = true;
                        break;
                    }
                    TAG_IRQ_PIPE => {
                        let mut pending_mask = 0u32;
                        let mut saw_eof = false;
                        // Bound reads per turn so stop_pipe is always observed promptly.
                        for _ in 0..16 {
                            // SAFETY: `buf` is writable for `buf.len()` bytes; `irq_rd` is non-blocking.
                            let r =
                                unsafe { libc::read(irq_rd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
                            if r > 0 {
                                for &b in &buf[..r as usize] {
                                    let vec = u32::from(b);
                                    let valid = (rx_base..rx_base + nq).contains(&vec)
                                        || (tx_base..tx_base + nq).contains(&vec);
                                    if valid {
                                        pending_mask |= 1u32 << vec;
                                    }
                                }
                                continue;
                            }
                            if r == 0 {
                                saw_eof = true;
                                break;
                            }
                            if io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                                continue;
                            }
                            break;
                        }

                        while pending_mask != 0 {
                            let vec = pending_mask.trailing_zeros();
                            pending_mask &= pending_mask - 1;
                            callbacks.raise_msix(vec);
                        }

                        if saw_eof {
                            should_stop = true;
                            break;
                        }
                    }
                    _ => {}
                }
            }

            if should_stop {
                break;
            }
        }
    })
}
