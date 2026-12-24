// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! RFC 1035 Section 4.2.2 wire-validated DNS-over-TCP proxy filter for Kosm-Net.
//!
//! Defers opening any upstream TCP socket until the guest sends a valid length-prefixed
//! DNS query, refusing arbitrary TCP tunneling over port 53 even when `/etc/resolv.conf`
//! points to a host loopback stub resolver.

use super::sockets::{TcpTarget, end_sending, open_tcp_client, recv_some, send_some};
use super::tags::{TAG_TCP_CONN, make_tag};
use super::tcp::is_passing;
use super::{ConnectionInstant, NetEngine};
use crate::fd::AsRawFd;
use crate::net::egress::{DNS_HEADER_LEN, MAX_DNS_MESSAGE_LEN, validate_dns_query, validate_dns_response};
use smoltcp::socket::tcp::{self, State as TcpState};
use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::atomic::Ordering;

const MAX_DNS_TCP_FRAME_BUF: usize = 2 + MAX_DNS_MESSAGE_LEN;
const MAX_DNS_TCP_QUEUE_BYTES: usize = 16 * 1024;
const MAX_DNS_TCP_PIPELINE: usize = 16;

/// RFC 1035 Section 4.2.2 length-prefixed DNS-over-TCP wire validator.
pub(super) struct DnsTcpFilter {
    upstream: SocketAddr,
    c2s_in: Vec<u8>,
    c2s_out: VecDeque<u8>,
    s2c_in: Vec<u8>,
    s2c_out: VecDeque<u8>,
    pending_tx_ids: VecDeque<u16>,
}

impl DnsTcpFilter {
    pub(super) fn new(upstream: SocketAddr) -> Self {
        Self {
            upstream,
            c2s_in: Vec::new(),
            c2s_out: VecDeque::new(),
            s2c_in: Vec::new(),
            s2c_out: VecDeque::new(),
            pending_tx_ids: VecDeque::new(),
        }
    }
}

impl NetEngine {
    /// Pumps a DNS-over-TCP connection, validating RFC 1035 framing on every message in both
    /// directions and refusing non-DNS byte streams before opening any upstream socket.
    pub(super) fn pump_dns_tcp_conn(&mut self, id: usize) -> bool {
        let Some(conn) = self.tcp_conns.get_mut(&id) else {
            return false;
        };
        let handle = conn.smol_handle;
        let tag = make_tag(TAG_TCP_CONN, id);
        let sock = self.sockets.get_mut::<tcp::Socket>(handle);
        let Some(filter) = conn.dns_filter.as_mut() else {
            return false;
        };

        let mut progress = false;
        let mut invalid_dns = false;
        let mut fatal = false;

        // 1. Read raw guest TCP bytes into c2s_in (bounded to 1 DNS frame).
        while sock.can_recv() && filter.c2s_in.len() < MAX_DNS_TCP_FRAME_BUF {
            let cap = MAX_DNS_TCP_FRAME_BUF - filter.c2s_in.len();
            let mut got = 0usize;
            let _ = sock.recv(|buf| {
                let take = buf.len().min(cap);
                filter.c2s_in.extend_from_slice(&buf[..take]);
                got = take;
                (take, ())
            });
            if got == 0 {
                break;
            }
            progress = true;
            conn.last_activity = ConnectionInstant::now();
        }

        // 2. Parse and validate complete 2-byte length-prefixed DNS queries.
        while filter.c2s_in.len() >= 2 {
            let msg_len = usize::from(u16::from_be_bytes([filter.c2s_in[0], filter.c2s_in[1]]));
            if !(DNS_HEADER_LEN..=MAX_DNS_MESSAGE_LEN).contains(&msg_len) {
                invalid_dns = true;
                break;
            }
            if filter.c2s_in.len() < 2 + msg_len {
                break;
            }
            let Some(tx_id) = validate_dns_query(&filter.c2s_in[2..2 + msg_len]) else {
                invalid_dns = true;
                break;
            };
            if filter.pending_tx_ids.len() >= MAX_DNS_TCP_PIPELINE
                || filter.c2s_out.len().saturating_add(2 + msg_len) > MAX_DNS_TCP_QUEUE_BYTES
            {
                break;
            }
            filter.c2s_out.extend(filter.c2s_in.drain(..2 + msg_len));
            filter.pending_tx_ids.push_back(tx_id);
            progress = true;
        }

        if invalid_dns {
            self.stats.dns_invalid_dropped.fetch_add(1, Ordering::Relaxed);
            self.abort_and_remove_tcp_conn(id);
            return true;
        }

        // 3. Lazy-connect to upstream DNS resolver only after at least one valid DNS query.
        if conn.host_fd.is_none() && !filter.c2s_out.is_empty() {
            let target = match filter.upstream {
                SocketAddr::V4(v4) => TcpTarget::V4(*v4.ip(), v4.port()),
                SocketAddr::V6(v6) => TcpTarget::V6(v6),
            };
            match open_tcp_client(target, self.reach.interface(), false) {
                Ok((host_fd, connecting)) => {
                    let reg = if connecting {
                        self.kq.add_write(host_fd.as_raw_fd(), tag)
                    } else {
                        self.kq.add_read(host_fd.as_raw_fd(), tag)
                    };
                    if reg.is_err() {
                        self.abort_and_remove_tcp_conn(id);
                        return true;
                    }
                    conn.host_fd = Some(host_fd);
                    conn.connecting = connecting;
                    conn.write_armed = connecting;
                    conn.read_armed = !connecting;
                    progress = true;
                }
                Err(err) => {
                    self.note_if_cut(&err);
                    self.abort_and_remove_tcp_conn(id);
                    return true;
                }
            }
        }

        if conn.connecting {
            return progress;
        }

        // 4. Flush validated queries to upstream DNS socket.
        if let Some(fd) = conn.host_fd.as_ref().map(AsRawFd::as_raw_fd) {
            while !filter.c2s_out.is_empty() {
                let (head, _) = filter.c2s_out.as_slices();
                match send_some(fd, head) {
                    Ok(0) => break,
                    Ok(n) => {
                        filter.c2s_out.drain(..n);
                        progress = true;
                        conn.last_activity = ConnectionInstant::now();
                    }
                    Err(err) if is_passing(&err) => {
                        if !conn.write_armed && self.kq.add_write(fd, tag).is_ok() {
                            conn.write_armed = true;
                        }
                        break;
                    }
                    Err(_) => {
                        fatal = true;
                        break;
                    }
                }
            }

            if fatal {
                self.abort_and_remove_tcp_conn(id);
                return true;
            }

            if filter.c2s_out.is_empty() && conn.write_armed {
                self.kq.delete_write(fd);
                conn.write_armed = false;
            }

            let guest_closed_write = matches!(
                sock.state(),
                TcpState::CloseWait
                    | TcpState::LastAck
                    | TcpState::Closing
                    | TcpState::TimeWait
                    | TcpState::Closed
            );
            if guest_closed_write
                && !sock.can_recv()
                && filter.c2s_in.is_empty()
                && filter.c2s_out.is_empty()
                && !conn.guest_eof
            {
                end_sending(fd);
                conn.guest_eof = true;
                progress = true;
            }

            // 5. Read upstream DNS responses and validate framing + matching tx_id + QR == 1.
            if !conn.host_eof {
                let mut tmp = [0u8; 4098];
                while filter.s2c_in.len() < MAX_DNS_TCP_FRAME_BUF {
                    let want = (MAX_DNS_TCP_FRAME_BUF - filter.s2c_in.len()).min(tmp.len());
                    // Even a server that resets the connection may have answered in full.
                    let read = match recv_some(fd, &mut tmp[..want]) {
                        Err(err) if err.kind() == std::io::ErrorKind::ConnectionReset => Ok(0),
                        other => other,
                    };
                    match read {
                        Ok(0) => {
                            conn.host_eof = true;
                            if conn.read_armed {
                                self.kq.delete_read(fd);
                                conn.read_armed = false;
                            }
                            progress = true;
                            break;
                        }
                        Ok(n) => {
                            filter.s2c_in.extend_from_slice(&tmp[..n]);
                            progress = true;
                            conn.last_activity = ConnectionInstant::now();
                        }
                        Err(err) if is_passing(&err) => break,
                        Err(_) => {
                            fatal = true;
                            break;
                        }
                    }
                }

                if fatal {
                    self.abort_and_remove_tcp_conn(id);
                    return true;
                }
            }

            // A whole answer may still be waiting for room when the server has gone. Each time the
            // guest takes some, try the input again before letting it see the end.
            loop {
                while filter.s2c_in.len() >= 2 {
                    let msg_len = usize::from(u16::from_be_bytes([filter.s2c_in[0], filter.s2c_in[1]]));
                    if !(DNS_HEADER_LEN..=MAX_DNS_MESSAGE_LEN).contains(&msg_len) {
                        invalid_dns = true;
                        break;
                    }
                    if filter.s2c_in.len() < 2 + msg_len {
                        break;
                    }
                    let msg = &filter.s2c_in[2..2 + msg_len];
                    let matched_pos =
                        filter.pending_tx_ids.iter().position(|&tx_id| validate_dns_response(msg, tx_id));
                    let Some(pos) = matched_pos else {
                        invalid_dns = true;
                        break;
                    };
                    if filter.s2c_out.len().saturating_add(2 + msg_len) > MAX_DNS_TCP_QUEUE_BYTES {
                        break;
                    }
                    filter.pending_tx_ids.remove(pos);
                    filter.s2c_out.extend(filter.s2c_in.drain(..2 + msg_len));
                    progress = true;
                }

                if invalid_dns {
                    self.stats.dns_invalid_dropped.fetch_add(1, Ordering::Relaxed);
                    self.abort_and_remove_tcp_conn(id);
                    return true;
                }
                if !sock.can_send() || filter.s2c_out.is_empty() {
                    break;
                }
                let (head, _) = filter.s2c_out.as_slices();
                let sent = sock.send_slice(head).unwrap_or(0);
                if sent == 0 {
                    break;
                }
                filter.s2c_out.drain(..sent);
                progress = true;
            }

            // Answers that there is no room for stay with the server's connection. Being told of them again
            // and again would keep the loop running until the guest takes some.
            if !conn.host_eof {
                let has_room = filter.s2c_in.len() < MAX_DNS_TCP_FRAME_BUF;
                if has_room && !conn.read_armed {
                    conn.read_armed = self.kq.add_read(fd, tag).is_ok();
                } else if !has_room && conn.read_armed {
                    self.kq.disable_read(fd, tag);
                    conn.read_armed = false;
                }
            }
        }

        if conn.host_eof
            && filter.s2c_out.is_empty()
            && (sock.state() != TcpState::CloseWait || sock.send_queue() == 0)
        {
            sock.close();
            progress = true;
        }

        let state = sock.state();
        if state == TcpState::Closed || (state == TcpState::TimeWait && conn.guest_eof && conn.host_eof) {
            self.tcp_reap_needed = true;
        }

        progress
    }
}

#[cfg(test)]
#[path = "dns_tcp_tests.rs"]
mod tests;
