// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Wire-validated DNS proxy, peer-pinned outbound UDP NAT, and bounded `hostfwd` UDP sessions.

use super::NetEngine;
use super::sockets::{open_udp_client, recvfrom_addr, sendto_addr};
use super::tags::{TAG_DNS_UDP, TAG_UDP_NAT, make_tag};
use crate::fd::{AsRawFd, OwnedFd};
use crate::net::dhcp_dns::{
    DNS_IPV4, DNS_IPV6_ULA, DNS_PORT, GUEST_IPV4, GW_IPV4, GW_MAC, build_ipv4_udp_frame, build_ipv6_udp_frame,
};
use crate::net::egress::{discover_upstream_dns, dns_failure, validate_dns_query, validate_dns_response};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

const MAX_HOSTFWD_UDP_SESSIONS: usize = 256;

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

/// Strictly peer-pinned UDP NAT flow key `(guest_ip, guest_port, target_peer)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct UdpNatKey {
    guest_ip: IpAddr,
    guest_port: u16,
    target: SocketAddr,
}

pub(super) struct UdpNatEntry {
    id: usize,
    key: UdpNatKey,
    orig_dst_ip: IpAddr,
    pub(super) fd: OwnedFd,
    is_ipv6: bool,
    pub(super) last_used: Instant,
}

pub(super) struct DnsUdpEntry {
    id: usize,
    pub(super) fd: OwnedFd,
    upstream: SocketAddr,
    tx_id: u16,
    guest_ip: IpAddr,
    guest_port: u16,
    is_ipv6: bool,
    pub(super) created: Instant,
}

/// What the file says at the start, where `used` are the servers in use. Windows has no file, and `used` are what it
/// said. Asked once more it could name new ones, and those would never be taken.
pub(super) fn dns_in_file(used: &[SocketAddr]) -> Vec<SocketAddr> {
    if cfg!(windows) { used.to_vec() } else { discover_upstream_dns() }
}

/// The servers in use change only when the file does. The system's own resolver may have named others at the
/// start, and the sandbox was made for those.
fn take_new_dns(used: &mut Vec<SocketAddr>, in_file: &mut Vec<SocketAddr>, now: Vec<SocketAddr>) {
    if now != *in_file {
        used.clone_from(&now);
        *in_file = now;
    }
}

impl NetEngine {
    // -----------------------------------------------------------------------
    // DNS Proxy (UDP & TCP Upstream Lookup)
    // -----------------------------------------------------------------------

    fn refresh_upstream_dns(&mut self) {
        if self.last_dns_refresh.is_some_and(|last| last.elapsed() >= DNS_REFRESH_INTERVAL) {
            self.last_dns_refresh = Some(Instant::now());
            take_new_dns(&mut self.upstream_dns, &mut self.dns_in_file, discover_upstream_dns());
        }
    }

    pub(super) fn upstream_dns_addr(&mut self) -> Option<SocketAddr> {
        self.refresh_upstream_dns();
        self.upstream_dns.first().copied()
    }

    pub(super) fn handle_dns_udp_query(
        &mut self,
        guest_ip: IpAddr,
        guest_port: u16,
        payload: &[u8],
        guest_is_ipv6: bool,
    ) {
        // Strictly validate DNS wire framing BEFORE creating a socket or forwarding anything.
        let Some(tx_id) = validate_dns_query(payload) else {
            self.stats.dns_invalid_dropped.fetch_add(1, Ordering::Relaxed);
            return;
        };

        self.refresh_upstream_dns();
        let Some(&upstream) = self.upstream_dns.first() else {
            if let Some(answer) = dns_failure(payload) {
                self.send_dns_answer(guest_ip, guest_port, &answer);
            }
            return;
        };

        if self.dns_pending.len() >= self.budget.max_dns
            || self.total_nat_sockets() >= self.budget.total_sockets
        {
            self.reap_expired_dgrams();
            if (self.dns_pending.len() >= self.budget.max_dns
                || self.total_nat_sockets() >= self.budget.total_sockets)
                && let Some(oldest_id) = self.dns_pending.values().min_by_key(|e| e.created).map(|e| e.id)
                && let Some(old) = self.dns_pending.remove(&oldest_id)
            {
                self.kq.delete_read(old.fd.as_raw_fd());
            }
            if self.total_nat_sockets() >= self.budget.total_sockets {
                return;
            }
        }

        let Ok(fd) = open_udp_client(upstream.is_ipv6(), self.reach.interface()) else {
            return;
        };
        if let Err(err) = sendto_addr(fd.as_raw_fd(), payload, upstream) {
            self.note_if_cut(&err);
            return;
        }
        let id = self.alloc_id();
        if self.kq.add_read(fd.as_raw_fd(), make_tag(TAG_DNS_UDP, id)).is_err() {
            return;
        }
        self.dns_pending.insert(
            id,
            DnsUdpEntry {
                id,
                fd,
                upstream,
                tx_id,
                guest_ip,
                guest_port,
                is_ipv6: guest_is_ipv6,
                created: Instant::now(),
            },
        );
    }

    fn send_dns_answer(&mut self, guest_ip: IpAddr, guest_port: u16, answer: &[u8]) {
        self.ip_id = self.ip_id.wrapping_add(1);
        let (mac, id) = (self.guest_mac, self.ip_id);
        let frame = match guest_ip {
            IpAddr::V4(ip) => {
                build_ipv4_udp_frame(GW_MAC, mac, DNS_IPV4, ip, DNS_PORT, guest_port, id, answer)
            }
            IpAddr::V6(ip) => {
                build_ipv6_udp_frame(GW_MAC, mac, DNS_IPV6_ULA, ip, DNS_PORT, guest_port, answer)
            }
        };
        if let Some(frame) = frame {
            self.dev.tx_sink.send_frame(&frame);
        }
    }

    pub(super) fn read_dns_udp(&mut self, id: usize) {
        let Some((fd, upstream, tx_id, guest_ip, guest_port, is_ipv6)) = self
            .dns_pending
            .get(&id)
            .map(|e| (e.fd.as_raw_fd(), e.upstream, e.tx_id, e.guest_ip, e.guest_port, e.is_ipv6))
        else {
            return;
        };

        let mut delivered = false;
        for _ in 0..16 {
            let Some((len, peer)) = recvfrom_addr(fd, &mut self.dgram_scratch) else {
                break;
            };
            // Pin response strictly to the upstream DNS resolver we queried.
            if peer != upstream {
                self.stats.udp_spoof_dropped.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            let payload = &self.dgram_scratch[..len];
            // Validate DNS response framing: matching transaction ID + QR == 1.
            if !validate_dns_response(payload, tx_id) {
                self.stats.dns_invalid_dropped.fetch_add(1, Ordering::Relaxed);
                continue;
            }

            let frame_opt = match (is_ipv6, guest_ip) {
                (false, IpAddr::V4(g_ip)) => {
                    self.ip_id = self.ip_id.wrapping_add(1);
                    build_ipv4_udp_frame(
                        GW_MAC,
                        self.guest_mac,
                        DNS_IPV4,
                        g_ip,
                        DNS_PORT,
                        guest_port,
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
                    guest_port,
                    payload,
                ),
                _ => None,
            };
            if let Some(frame) = frame_opt {
                self.dev.tx_sink.send_frame(&frame);
            }
            delivered = true;
            break;
        }

        if delivered && let Some(entry) = self.dns_pending.remove(&id) {
            self.kq.delete_read(entry.fd.as_raw_fd());
        }
    }

    // -----------------------------------------------------------------------
    // Peer-Pinned Outbound UDP NAT & Bounded HostFwd UDP
    // -----------------------------------------------------------------------

    pub(super) fn forward_guest_udp(
        &mut self,
        guest_ip: IpAddr,
        guest_port: u16,
        orig_dst_ip: IpAddr,
        target: SocketAddr,
        payload: &[u8],
    ) {
        let key = UdpNatKey { guest_ip, guest_port, target };
        let fd = if let Some(&id) = self.udp_by_key.get(&key) {
            if let Some(entry) = self.udp_by_id.get_mut(&id) {
                entry.last_used = Instant::now();
                entry.fd.as_raw_fd()
            } else {
                return;
            }
        } else {
            if self.udp_by_id.len() >= self.budget.max_udp
                || self.total_nat_sockets() >= self.budget.total_sockets
            {
                self.reap_expired_dgrams();
                if (self.udp_by_id.len() >= self.budget.max_udp
                    || self.total_nat_sockets() >= self.budget.total_sockets)
                    && let Some(oldest_id) = self.udp_by_id.values().min_by_key(|e| e.last_used).map(|e| e.id)
                    && let Some(old) = self.udp_by_id.remove(&oldest_id)
                {
                    self.kq.delete_read(old.fd.as_raw_fd());
                    self.udp_by_key.remove(&old.key);
                }
                if self.total_nat_sockets() >= self.budget.total_sockets {
                    return;
                }
            }

            let is_ipv6 = target.is_ipv6();
            let Ok(sock_fd) = open_udp_client(is_ipv6, self.reach.interface()) else {
                return;
            };
            let id = self.alloc_id();
            if self.kq.add_read(sock_fd.as_raw_fd(), make_tag(TAG_UDP_NAT, id)).is_err() {
                return;
            }
            let raw = sock_fd.as_raw_fd();
            self.udp_by_key.insert(key, id);
            self.udp_by_id.insert(
                id,
                UdpNatEntry { id, key, orig_dst_ip, fd: sock_fd, is_ipv6, last_used: Instant::now() },
            );
            raw
        };

        match sendto_addr(fd, payload, target) {
            Ok(_) => {
                self.stats.udp_packets_nat.fetch_add(1, Ordering::Relaxed);
            }
            Err(err) => self.note_if_cut(&err),
        }
    }

    pub(super) fn read_udp_nat(&mut self, id: usize) {
        let Some((fd, key, orig_dst_ip, is_ipv6)) = self.udp_by_id.get_mut(&id).map(|e| {
            e.last_used = Instant::now();
            (e.fd.as_raw_fd(), e.key, e.orig_dst_ip, e.is_ipv6)
        }) else {
            return;
        };

        for _ in 0..32 {
            let Some((len, peer)) = recvfrom_addr(fd, &mut self.dgram_scratch) else {
                break;
            };
            // Strict peer pinning: drop spoofed datagrams from any third-party (ip, port).
            if peer != key.target {
                self.stats.udp_spoof_dropped.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            let payload = &self.dgram_scratch[..len];
            let frame_opt = match (is_ipv6, key.guest_ip, orig_dst_ip) {
                (false, IpAddr::V4(g_ip), IpAddr::V4(src_ip)) => {
                    self.ip_id = self.ip_id.wrapping_add(1);
                    build_ipv4_udp_frame(
                        GW_MAC,
                        self.guest_mac,
                        src_ip,
                        g_ip,
                        key.target.port(),
                        key.guest_port,
                        self.ip_id,
                        payload,
                    )
                }
                (true, IpAddr::V6(g_ip), IpAddr::V6(src_ip)) => build_ipv6_udp_frame(
                    GW_MAC,
                    self.guest_mac,
                    src_ip,
                    g_ip,
                    key.target.port(),
                    key.guest_port,
                    payload,
                ),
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
                    if u.sessions.len() >= MAX_HOSTFWD_UDP_SESSIONS
                        && let Some(oldest_port) =
                            u.sessions.iter().min_by_key(|(_, (_, ts))| *ts).map(|(&p, _)| p)
                    {
                        u.sessions.remove(&oldest_port);
                    }
                    // Find an unused ephemeral port so wrap-around cannot clobber an active session.
                    let mut chosen = None;
                    for _ in 0..16_384 {
                        let port = self.next_ephemeral_port;
                        self.next_ephemeral_port = if port >= 65_534 { 49_152 } else { port + 1 };
                        if !u.sessions.contains_key(&port) {
                            chosen = Some(port);
                            break;
                        }
                    }
                    let Some(port) = chosen else {
                        continue;
                    };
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

    pub(super) fn reap_expired_dgrams(&mut self) {
        #[cfg(windows)]
        if let Some(carried) = &mut self.carried {
            carried.forget_idle(Instant::now());
        }
        if self.dns_pending.is_empty()
            && self.udp_by_id.is_empty()
            && self.icmp_by_id.is_empty()
            && self.hostfwd_udp.is_empty()
        {
            return;
        }
        let now = Instant::now();
        let mut expired = std::mem::take(&mut self.reap_id_scratch);

        if !self.dns_pending.is_empty() {
            expired.clear();
            expired.extend(
                self.dns_pending
                    .values()
                    .filter(|e| now.duration_since(e.created) >= DNS_IDLE_TIMEOUT)
                    .map(|e| e.id),
            );
            for &id in &expired {
                if let Some(entry) = self.dns_pending.remove(&id) {
                    self.kq.delete_read(entry.fd.as_raw_fd());
                }
            }
        }

        if !self.udp_by_id.is_empty() {
            expired.clear();
            expired.extend(
                self.udp_by_id
                    .values()
                    .filter(|e| now.duration_since(e.last_used) >= UDP_IDLE_TIMEOUT)
                    .map(|e| e.id),
            );
            for &id in &expired {
                if let Some(entry) = self.udp_by_id.remove(&id) {
                    self.kq.delete_read(entry.fd.as_raw_fd());
                    self.udp_by_key.remove(&entry.key);
                }
            }
        }

        if !self.icmp_by_id.is_empty() {
            expired.clear();
            expired.extend(
                self.icmp_by_id
                    .values()
                    .filter(|e| now.duration_since(e.last_used) >= ICMP_IDLE_TIMEOUT)
                    .map(|e| e.id),
            );
            for &id in &expired {
                if let Some(entry) = self.icmp_by_id.remove(&id) {
                    self.kq.delete_read(entry.fd.as_raw_fd());
                    self.icmp_by_key.remove(&(entry.guest_ip, entry.target_ip, entry.orig_ident));
                }
            }
        }

        expired.clear();
        self.reap_id_scratch = expired;

        for u in &mut self.hostfwd_udp {
            u.sessions.retain(|_, (_, last)| now.duration_since(*last) < UDP_IDLE_TIMEOUT);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_resolver_file_that_says_the_same_changes_no_server() {
        let servers = |text: &str| vec![text.parse::<SocketAddr>().unwrap()];
        let (system, stub) = (servers("192.0.2.53:53"), servers("127.0.0.1:53"));
        let (mut used, mut in_file) = (system.clone(), stub.clone());
        take_new_dns(&mut used, &mut in_file, stub);
        assert_eq!(used, system, "the file has a stub the sandbox was not made for");
        let new = servers("198.51.100.53:53");
        take_new_dns(&mut used, &mut in_file, new.clone());
        assert_eq!((used, in_file), (new.clone(), new));
    }

    /// The network of a PC can come up while the helper starts.
    #[cfg(windows)]
    #[test]
    fn servers_that_windows_names_right_after_the_first_ones_are_taken() {
        let first = vec!["192.0.2.53:53".parse::<SocketAddr>().unwrap()];
        assert_eq!(dns_in_file(&first), first);
    }
}
