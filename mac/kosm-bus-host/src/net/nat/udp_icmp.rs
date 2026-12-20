// SPDX-License-Identifier: GPL-2.0-or-later
//! DNS proxy, outbound UDP NAT, `hostfwd` UDP sessions, and unprivileged ICMPv4 ping proxy.

use super::NetEngine;
use super::kqueue::{TAG_DNS_UDP, TAG_ICMP_PING, TAG_UDP_NAT, make_tag};
use super::sockets::{TcpTarget, open_icmp_v4_dgram, open_udp_client, recvfrom_addr, sendto_addr};
use crate::net::dhcp_dns::{
    DNS_IPV4, DNS_IPV6_ULA, DNS_PORT, GUEST_IPV4, GW_IPV4, GW_IPV6_ULA, GW_MAC, build_ipv4_icmp_frame,
    build_ipv4_udp_frame, build_ipv6_udp_frame, discover_upstream_dns,
};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

const MAX_UDP_NAT: usize = 256;
const MAX_DNS_PENDING: usize = 128;
const MAX_ICMP_NAT: usize = 64;

pub(super) const UDP_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
pub(super) const DNS_IDLE_TIMEOUT: Duration = Duration::from_secs(10);
pub(super) const ICMP_IDLE_TIMEOUT: Duration = Duration::from_secs(15);
const DNS_REFRESH_INTERVAL: Duration = Duration::from_secs(30);

pub(super) struct HostFwdUdpSocket {
    pub(super) fd: OwnedFd,
    pub(super) guest_port: u16,
    /// Maps ephemeral virtual gateway source port -> remote host SocketAddr + last activity.
    pub(super) sessions: HashMap<u16, (SocketAddr, Instant)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct UdpNatKey {
    guest_ip: IpAddr,
    guest_port: u16,
}

pub(super) struct UdpNatEntry {
    id: usize,
    key: UdpNatKey,
    pub(super) fd: OwnedFd,
    is_ipv6: bool,
    pub(super) last_used: Instant,
}

pub(super) struct DnsUdpEntry {
    id: usize,
    pub(super) fd: OwnedFd,
    guest_ip: IpAddr,
    guest_port: u16,
    is_ipv6: bool,
    pub(super) created: Instant,
}

pub(super) struct IcmpPingEntry {
    id: usize,
    pub(super) fd: OwnedFd,
    guest_ip: Ipv4Addr,
    orig_ident: u16,
    pub(super) last_used: Instant,
}

impl NetEngine {
    // -----------------------------------------------------------------------
    // DNS Proxy (UDP & TCP)
    // -----------------------------------------------------------------------

    fn refresh_upstream_dns(&mut self) {
        if self.last_dns_refresh.elapsed() >= DNS_REFRESH_INTERVAL {
            self.last_dns_refresh = Instant::now();
            self.upstream_dns = discover_upstream_dns();
        }
    }

    pub(super) fn upstream_dns_tcp_target(&mut self) -> Option<TcpTarget> {
        self.refresh_upstream_dns();
        self.upstream_dns.first().map(|sa| match sa.ip() {
            IpAddr::V4(v4) => TcpTarget::V4(v4, sa.port()),
            IpAddr::V6(v6) => TcpTarget::V6(v6, sa.port()),
        })
    }

    pub(super) fn handle_dns_udp_query(
        &mut self,
        guest_ip: IpAddr,
        guest_port: u16,
        payload: &[u8],
        guest_is_ipv6: bool,
    ) {
        self.refresh_upstream_dns();
        let Some(&upstream) = self.upstream_dns.first() else {
            return;
        };

        if self.dns_pending.len() >= MAX_DNS_PENDING {
            // Evict oldest pending DNS query.
            if let Some(oldest_id) = self.dns_pending.values().min_by_key(|e| e.created).map(|e| e.id)
                && let Some(old) = self.dns_pending.remove(&oldest_id)
            {
                self.kq.delete_read(old.fd.as_raw_fd());
            }
        }

        let Ok(fd) = open_udp_client(upstream.is_ipv6()) else {
            return;
        };
        if sendto_addr(fd.as_raw_fd(), payload, upstream).is_err() {
            return;
        }
        let id = self.alloc_id();
        if self.kq.add_read(fd.as_raw_fd(), make_tag(TAG_DNS_UDP, id)).is_err() {
            return;
        }
        self.dns_pending.insert(
            id,
            DnsUdpEntry { id, fd, guest_ip, guest_port, is_ipv6: guest_is_ipv6, created: Instant::now() },
        );
    }

    pub(super) fn read_dns_udp(&mut self, id: usize) {
        let Some(entry) = self.dns_pending.remove(&id) else {
            return;
        };
        self.kq.delete_read(entry.fd.as_raw_fd());

        // SAFETY: `dgram_scratch` is a valid writable 64 KiB buffer.
        let n = unsafe {
            libc::recv(
                entry.fd.as_raw_fd(),
                self.dgram_scratch.as_mut_ptr().cast(),
                self.dgram_scratch.len(),
                0,
            )
        };
        if n <= 0 {
            return;
        }
        let payload = &self.dgram_scratch[..n as usize];
        let frame_opt = match (entry.is_ipv6, entry.guest_ip) {
            (false, IpAddr::V4(g_ip)) => {
                self.ip_id = self.ip_id.wrapping_add(1);
                build_ipv4_udp_frame(
                    GW_MAC,
                    self.guest_mac,
                    DNS_IPV4,
                    g_ip,
                    DNS_PORT,
                    entry.guest_port,
                    self.ip_id,
                    payload,
                )
            }
            (true, IpAddr::V6(g_ip)) => build_ipv6_udp_frame(
                GW_MAC,
                self.guest_mac,
                DNS_IPV6_ULA,
                g_ip,
                DNS_PORT,
                entry.guest_port,
                payload,
            ),
            _ => None,
        };
        if let Some(frame) = frame_opt {
            self.dev.tx_sink.send_frame(&frame);
        }
    }

    // -----------------------------------------------------------------------
    // Outbound UDP NAT & HostFwd UDP
    // -----------------------------------------------------------------------

    pub(super) fn forward_guest_udp(
        &mut self,
        guest_ip: IpAddr,
        guest_port: u16,
        target: SocketAddr,
        payload: &[u8],
    ) {
        let key = UdpNatKey { guest_ip, guest_port };
        let fd = if let Some(&id) = self.udp_by_key.get(&key) {
            if let Some(entry) = self.udp_by_id.get_mut(&id) {
                entry.last_used = Instant::now();
                entry.fd.as_raw_fd()
            } else {
                return;
            }
        } else {
            if self.udp_by_id.len() >= MAX_UDP_NAT
                && let Some(oldest_id) = self.udp_by_id.values().min_by_key(|e| e.last_used).map(|e| e.id)
                && let Some(old) = self.udp_by_id.remove(&oldest_id)
            {
                self.kq.delete_read(old.fd.as_raw_fd());
                self.udp_by_key.remove(&old.key);
            }

            let is_ipv6 = target.is_ipv6();
            let Ok(sock_fd) = open_udp_client(is_ipv6) else {
                return;
            };
            let id = self.alloc_id();
            if self.kq.add_read(sock_fd.as_raw_fd(), make_tag(TAG_UDP_NAT, id)).is_err() {
                return;
            }
            let raw = sock_fd.as_raw_fd();
            self.udp_by_key.insert(key, id);
            self.udp_by_id
                .insert(id, UdpNatEntry { id, key, fd: sock_fd, is_ipv6, last_used: Instant::now() });
            raw
        };

        if sendto_addr(fd, payload, target).is_ok() {
            self.stats.udp_packets_nat.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(super) fn read_udp_nat(&mut self, id: usize) {
        let Some((fd, key, is_ipv6)) = self.udp_by_id.get_mut(&id).map(|e| {
            e.last_used = Instant::now();
            (e.fd.as_raw_fd(), e.key, e.is_ipv6)
        }) else {
            return;
        };

        for _ in 0..32 {
            let Some((len, peer)) = recvfrom_addr(fd, &mut self.dgram_scratch) else {
                break;
            };
            let payload = &self.dgram_scratch[..len];
            let frame_opt = match (is_ipv6, key.guest_ip, peer) {
                (false, IpAddr::V4(g_ip), SocketAddr::V4(p)) => {
                    let src_ip = if *p.ip() == Ipv4Addr::LOCALHOST { GW_IPV4 } else { *p.ip() };
                    self.ip_id = self.ip_id.wrapping_add(1);
                    build_ipv4_udp_frame(
                        GW_MAC,
                        self.guest_mac,
                        src_ip,
                        g_ip,
                        p.port(),
                        key.guest_port,
                        self.ip_id,
                        payload,
                    )
                }
                (true, IpAddr::V6(g_ip), SocketAddr::V6(p)) => {
                    let src_ip = if *p.ip() == Ipv6Addr::LOCALHOST { GW_IPV6_ULA } else { *p.ip() };
                    build_ipv6_udp_frame(
                        GW_MAC,
                        self.guest_mac,
                        src_ip,
                        g_ip,
                        p.port(),
                        key.guest_port,
                        payload,
                    )
                }
                _ => None,
            };
            if let Some(frame) = frame_opt {
                self.dev.tx_sink.send_frame(&frame);
            }
        }
    }

    pub(super) fn read_hostfwd_udp(&mut self, idx: usize) {
        let Some((fd, guest_port)) = self.hostfwd_udp.get(idx).map(|u| (u.fd.as_raw_fd(), u.guest_port))
        else {
            return;
        };

        for _ in 0..32 {
            let Some((len, peer)) = recvfrom_addr(fd, &mut self.dgram_scratch) else {
                break;
            };
            let gw_port = {
                let u = &mut self.hostfwd_udp[idx];
                if let Some((&existing_port, _)) = u.sessions.iter().find(|(_, (sa, _))| *sa == peer) {
                    if let Some(entry) = u.sessions.get_mut(&existing_port) {
                        entry.1 = Instant::now();
                    }
                    existing_port
                } else {
                    let port = self.next_ephemeral_port;
                    self.next_ephemeral_port = if port >= 65_534 { 49_152 } else { port + 1 };
                    u.sessions.insert(port, (peer, Instant::now()));
                    port
                }
            };
            let payload = &self.dgram_scratch[..len];
            self.ip_id = self.ip_id.wrapping_add(1);
            if let Some(frame) = build_ipv4_udp_frame(
                GW_MAC,
                self.guest_mac,
                GW_IPV4,
                GUEST_IPV4,
                gw_port,
                guest_port,
                self.ip_id,
                payload,
            ) {
                self.dev.tx_sink.send_frame(&frame);
            }
        }
    }

    pub(super) fn try_send_hostfwd_udp_reply(&mut self, dst_port: u16, payload: &[u8]) -> bool {
        for u in &mut self.hostfwd_udp {
            if let Some((peer, last)) = u.sessions.get_mut(&dst_port) {
                *last = Instant::now();
                let _ = sendto_addr(u.fd.as_raw_fd(), payload, *peer);
                return true;
            }
        }
        false
    }

    // -----------------------------------------------------------------------
    // Unprivileged External ICMPv4 Ping Proxy (macOS SOCK_DGRAM IPPROTO_ICMP)
    // -----------------------------------------------------------------------

    pub(super) fn forward_guest_icmp_v4(&mut self, src_ip: Ipv4Addr, dst_ip: Ipv4Addr, icmp_pkt: &[u8]) {
        if icmp_pkt.len() < 8 {
            return;
        }
        let orig_ident = u16::from_be_bytes([icmp_pkt[4], icmp_pkt[5]]);
        let key = (src_ip, orig_ident);

        let fd = if let Some(&id) = self.icmp_by_key.get(&key) {
            if let Some(entry) = self.icmp_by_id.get_mut(&id) {
                entry.last_used = Instant::now();
                entry.fd.as_raw_fd()
            } else {
                return;
            }
        } else {
            if self.icmp_by_id.len() >= MAX_ICMP_NAT
                && let Some(oldest_id) = self.icmp_by_id.values().min_by_key(|e| e.last_used).map(|e| e.id)
                && let Some(old) = self.icmp_by_id.remove(&oldest_id)
            {
                self.kq.delete_read(old.fd.as_raw_fd());
                self.icmp_by_key.remove(&(old.guest_ip, old.orig_ident));
            }

            let Ok(sock_fd) = open_icmp_v4_dgram() else {
                return;
            };
            let id = self.alloc_id();
            if self.kq.add_read(sock_fd.as_raw_fd(), make_tag(TAG_ICMP_PING, id)).is_err() {
                return;
            }
            let raw = sock_fd.as_raw_fd();
            self.icmp_by_key.insert(key, id);
            self.icmp_by_id.insert(
                id,
                IcmpPingEntry { id, fd: sock_fd, guest_ip: src_ip, orig_ident, last_used: Instant::now() },
            );
            raw
        };

        let _ = sendto_addr(fd, icmp_pkt, SocketAddr::new(IpAddr::V4(dst_ip), 0));
    }

    pub(super) fn read_icmp_ping(&mut self, id: usize) {
        let Some((fd, guest_ip, orig_ident)) = self.icmp_by_id.get_mut(&id).map(|e| {
            e.last_used = Instant::now();
            (e.fd.as_raw_fd(), e.guest_ip, e.orig_ident)
        }) else {
            return;
        };

        let Some((len, peer)) = recvfrom_addr(fd, &mut self.dgram_scratch) else {
            return;
        };
        let SocketAddr::V4(peer_v4) = peer else {
            return;
        };
        // macOS SOCK_DGRAM IPPROTO_ICMP returns the IPv4 header + ICMP reply.
        let raw = &self.dgram_scratch[..len];
        let icmp_slice = if raw.len() >= 28 && (raw[0] >> 4) == 4 {
            let ihl = usize::from(raw[0] & 0x0f) * 4;
            if ihl >= 20 && raw.len() >= ihl + 8 {
                &raw[ihl..]
            } else {
                return;
            }
        } else if raw.len() >= 8 {
            raw
        } else {
            return;
        };

        let mut reply = icmp_slice.to_vec();
        if reply.len() >= 8 && reply[0] == 0 {
            // Restore original guest ICMP Echo identifier.
            reply[4..6].copy_from_slice(&orig_ident.to_be_bytes());
        }
        self.ip_id = self.ip_id.wrapping_add(1);
        if let Some(frame) =
            build_ipv4_icmp_frame(GW_MAC, self.guest_mac, *peer_v4.ip(), guest_ip, self.ip_id, 0, &reply)
        {
            self.dev.tx_sink.send_frame(&frame);
        }
    }

    pub(super) fn reap_expired_dgrams(&mut self) {
        let now = Instant::now();

        let expired_dns: Vec<usize> = self
            .dns_pending
            .values()
            .filter(|e| now.duration_since(e.created) >= DNS_IDLE_TIMEOUT)
            .map(|e| e.id)
            .collect();
        for id in expired_dns {
            if let Some(entry) = self.dns_pending.remove(&id) {
                self.kq.delete_read(entry.fd.as_raw_fd());
            }
        }

        let expired_udp: Vec<usize> = self
            .udp_by_id
            .values()
            .filter(|e| now.duration_since(e.last_used) >= UDP_IDLE_TIMEOUT)
            .map(|e| e.id)
            .collect();
        for id in expired_udp {
            if let Some(entry) = self.udp_by_id.remove(&id) {
                self.kq.delete_read(entry.fd.as_raw_fd());
                self.udp_by_key.remove(&entry.key);
            }
        }

        let expired_icmp: Vec<usize> = self
            .icmp_by_id
            .values()
            .filter(|e| now.duration_since(e.last_used) >= ICMP_IDLE_TIMEOUT)
            .map(|e| e.id)
            .collect();
        for id in expired_icmp {
            if let Some(entry) = self.icmp_by_id.remove(&id) {
                self.kq.delete_read(entry.fd.as_raw_fd());
                self.icmp_by_key.remove(&(entry.guest_ip, entry.orig_ident));
            }
        }

        for u in &mut self.hostfwd_udp {
            u.sessions.retain(|_, (_, last)| now.duration_since(*last) < UDP_IDLE_TIMEOUT);
        }
    }
}
