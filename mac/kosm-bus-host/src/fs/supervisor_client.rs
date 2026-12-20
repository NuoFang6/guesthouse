// SPDX-License-Identifier: GPL-2.0-or-later
//! VMM-side client (`SupervisorClient`) talking to an out-of-process `FsdSupervisor`
//! over `fsd-sup.sock`.
//!
//! Performs zero `posix_spawn`, zero `FSEvents`, and zero host share-path lookups;
//! sends the BAR-4 `PshmRegion` FD once during `HELLO` and receives `(req_tx, rep_rx)`
//! pipe descriptors + numeric `INVAL_READY` notifications over the pre-connected socket.

use super::limiter::FsKqueue;
use super::shm::{GHFS_DB_INVAL, GhfsDoorbell};
use super::supervisor_proto::{
    RecvMsgOutcome, SUP_MSG_BYTES, SUP_REP_DRY, SUP_REP_ERROR, SUP_REP_INVAL_READY, SUP_REP_SPAWNED,
    SUP_REP_THROTTLED, SUP_REQ_NOTIFY_ACK, SendMsgOutcome, SupRepMsg, SupReqMsg, poll_fd, recv_msg_with_fds,
    reject_symlink_socket_path, send_msg_with_fds, set_sock_nosigpipe,
};
use crate::shm::{set_cloexec, set_nonblock, set_nosigpipe, verify_peer_uid};
use guesthouse_kosm_bus_proto::KOSM_BUS_BAR4_FS_SIZE;
use std::collections::VecDeque;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::time::{Duration, Instant};

const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
const CLIENT_TX_QUEUE_CAP: usize = 64;

/// Initial spawn outcome returned by [`SupervisorClient::connect_and_hello`].
pub(super) enum InitialConnect {
    Spawned { pid: libc::pid_t, req_tx: OwnedFd, rep_rx: OwnedFd },
    Dry,
}

/// Asynchronous event decoded from `fsd-sup.sock` inside `FsWorker`'s `kqueue` loop.
pub(super) enum SupervisorEvent {
    Spawned { pid: libc::pid_t, req_tx: OwnedFd, rep_rx: OwnedFd },
    Throttled { retry_after_ms: u64 },
    InvalReady(GhfsDoorbell),
    Disconnected,
}

/// Non-blocking VMM client handle to an out-of-process [`super::supervisor::FsdSupervisor`].
pub(super) struct SupervisorClient {
    sock: OwnedFd,
    rx_buf: [u8; SUP_MSG_BYTES],
    rx_used: usize,
    rx_fds: Vec<OwnedFd>,
    tx_queue: VecDeque<SupReqMsg>,
    tx_write_armed: bool,
    current_epoch: u64,
    respawn_in_flight: bool,
    disconnected: bool,
}

impl SupervisorClient {
    /// Connects to `sock_path` (rejecting symlinks and foreign peer UIDs), performs the
    /// initial `HELLO` handshake transferring `shm_fd` via `SCM_RIGHTS`, and switches the
    /// socket and received pipes into non-blocking `FD_CLOEXEC` mode.
    pub(super) fn connect_and_hello(sock_path: &Path, shm_fd: RawFd) -> io::Result<(Self, InitialConnect)> {
        reject_symlink_socket_path(sock_path, false)?;

        let path_bytes = sock_path.as_os_str().as_bytes();
        // SAFETY: zeroed `sockaddr_un` used only to measure `sun_path` capacity.
        let addr_cap = unsafe { std::mem::zeroed::<libc::sockaddr_un>() }.sun_path.len();
        if path_bytes.is_empty() || path_bytes.len() >= addr_cap || path_bytes.contains(&0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid fsd supervisor socket path {}", sock_path.display()),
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

        // Verify the supervisor peer belongs to the same effective UID before sending SHM FD.
        // SAFETY: `geteuid` is always safe to call.
        let my_uid = unsafe { libc::geteuid() };
        verify_peer_uid(sock.as_raw_fd(), my_uid)?;

        // Send HELLO carrying `shm_fd` via SCM_RIGHTS within bounded timeout.
        let hello_bytes = SupReqMsg::hello(KOSM_BUS_BAR4_FS_SIZE).to_bytes();
        let deadline = Instant::now() + HELLO_TIMEOUT;
        loop {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() || !poll_fd(sock.as_raw_fd(), libc::POLLOUT, rem)? {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "timed out sending HELLO to supervisor"));
            }
            match send_msg_with_fds(sock.as_raw_fd(), &hello_bytes, &[shm_fd])? {
                SendMsgOutcome::Sent => break,
                SendMsgOutcome::WouldBlock => continue,
                SendMsgOutcome::Closed => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "fsd supervisor closed connection during HELLO",
                    ));
                }
            }
        }

        // Receive initial reply (SPAWNED + 2 FDs, DRY, or ERROR) within bounded timeout.
        let mut rx_buf = [0u8; SUP_MSG_BYTES];
        let mut rx_used = 0usize;
        let mut rx_fds = Vec::new();
        while rx_used < SUP_MSG_BYTES {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() || !poll_fd(sock.as_raw_fd(), libc::POLLIN, rem)? {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "timed out waiting for supervisor HELLO reply",
                ));
            }
            match recv_msg_with_fds(sock.as_raw_fd(), &mut rx_buf[rx_used..], 2)? {
                RecvMsgOutcome::WouldBlock => continue,
                RecvMsgOutcome::FatalCtrunc => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "SCM_RIGHTS control data truncated during HELLO (MSG_CTRUNC)",
                    ));
                }
                RecvMsgOutcome::Eof => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "fsd supervisor disconnected before replying to HELLO",
                    ));
                }
                RecvMsgOutcome::Data { bytes, fds } => {
                    rx_used += bytes;
                    rx_fds.extend(fds);
                    if rx_fds.len() > 2 {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "supervisor sent more than 2 FDs in HELLO reply",
                        ));
                    }
                }
            }
        }

        let rep = SupRepMsg::from_bytes(&rx_buf);
        let (initial, current_epoch) = match rep.kind {
            SUP_REP_SPAWNED => {
                if rx_fds.len() != 2 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("supervisor SPAWNED carried {} FDs, expected 2", rx_fds.len()),
                    ));
                }
                let mut iter = rx_fds.into_iter();
                let req_tx = iter.next().expect("fd 0");
                let rep_rx = iter.next().expect("fd 1");
                configure_fsd_pipes(&req_tx, &rep_rx)?;
                (InitialConnect::Spawned { pid: rep.len_or_pid as libc::pid_t, req_tx, rep_rx }, rep.epoch)
            }
            SUP_REP_DRY => {
                if !rx_fds.is_empty() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "supervisor DRY reply carried unexpected FDs",
                    ));
                }
                (InitialConnect::Dry, 0)
            }
            SUP_REP_ERROR => {
                let code = rep.len_or_pid as i32;
                return Err(io::Error::from_raw_os_error(if code > 0 { code } else { libc::EIO }));
            }
            other => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("unexpected supervisor HELLO reply kind {other}"),
                ));
            }
        };

        set_nonblock(sock.as_raw_fd())?;

        Ok((
            Self {
                sock,
                rx_buf: [0u8; SUP_MSG_BYTES],
                rx_used: 0,
                rx_fds: Vec::new(),
                tx_queue: VecDeque::with_capacity(16),
                tx_write_armed: false,
                current_epoch,
                respawn_in_flight: false,
                disconnected: false,
            },
            initial,
        ))
    }

    #[inline]
    pub(super) fn as_raw_fd(&self) -> RawFd {
        self.sock.as_raw_fd()
    }

    #[inline]
    pub(super) fn is_disconnected(&self) -> bool {
        self.disconnected
    }

    #[inline]
    pub(super) fn respawn_in_flight(&self) -> bool {
        self.respawn_in_flight
    }

    pub(super) fn queue_respawn(&mut self, reason: u64) {
        if self.disconnected || self.respawn_in_flight {
            return;
        }
        while self.tx_queue.len() >= CLIENT_TX_QUEUE_CAP {
            // Drop oldest NOTIFY_ACK if queue is saturated so RESPAWN always fits.
            let _ = self.tx_queue.pop_front();
        }
        self.tx_queue.push_back(SupReqMsg::respawn(reason));
        self.respawn_in_flight = true;
    }

    pub(super) fn queue_notify_ack(&mut self, credit: u32, dropped: u32) {
        if self.disconnected || self.current_epoch == 0 || (credit == 0 && dropped == 0) {
            return;
        }
        // Coalesce consecutive NOTIFY_ACKs for the same spawn epoch when queue is non-empty.
        if let Some(back) = self.tx_queue.back_mut()
            && back.op == SUP_REQ_NOTIFY_ACK
            && back.arg1 == self.current_epoch
        {
            let (prev_c, prev_d, epoch) = back.decode_notify_ack();
            let next_c = prev_c.saturating_add(credit).min(1024);
            let next_d = prev_d.saturating_add(dropped).min(1024);
            *back = SupReqMsg::notify_ack(next_c, next_d, epoch);
            return;
        }
        if self.tx_queue.len() < CLIENT_TX_QUEUE_CAP {
            self.tx_queue.push_back(SupReqMsg::notify_ack(credit, dropped, self.current_epoch));
        }
    }

    /// Flushes queued `SupReqMsg` frames to `fsd-sup.sock` non-blockingly.
    /// Returns `false` if the supervisor connection closed or failed.
    pub(super) fn flush_tx(&mut self, kq: &FsKqueue, write_tag: usize) -> bool {
        if self.disconnected {
            return false;
        }
        let sock_fd = self.sock.as_raw_fd();
        while let Some(front) = self.tx_queue.front() {
            let bytes = front.to_bytes();
            match send_msg_with_fds(sock_fd, &bytes, &[]) {
                Ok(SendMsgOutcome::Sent) => {
                    let _ = self.tx_queue.pop_front();
                }
                Ok(SendMsgOutcome::WouldBlock) => break,
                Ok(SendMsgOutcome::Closed) | Err(_) => {
                    self.mark_disconnected(kq);
                    return false;
                }
            }
        }

        let want_write = !self.tx_queue.is_empty();
        if want_write && !self.tx_write_armed {
            if kq.add_write(sock_fd, write_tag).is_ok() {
                self.tx_write_armed = true;
            } else {
                self.mark_disconnected(kq);
                return false;
            }
        } else if !want_write && self.tx_write_armed {
            kq.delete_write(sock_fd);
            self.tx_write_armed = false;
        }
        true
    }

    /// Drains all available 24-byte frames from `fsd-sup.sock` into `out`.
    pub(super) fn read_events(&mut self, kq: &FsKqueue, out: &mut Vec<SupervisorEvent>) {
        if self.disconnected {
            return;
        }
        loop {
            let dst = &mut self.rx_buf[self.rx_used..];
            match recv_msg_with_fds(self.sock.as_raw_fd(), dst, 2) {
                Ok(RecvMsgOutcome::WouldBlock) => return,
                Ok(RecvMsgOutcome::Eof | RecvMsgOutcome::FatalCtrunc) | Err(_) => {
                    self.mark_disconnected(kq);
                    out.push(SupervisorEvent::Disconnected);
                    return;
                }
                Ok(RecvMsgOutcome::Data { bytes, fds }) => {
                    self.rx_used += bytes;
                    self.rx_fds.extend(fds);
                    if self.rx_fds.len() > 2 {
                        self.mark_disconnected(kq);
                        out.push(SupervisorEvent::Disconnected);
                        return;
                    }
                    if self.rx_used == SUP_MSG_BYTES {
                        let rep = SupRepMsg::from_bytes(&self.rx_buf);
                        let rep_fds = std::mem::take(&mut self.rx_fds);
                        self.rx_used = 0;
                        if !self.decode_reply(kq, rep, rep_fds, out) {
                            return;
                        }
                    }
                }
            }
        }
    }

    fn decode_reply(
        &mut self,
        kq: &FsKqueue,
        rep: SupRepMsg,
        rep_fds: Vec<OwnedFd>,
        out: &mut Vec<SupervisorEvent>,
    ) -> bool {
        match rep.kind {
            SUP_REP_SPAWNED => {
                if rep_fds.len() != 2 {
                    self.mark_disconnected(kq);
                    out.push(SupervisorEvent::Disconnected);
                    return false;
                }
                let mut iter = rep_fds.into_iter();
                let req_tx = iter.next().expect("fd 0");
                let rep_rx = iter.next().expect("fd 1");
                if configure_fsd_pipes(&req_tx, &rep_rx).is_err() {
                    self.mark_disconnected(kq);
                    out.push(SupervisorEvent::Disconnected);
                    return false;
                }
                self.current_epoch = rep.epoch;
                self.respawn_in_flight = false;
                out.push(SupervisorEvent::Spawned { pid: rep.len_or_pid as libc::pid_t, req_tx, rep_rx });
                true
            }
            SUP_REP_THROTTLED => {
                if !rep_fds.is_empty() {
                    self.mark_disconnected(kq);
                    out.push(SupervisorEvent::Disconnected);
                    return false;
                }
                self.respawn_in_flight = false;
                out.push(SupervisorEvent::Throttled { retry_after_ms: rep.aux });
                true
            }
            SUP_REP_INVAL_READY => {
                if !rep_fds.is_empty() {
                    self.mark_disconnected(kq);
                    out.push(SupervisorEvent::Disconnected);
                    return false;
                }
                // Drop stale invalidations emitted for a superseded fsd generation or while a
                // respawn is already in flight.
                if !self.respawn_in_flight && rep.epoch == self.current_epoch && self.current_epoch != 0 {
                    out.push(SupervisorEvent::InvalReady(GhfsDoorbell {
                        token: rep.aux,
                        len: rep.len_or_pid,
                        error: 0,
                        slot: rep.slot,
                        kind: GHFS_DB_INVAL,
                        flags: rep.flags,
                        aux: 0,
                    }));
                }
                true
            }
            SUP_REP_DRY | SUP_REP_ERROR => {
                self.mark_disconnected(kq);
                out.push(SupervisorEvent::Disconnected);
                false
            }
            _ => {
                self.mark_disconnected(kq);
                out.push(SupervisorEvent::Disconnected);
                false
            }
        }
    }

    pub(super) fn detach_from_kqueue(&mut self, kq: &FsKqueue) {
        kq.delete_read(self.sock.as_raw_fd());
        if self.tx_write_armed {
            kq.delete_write(self.sock.as_raw_fd());
            self.tx_write_armed = false;
        }
    }

    fn mark_disconnected(&mut self, kq: &FsKqueue) {
        self.disconnected = true;
        self.respawn_in_flight = false;
        self.tx_queue.clear();
        self.rx_fds.clear();
        self.detach_from_kqueue(kq);
    }
}

fn configure_fsd_pipes(req_tx: &OwnedFd, rep_rx: &OwnedFd) -> io::Result<()> {
    set_cloexec(req_tx.as_raw_fd())?;
    set_nonblock(req_tx.as_raw_fd())?;
    set_nosigpipe(req_tx.as_raw_fd())?;
    set_cloexec(rep_rx.as_raw_fd())?;
    set_nonblock(rep_rx.as_raw_fd())?;
    Ok(())
}
