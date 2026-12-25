// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The guest's name lookups over UDP. It knows one server, which is us, so asking another one when a server
//! is silent or can't be reached is up to us as well.

use super::sockets::{open_udp_client, recvfrom_addr, sendto_addr};
use super::tags::{TAG_DNS_UDP, make_tag};
use super::{ConnectionInstant, NetEngine};
use crate::fd::{AsRawFd, OwnedFd};
use crate::net::dhcp_dns::{
    DNS_IPV4, DNS_IPV6_ULA, DNS_PORT, GW_MAC, build_ipv4_udp_frame, build_ipv6_udp_frame,
};
use crate::net::egress::{discover_upstream_dns, dns_failure, validate_dns_query, validate_dns_response};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// How long an answer is waited for in all.
pub(super) const DNS_IDLE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a server may be silent before the next one is asked too. Windows waits as long.
pub(super) const DNS_PATIENCE: Duration = Duration::from_secs(1);
/// How many servers one question goes to at most.
const MOST_SERVERS: usize = 3;
/// How long a silent server is asked after the others.
const SILENT_FOR: Duration = Duration::from_secs(30);
/// Minimum gap between immediate error/all-silent DNS refreshes so offline retries cannot hammer
/// the NAT event loop with synchronous resolver discovery on every packet.
const DNS_WAKE_REFRESH_COOLDOWN: Duration = Duration::from_millis(250);
/// Windows asks its adapters' servers; macOS re-reads `/etc/resolv.conf` every 2 s so waking a Mac
/// on a new Wi-Fi/VPN picks up updated servers promptly. Inside macOS `net-helper`'s Seatbelt
/// sandbox (`(deny default)` with no Mach lookups and no `/usr/lib` `dlopen`), `libresolv`
/// (`gh_net_dns_servers`) cannot query `configd`, so refresh uses `/etc/resolv.conf` instead.
const DNS_REFRESH_INTERVAL: Duration =
    Duration::from_secs(if cfg!(any(windows, target_os = "macos")) { 2 } else { 30 });

/// A question of the guest, and the servers it went to.
pub(super) struct Question {
    /// The same for each time it is asked.
    id: usize,
    tx_id: u16,
    guest_ip: IpAddr,
    guest_port: u16,
    query: Vec<u8>,
    asked: Vec<SocketAddr>,
    /// Whether this query has already triggered an immediate wake/roam DNS refresh.
    refreshed_on_err: bool,
    /// Whether that refresh changed the upstream server list (grants one extra retry).
    refreshed_changed: bool,
}

/// A question that one server has.
pub(super) struct DnsUdpEntry {
    pub(super) id: usize,
    pub(super) fd: OwnedFd,
    upstream: SocketAddr,
    question: usize,
    tx_id: u16,
    guest_ip: IpAddr,
    guest_port: u16,
    pub(super) created: ConnectionInstant,
    /// Until it is time for the next server.
    pub(super) to_pass_on: Option<Question>,
}

/// How a server has let questions go unanswered since its last answer.
#[derive(Clone, Copy)]
pub(super) struct Silence {
    times: u8,
    last: ConnectionInstant,
}

impl Silence {
    /// One lost datagram makes no silent server.
    fn is_known(&self) -> bool {
        self.times >= 2 && self.last.elapsed() < SILENT_FOR
    }
}

/// What the file says at the start, where `used` are the servers in use. Windows has no file, and `used` are what it
/// said. Asked once more it could name new ones, and those would never be taken.
pub(super) fn dns_in_file(used: &[SocketAddr]) -> Vec<SocketAddr> {
    if cfg!(windows) { used.to_vec() } else { discover_upstream_dns() }
}

/// The servers in use change only when the file does. The system's own resolver may have named others at the
/// start, and the sandbox was made for those. Returns `true` when `used` changed.
fn take_new_dns(used: &mut Vec<SocketAddr>, in_file: &mut Vec<SocketAddr>, now: Vec<SocketAddr>) -> bool {
    if now != *in_file {
        let changed = now != *used;
        used.clone_from(&now);
        *in_file = now;
        return changed;
    }
    false
}

/// Whether a socket open or send failed because the host route to the upstream server is gone
/// (e.g., after waking from sleep on a different Wi-Fi or dropping a VPN).
fn is_route_unreachable(err: &std::io::Error) -> bool {
    #[cfg(unix)]
    let raw_unreachable = matches!(err.raw_os_error(), Some(libc::ENETUNREACH | libc::EHOSTUNREACH));
    #[cfg(not(unix))]
    let raw_unreachable = false;
    raw_unreachable
        || matches!(err.kind(), std::io::ErrorKind::NetworkUnreachable | std::io::ErrorKind::HostUnreachable)
}

/// The first of `servers` that isn't in `asked`, and one that is known to be silent only if there is no
/// other.
fn next_server(
    servers: &[SocketAddr],
    silent: &HashMap<SocketAddr, Silence>,
    asked: &[SocketAddr],
) -> Option<SocketAddr> {
    let left = || servers.iter().filter(|server| !asked.contains(server));
    let is_silent = |server: &SocketAddr| silent.get(server).is_some_and(Silence::is_known);
    left().find(|server| !is_silent(server)).or_else(|| left().next()).copied()
}

impl NetEngine {
    fn all_servers_silent(&self) -> bool {
        !self.upstream_dns.is_empty()
            && self.upstream_dns.iter().all(|s| self.dns_silent.get(s).is_some_and(Silence::is_known))
    }

    /// Immediately refreshes upstream DNS servers using `discover` when refresh is enabled and
    /// `DNS_WAKE_REFRESH_COOLDOWN` has elapsed (preserving `HostOnly` / `OnlyThrough` / test-override
    /// isolation when `last_dns_refresh` is `None`).
    fn refresh_upstream_dns_with(&mut self, discover: impl FnOnce() -> Vec<SocketAddr>) -> bool {
        let Some(last) = self.last_dns_refresh else {
            return false;
        };
        if last.elapsed() < DNS_WAKE_REFRESH_COOLDOWN {
            return false;
        }
        self.last_dns_refresh = Some(Instant::now());
        let changed = take_new_dns(&mut self.upstream_dns, &mut self.dns_in_file, discover());
        let servers = &self.upstream_dns;
        self.dns_silent.retain(|server, _| servers.contains(server));
        changed
    }

    fn refresh_upstream_dns_now(&mut self) -> bool {
        self.refresh_upstream_dns_with(discover_upstream_dns)
    }

    fn refresh_upstream_dns(&mut self) {
        if self.last_dns_refresh.is_some_and(|last| last.elapsed() >= DNS_REFRESH_INTERVAL) {
            self.refresh_upstream_dns_now();
        }
    }

    pub(super) fn upstream_dns_addr(&mut self) -> Option<SocketAddr> {
        self.refresh_upstream_dns();
        if self.upstream_dns.is_empty() || self.all_servers_silent() {
            self.refresh_upstream_dns_now();
        }
        next_server(&self.upstream_dns, &self.dns_silent, &[])
    }

    pub(super) fn handle_dns_udp_query(&mut self, guest_ip: IpAddr, guest_port: u16, payload: &[u8]) {
        // Strictly validate DNS wire framing BEFORE creating a socket or forwarding anything.
        let Some(tx_id) = validate_dns_query(payload) else {
            self.stats.dns_invalid_dropped.fetch_add(1, Ordering::Relaxed);
            return;
        };
        self.refresh_upstream_dns();
        let id = self.alloc_id();
        self.ask_dns(Question {
            id,
            tx_id,
            guest_ip,
            guest_port,
            query: payload.to_vec(),
            asked: Vec::new(),
            refreshed_on_err: false,
            refreshed_changed: false,
        });
    }

    /// Whether there is a place to send `question` to one more server. The oldest one may have to go for it, and
    /// this question itself only if there is no other.
    fn has_dns_slot(&mut self, question: usize) -> bool {
        let full = |engine: &Self| {
            engine.dns_pending.len() >= engine.budget.max_dns
                || engine.total_nat_sockets() >= engine.budget.total_sockets
        };
        if full(self) {
            self.reap_expired_dgrams();
        }
        if full(self)
            && let Some(oldest_id) =
                self.dns_pending.values().min_by_key(|e| (e.question == question, e.created)).map(|e| e.id)
        {
            self.remove_dns(oldest_id);
        }
        self.total_nat_sockets() < self.budget.total_sockets
    }

    fn remove_dns(&mut self, id: usize) {
        if let Some(entry) = self.dns_pending.remove(&id) {
            self.kq.delete_read(entry.fd.as_raw_fd());
        }
    }

    /// Sends a question to the next server that can be reached. The guest is told when there is none and no
    /// other server has the question.
    fn ask_dns(&mut self, mut question: Question) {
        if !question.refreshed_on_err && (self.upstream_dns.is_empty() || self.all_servers_silent()) {
            question.refreshed_on_err = true;
            question.refreshed_changed |= self.refresh_upstream_dns_now();
        }
        while question.asked.len() < MOST_SERVERS + usize::from(question.refreshed_changed)
            && let Some(upstream) = next_server(&self.upstream_dns, &self.dns_silent, &question.asked)
        {
            question.asked.push(upstream);
            if !self.has_dns_slot(question.id) {
                return;
            }
            let fd = match open_udp_client(upstream.is_ipv6(), self.reach.interface()) {
                Ok(fd) => fd,
                Err(err) => {
                    if !question.refreshed_on_err && is_route_unreachable(&err) {
                        question.refreshed_on_err = true;
                        question.refreshed_changed |= self.refresh_upstream_dns_now();
                    }
                    continue;
                }
            };
            if let Err(err) = sendto_addr(fd.as_raw_fd(), &question.query, upstream) {
                self.note_if_cut(&err);
                if !question.refreshed_on_err && is_route_unreachable(&err) {
                    question.refreshed_on_err = true;
                    question.refreshed_changed |= self.refresh_upstream_dns_now();
                }
                continue;
            }
            let id = self.alloc_id();
            if self.kq.add_read(fd.as_raw_fd(), make_tag(TAG_DNS_UDP, id)).is_err() {
                return;
            }
            let entry = DnsUdpEntry {
                id,
                fd,
                upstream,
                question: question.id,
                tx_id: question.tx_id,
                guest_ip: question.guest_ip,
                guest_port: question.guest_port,
                created: ConnectionInstant::now(),
                to_pass_on: Some(question),
            };
            self.dns_pending.insert(id, entry);
            return;
        }
        if !self.dns_pending.values().any(|e| e.question == question.id)
            && let Some(answer) = dns_failure(&question.query)
        {
            self.send_dns_answer(question.guest_ip, question.guest_port, &answer);
        }
    }

    /// Asks the next server what one has been silent about for long enough. That one may still answer.
    pub(super) fn pass_on_dns(&mut self) {
        let mut due = Vec::new();
        for entry in self.dns_pending.values_mut() {
            if entry.created.elapsed() >= DNS_PATIENCE
                && let Some(question) = entry.to_pass_on.take()
            {
                due.push((entry.upstream, entry.created, question));
            }
        }
        if due.is_empty() {
            return;
        }
        let now = ConnectionInstant::now();
        for (server, asked_at, _) in &due {
            let silence = self.dns_silent.entry(*server).or_insert(Silence { times: 1, last: now });
            // Several questions that were lost together count once.
            if *asked_at > silence.last {
                *silence = Silence { times: silence.times.saturating_add(1), last: now };
            }
        }
        // The PC may be in another network by now.
        self.refresh_upstream_dns();
        for (_, _, question) in due {
            self.ask_dns(question);
        }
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
        let Some(entry) = self.dns_pending.get(&id) else { return };
        let (fd, upstream, tx_id) = (entry.fd.as_raw_fd(), entry.upstream, entry.tx_id);
        let (question, guest_ip, guest_port) = (entry.question, entry.guest_ip, entry.guest_port);

        for _ in 0..16 {
            let Some((len, peer)) = recvfrom_addr(fd, &mut self.dgram_scratch) else {
                break;
            };
            // Pin response strictly to the upstream DNS resolver we queried.
            if peer != upstream {
                self.stats.udp_spoof_dropped.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            // Validate DNS response framing: matching transaction ID + QR == 1.
            if !validate_dns_response(&self.dgram_scratch[..len], tx_id) {
                self.stats.dns_invalid_dropped.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            let answer = self.dgram_scratch[..len].to_vec();
            self.send_dns_answer(guest_ip, guest_port, &answer);
            self.dns_silent.remove(&upstream);
            // The guest wants one answer, whoever else has the question.
            let kq = &self.kq;
            self.dns_pending.retain(|_, e| {
                let keep = e.question != question;
                if !keep {
                    kq.delete_read(e.fd.as_raw_fd());
                }
                keep
            });
            break;
        }
    }
}

#[cfg(test)]
#[path = "dns_udp_tests.rs"]
mod tests;

#[cfg(test)]
mod wake_tests {
    use super::super::tests_v6::Nat;
    use super::*;

    #[test]
    fn refresh_interval_and_wake_recovery_pick_up_updated_servers() {
        #[cfg(any(windows, target_os = "macos"))]
        assert_eq!(DNS_REFRESH_INTERVAL, Duration::from_secs(2));

        let old: SocketAddr = "192.0.2.53:53".parse().unwrap();
        let new: SocketAddr = "198.51.100.53:53".parse().unwrap();

        let (mut used, mut in_file) = (vec![old], vec![old]);
        assert!(!take_new_dns(&mut used, &mut in_file, vec![old]));
        assert!(take_new_dns(&mut used, &mut in_file, vec![new]));
        assert_eq!(used, vec![new]);
        assert_eq!(in_file, vec![new]);

        // Refresh is ignored when disabled (e.g. HostOnly / OnlyThrough / test override).
        let mut nat = Nat::new(false);
        nat.engine.apply_test_overrides(Vec::new(), Some(vec![old]));
        assert!(!nat.engine.refresh_upstream_dns_with(|| vec![new]));
        assert_eq!(nat.engine.upstream_dns, vec![old]);

        // Immediate refresh is throttled by DNS_WAKE_REFRESH_COOLDOWN.
        nat.engine.dns_in_file = vec![old];
        nat.engine.last_dns_refresh = Some(Instant::now());
        nat.engine.dns_silent.insert(old, Silence { times: 2, last: ConnectionInstant::now() });
        assert!(nat.engine.all_servers_silent());
        let mut called = false;
        assert!(!nat.engine.refresh_upstream_dns_with(|| {
            called = true;
            vec![new]
        }));
        assert!(!called);
        assert_eq!(nat.engine.upstream_dns, vec![old]);

        // Once the cooldown has elapsed and all known servers are silent, refresh replaces them and clears silence.
        nat.engine.last_dns_refresh =
            Some(Instant::now().checked_sub(DNS_WAKE_REFRESH_COOLDOWN).unwrap_or_else(Instant::now));
        assert!(nat.engine.refresh_upstream_dns_with(|| vec![new]));
        assert_eq!(nat.engine.upstream_dns, vec![new]);
        assert!(nat.engine.dns_silent.is_empty());
        assert!(!nat.engine.all_servers_silent());

        #[cfg(unix)]
        {
            assert!(is_route_unreachable(&std::io::Error::from_raw_os_error(libc::ENETUNREACH)));
            assert!(is_route_unreachable(&std::io::Error::from_raw_os_error(libc::EHOSTUNREACH)));
            assert!(!is_route_unreachable(&std::io::Error::from_raw_os_error(libc::EACCES)));
        }
    }

    #[test]
    fn refreshed_changed_persists_across_pass_on_dns_retry() {
        let old: SocketAddr = "192.0.2.53:53".parse().unwrap();
        let tried1: SocketAddr = "198.51.100.1:53".parse().unwrap();
        let tried2: SocketAddr = "198.51.100.2:53".parse().unwrap();
        let extra = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        extra.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let extra_addr = extra.local_addr().unwrap();

        let mut nat = Nat::new(false);
        nat.engine.apply_test_overrides(Vec::new(), Some(vec![tried1, tried2, extra_addr]));
        let query = vec![0x12, 0x34, 0x01, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0, 1, b'a', 0, 0, 1, 0, 1];
        let q = Question {
            id: 1,
            tx_id: 0x1234,
            guest_ip: "10.0.2.15".parse().unwrap(),
            guest_port: 50000,
            query: query.clone(),
            asked: vec![old, tried1, tried2],
            refreshed_on_err: true,
            refreshed_changed: true,
        };
        let stub = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let entry_fd = crate::fd::OwnedFd::from(stub);
        let id = nat.engine.alloc_id();
        nat.engine.dns_pending.insert(
            id,
            DnsUdpEntry {
                id,
                fd: entry_fd,
                upstream: tried2,
                question: q.id,
                tx_id: q.tx_id,
                guest_ip: q.guest_ip,
                guest_port: q.guest_port,
                created: ConnectionInstant::now()
                    .checked_sub(DNS_PATIENCE + Duration::from_millis(10))
                    .unwrap_or_else(ConnectionInstant::now),
                to_pass_on: Some(q),
            },
        );

        nat.engine.pass_on_dns();

        let mut buf = [0u8; 64];
        let (n, _) = extra.recv_from(&mut buf).expect("fourth server should be retried after refresh");
        assert_eq!(&buf[..n], &query[..]);
    }
}
