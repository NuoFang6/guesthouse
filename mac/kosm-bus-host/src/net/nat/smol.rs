// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! `smoltcp 0.14` device adapter backed by BAR 4 SHM rings and interface/socket builders.

use super::fragments::send_in_pieces;
use super::thrown::Repeats;
use super::window::keep_a_step_back;
use crate::net::dhcp_dns::{ETH_HLEN, GW_IPV4, GW_IPV6_LL, GW_IPV6_ULA, GW_MAC};
use crate::net::ring::NetRxRings;
use smoltcp::iface::{Config as IfaceConfig, Interface};
use smoltcp::phy::{Checksum, ChecksumCapabilities, Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::socket::tcp;
use smoltcp::time::{Duration as SmolDuration, Instant as SmolInstant};
use smoltcp::wire::{HardwareAddress, IpAddress, IpCidr};
use std::collections::VecDeque;
use std::net::IpAddr;

/// Maximum pooled reusable ingress buffers (matches `MAX_BATCH_SEGMENTS` for zero allocs).
pub(super) const BUF_POOL_CAP: usize = 256;

/// Maximum deferred egress frames when guest RX ring is temporarily full.
const DEFERRED_EGRESS_CAP: usize = 64;
/// Leave half the queue for answers to frames the guest sends us.
const DEFERRED_BATCH: usize = DEFERRED_EGRESS_CAP / 2;
/// Going through that queue costs a copy. Send eight batches straight to the ring between two of them.
const DIRECT_FRAMES: usize = 8 * DEFERRED_BATCH;

// ---------------------------------------------------------------------------
// smoltcp Device Adapter Backed by BAR 4 SHM Rings
// ---------------------------------------------------------------------------

pub(super) struct EgressSink {
    mtu: usize,
    /// The number that the pieces of the last long datagram share.
    pieces_id: u32,
    pub(super) rings: NetRxRings,
    scratch: Vec<u8>,
    pub(super) deferred: VecDeque<Vec<u8>>,
    deferred_pool: Vec<Vec<u8>>,
    direct_left: usize,
    /// Whether smoltcp had more to send in its last turn than the guest has room for.
    pub(super) kept_back: bool,
    pub(super) repeats: Repeats,
}

impl EgressSink {
    fn new(mtu: usize, rings: NetRxRings) -> Self {
        Self {
            mtu,
            pieces_id: crate::net::egress::random_u64() as u32,
            rings,
            scratch: vec![0u8; 65_568],
            deferred: VecDeque::with_capacity(DEFERRED_EGRESS_CAP),
            deferred_pool: Vec::with_capacity(DEFERRED_EGRESS_CAP),
            direct_left: 0,
            kept_back: false,
            repeats: Repeats::default(),
        }
    }

    fn push_deferred(&mut self, frame: &[u8]) {
        if self.deferred.len() >= DEFERRED_EGRESS_CAP {
            return;
        }
        let mut buf = self.deferred_pool.pop().unwrap_or_else(|| Vec::with_capacity(frame.len()));
        buf.clear();
        buf.extend_from_slice(frame);
        self.deferred.push_back(buf);
    }

    pub(super) fn clear_deferred(&mut self) {
        self.direct_left = 0;
        while let Some(buf) = self.deferred.pop_front() {
            if self.deferred_pool.len() < DEFERRED_EGRESS_CAP {
                self.deferred_pool.push(buf);
            }
        }
    }

    pub(super) fn drain_deferred(&mut self) {
        while let Some(front) = self.deferred.front() {
            let q = self.rings.select_rx_queue(front);
            if self.rings.push_rx(q, front).is_ok() {
                if let Some(buf) = self.deferred.pop_front()
                    && self.deferred_pool.len() < DEFERRED_EGRESS_CAP
                {
                    self.deferred_pool.push(buf);
                }
            } else {
                break;
            }
        }
    }

    pub(super) fn has_space_for(&self, frame_len: usize) -> bool {
        if !self.deferred.is_empty() {
            return false;
        }
        for q in 0..self.rings.num_queues() {
            if self.rings.can_push_rx(q, frame_len) {
                return true;
            }
        }
        false
    }

    /// [`Self::has_space_for`] before a wait: without space, the guest rings once it has made some.
    pub(super) fn has_space_or_asks_for_it(&self, frame_len: usize) -> bool {
        // The frames in `deferred` have asked for it already.
        self.deferred.is_empty() && self.rings.can_push_rx_or_asks(frame_len)
    }

    pub(super) fn send_frame(&mut self, frame: &[u8]) {
        let mut id = self.pieces_id;
        send_in_pieces(frame, self.mtu, &mut id, |piece| self.send_piece(piece));
        self.pieces_id = id;
    }

    #[cfg(test)]
    pub(super) fn set_mtu(&mut self, mtu: usize) {
        self.mtu = mtu;
    }

    fn send_piece(&mut self, frame: &[u8]) {
        if !self.deferred.is_empty() {
            self.drain_deferred();
        }
        if self.deferred.is_empty() {
            let q = self.rings.select_rx_queue(frame);
            if self.rings.push_rx(q, frame).is_ok() {
                return;
            }
        }
        self.push_deferred(frame);
    }
}

pub(super) struct SmolShmDevice {
    mtu: usize,
    tcp_tx_csum: bool,
    current_rx: Vec<u8>,
    pub(super) ingress: VecDeque<Vec<u8>>,
    pub(super) buf_pool: Vec<Vec<u8>>,
    pub(super) tx_sink: EgressSink,
}

impl SmolShmDevice {
    pub(super) fn new(mtu: usize, rx_rings: NetRxRings, tcp_tx_csum: bool) -> Self {
        Self {
            mtu,
            tcp_tx_csum,
            current_rx: Vec::new(),
            ingress: VecDeque::with_capacity(BUF_POOL_CAP),
            buf_pool: Vec::with_capacity(BUF_POOL_CAP),
            tx_sink: EgressSink::new(mtu, rx_rings),
        }
    }

    pub(super) fn push_ingress(&mut self, frame: &[u8]) {
        let mut buf = self.buf_pool.pop().unwrap_or_else(|| Vec::with_capacity(frame.len()));
        buf.clear();
        buf.extend_from_slice(frame);
        self.ingress.push_back(buf);
    }

    pub(super) fn clear_ingress(&mut self) {
        while let Some(buf) = self.ingress.pop_front() {
            if self.buf_pool.len() < BUF_POOL_CAP {
                self.buf_pool.push(buf);
            }
        }
    }
}

pub(super) struct SmolRxToken<'a> {
    buf: &'a [u8],
}

impl RxToken for SmolRxToken<'_> {
    fn consume<R, F>(self, f: F) -> R
    where
        F: FnOnce(&[u8]) -> R,
    {
        f(self.buf)
    }
}

pub(super) struct SmolTxToken<'a> {
    sink: &'a mut EgressSink,
}

impl TxToken for SmolTxToken<'_> {
    fn consume<R, F>(self, len: usize, f: F) -> R
    where
        F: FnOnce(&mut [u8]) -> R,
    {
        if self.sink.scratch.len() < len {
            self.sink.scratch.resize(len, 0);
        }
        let res = f(&mut self.sink.scratch[..len]);
        keep_a_step_back(&mut self.sink.scratch[..len]);
        let goes_twice = self.sink.repeats.goes_out(&self.sink.scratch[..len]);
        let q = self.sink.rings.select_rx_queue(&self.sink.scratch[..len]);
        if !self.sink.deferred.is_empty() {
            self.sink.drain_deferred();
        }
        let need_defer = if self.sink.deferred.is_empty() {
            self.sink.rings.push_rx(q, &self.sink.scratch[..len]).is_err()
        } else {
            true
        };
        if need_defer && self.sink.deferred.len() < DEFERRED_EGRESS_CAP {
            let mut buf = self.sink.deferred_pool.pop().unwrap_or_else(|| Vec::with_capacity(len));
            buf.clear();
            buf.extend_from_slice(&self.sink.scratch[..len]);
            self.sink.deferred.push_back(buf);
        }
        if goes_twice {
            let frame = std::mem::take(&mut self.sink.scratch);
            self.sink.send_piece(&frame[..len]);
            self.sink.scratch = frame;
        }
        res
    }
}

impl Device for SmolShmDevice {
    type RxToken<'a>
        = SmolRxToken<'a>
    where
        Self: 'a;
    type TxToken<'a>
        = SmolTxToken<'a>
    where
        Self: 'a;

    fn receive(&mut self, _timestamp: SmolInstant) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        let pkt = self.ingress.pop_front()?;
        let old = std::mem::replace(&mut self.current_rx, pkt);
        if self.buf_pool.len() < BUF_POOL_CAP && old.capacity() > 0 {
            self.buf_pool.push(old);
        }
        Some((SmolRxToken { buf: &self.current_rx }, SmolTxToken { sink: &mut self.tx_sink }))
    }

    fn transmit(&mut self, _timestamp: SmolInstant) -> Option<Self::TxToken<'_>> {
        // smoltcp starts at the first socket each time. If the guest makes just one place at a time,
        // let the later sockets queue their frames behind the first one.
        let sink = &mut self.tx_sink;
        if sink.deferred.len() >= DEFERRED_BATCH {
            sink.direct_left = DIRECT_FRAMES;
            sink.kept_back = true;
            sink.repeats.is_one_refused = true;
            return None;
        }
        if sink.direct_left > 0 {
            if !sink.has_space_for(self.mtu + ETH_HLEN) {
                sink.kept_back = true;
                sink.repeats.is_one_refused = true;
                return None;
            }
            sink.direct_left -= 1;
        }
        Some(SmolTxToken { sink })
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ethernet;
        caps.max_transmission_unit = self.mtu + ETH_HLEN;
        caps.max_burst_size = None;
        let mut csum = ChecksumCapabilities::default();
        // Always compute the 20 B IPv4 header checksum (required by Linux ip_rcv_core).
        // Skip software TCP TX checksums for native Kosm-Net (which sets KOSM_NET_DESC_F_DATA_VALID
        // -> CHECKSUM_UNNECESSARY), but compute valid TCP TX checksums for frame bridges such as
        // `virtio-net-pci` that do not negotiate `VIRTIO_NET_F_GUEST_CSUM`.
        csum.ipv4 = Checksum::Tx;
        csum.udp = Checksum::Tx;
        csum.tcp = if self.tcp_tx_csum { Checksum::Tx } else { Checksum::None };
        csum.icmpv4 = Checksum::Tx;
        csum.icmpv6 = Checksum::Tx;
        caps.checksum = csum;
        caps
    }
}

// ---------------------------------------------------------------------------
// smoltcp Interface & Socket Construction Helpers
// ---------------------------------------------------------------------------

/// The gateway's addresses, whose prefixes are also the only ones an answer has a way back to.
const GATEWAY_ADDRESSES: [IpCidr; 3] = [
    IpCidr::new(IpAddress::Ipv4(GW_IPV4), 24),
    IpCidr::new(IpAddress::Ipv6(GW_IPV6_LL), 64),
    IpCidr::new(IpAddress::Ipv6(GW_IPV6_ULA), 64),
];

// smoltcp has room for two unless a feature asks for more. Without the last one a guest's IPv6
// connections open on the host's side and are never answered.
const _: () = assert!(smoltcp::config::IFACE_MAX_ADDR_COUNT >= GATEWAY_ADDRESSES.len());

pub(super) fn build_smoltcp_iface(dev: &mut SmolShmDevice, now: SmolInstant) -> Interface {
    let mut cfg = IfaceConfig::new(HardwareAddress::Ethernet(GW_MAC));
    // CSPRNG seed per boot for unpredictable TCP ISNs.
    cfg.random_seed = crate::net::egress::random_u64();

    let mut iface = Interface::new(cfg, dev, now);
    iface.set_any_ip(true);
    iface.update_ip_addrs(|addrs| {
        addrs.extend(GATEWAY_ADDRESSES);
    });
    iface
}

pub(super) fn new_smoltcp_tcp_socket(buf_size: usize) -> tcp::Socket<'static> {
    let rx = tcp::SocketBuffer::new(vec![0u8; buf_size]);
    let tx = tcp::SocketBuffer::new(vec![0u8; buf_size]);
    let mut sock = tcp::Socket::new(rx, tx);
    sock.set_nagle_enabled(false);
    sock.set_ack_delay(None);
    sock.set_timeout(Some(SmolDuration::from_secs(120)));
    sock.set_keep_alive(Some(SmolDuration::from_secs(30)));
    sock
}

#[inline]
pub(super) fn ip_addr_to_smol(ip: IpAddr) -> IpAddress {
    match ip {
        IpAddr::V4(v4) => IpAddress::Ipv4(v4),
        IpAddr::V6(v6) => IpAddress::Ipv6(v6),
    }
}
