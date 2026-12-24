// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The guest's pings of other machines, over the ICMP sockets the kernel gives any user.

use super::sockets::{open_icmp_v4_dgram, recvfrom_addr, sendto_addr};
use super::tags::{TAG_ICMP_PING, make_tag};
use super::{ConnectionInstant, NetEngine};
use crate::fd::{AsRawFd, OwnedFd};
use crate::net::dhcp_dns::{GW_MAC, build_ipv4_icmp_frame};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::Ordering;

pub(super) struct IcmpPingEntry {
    pub(super) id: usize,
    pub(super) fd: OwnedFd,
    pub(super) guest_ip: Ipv4Addr,
    pub(super) target_ip: Ipv4Addr,
    pub(super) orig_ident: u16,
    pub(super) last_used: ConnectionInstant,
}

impl NetEngine {
    pub(super) fn forward_guest_icmp_v4(&mut self, src_ip: Ipv4Addr, dst_ip: Ipv4Addr, icmp_pkt: &[u8]) {
        if icmp_pkt.len() < 8 {
            return;
        }
        let orig_ident = u16::from_be_bytes([icmp_pkt[4], icmp_pkt[5]]);
        let key = (src_ip, dst_ip, orig_ident);

        let fd = if let Some(&id) = self.icmp_by_key.get(&key) {
            if let Some(entry) = self.icmp_by_id.get_mut(&id) {
                entry.last_used = ConnectionInstant::now();
                entry.fd.as_raw_fd()
            } else {
                return;
            }
        } else {
            if self.icmp_by_id.len() >= self.budget.max_icmp
                || self.total_nat_sockets() >= self.budget.total_sockets
            {
                self.reap_expired_dgrams();
                if (self.icmp_by_id.len() >= self.budget.max_icmp
                    || self.total_nat_sockets() >= self.budget.total_sockets)
                    && let Some(oldest_id) =
                        self.icmp_by_id.values().min_by_key(|e| e.last_used).map(|e| e.id)
                    && let Some(old) = self.icmp_by_id.remove(&oldest_id)
                {
                    self.kq.delete_read(old.fd.as_raw_fd());
                    self.icmp_by_key.remove(&(old.guest_ip, old.target_ip, old.orig_ident));
                }
                if self.total_nat_sockets() >= self.budget.total_sockets {
                    return;
                }
            }

            let Ok(sock_fd) = open_icmp_v4_dgram(self.reach.interface()) else {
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
                IcmpPingEntry {
                    id,
                    fd: sock_fd,
                    guest_ip: src_ip,
                    target_ip: dst_ip,
                    orig_ident,
                    last_used: ConnectionInstant::now(),
                },
            );
            raw
        };

        if let Err(err) = sendto_addr(fd, icmp_pkt, SocketAddr::new(IpAddr::V4(dst_ip), 0)) {
            self.note_if_cut(&err);
        }
    }

    pub(super) fn read_icmp_ping(&mut self, id: usize) {
        let Some((fd, guest_ip, target_ip, orig_ident)) = self.icmp_by_id.get_mut(&id).map(|e| {
            e.last_used = ConnectionInstant::now();
            (e.fd.as_raw_fd(), e.guest_ip, e.target_ip, e.orig_ident)
        }) else {
            return;
        };

        let Some((len, peer)) = recvfrom_addr(fd, &mut self.dgram_scratch) else {
            return;
        };
        let SocketAddr::V4(peer_v4) = peer else {
            return;
        };
        // Drop unsolicited ICMP replies from peers other than the pinged destination.
        if *peer_v4.ip() != target_ip {
            self.stats.udp_spoof_dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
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
            build_ipv4_icmp_frame(GW_MAC, self.guest_mac, target_ip, guest_ip, self.ip_id, 0, &reply)
        {
            self.dev.tx_sink.send_frame(&frame);
        }
    }
}
