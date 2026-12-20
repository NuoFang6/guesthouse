// SPDX-License-Identifier: GPL-2.0-or-later
//! Wire-validated DNS proxy, peer-pinned outbound UDP NAT, outbound TCP proxying with
//! idle/half-open timeouts, and bounded inbound `hostfwd` TCP listeners for `NetStack`.

use std::collections::VecDeque;
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream, UdpSocket};
use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};

use kosm_bus_host::net::egress::{validate_dns_query, validate_dns_response};
use smoltcp::socket::tcp::{self, Socket as TcpSocket, State as TcpState};
use smoltcp::time::Duration as SmolDuration;
use smoltcp::wire::{IpAddress, IpListenEndpoint, Ipv4Address};

use super::stack::{NetStack, TcpProxy, UdpFlow};
use super::sys::{
    ConnectStatus, MAX_TX_TO_GUEST_FRAMES, check_connect_status, connect_nonblocking_ipv4, set_sock_nosigpipe,
};
use super::{DNS_IP, GATEWAY_IP, GUEST_IP};

const TCP_BUF_SIZE: usize = 65_536;
const UDP_NAT_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const DNS_IDLE_TIMEOUT: Duration = Duration::from_secs(10);
pub(super) const TCP_HALF_OPEN_TIMEOUT: Duration = Duration::from_secs(15);
const TCP_IDLE_TIMEOUT: Duration = Duration::from_secs(300);
const MAX_PENDING_DNS_IDS_PER_FLOW: usize = 16;

fn configure_smol_tcp_socket(sock: &mut TcpSocket<'static>) {
    sock.set_timeout(Some(SmolDuration::from_secs(120)));
    sock.set_keep_alive(Some(SmolDuration::from_secs(30)));
}

impl NetStack {
    pub(super) fn handle_udp_outbound(
        &mut self,
        guest_port: u16,
        dst_ip: Ipv4Address,
        dst_port: u16,
        payload: &[u8],
        is_dns: bool,
    ) {
        let dns_tx_id = if is_dns {
            match validate_dns_query(payload) {
                Some(id) => Some(id),
                None => {
                    self.dns_invalid_dropped = self.dns_invalid_dropped.saturating_add(1);
                    return;
                }
            }
        } else {
            None
        };

        let expected_peer = if is_dns {
            self.dns_server
        } else {
            let target_ip =
                if dst_ip == GATEWAY_IP { Ipv4Addr::LOCALHOST } else { Ipv4Addr::from(dst_ip.octets()) };
            SocketAddrV4::new(target_ip, dst_port)
        };

        let key = (guest_port, dst_ip, dst_port);
        if !self.udp_flows.contains_key(&key) {
            if self.udp_flows.len() >= self.budget.max_udp
                || self.total_nat_sockets() >= self.budget.total_sockets
            {
                self.reap_idle_udp();
                if (self.udp_flows.len() >= self.budget.max_udp
                    || self.total_nat_sockets() >= self.budget.total_sockets)
                    && let Some(oldest_key) =
                        self.udp_flows.iter().min_by_key(|(_, f)| f.last_active).map(|(&k, _)| k)
                    && let Some(old) = self.udp_flows.remove(&oldest_key)
                {
                    self.kq.del(old.sock.as_raw_fd(), libc::EVFILT_READ);
                }
                if self.total_nat_sockets() >= self.budget.total_sockets {
                    return;
                }
            }
            let Ok(sock) = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)) else {
                return;
            };
            if sock.set_nonblocking(true).is_err() {
                return;
            }
            self.kq.add(sock.as_raw_fd(), libc::EVFILT_READ, 0);
            self.udp_flows.insert(
                key,
                UdpFlow {
                    sock,
                    guest_port,
                    remote_ip: dst_ip,
                    remote_port: dst_port,
                    expected_peer,
                    is_dns,
                    pending_dns_ids: VecDeque::new(),
                    last_active: Instant::now(),
                },
            );
        }

        if let Some(flow) = self.udp_flows.get_mut(&key) {
            flow.last_active = Instant::now();
            flow.expected_peer = expected_peer;
            if let Some(tx_id) = dns_tx_id {
                if flow.pending_dns_ids.len() >= MAX_PENDING_DNS_IDS_PER_FLOW {
                    flow.pending_dns_ids.pop_front();
                }
                flow.pending_dns_ids.push_back(tx_id);
            }
            let _ = flow.sock.send_to(payload, SocketAddr::V4(expected_peer));
        }
    }

    pub(super) fn poll_udp_reads(&mut self) {
        let mut buf = vec![0u8; usize::from(self.cfg.mtu).max(4096)];
        let mut replies: Vec<(Ipv4Address, u16, u16, Vec<u8>)> = Vec::new();
        let max_replies = MAX_TX_TO_GUEST_FRAMES.saturating_sub(self.phy.tx_to_guest.len());
        let mut spoof_drops = 0u64;
        let mut dns_drops = 0u64;

        for flow in self.udp_flows.values_mut() {
            for _ in 0..32 {
                match flow.sock.recv_from(&mut buf) {
                    Ok((n, from)) => {
                        // Strict UDP peer pinning: drop datagrams from any third-party (ip, port).
                        if from != SocketAddr::V4(flow.expected_peer) {
                            spoof_drops = spoof_drops.saturating_add(1);
                            continue;
                        }
                        if flow.is_dns {
                            let matched_pos = flow
                                .pending_dns_ids
                                .iter()
                                .position(|&tx_id| validate_dns_response(&buf[..n], tx_id));
                            let Some(pos) = matched_pos else {
                                dns_drops = dns_drops.saturating_add(1);
                                continue;
                            };
                            flow.pending_dns_ids.remove(pos);
                        }
                        flow.last_active = Instant::now();
                        if replies.len() < max_replies {
                            let src_ip = if flow.is_dns { DNS_IP } else { flow.remote_ip };
                            replies.push((src_ip, flow.remote_port, flow.guest_port, buf[..n].to_vec()));
                        } else {
                            self.phy.tx_to_guest.record_drop();
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(_) => break,
                }
            }
        }
        self.udp_spoof_dropped = self.udp_spoof_dropped.saturating_add(spoof_drops);
        self.dns_invalid_dropped = self.dns_invalid_dropped.saturating_add(dns_drops);

        let dst_mac = self.guest_mac;
        for (src_ip, src_port, dst_port, payload) in replies {
            self.emit_udp_frame(dst_mac, src_ip, src_port, GUEST_IP, dst_port, &payload);
        }
    }

    pub(super) fn reap_idle_udp(&mut self) {
        let now = Instant::now();
        let kq_raw = self.kq.raw();
        self.udp_flows.retain(|_, flow| {
            let limit = if flow.is_dns { DNS_IDLE_TIMEOUT } else { UDP_NAT_IDLE_TIMEOUT };
            let alive = now.saturating_duration_since(flow.last_active) < limit;
            if !alive {
                let ev = libc::kevent {
                    ident: flow.sock.as_raw_fd() as usize,
                    filter: libc::EVFILT_READ,
                    flags: libc::EV_DELETE,
                    fflags: 0,
                    data: 0,
                    udata: core::ptr::null_mut(),
                };
                unsafe {
                    libc::kevent(kq_raw, &ev, 1, core::ptr::null_mut(), 0, core::ptr::null());
                }
            }
            alive
        });
    }

    pub(super) fn open_outbound_tcp(&mut self, dst_ip: Ipv4Address, dport: u16) {
        if self.tcp_proxies.len() >= self.budget.max_tcp
            || self.total_nat_sockets() >= self.budget.total_sockets
        {
            self.reap_idle_udp();
            if self.tcp_proxies.len() >= self.budget.max_tcp
                || self.total_nat_sockets() >= self.budget.total_sockets
            {
                return;
            }
        }
        let target_ip =
            if dst_ip == GATEWAY_IP { Ipv4Addr::LOCALHOST } else { Ipv4Addr::from(dst_ip.octets()) };
        let Ok((stream, connecting)) = connect_nonblocking_ipv4(target_ip, dport) else {
            return;
        };
        let host_fd = stream.as_raw_fd();
        let mut sock = TcpSocket::new(
            tcp::SocketBuffer::new(vec![0u8; TCP_BUF_SIZE]),
            tcp::SocketBuffer::new(vec![0u8; TCP_BUF_SIZE]),
        );
        configure_smol_tcp_socket(&mut sock);
        if sock.listen(IpListenEndpoint { addr: Some(IpAddress::Ipv4(dst_ip)), port: dport }).is_err() {
            return;
        }
        let handle = self.sockets.add(sock);
        self.kq.add(host_fd, libc::EVFILT_READ, 0);
        if connecting {
            self.kq.add(host_fd, libc::EVFILT_WRITE, 0);
        }
        self.tcp_proxies.push(TcpProxy {
            handle,
            host: stream,
            host_fd,
            connecting,
            host_eof: false,
            guest_eof: false,
            read_interest: true,
            write_interest: connecting,
            last_activity: Instant::now(),
        });
    }

    pub(super) fn accept_hostfwds(&mut self) {
        let mut accepted: Vec<(TcpStream, u16)> = Vec::new();
        let remaining_tcp = self.budget.max_tcp.saturating_sub(self.tcp_proxies.len());
        let remaining_total = self.budget.total_sockets.saturating_sub(self.total_nat_sockets());
        let cap = remaining_tcp.min(remaining_total);
        if cap == 0 {
            return;
        }

        for l in &self.listeners {
            while accepted.len() < cap {
                match l.listener.accept() {
                    Ok((stream, _peer)) => {
                        let _ = stream.set_nonblocking(true);
                        let _ = stream.set_nodelay(true);
                        set_sock_nosigpipe(stream.as_raw_fd());
                        accepted.push((stream, l.guest_port));
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(_) => break,
                }
            }
        }

        for (stream, guest_port) in accepted {
            if self.tcp_proxies.len() >= self.budget.max_tcp
                || self.total_nat_sockets() >= self.budget.total_sockets
            {
                break;
            }
            let local_port = self.alloc_ephemeral_port();
            let mut sock = TcpSocket::new(
                tcp::SocketBuffer::new(vec![0u8; TCP_BUF_SIZE]),
                tcp::SocketBuffer::new(vec![0u8; TCP_BUF_SIZE]),
            );
            configure_smol_tcp_socket(&mut sock);
            if sock.connect(self.iface.context(), (GUEST_IP, guest_port), (GATEWAY_IP, local_port)).is_err() {
                continue;
            }
            let host_fd = stream.as_raw_fd();
            let handle = self.sockets.add(sock);
            self.kq.add(host_fd, libc::EVFILT_READ, 0);
            self.tcp_proxies.push(TcpProxy {
                handle,
                host: stream,
                host_fd,
                connecting: false,
                host_eof: false,
                guest_eof: false,
                read_interest: true,
                write_interest: false,
                last_activity: Instant::now(),
            });
        }
    }

    pub(super) fn pump_tcp_proxies(&mut self) {
        let mut tmp = [0u8; 16_384];
        let mut remove_indices = Vec::new();
        let now = Instant::now();

        for (idx, proxy) in self.tcp_proxies.iter_mut().enumerate() {
            if proxy.connecting {
                match check_connect_status(proxy.host_fd) {
                    ConnectStatus::Pending => {
                        if now.saturating_duration_since(proxy.last_activity) >= TCP_HALF_OPEN_TIMEOUT {
                            self.sockets.get_mut::<TcpSocket>(proxy.handle).abort();
                            remove_indices.push(idx);
                        }
                        continue;
                    }
                    ConnectStatus::Connected => {
                        proxy.connecting = false;
                        proxy.last_activity = now;
                        if proxy.write_interest {
                            self.kq.del(proxy.host_fd, libc::EVFILT_WRITE);
                            proxy.write_interest = false;
                        }
                    }
                    ConnectStatus::Failed => {
                        self.sockets.get_mut::<TcpSocket>(proxy.handle).abort();
                        remove_indices.push(idx);
                        continue;
                    }
                }
            }

            let sock = self.sockets.get_mut::<TcpSocket>(proxy.handle);
            let state = sock.state();

            // 1. Guest -> Host (`smoltcp` recv -> BSD `TcpStream::write`).
            let mut want_write = false;
            while sock.can_recv() {
                let mut wrote_any = false;
                let mut host_err = false;
                let _ = sock.recv(|data| {
                    if data.is_empty() {
                        return (0, ());
                    }
                    match proxy.host.write(data) {
                        Ok(0) => {
                            host_err = true;
                            (0, ())
                        }
                        Ok(n) => {
                            wrote_any = true;
                            (n, ())
                        }
                        Err(e) if e.kind() == ErrorKind::WouldBlock => {
                            want_write = true;
                            (0, ())
                        }
                        Err(_) => {
                            host_err = true;
                            (0, ())
                        }
                    }
                });
                if host_err {
                    sock.abort();
                    break;
                }
                if wrote_any {
                    proxy.last_activity = now;
                } else {
                    break;
                }
            }
            if want_write && !proxy.write_interest {
                self.kq.add(proxy.host_fd, libc::EVFILT_WRITE, 0);
                proxy.write_interest = true;
            } else if !want_write && proxy.write_interest {
                self.kq.del(proxy.host_fd, libc::EVFILT_WRITE);
                proxy.write_interest = false;
            }

            // Guest half-closed (FIN received).
            if !proxy.guest_eof
                && matches!(
                    state,
                    TcpState::CloseWait
                        | TcpState::LastAck
                        | TcpState::Closing
                        | TcpState::TimeWait
                        | TcpState::Closed
                )
            {
                proxy.guest_eof = true;
                let _ = proxy.host.shutdown(std::net::Shutdown::Write);
            }

            // 2. Host -> Guest (BSD `TcpStream::read` -> `smoltcp` send).
            if !proxy.host_eof && sock.can_send() {
                loop {
                    let space = sock.send_capacity().saturating_sub(sock.send_queue());
                    if space == 0 {
                        break;
                    }
                    let want = space.min(tmp.len());
                    match proxy.host.read(&mut tmp[..want]) {
                        Ok(0) => {
                            proxy.host_eof = true;
                            if proxy.read_interest {
                                self.kq.del(proxy.host_fd, libc::EVFILT_READ);
                                proxy.read_interest = false;
                            }
                            sock.close();
                            break;
                        }
                        Ok(n) => {
                            proxy.last_activity = now;
                            let _ = sock.send_slice(&tmp[..n]);
                        }
                        Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                        Err(_) => {
                            proxy.host_eof = true;
                            if proxy.read_interest {
                                self.kq.del(proxy.host_fd, libc::EVFILT_READ);
                                proxy.read_interest = false;
                            }
                            sock.abort();
                            break;
                        }
                    }
                }
            }

            // Pause EVFILT_READ while smoltcp's send buffer is full so kevent does not busy-spin.
            if !proxy.host_eof {
                let want_read = sock.can_send() && sock.send_queue() < sock.send_capacity();
                if want_read && !proxy.read_interest {
                    self.kq.add(proxy.host_fd, libc::EVFILT_READ, 0);
                    proxy.read_interest = true;
                } else if !want_read && proxy.read_interest {
                    self.kq.del(proxy.host_fd, libc::EVFILT_READ);
                    proxy.read_interest = false;
                }
            }

            let final_state = sock.state();
            let idle = now.saturating_duration_since(proxy.last_activity);
            let half_open_expired =
                matches!(final_state, TcpState::Listen | TcpState::SynSent | TcpState::SynReceived)
                    && idle >= TCP_HALF_OPEN_TIMEOUT;
            let stale_idle = idle >= TCP_IDLE_TIMEOUT;
            if half_open_expired || stale_idle {
                sock.abort();
                remove_indices.push(idx);
            } else if final_state == TcpState::Closed
                || (final_state == TcpState::TimeWait && proxy.guest_eof && proxy.host_eof)
            {
                remove_indices.push(idx);
            }
        }

        for idx in remove_indices.into_iter().rev() {
            let proxy = self.tcp_proxies.swap_remove(idx);
            if proxy.read_interest {
                self.kq.del(proxy.host_fd, libc::EVFILT_READ);
            }
            if proxy.write_interest {
                self.kq.del(proxy.host_fd, libc::EVFILT_WRITE);
            }
            self.sockets.remove(proxy.handle);
        }
    }
}
