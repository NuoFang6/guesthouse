// SPDX-License-Identifier: GPL-2.0-or-later
//! TCP transparent proxy, `hostfwd` TCP accept, `guestfwd` Unix bridge, and zero-copy pumping.

use super::NetEngine;
use super::kqueue::{TAG_TCP_CONN, make_tag};
use super::smol::{ip_addr_to_smol, new_smoltcp_tcp_socket};
use super::sockets::{TcpTarget, configure_tcp_stream_fd, open_tcp_client};
use crate::net::dhcp_dns::{GUEST_IPV4, GW_IPV4};
use smoltcp::iface::SocketHandle;
use smoltcp::socket::tcp::{self, State as TcpState};
use smoltcp::wire::{IpAddress, IpEndpoint};
use std::io;
use std::mem::size_of;
use std::net::IpAddr;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// 1 MiB RX + 1 MiB TX per active TCP socket for the first 32 connections
/// (unlocks 6-10+ Gbit/s single-stream throughput over BAR 4 SHM).
const TCP_BUF_LARGE: usize = 1024 * 1024;
const TCP_BUF_MEDIUM: usize = 256 * 1024;
const TCP_BUF_SMALL: usize = 64 * 1024;
const TCP_BUF_LARGE_THRESHOLD: usize = 32;
const TCP_BUF_MEDIUM_THRESHOLD: usize = 128;
const MAX_TCP_CONNS: usize = 512;

/// Maximum bytes pumped per connection per turn before yielding to smoltcp egress.
const TCP_PUMP_BURST: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct TcpFourTuple {
    pub(super) guest_ip: IpAddr,
    pub(super) guest_port: u16,
    pub(super) remote_ip: IpAddr,
    pub(super) remote_port: u16,
}

pub(super) struct TcpConn {
    pub(super) smol_handle: SocketHandle,
    pub(super) host_fd: OwnedFd,
    tuple: TcpFourTuple,
    connecting: bool,
    read_armed: bool,
    write_armed: bool,
    host_eof: bool,
    guest_eof: bool,
    is_hostfwd: bool,
    last_activity: Instant,
}

pub(super) struct HostFwdTcpListener {
    pub(super) fd: OwnedFd,
    pub(super) guest_port: u16,
}

impl NetEngine {
    fn tcp_buffer_size(&self) -> usize {
        let active = self.tcp_conns.len();
        if active < TCP_BUF_LARGE_THRESHOLD {
            TCP_BUF_LARGE
        } else if active < TCP_BUF_MEDIUM_THRESHOLD {
            TCP_BUF_MEDIUM
        } else {
            TCP_BUF_SMALL
        }
    }

    pub(super) fn feed_tcp_into_smoltcp(&mut self, frame: &[u8]) {
        self.dev.push_ingress(frame);
        let now = self.smol_now();
        let _ = self.iface.poll_ingress_single(now, &mut self.dev, &mut self.sockets);
    }

    pub(super) fn handle_guest_tcp_frame(
        &mut self,
        frame: &[u8],
        tcp_hdr: &[u8],
        tuple: TcpFourTuple,
        target: TcpTarget,
    ) {
        if self.tcp_tuples.contains_key(&tuple) {
            self.feed_tcp_into_smoltcp(frame);
            return;
        }

        let flags = tcp_hdr[13];
        let is_syn = (flags & 0x02) != 0;
        let is_ack = (flags & 0x10) != 0;
        let is_rst = (flags & 0x04) != 0;

        if !is_syn || is_ack || is_rst {
            // Let smoltcp emit RST for stray non-SYN packets (never for RST).
            self.feed_tcp_into_smoltcp(frame);
            return;
        }

        if self.tcp_conns.len() >= MAX_TCP_CONNS {
            // Reap any idle/closed sockets first; if still full, reject with RST via smoltcp.
            self.reap_closed_tcp();
            if self.tcp_conns.len() >= MAX_TCP_CONNS {
                self.feed_tcp_into_smoltcp(frame);
                return;
            }
        }

        let (host_fd, connecting) = match open_tcp_client(target) {
            Ok(pair) => pair,
            Err(_) => {
                // Immediate connect error (ECONNREFUSED / ENOENT): feed SYN with no listener
                // so smoltcp replies immediately with TCP RST!
                self.feed_tcp_into_smoltcp(frame);
                return;
            }
        };

        let id = self.alloc_id();
        let tag = make_tag(TAG_TCP_CONN, id);

        let reg_res = if connecting {
            self.kq.add_write(host_fd.as_raw_fd(), tag)
        } else {
            self.kq.add_read(host_fd.as_raw_fd(), tag)
        };
        if reg_res.is_err() {
            self.feed_tcp_into_smoltcp(frame);
            return;
        }

        let buf_sz = self.tcp_buffer_size();
        let mut sock = new_smoltcp_tcp_socket(buf_sz);
        let listen_ip = ip_addr_to_smol(tuple.remote_ip);
        if sock.listen(IpEndpoint::new(listen_ip, tuple.remote_port)).is_err() {
            self.kq.delete_read(host_fd.as_raw_fd());
            self.kq.delete_write(host_fd.as_raw_fd());
            self.feed_tcp_into_smoltcp(frame);
            return;
        }

        let smol_handle = self.sockets.add(sock);
        self.tcp_tuples.insert(tuple, id);
        self.tcp_conns.insert(
            id,
            TcpConn {
                smol_handle,
                host_fd,
                tuple,
                connecting,
                read_armed: !connecting,
                write_armed: connecting,
                host_eof: false,
                guest_eof: false,
                is_hostfwd: false,
                last_activity: Instant::now(),
            },
        );
        self.stats.tcp_conns_opened.fetch_add(1, Ordering::Relaxed);

        // Ensure neighbor entry is warm and feed this SYN immediately so the socket
        // transitions Listen -> SynReceived bound to this exact 4-tuple before the next
        // packet in the batch is inspected!
        if matches!(tuple.guest_ip, IpAddr::V4(_)) {
            self.refresh_guest_neighbor(false);
        }
        self.feed_tcp_into_smoltcp(frame);
    }

    pub(super) fn accept_hostfwd_tcp(&mut self, idx: usize) {
        let Some((listen_fd, guest_port)) =
            self.hostfwd_tcp.get(idx).map(|l| (l.fd.as_raw_fd(), l.guest_port))
        else {
            return;
        };

        loop {
            // SAFETY: null sockaddr/len is valid for `accept`.
            let raw = unsafe { libc::accept(listen_fd, std::ptr::null_mut(), std::ptr::null_mut()) };
            if raw < 0 {
                let err = io::Error::last_os_error().raw_os_error();
                if err == Some(libc::EINTR) {
                    continue;
                }
                break;
            }
            // SAFETY: `raw` is a newly accepted socket fd.
            let host_fd = unsafe { OwnedFd::from_raw_fd(raw) };
            if configure_tcp_stream_fd(host_fd.as_raw_fd()).is_err() {
                continue;
            }
            if self.tcp_conns.len() >= MAX_TCP_CONNS {
                self.reap_closed_tcp();
                if self.tcp_conns.len() >= MAX_TCP_CONNS {
                    continue;
                }
            }

            // Guarantee guest MAC is present in smoltcp neighbor cache before SYN egress.
            self.refresh_guest_neighbor(true);

            let local_port = self.alloc_ephemeral_port();
            let buf_sz = self.tcp_buffer_size();
            let mut sock = new_smoltcp_tcp_socket(buf_sz);
            let remote_ep = IpEndpoint::new(IpAddress::Ipv4(GUEST_IPV4), guest_port);
            let local_ep = IpEndpoint::new(IpAddress::Ipv4(GW_IPV4), local_port);
            if sock.connect(self.iface.context(), remote_ep, local_ep).is_err() {
                continue;
            }

            let smol_handle = self.sockets.add(sock);
            let id = self.alloc_id();
            let tuple = TcpFourTuple {
                guest_ip: IpAddr::V4(GUEST_IPV4),
                guest_port,
                remote_ip: IpAddr::V4(GW_IPV4),
                remote_port: local_port,
            };

            // Arm EVFILT_READ only once the guest completes the handshake (`can_send()`),
            // preventing any kqueue spin while waiting in SynSent.
            self.tcp_tuples.insert(tuple, id);
            self.tcp_conns.insert(
                id,
                TcpConn {
                    smol_handle,
                    host_fd,
                    tuple,
                    connecting: false,
                    read_armed: false,
                    write_armed: false,
                    host_eof: false,
                    guest_eof: false,
                    is_hostfwd: true,
                    last_activity: Instant::now(),
                },
            );
            self.stats.tcp_conns_opened.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(super) fn handle_tcp_host_event(&mut self, id: usize, filter: i16, _flags: u16) {
        let Some(conn) = self.tcp_conns.get_mut(&id) else {
            return;
        };
        let fd = conn.host_fd.as_raw_fd();

        if conn.connecting && filter == libc::EVFILT_WRITE {
            let mut so_err: libc::c_int = 0;
            let mut len = size_of::<libc::c_int>() as libc::socklen_t;
            // SAFETY: `so_err` is valid mutable `c_int` of length `len`.
            let rc = unsafe {
                libc::getsockopt(
                    fd,
                    libc::SOL_SOCKET,
                    libc::SO_ERROR,
                    (&mut so_err as *mut libc::c_int).cast(),
                    &mut len,
                )
            };
            self.kq.delete_write(fd);
            conn.write_armed = false;
            conn.connecting = false;

            if rc < 0 || so_err != 0 {
                // Async connect failed: abort smoltcp socket and flush TCP RST to guest.
                self.abort_and_remove_tcp_conn(id);
                return;
            }

            let tag = make_tag(TAG_TCP_CONN, id);
            if self.kq.add_read(fd, tag).is_ok() {
                conn.read_armed = true;
            }
        }

        let _ = self.pump_one_tcp_conn(id);
    }

    pub(super) fn pump_all_tcp_conns(&mut self) -> bool {
        if self.tcp_conns.is_empty() {
            return false;
        }
        let ids: Vec<usize> = self.tcp_conns.keys().copied().collect();
        let mut any_progress = false;
        for id in ids {
            if self.pump_one_tcp_conn(id) {
                any_progress = true;
            }
        }
        any_progress
    }

    fn pump_one_tcp_conn(&mut self, id: usize) -> bool {
        let Some(conn) = self.tcp_conns.get_mut(&id) else {
            return false;
        };
        if conn.connecting {
            return false;
        }

        let fd = conn.host_fd.as_raw_fd();
        let handle = conn.smol_handle;
        let tag = make_tag(TAG_TCP_CONN, id);
        let sock = self.sockets.get_mut::<tcp::Socket>(handle);
        let mut progress = false;
        let mut fatal = false;

        // 1. Guest -> Host: zero-extra-copy slice closure directly from smoltcp rx_buffer to send().
        let mut sent_to_host = 0usize;
        while sock.can_recv() && sent_to_host < TCP_PUMP_BURST {
            let mut would_block = false;
            let mut wrote = 0usize;
            let recv_res = sock.recv(|buf| {
                if buf.is_empty() {
                    return (0, ());
                }
                // SAFETY: `fd` is a valid non-blocking stream socket with SO_NOSIGPIPE; `buf` is readable.
                let n = unsafe { libc::send(fd, buf.as_ptr().cast(), buf.len(), 0) };
                if n > 0 {
                    wrote = n as usize;
                    (wrote, ())
                } else if n < 0 {
                    match io::Error::last_os_error().raw_os_error() {
                        Some(libc::EAGAIN) | Some(libc::EINTR) => would_block = true,
                        _ => fatal = true,
                    }
                    (0, ())
                } else {
                    (0, ())
                }
            });
            if fatal {
                break;
            }
            if wrote > 0 {
                sent_to_host += wrote;
                progress = true;
                conn.last_activity = Instant::now();
            }
            if would_block {
                if !conn.write_armed && self.kq.add_write(fd, tag).is_ok() {
                    conn.write_armed = true;
                }
                break;
            }
            if wrote == 0 || recv_res.is_err() {
                break;
            }
        }

        if fatal {
            self.abort_and_remove_tcp_conn(id);
            return true;
        }

        if !sock.can_recv() && conn.write_armed {
            self.kq.delete_write(fd);
            conn.write_armed = false;
        }

        // Propagate guest FIN -> host SHUT_WR once all buffered guest RX data has been flushed.
        let guest_closed_write = matches!(
            sock.state(),
            TcpState::CloseWait
                | TcpState::LastAck
                | TcpState::Closing
                | TcpState::TimeWait
                | TcpState::Closed
        );
        if guest_closed_write && !sock.can_recv() && !conn.guest_eof {
            // SAFETY: `fd` is an open stream socket owned by `conn`.
            unsafe { libc::shutdown(fd, libc::SHUT_WR) };
            conn.guest_eof = true;
            progress = true;
        }

        // 2. Host -> Guest: zero-extra-copy recv() straight into smoltcp tx_buffer.
        if !conn.host_eof {
            if sock.can_send() {
                let mut read_from_host = 0usize;
                while sock.can_send() && read_from_host < TCP_PUMP_BURST {
                    let mut would_block = false;
                    let mut eof = false;
                    let mut got = 0usize;
                    let send_res = sock.send(|buf| {
                        if buf.is_empty() {
                            return (0, ());
                        }
                        // SAFETY: `fd` is a valid non-blocking stream socket; `buf` is writable.
                        let n = unsafe { libc::recv(fd, buf.as_mut_ptr().cast(), buf.len(), 0) };
                        if n > 0 {
                            got = n as usize;
                            (got, ())
                        } else if n == 0 {
                            eof = true;
                            (0, ())
                        } else {
                            match io::Error::last_os_error().raw_os_error() {
                                Some(libc::EAGAIN) | Some(libc::EINTR) => would_block = true,
                                _ => fatal = true,
                            }
                            (0, ())
                        }
                    });
                    if fatal {
                        break;
                    }
                    if got > 0 {
                        read_from_host += got;
                        progress = true;
                        conn.last_activity = Instant::now();
                    }
                    if eof {
                        conn.host_eof = true;
                        if conn.read_armed {
                            self.kq.delete_read(fd);
                            conn.read_armed = false;
                        }
                        if sock.state() != TcpState::CloseWait || sock.send_queue() == 0 {
                            sock.close();
                        }
                        progress = true;
                        break;
                    }
                    if would_block {
                        if !conn.read_armed && self.kq.add_read(fd, tag).is_ok() {
                            conn.read_armed = true;
                        }
                        break;
                    }
                    if got == 0 || send_res.is_err() {
                        break;
                    }
                }

                if fatal {
                    self.abort_and_remove_tcp_conn(id);
                    return true;
                }

                if !conn.host_eof {
                    if sock.can_send() {
                        if !conn.read_armed && self.kq.add_read(fd, tag).is_ok() {
                            conn.read_armed = true;
                        }
                    } else if conn.read_armed {
                        self.kq.disable_read(fd, tag);
                        conn.read_armed = false;
                    }
                }
            } else if conn.read_armed {
                self.kq.disable_read(fd, tag);
                conn.read_armed = false;
            }
        } else if sock.state() == TcpState::CloseWait && sock.send_queue() == 0 {
            // Complete deferred close after tx_buffer finishes draining to avoid entering
            // LastAck with pending unsent data (works around smoltcp LastAck zero-window).
            sock.close();
            progress = true;
        }

        progress
    }

    pub(super) fn reap_closed_tcp(&mut self) {
        let mut to_remove = Vec::new();
        for (&id, conn) in &self.tcp_conns {
            let sock = self.sockets.get::<tcp::Socket>(conn.smol_handle);
            let state = sock.state();
            let done = state == TcpState::Closed
                || (state == TcpState::TimeWait && conn.guest_eof && conn.host_eof)
                || (conn.is_hostfwd
                    && state == TcpState::SynSent
                    && conn.last_activity.elapsed() > Duration::from_secs(15));
            if done {
                to_remove.push(id);
            }
        }
        for id in to_remove {
            self.remove_tcp_conn(id);
        }
    }

    fn abort_and_remove_tcp_conn(&mut self, id: usize) {
        if let Some(conn) = self.tcp_conns.get(&id) {
            let sock = self.sockets.get_mut::<tcp::Socket>(conn.smol_handle);
            sock.abort();
            let now = self.smol_now();
            let _ = self.iface.poll_egress(now, &mut self.dev, &mut self.sockets);
        }
        self.remove_tcp_conn(id);
    }

    fn remove_tcp_conn(&mut self, id: usize) {
        if let Some(conn) = self.tcp_conns.remove(&id) {
            self.kq.delete_read(conn.host_fd.as_raw_fd());
            self.kq.delete_write(conn.host_fd.as_raw_fd());
            if self.tcp_tuples.get(&conn.tuple) == Some(&id) {
                self.tcp_tuples.remove(&conn.tuple);
            }
            self.sockets.remove(conn.smol_handle);
        }
    }
}
