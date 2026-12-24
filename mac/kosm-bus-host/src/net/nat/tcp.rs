// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! TCP transparent proxy, wire-validated DNS-over-TCP proxy, `hostfwd` TCP accept,
//! `guestfwd` Unix bridge, and zero-copy pumping.

use super::dns_tcp::DnsTcpFilter;
use super::smol::{ip_addr_to_smol, new_smoltcp_tcp_socket};
use super::sockets::{
    PeerUid, TcpTarget, accept_tcp, configure_tcp_stream_fd, connect_result, end_sending, open_tcp_client,
    own_uid, recv_some, send_some, verify_peer_uid,
};
use super::tags::{TAG_HOSTFWD_TCP, TAG_TCP_CONN, make_tag};
use super::thrown::GuestWindow;
use super::{ConnectionInstant, NetEngine};
use crate::fd::{AsRawFd, OwnedFd};
use crate::net::dhcp_dns::{GUEST_IPV4, GW_IPV4};
use smoltcp::iface::{PollIngressSingleResult, SocketHandle, SocketSet};
use smoltcp::socket::tcp::{self, State as TcpState};
use smoltcp::wire::{IpAddress, IpEndpoint};
use std::io;
use std::net::IpAddr;
use std::sync::atomic::Ordering;
use std::time::Duration;

/// 1 MiB RX + 1 MiB TX per active TCP socket for the first 16 connections
/// (unlocks 6-10+ Gbit/s single-stream throughput over BAR 4 SHM).
const TCP_BUF_LARGE: usize = 1024 * 1024;
const TCP_BUF_MEDIUM: usize = 256 * 1024;
const TCP_BUF_SMALL: usize = 64 * 1024;
const TCP_BUF_DNS: usize = 16 * 1024;
const TCP_BUF_LARGE_THRESHOLD: usize = 16;
const TCP_BUF_MEDIUM_THRESHOLD: usize = 64;

/// Aggregate smoltcp RX+TX buffer memory budget across all active TCP connections (64 MiB).
const MAX_TOTAL_TCP_BUF_BYTES: usize = 64 * 1024 * 1024;

/// Maximum bytes pumped per connection per turn before yielding to smoltcp egress.
const TCP_PUMP_BURST: usize = 1024 * 1024;

/// Half-open / async-connect / DNS-TCP idle eviction timeout.
pub(super) const TCP_HALF_OPEN_TIMEOUT: Duration = Duration::from_secs(15);
/// Shorter outbound IPv6 connect deadline so unreachable host IPv6 fails fast to IPv4.
pub(super) const TCP_CONNECT_TIMEOUT_V6: Duration = Duration::from_secs(3);
/// How long nothing has to have moved on a connection before it goes for another one that needs its place. Only the
/// one that was quiet for longest does.
const TCP_IDLE_TIMEOUT: Duration = Duration::from_secs(300);
/// And before it goes in any case. RFC 5382 asks for two hours and four minutes at least. A shell or a database
/// that nobody uses for a while would be cut off otherwise. A guest that has gone is noticed much sooner.
pub(super) const TCP_FORGOTTEN_TIMEOUT: Duration = Duration::from_secs(2 * 3600 + 4 * 60);

pub(super) struct PendingSyn {
    pub(super) frame: Box<[u8]>,
    pub(super) isn: u32,
    pub(super) deadline: ConnectionInstant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct TcpFourTuple {
    pub(super) guest_ip: IpAddr,
    pub(super) guest_port: u16,
    pub(super) remote_ip: IpAddr,
    pub(super) remote_port: u16,
}

pub(super) struct TcpConn {
    pub(super) smol_handle: SocketHandle,
    pub(super) host_fd: Option<OwnedFd>,
    pub(super) tuple: TcpFourTuple,
    pub(super) buf_bytes: usize,
    pub(super) connecting: bool,
    pub(super) pending_syn: Option<PendingSyn>,
    pub(super) is_hostfwd: bool,
    pub(super) expected_unix_uid: Option<PeerUid>,
    pub(super) read_armed: bool,
    pub(super) write_armed: bool,
    pub(super) host_eof: bool,
    pub(super) guest_eof: bool,
    pub(super) in_ready_queue: bool,
    pub(super) guest_window: GuestWindow,
    pub(super) dns_filter: Option<DnsTcpFilter>,
    /// The guest is as silent as the PC while that sleeps, which doesn't count.
    pub(super) last_activity: ConnectionInstant,
}

impl TcpConn {
    pub(super) fn needs_half_open_timer(&self, sockets: &SocketSet<'static>) -> bool {
        if self.connecting || self.dns_filter.is_some() {
            return true;
        }
        let state = sockets.get::<tcp::Socket>(self.smol_handle).state();
        matches!(state, TcpState::Listen | TcpState::SynSent | TcpState::SynReceived)
    }
}

/// Whether a call on a socket only has to be made again, later or at once.
pub(super) fn is_passing(err: &io::Error) -> bool {
    matches!(err.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted)
}

pub(super) struct HostFwdTcpListener {
    pub(super) fd: OwnedFd,
    pub(super) guest_port: u16,
}

impl NetEngine {
    fn tcp_buffer_size(&self) -> usize {
        let active = self.tcp_conns.len();
        let remaining = MAX_TOTAL_TCP_BUF_BYTES.saturating_sub(self.tcp_buf_bytes);
        let desired = if active < TCP_BUF_LARGE_THRESHOLD {
            TCP_BUF_LARGE
        } else if active < TCP_BUF_MEDIUM_THRESHOLD {
            TCP_BUF_MEDIUM
        } else {
            TCP_BUF_SMALL
        };
        if desired * 2 <= remaining {
            desired
        } else if TCP_BUF_MEDIUM * 2 <= remaining {
            TCP_BUF_MEDIUM
        } else {
            TCP_BUF_SMALL
        }
    }

    fn has_tcp_slot(&self, per_dir_buf: usize) -> bool {
        self.tcp_conns.len() < self.budget.max_tcp
            && self.total_nat_sockets() < self.budget.total_sockets
            && self.tcp_buf_bytes.saturating_add(per_dir_buf * 2) <= MAX_TOTAL_TCP_BUF_BYTES
    }

    fn has_tcp_capacity(&mut self, per_dir_buf: usize) -> bool {
        if self.has_tcp_slot(per_dir_buf) {
            return true;
        }
        if self.held.is_some() {
            // Nothing can be told to be over while the guest can't say anything.
            return false;
        }
        self.reap_closed_tcp();
        self.reap_expired_dgrams();
        self.make_a_tcp_slot(per_dir_buf);
        self.has_tcp_slot(per_dir_buf)
    }

    /// Both sides have closed it, and at most the answer to the guest's FIN is still to be sent.
    fn has_ended(&self, conn: &TcpConn) -> bool {
        let state = self.sockets.get::<tcp::Socket>(conn.smol_handle).state();
        conn.pending_syn.is_none()
            && (state == TcpState::Closed || (state == TcpState::TimeWait && conn.guest_eof && conn.host_eof))
    }

    /// Connections that have ended go first, though the guest may miss a last answer: a new one needs the place
    /// more. If there are none, one that was quiet for long goes. A forward's keeps its place until it ends.
    fn make_a_tcp_slot(&mut self, per_dir_buf: usize) {
        while !self.has_tcp_slot(per_dir_buf) {
            let ended = self.tcp_conns.iter().filter(|(_, conn)| self.has_ended(conn));
            let Some((_, id)) = ended.map(|(&id, conn)| (conn.last_activity.elapsed(), id)).max() else {
                return self.cut_the_quietest_tcp();
            };
            self.remove_tcp_conn(id);
        }
    }

    fn cut_the_quietest_tcp(&mut self) {
        let others = self.tcp_conns.iter().filter(|(_, conn)| !conn.is_hostfwd);
        let quietest = others.map(|(&id, conn)| (conn.last_activity.elapsed(), id)).max();
        if let Some((idle, id)) = quietest
            && idle >= TCP_IDLE_TIMEOUT
        {
            self.abort_and_remove_tcp_conn(id);
        }
    }

    /// Leaves new connections to the forwards in their listeners' backlogs. Nothing can be done for them
    /// while the guest holds every slot, and a listener that stays ready would end each sleep at once.
    fn pause_forwards(&mut self) {
        for (idx, listener) in self.hostfwd_tcp.iter().enumerate() {
            self.kq.disable_read(listener.fd.as_raw_fd(), make_tag(TAG_HOSTFWD_TCP, idx));
        }
        self.forwards_paused = true;
    }

    /// Looks at the listeners again once there is a slot. Slots only come back in a turn of the loop, which
    /// asks for this before it sleeps.
    pub(super) fn resume_forwards(&mut self) {
        if !self.forwards_paused || !self.has_tcp_slot(self.tcp_buffer_size()) {
            return;
        }
        for (idx, listener) in self.hostfwd_tcp.iter().enumerate() {
            let _ = self.kq.add_read(listener.fd.as_raw_fd(), make_tag(TAG_HOSTFWD_TCP, idx));
        }
        self.forwards_paused = false;
    }

    /// Marks TCP connection `id` for O(1) pumping on this loop turn (deduplicated via flag).
    #[inline]
    pub(super) fn mark_tcp_ready(&mut self, id: usize) {
        if let Some(conn) = self.tcp_conns.get_mut(&id)
            && !conn.in_ready_queue
        {
            conn.in_ready_queue = true;
            self.ready_tcp_ids.push(id);
        }
    }

    /// Enqueues a steady-state TCP segment into `smoltcp` ingress for the single batched
    /// `iface.poll()` per drain cycle (zero per-segment `poll_ingress_single()` thrashing).
    #[inline]
    pub(super) fn enqueue_tcp_ingress(&mut self, frame: &[u8]) {
        self.dev.push_ingress(frame);
    }

    /// Flushes queued ingress plus a newly accepted SYN so a newly created `Listen` socket
    /// binds its exact 4-tuple immediately before any subsequent SYN in the same batch.
    fn feed_new_tcp_syn(&mut self, frame: &[u8]) {
        self.dev.push_ingress(frame);
        let now = self.smol_now();
        while !self.dev.ingress.is_empty() {
            if self.iface.poll_ingress_single(now, &mut self.dev, &mut self.sockets)
                == PollIngressSingleResult::None
            {
                break;
            }
        }
    }

    /// Opens a wire-validated DNS-over-TCP session; does NOT connect to the host resolver
    /// until the guest sends a valid length-prefixed DNS query.
    pub(super) fn handle_guest_dns_tcp_frame(&mut self, frame: &[u8], tcp_hdr: &[u8], tuple: TcpFourTuple) {
        if let Some(&id) = self.tcp_tuples.get(&tuple) {
            self.mark_tcp_ready(id);
            self.enqueue_tcp_ingress(frame);
            return;
        }

        let flags = tcp_hdr[13];
        let is_syn = (flags & 0x02) != 0;
        let is_ack = (flags & 0x10) != 0;
        let is_rst = (flags & 0x04) != 0;
        if !is_syn || is_ack || is_rst {
            self.enqueue_tcp_ingress(frame);
            return;
        }

        let Some(upstream) = self.upstream_dns_addr() else {
            self.enqueue_tcp_ingress(frame);
            return;
        };

        if !self.has_tcp_capacity(TCP_BUF_DNS) {
            self.enqueue_tcp_ingress(frame);
            return;
        }

        let mut sock = new_smoltcp_tcp_socket(TCP_BUF_DNS);
        let listen_ip = ip_addr_to_smol(tuple.remote_ip);
        if sock.listen(IpEndpoint::new(listen_ip, tuple.remote_port)).is_err() {
            self.enqueue_tcp_ingress(frame);
            return;
        }

        let id = self.alloc_id();
        let smol_handle = self.sockets.add(sock);
        let total_buf = TCP_BUF_DNS * 2;
        self.tcp_buf_bytes = self.tcp_buf_bytes.saturating_add(total_buf);
        self.tcp_tuples.insert(tuple, id);
        self.tcp_conns.insert(
            id,
            TcpConn {
                smol_handle,
                host_fd: None,
                tuple,
                buf_bytes: total_buf,
                connecting: false,
                pending_syn: None,
                is_hostfwd: false,
                expected_unix_uid: None,
                read_armed: false,
                write_armed: false,
                host_eof: false,
                guest_eof: false,
                in_ready_queue: false,
                guest_window: GuestWindow::of_syn(tcp_hdr),
                dns_filter: Some(DnsTcpFilter::new(upstream)),
                last_activity: ConnectionInstant::now(),
            },
        );
        self.stats.tcp_conns_opened.fetch_add(1, Ordering::Relaxed);
        self.mark_tcp_ready(id);

        if matches!(tuple.guest_ip, IpAddr::V4(_)) {
            self.refresh_guest_neighbor(false);
        }
        self.feed_new_tcp_syn(frame);
    }

    pub(super) fn handle_guest_tcp_frame(
        &mut self,
        frame: &[u8],
        tcp_hdr: &[u8],
        tuple: TcpFourTuple,
        target: TcpTarget,
    ) {
        let flags = tcp_hdr[13];
        let is_syn = (flags & 0x02) != 0;
        let is_ack = (flags & 0x10) != 0;
        let is_rst = (flags & 0x04) != 0;
        let isn = u32::from_be_bytes([tcp_hdr[4], tcp_hdr[5], tcp_hdr[6], tcp_hdr[7]]);

        if let Some(&id) = self.tcp_tuples.get(&tuple) {
            if let Some(pending_isn) =
                self.tcp_conns.get(&id).and_then(|c| c.pending_syn.as_ref().map(|p| p.isn))
            {
                if is_rst {
                    self.remove_tcp_conn(id);
                    return;
                }
                if is_syn && !is_ack {
                    if pending_isn == isn {
                        // Duplicate SYN retransmit while host connect is still in flight.
                        return;
                    }
                    // New ISN replaces the stale pending attempt.
                    self.remove_tcp_conn(id);
                } else {
                    return;
                }
            } else {
                self.pass_on_segment(id, frame, tcp_hdr);
                return;
            }
        }

        if !is_syn || is_ack || is_rst {
            // Let smoltcp emit RST for stray non-SYN packets (never for RST).
            self.enqueue_tcp_ingress(frame);
            return;
        }

        let buf_sz = self.tcp_buffer_size();
        if !self.has_tcp_capacity(buf_sz) {
            self.enqueue_tcp_ingress(frame);
            return;
        }

        let expected_unix_uid = matches!(target, TcpTarget::Unix(_)).then(own_uid);

        let among_the_first = self.tcp_conns.len() < TCP_BUF_LARGE_THRESHOLD;
        let (host_fd, connecting) = match open_tcp_client(target, self.reach.interface(), among_the_first) {
            Ok(pair) => pair,
            Err(err) => {
                self.note_if_cut(&err);
                // Immediate connect error (ECONNREFUSED / ENOENT): feed SYN with no listener
                // so smoltcp replies immediately with TCP RST!
                self.enqueue_tcp_ingress(frame);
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
            self.enqueue_tcp_ingress(frame);
            return;
        }

        let mut sock = new_smoltcp_tcp_socket(buf_sz);
        if !connecting {
            let listen_ip = ip_addr_to_smol(tuple.remote_ip);
            if sock.listen(IpEndpoint::new(listen_ip, tuple.remote_port)).is_err() {
                self.kq.delete_read(host_fd.as_raw_fd());
                self.kq.delete_write(host_fd.as_raw_fd());
                self.enqueue_tcp_ingress(frame);
                return;
            }
        }

        let now = ConnectionInstant::now();
        let pending_syn = if connecting {
            let timeout = if matches!(tuple.remote_ip, IpAddr::V6(_)) {
                TCP_CONNECT_TIMEOUT_V6
            } else {
                TCP_HALF_OPEN_TIMEOUT
            };
            Some(PendingSyn { frame: frame.into(), isn, deadline: now + timeout })
        } else {
            None
        };

        let smol_handle = self.sockets.add(sock);
        let total_buf = buf_sz * 2;
        self.tcp_buf_bytes = self.tcp_buf_bytes.saturating_add(total_buf);
        self.tcp_tuples.insert(tuple, id);
        self.tcp_conns.insert(
            id,
            TcpConn {
                smol_handle,
                host_fd: Some(host_fd),
                tuple,
                buf_bytes: total_buf,
                connecting,
                pending_syn,
                is_hostfwd: false,
                expected_unix_uid,
                read_armed: !connecting,
                write_armed: connecting,
                host_eof: false,
                guest_eof: false,
                in_ready_queue: false,
                guest_window: GuestWindow::of_syn(tcp_hdr),
                dns_filter: None,
                last_activity: ConnectionInstant::now(),
            },
        );
        self.stats.tcp_conns_opened.fetch_add(1, Ordering::Relaxed);

        if connecting {
            // Defer guest SYN-ACK until host connect() completes so unreachable IPv6 fails fast.
            return;
        }

        self.mark_tcp_ready(id);

        // Ensure neighbor entry is warm and feed this SYN immediately so the socket
        // transitions Listen -> SynReceived bound to this exact 4-tuple before the next
        // packet in the batch is inspected!
        if matches!(tuple.guest_ip, IpAddr::V4(_)) {
            self.refresh_guest_neighbor(false);
        }
        self.feed_new_tcp_syn(frame);
    }

    pub(super) fn accept_hostfwd_tcp(&mut self, idx: usize) {
        let Some((listen_fd, guest_port)) =
            self.hostfwd_tcp.get(idx).map(|l| (l.fd.as_raw_fd(), l.guest_port))
        else {
            return;
        };

        loop {
            let buf_sz = self.tcp_buffer_size();
            if !self.has_tcp_capacity(buf_sz) {
                self.pause_forwards();
                break;
            }
            let host_fd = match accept_tcp(listen_fd) {
                Ok(host_fd) => host_fd,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            };
            if configure_tcp_stream_fd(host_fd.as_raw_fd()).is_err() {
                continue;
            }

            // Guarantee guest MAC is present in smoltcp neighbor cache before SYN egress.
            self.refresh_guest_neighbor(true);

            let local_port = self.alloc_ephemeral_port();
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

            let total_buf = buf_sz * 2;
            self.tcp_buf_bytes = self.tcp_buf_bytes.saturating_add(total_buf);
            // Arm EVFILT_READ only once the guest completes the handshake (`can_send()`),
            // preventing any polling loop while waiting in SynSent.
            self.tcp_tuples.insert(tuple, id);
            self.tcp_conns.insert(
                id,
                TcpConn {
                    smol_handle,
                    host_fd: Some(host_fd),
                    tuple,
                    buf_bytes: total_buf,
                    connecting: false,
                    pending_syn: None,
                    is_hostfwd: true,
                    expected_unix_uid: None,
                    read_armed: false,
                    write_armed: false,
                    host_eof: false,
                    guest_eof: false,
                    in_ready_queue: false,
                    guest_window: GuestWindow::default(),
                    dns_filter: None,
                    last_activity: ConnectionInstant::now(),
                },
            );
            self.stats.tcp_conns_opened.fetch_add(1, Ordering::Relaxed);
            self.mark_tcp_ready(id);
        }
    }

    pub(super) fn handle_tcp_host_event(&mut self, id: usize, writable: bool) {
        let Some(conn) = self.tcp_conns.get_mut(&id) else {
            return;
        };
        let Some(fd) = conn.host_fd.as_ref().map(AsRawFd::as_raw_fd) else {
            return;
        };

        if conn.connecting && writable {
            let connected = connect_result(fd);
            self.kq.delete_write(fd);
            conn.write_armed = false;
            conn.connecting = false;
            let pending = conn.pending_syn.take();
            let smol_handle = conn.smol_handle;
            let tuple = conn.tuple;
            let expected_uid = conn.expected_unix_uid;

            if connected.is_err() {
                // Async connect failed: release slot and feed saved SYN without listener so
                // smoltcp replies immediately with TCP RST (or abort if already listening).
                if let Some(p) = pending {
                    self.remove_tcp_conn(id);
                    self.feed_new_tcp_syn(&p.frame);
                } else {
                    self.abort_and_remove_tcp_conn(id);
                }
                return;
            }

            if let Some(uid) = expected_uid
                && verify_peer_uid(fd, uid).is_err()
            {
                if let Some(p) = pending {
                    self.remove_tcp_conn(id);
                    self.feed_new_tcp_syn(&p.frame);
                } else {
                    self.abort_and_remove_tcp_conn(id);
                }
                return;
            }

            let tag = make_tag(TAG_TCP_CONN, id);
            if let Some(p) = pending {
                let listen_ip = ip_addr_to_smol(tuple.remote_ip);
                let listen_ok = self
                    .sockets
                    .get_mut::<tcp::Socket>(smol_handle)
                    .listen(IpEndpoint::new(listen_ip, tuple.remote_port))
                    .is_ok();
                if !listen_ok {
                    self.remove_tcp_conn(id);
                    self.feed_new_tcp_syn(&p.frame);
                    return;
                }
                if self.kq.add_read(fd, tag).is_ok()
                    && let Some(c) = self.tcp_conns.get_mut(&id)
                {
                    c.read_armed = true;
                    c.last_activity = ConnectionInstant::now();
                }
                if matches!(tuple.guest_ip, IpAddr::V4(_)) {
                    self.refresh_guest_neighbor(false);
                }
                self.feed_new_tcp_syn(&p.frame);
            } else if self.kq.add_read(fd, tag).is_ok()
                && let Some(c) = self.tcp_conns.get_mut(&id)
            {
                c.read_armed = true;
            }
        }

        // Queue `id` for O(1) pumping after batched `iface.poll()` (`PERF-14`).
        self.mark_tcp_ready(id);
    }

    /// O(ready) TCP pump draining only connections activated by socket readiness or guest TX.
    pub(super) fn pump_ready_tcp_conns(&mut self) -> bool {
        if self.ready_tcp_ids.is_empty() {
            return false;
        }
        std::mem::swap(&mut self.ready_tcp_ids, &mut self.pump_scratch_ids);
        let mut any_progress = false;
        let mut idx = 0usize;
        while idx < self.pump_scratch_ids.len() {
            let id = self.pump_scratch_ids[idx];
            idx += 1;
            if let Some(conn) = self.tcp_conns.get_mut(&id) {
                conn.in_ready_queue = false;
            } else {
                continue;
            }
            if self.pump_one_tcp_conn(id) {
                any_progress = true;
            }
        }
        self.pump_scratch_ids.clear();
        any_progress
    }

    fn pump_one_tcp_conn(&mut self, id: usize) -> bool {
        self.stats.tcp_pumps.fetch_add(1, Ordering::Relaxed);
        if self.tcp_conns.get(&id).is_some_and(|c| c.dns_filter.is_some()) {
            return self.pump_dns_tcp_conn(id);
        }

        let Some(conn) = self.tcp_conns.get_mut(&id) else {
            return false;
        };
        if conn.connecting {
            return false;
        }
        let Some(fd) = conn.host_fd.as_ref().map(AsRawFd::as_raw_fd) else {
            return false;
        };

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
                match send_some(fd, buf) {
                    Ok(n) => wrote = n,
                    Err(err) if is_passing(&err) => would_block = true,
                    Err(_) => fatal = true,
                }
                (wrote, ())
            });
            if fatal {
                break;
            }
            if wrote > 0 {
                sent_to_host += wrote;
                progress = true;
                conn.last_activity = ConnectionInstant::now();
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
            end_sending(fd);
            conn.guest_eof = true;
            progress = true;
        }

        // 2. Host -> Guest: zero-extra-copy recv() straight into smoltcp tx_buffer.
        let mut hit_rx_burst = false;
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
                        match recv_some(fd, buf) {
                            Ok(0) => eof = true,
                            Ok(n) => got = n,
                            Err(err) if is_passing(&err) => would_block = true,
                            Err(_) => fatal = true,
                        }
                        (got, ())
                    });
                    if fatal {
                        break;
                    }
                    if got > 0 {
                        read_from_host += got;
                        progress = true;
                        conn.last_activity = ConnectionInstant::now();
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
                        if read_from_host >= TCP_PUMP_BURST {
                            hit_rx_burst = true;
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

        let state = sock.state();
        let closed_now =
            state == TcpState::Closed || (state == TcpState::TimeWait && conn.guest_eof && conn.host_eof);
        let requeue = (sent_to_host >= TCP_PUMP_BURST && sock.can_recv()) || hit_rx_burst;
        if closed_now {
            self.tcp_reap_needed = true;
        } else if requeue {
            self.mark_tcp_ready(id);
        }

        progress
    }

    pub(super) fn reap_closed_tcp(&mut self) {
        if self.tcp_conns.is_empty() {
            return;
        }
        let now = ConnectionInstant::now();
        let mut to_remove = std::mem::take(&mut self.reap_tcp_scratch);
        to_remove.clear();
        for (&id, conn) in &self.tcp_conns {
            let sock = self.sockets.get::<tcp::Socket>(conn.smol_handle);
            let state = sock.state();
            let idle = conn.last_activity.elapsed();
            let clean_done = self.has_ended(conn);
            let half_open_expired = if let Some(ref p) = conn.pending_syn {
                now >= p.deadline
            } else {
                (conn.connecting
                    || matches!(state, TcpState::Listen | TcpState::SynSent | TcpState::SynReceived))
                    && idle >= TCP_HALF_OPEN_TIMEOUT
            };
            let dns_idle_expired = conn.dns_filter.is_some() && idle >= TCP_HALF_OPEN_TIMEOUT;
            let stale_idle = !conn.is_hostfwd && idle >= TCP_FORGOTTEN_TIMEOUT;
            if clean_done && state == TcpState::TimeWait && self.dev.tx_sink.kept_back {
                // The answer to the guest's FIN may be among what had no room yet, and it would go with the
                // connection. The guest would then ask for it again and again.
                self.tcp_reap_needed = true;
            } else if clean_done {
                to_remove.push((id, false));
            } else if half_open_expired || dns_idle_expired || stale_idle {
                to_remove.push((id, true));
            }
        }
        for &(id, should_abort) in &to_remove {
            if should_abort {
                let pending = self.tcp_conns.get_mut(&id).and_then(|c| c.pending_syn.take());
                if let Some(p) = pending {
                    self.remove_tcp_conn(id);
                    self.feed_new_tcp_syn(&p.frame);
                } else {
                    self.abort_and_remove_tcp_conn(id);
                }
            } else {
                self.remove_tcp_conn(id);
            }
        }
        to_remove.clear();
        self.reap_tcp_scratch = to_remove;
        // A connection waits in a forward's backlog.
        if self.forwards_paused {
            self.make_a_tcp_slot(self.tcp_buffer_size());
        }
    }

    pub(super) fn abort_and_remove_tcp_conn(&mut self, id: usize) {
        if let Some(conn) = self.tcp_conns.get(&id) {
            let sock = self.sockets.get_mut::<tcp::Socket>(conn.smol_handle);
            if sock.state() != TcpState::Closed {
                sock.abort();
                let now = self.smol_now();
                let _ = self.iface.poll_egress(now, &mut self.dev, &mut self.sockets);
            }
        }
        self.remove_tcp_conn(id);
    }

    pub(super) fn remove_tcp_conn(&mut self, id: usize) {
        self.dev.tx_sink.repeats.forget(id);
        if let Some(conn) = self.tcp_conns.remove(&id) {
            self.tcp_buf_bytes = self.tcp_buf_bytes.saturating_sub(conn.buf_bytes);
            if let Some(fd) = conn.host_fd.as_ref() {
                self.kq.delete_read(fd.as_raw_fd());
                self.kq.delete_write(fd.as_raw_fd());
            }
            if self.tcp_tuples.get(&conn.tuple) == Some(&id) {
                self.tcp_tuples.remove(&conn.tuple);
            }
            self.sockets.remove(conn.smol_handle);
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::net::nat::NetStats;
    use crate::net::ring::{NetRingSet, init_net_ring};
    use crate::shm::{Doorbell, PipePair, ShmRegion};
    use crate::{HostCallbacks, NetConfig};
    use guesthouse_kosm_bus_proto::{
        KOSM_BUS_BAR4_NET_SIZE, KOSM_BUS_MSIX_NET_RX_BASE, KOSM_BUS_MSIX_NET_TX_BASE, KOSM_BUS_PAGE_SIZE,
        KOSM_NET_MAX_DOORBELL_QUEUES, KOSM_NET_RING_REGION_SIZE, net_arena_size_for_queues, net_rx_queue,
        net_rx_ring_offset, net_tx_queue, net_tx_ring_offset,
    };
    use smoltcp::wire::EthernetAddress;
    use std::net::Ipv4Addr;
    use std::os::unix::net::UnixStream;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn guestfwd_async_connect_completion_drops_connection_on_uid_mismatch() {
        let dir = PathBuf::from(format!("/tmp/knet_tcp_uid_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let cfg = NetConfig { num_queues: 1, ..NetConfig::default() };
        let arena_size = net_arena_size_for_queues(1).unwrap();
        let shm = Arc::new(
            ShmRegion::create_anonymous_unlinked(&dir, "tcp-uid", KOSM_BUS_BAR4_NET_SIZE as usize).unwrap(),
        );
        shm.zero_range(
            0,
            (KOSM_BUS_PAGE_SIZE + KOSM_NET_MAX_DOORBELL_QUEUES * KOSM_NET_RING_REGION_SIZE) as usize,
        );
        init_net_ring(
            &shm,
            net_tx_ring_offset(0).unwrap(),
            net_tx_queue(0).unwrap(),
            KOSM_BUS_MSIX_NET_TX_BASE,
            true,
        );
        init_net_ring(
            &shm,
            net_rx_ring_offset(0).unwrap(),
            net_rx_queue(0).unwrap(),
            KOSM_BUS_MSIX_NET_RX_BASE,
            false,
        );
        let mut db_arr: [Option<Doorbell>; KOSM_NET_MAX_DOORBELL_QUEUES as usize] =
            [const { None }; KOSM_NET_MAX_DOORBELL_QUEUES as usize];
        db_arr[0] = Some(Doorbell::new().unwrap());
        db_arr[4] = Some(Doorbell::new().unwrap());
        let rings = NetRingSet::new(Arc::clone(&shm), Arc::new(HostCallbacks::default()), 1, arena_size);
        let mut engine = NetEngine::prepare(
            &cfg,
            cfg.mtu,
            EthernetAddress(cfg.mac),
            rings,
            Arc::new(db_arr),
            Arc::new(PipePair::new().unwrap()),
            Arc::new(AtomicBool::new(false)),
            Arc::new(NetStats::default()),
        )
        .unwrap()
        .engine;

        // Simulate a guestfwd Unix socket finishing an EINPROGRESS connect whose peer UID
        // does not match expected_unix_uid: handle_tcp_host_event must close & drop it.
        let (client, mut peer) = UnixStream::pair().unwrap();
        peer.set_nonblocking(true).unwrap();
        let host_fd: OwnedFd = client.into();
        let raw_fd = host_fd.as_raw_fd();
        let id = engine.alloc_id();
        engine.kq.add_write(raw_fd, make_tag(TAG_TCP_CONN, id)).unwrap();

        let tuple = TcpFourTuple {
            guest_ip: IpAddr::V4(GUEST_IPV4),
            guest_port: 54_321,
            remote_ip: IpAddr::V4(Ipv4Addr::new(10, 0, 2, 4)),
            remote_port: 80,
        };
        let smol_handle = engine.sockets.add(new_smoltcp_tcp_socket(16_384));
        // SAFETY: `geteuid` has no preconditions.
        let wrong_uid = unsafe { libc::geteuid() }.wrapping_add(1);
        engine.tcp_buf_bytes += 32_768;
        engine.tcp_tuples.insert(tuple, id);
        engine.tcp_conns.insert(
            id,
            TcpConn {
                smol_handle,
                host_fd: Some(host_fd),
                tuple,
                buf_bytes: 32_768,
                connecting: true,
                pending_syn: None,
                is_hostfwd: false,
                expected_unix_uid: Some(wrong_uid),
                read_armed: false,
                write_armed: true,
                host_eof: false,
                guest_eof: false,
                in_ready_queue: false,
                guest_window: GuestWindow::default(),
                dns_filter: None,
                last_activity: ConnectionInstant::now(),
            },
        );

        engine.handle_tcp_host_event(id, true);

        assert!(engine.tcp_conns.is_empty(), "mismatched guestfwd connection must be removed");
        assert!(engine.tcp_tuples.is_empty());
        assert_eq!(engine.tcp_buf_bytes, 0);
        // Peer must immediately observe EOF because the engine closed host_fd.
        let mut b = [0u8; 1];
        assert_eq!(std::io::Read::read(&mut peer, &mut b).unwrap(), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
