// SPDX-License-Identifier: GPL-2.0-or-later
//! `smoltcp 0.14` TCP transparent proxy, `kqueue` BSD socket NAT engine,
//! `hostfwd`/`guestfwd` bridges, UDP NAT, DNS proxy, and ICMP ping for Kosm-Net.

use crate::net::dhcp_dns::{
    DNS_IPV4, DNS_IPV6_ULA, DNS_PORT, ETH_HLEN, ETH_P_ARP, ETH_P_IP, ETH_P_IPV6, GUEST_IPV4,
    GW_IPV4, GW_IPV6_LL, GW_IPV6_ULA, GW_MAC, IPPROTO_ICMP, IPPROTO_ICMPV6, IPPROTO_TCP,
    IPPROTO_UDP, PmtudAction, build_arp_reply, build_ipv4_icmp_frame, build_ipv4_udp_frame,
    build_ipv6_icmp_frame, build_ipv6_udp_frame, check_dgram_pmtud, discover_upstream_dns,
    handle_arp, handle_dhcpv4, handle_ipv6_ndisc, is_blocked_outbound_ip,
    is_frame_to_host_loopback,
};
use crate::net::ring::{NetRingSet, segment_gso_frame};
use crate::shm::{PipePair, c_path, set_cloexec, set_nonblock, set_nosigpipe};
use crate::{NetConfig, NetGuestFwd};
use smoltcp::iface::{Config as IfaceConfig, Interface, PollResult, SocketHandle, SocketSet};
use smoltcp::phy::{Checksum, ChecksumCapabilities, Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::socket::tcp::{self, State as TcpState};
use smoltcp::time::{Duration as SmolDuration, Instant as SmolInstant};
use smoltcp::wire::{EthernetAddress, HardwareAddress, IpAddress, IpCidr, IpEndpoint};
use std::collections::{HashMap, VecDeque};
use std::io;
use std::mem::size_of;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------
// Tuning Constants
// ---------------------------------------------------------------------------

/// 1 MiB RX + 1 MiB TX per active TCP socket for the first 32 connections
/// (unlocks 6-10+ Gbit/s single-stream throughput over BAR 4 SHM).
const TCP_BUF_LARGE: usize = 1024 * 1024;
const TCP_BUF_MEDIUM: usize = 256 * 1024;
const TCP_BUF_SMALL: usize = 64 * 1024;
const TCP_BUF_LARGE_THRESHOLD: usize = 32;
const TCP_BUF_MEDIUM_THRESHOLD: usize = 128;
const MAX_TCP_CONNS: usize = 512;

/// Host BSD socket SO_SNDBUF / SO_RCVBUF hint (1 MiB).
const HOST_SOCK_BUF_BYTES: libc::c_int = 1024 * 1024;

/// Maximum bytes pumped per connection per turn before yielding to smoltcp egress.
const TCP_PUMP_BURST: usize = 1024 * 1024;

/// Maximum pooled reusable ingress buffers (zero malloc on hot path).
const BUF_POOL_CAP: usize = 128;

/// Maximum deferred egress frames when guest RX ring is temporarily full.
const DEFERRED_EGRESS_CAP: usize = 64;

const MAX_UDP_NAT: usize = 256;
const MAX_DNS_PENDING: usize = 128;
const MAX_ICMP_NAT: usize = 64;

const UDP_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const DNS_IDLE_TIMEOUT: Duration = Duration::from_secs(10);
const ICMP_IDLE_TIMEOUT: Duration = Duration::from_secs(15);
const DNS_REFRESH_INTERVAL: Duration = Duration::from_secs(30);
const NEIGHBOR_REFRESH_INTERVAL: Duration = Duration::from_secs(25);

// ---------------------------------------------------------------------------
// kqueue Tag Encoding (high 8 bits = kind, low 56 bits = id)
// ---------------------------------------------------------------------------

const TAG_SHIFT: usize = 56;
const TAG_MASK: usize = (1usize << TAG_SHIFT) - 1;

const TAG_STOP: usize = 1;
const TAG_DOORBELL: usize = 2;
const TAG_HOSTFWD_TCP: usize = 3;
const TAG_HOSTFWD_UDP: usize = 4;
const TAG_TCP_CONN: usize = 5;
const TAG_UDP_NAT: usize = 6;
const TAG_DNS_UDP: usize = 7;
const TAG_ICMP_PING: usize = 8;

#[inline]
const fn make_tag(kind: usize, id: usize) -> usize {
    (kind << TAG_SHIFT) | (id & TAG_MASK)
}

#[inline]
const fn split_tag(tag: usize) -> (usize, usize) {
    (tag >> TAG_SHIFT, tag & TAG_MASK)
}

// ---------------------------------------------------------------------------
// Timeout-Capable macOS kqueue Wrapper
// ---------------------------------------------------------------------------

pub(crate) struct NetKqueue {
    fd: OwnedFd,
}

impl NetKqueue {
    pub(crate) fn new() -> io::Result<Self> {
        // SAFETY: `kqueue()` takes no arguments and returns a new fd or -1.
        let raw = unsafe { libc::kqueue() };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw` was returned by `kqueue`.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        set_cloexec(fd.as_raw_fd())?;
        Ok(Self { fd })
    }

    fn apply(&self, fd: RawFd, filter: i16, flags: u16, tag: usize) -> io::Result<()> {
        let kev = libc::kevent {
            ident: fd as libc::uintptr_t,
            filter,
            flags,
            fflags: 0,
            data: 0,
            udata: tag as *mut libc::c_void,
        };
        // SAFETY: `kev` points to 1 valid kevent; null eventlist/timeout applies synchronously.
        let rc = unsafe {
            libc::kevent(
                self.fd.as_raw_fd(),
                &kev,
                1,
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
            )
        };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(crate) fn add_read(&self, fd: RawFd, tag: usize) -> io::Result<()> {
        self.apply(fd, libc::EVFILT_READ, libc::EV_ADD | libc::EV_ENABLE, tag)
    }

    pub(crate) fn disable_read(&self, fd: RawFd, tag: usize) {
        let _ = self.apply(fd, libc::EVFILT_READ, libc::EV_DISABLE, tag);
    }

    pub(crate) fn delete_read(&self, fd: RawFd) {
        let _ = self.apply(fd, libc::EVFILT_READ, libc::EV_DELETE, 0);
    }

    pub(crate) fn add_write(&self, fd: RawFd, tag: usize) -> io::Result<()> {
        self.apply(fd, libc::EVFILT_WRITE, libc::EV_ADD | libc::EV_ENABLE, tag)
    }

    pub(crate) fn delete_write(&self, fd: RawFd) {
        let _ = self.apply(fd, libc::EVFILT_WRITE, libc::EV_DELETE, 0);
    }

    /// Waits for events up to `timeout` (`None` = sleep indefinitely with 0 idle wakeups).
    pub(crate) fn wait(
        &self,
        events: &mut [libc::kevent],
        timeout: Option<Duration>,
    ) -> io::Result<usize> {
        let ts = timeout.map(|d| libc::timespec {
            tv_sec: d.as_secs().min(i64::MAX as u64) as libc::time_t,
            tv_nsec: d.subsec_nanos() as libc::c_long,
        });
        let ts_ptr = ts.as_ref().map_or(std::ptr::null(), |t| t as *const libc::timespec);
        loop {
            // SAFETY: `events` is a valid mutable slice; `ts_ptr` is null or valid timespec.
            let n = unsafe {
                libc::kevent(
                    self.fd.as_raw_fd(),
                    std::ptr::null(),
                    0,
                    events.as_mut_ptr(),
                    events.len() as libc::c_int,
                    ts_ptr,
                )
            };
            if n >= 0 {
                return Ok(n as usize);
            }
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(err);
        }
    }
}

// ---------------------------------------------------------------------------
// smoltcp Device Adapter Backed by BAR 4 SHM Rings
// ---------------------------------------------------------------------------

struct EgressSink {
    rings: NetRingSet,
    scratch: Vec<u8>,
    deferred: VecDeque<Vec<u8>>,
}

impl EgressSink {
    fn new(rings: NetRingSet) -> Self {
        Self {
            rings,
            scratch: vec![0u8; 65_568],
            deferred: VecDeque::new(),
        }
    }

    fn drain_deferred(&mut self) {
        while let Some(front) = self.deferred.front() {
            let q = self.rings.select_rx_queue(front);
            if self.rings.push_rx(q, front).is_ok() {
                self.deferred.pop_front();
            } else {
                break;
            }
        }
    }

    fn has_space_for(&self, frame_len: usize) -> bool {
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

    fn send_frame(&mut self, frame: &[u8]) {
        if !self.deferred.is_empty() {
            self.drain_deferred();
        }
        if self.deferred.is_empty() {
            let q = self.rings.select_rx_queue(frame);
            if self.rings.push_rx(q, frame).is_ok() {
                return;
            }
        }
        if self.deferred.len() < DEFERRED_EGRESS_CAP {
            self.deferred.push_back(frame.to_vec());
        }
    }
}

struct SmolShmDevice {
    mtu: usize,
    current_rx: Vec<u8>,
    ingress: VecDeque<Vec<u8>>,
    buf_pool: Vec<Vec<u8>>,
    tx_sink: EgressSink,
}

impl SmolShmDevice {
    fn new(mtu: usize, rings: NetRingSet) -> Self {
        Self {
            mtu,
            current_rx: Vec::new(),
            ingress: VecDeque::new(),
            buf_pool: Vec::with_capacity(BUF_POOL_CAP),
            tx_sink: EgressSink::new(rings),
        }
    }

    fn push_ingress(&mut self, frame: &[u8]) {
        let mut buf = self.buf_pool.pop().unwrap_or_else(|| Vec::with_capacity(frame.len()));
        buf.clear();
        buf.extend_from_slice(frame);
        self.ingress.push_back(buf);
    }

    fn clear_ingress(&mut self) {
        while let Some(buf) = self.ingress.pop_front() {
            if self.buf_pool.len() < BUF_POOL_CAP {
                self.buf_pool.push(buf);
            }
        }
    }
}

struct SmolRxToken<'a> {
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

struct SmolTxToken<'a> {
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
        let q = self.sink.rings.select_rx_queue(&self.sink.scratch[..len]);
        if !self.sink.deferred.is_empty() {
            self.sink.drain_deferred();
        }
        if self.sink.deferred.is_empty() {
            if self.sink.rings.push_rx(q, &self.sink.scratch[..len]).is_err()
                && self.sink.deferred.len() < DEFERRED_EGRESS_CAP
            {
                self.sink.deferred.push_back(self.sink.scratch[..len].to_vec());
            }
        } else if self.sink.deferred.len() < DEFERRED_EGRESS_CAP {
            self.sink.deferred.push_back(self.sink.scratch[..len].to_vec());
        }
        res
    }
}

impl Device for SmolShmDevice {
    type RxToken<'a> = SmolRxToken<'a> where Self: 'a;
    type TxToken<'a> = SmolTxToken<'a> where Self: 'a;

    fn receive(&mut self, _timestamp: SmolInstant) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        let pkt = self.ingress.pop_front()?;
        let old = std::mem::replace(&mut self.current_rx, pkt);
        if self.buf_pool.len() < BUF_POOL_CAP && old.capacity() > 0 {
            self.buf_pool.push(old);
        }
        Some((
            SmolRxToken { buf: &self.current_rx },
            SmolTxToken { sink: &mut self.tx_sink },
        ))
    }

    fn transmit(&mut self, _timestamp: SmolInstant) -> Option<Self::TxToken<'_>> {
        if !self.tx_sink.has_space_for(self.mtu + ETH_HLEN) {
            return None;
        }
        Some(SmolTxToken { sink: &mut self.tx_sink })
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ethernet;
        caps.max_transmission_unit = self.mtu + ETH_HLEN;
        caps.max_burst_size = None;
        let mut csum = ChecksumCapabilities::default();
        // Always compute the 20 B IPv4 header checksum (required by Linux ip_rcv_core).
        // Skip software TCP payload checksums in both directions: Linux sends CHECKSUM_PARTIAL
        // and receives KOSM_NET_DESC_F_DATA_VALID -> CHECKSUM_UNNECESSARY.
        csum.ipv4 = Checksum::Tx;
        csum.udp = Checksum::Tx;
        csum.tcp = Checksum::None;
        csum.icmpv4 = Checksum::Tx;
        csum.icmpv6 = Checksum::Tx;
        caps.checksum = csum;
        caps
    }
}

// ---------------------------------------------------------------------------
// NAT Connection State Tables
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct TcpFourTuple {
    guest_ip: IpAddr,
    guest_port: u16,
    remote_ip: IpAddr,
    remote_port: u16,
}

enum TcpTarget {
    V4(Ipv4Addr, u16),
    V6(Ipv6Addr, u16),
    Unix(PathBuf),
}

struct TcpConn {
    smol_handle: SocketHandle,
    host_fd: OwnedFd,
    tuple: TcpFourTuple,
    connecting: bool,
    read_armed: bool,
    write_armed: bool,
    host_eof: bool,
    guest_eof: bool,
    is_hostfwd: bool,
    last_activity: Instant,
}

struct HostFwdTcpListener {
    fd: OwnedFd,
    guest_port: u16,
}

struct HostFwdUdpSocket {
    fd: OwnedFd,
    guest_port: u16,
    /// Maps ephemeral virtual gateway source port -> remote host SocketAddr + last activity.
    sessions: HashMap<u16, (SocketAddr, Instant)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct UdpNatKey {
    guest_ip: IpAddr,
    guest_port: u16,
}

struct UdpNatEntry {
    id: usize,
    key: UdpNatKey,
    fd: OwnedFd,
    is_ipv6: bool,
    last_used: Instant,
}

struct DnsUdpEntry {
    id: usize,
    fd: OwnedFd,
    guest_ip: IpAddr,
    guest_port: u16,
    is_ipv6: bool,
    created: Instant,
}

struct IcmpPingEntry {
    id: usize,
    fd: OwnedFd,
    guest_ip: Ipv4Addr,
    orig_ident: u16,
    last_used: Instant,
}

/// Shared diagnostic counters observable by tests and monitoring.
#[derive(Default)]
pub(crate) struct NetStats {
    pub(crate) blocked_loopback: AtomicU64,
    pub(crate) tcp_conns_opened: AtomicU64,
    pub(crate) udp_packets_nat: AtomicU64,
}

/// Startup result returned synchronously from binding `host_fwds` before spawning the worker.
pub(crate) struct PreparedNetEngine {
    pub(crate) engine: NetEngine,
    pub(crate) bound_hostfwd_ports: Vec<(u16, bool)>,
}

pub(crate) struct NetEngine {
    kq: NetKqueue,
    stop_pipe: Arc<PipePair>,
    doorbells: Arc<[Option<PipePair>; 8]>,
    reset_flag: Arc<AtomicBool>,
    stats: Arc<NetStats>,

    mtu: u32,
    host_loopback: bool,
    guest_mac: EthernetAddress,
    guest_ipv6: Option<Ipv6Addr>,
    guest_fwds: Vec<NetGuestFwd>,
    guest_fwd_ips: Vec<Ipv4Addr>,

    start_time: Instant,
    ip_id: u16,
    next_id: usize,
    next_ephemeral_port: u16,
    last_neighbor_refresh: Instant,
    last_dns_refresh: Instant,
    upstream_dns: Vec<SocketAddr>,

    dev: SmolShmDevice,
    iface: Interface,
    sockets: SocketSet<'static>,

    hostfwd_tcp: Vec<HostFwdTcpListener>,
    hostfwd_udp: Vec<HostFwdUdpSocket>,

    tcp_conns: HashMap<usize, TcpConn>,
    tcp_tuples: HashMap<TcpFourTuple, usize>,

    udp_by_id: HashMap<usize, UdpNatEntry>,
    udp_by_key: HashMap<UdpNatKey, usize>,

    dns_pending: HashMap<usize, DnsUdpEntry>,
    icmp_by_id: HashMap<usize, IcmpPingEntry>,
    icmp_by_key: HashMap<(Ipv4Addr, u16), usize>,

    tx_scratch: Vec<u8>,
    seg_scratch: Vec<u8>,
    dgram_scratch: Vec<u8>,
}

impl NetEngine {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare(
        cfg: &NetConfig,
        mtu: u32,
        guest_mac: EthernetAddress,
        rings: NetRingSet,
        doorbells: Arc<[Option<PipePair>; 8]>,
        stop_pipe: Arc<PipePair>,
        reset_flag: Arc<AtomicBool>,
        stats: Arc<NetStats>,
    ) -> io::Result<PreparedNetEngine> {
        let kq = NetKqueue::new()?;
        kq.add_read(stop_pipe.read_fd(), make_tag(TAG_STOP, 0))?;

        for (q, slot) in doorbells.iter().enumerate() {
            if let Some(pipe) = slot {
                kq.add_read(pipe.read_fd(), make_tag(TAG_DOORBELL, q))?;
            }
        }

        let mut hostfwd_tcp = Vec::new();
        let mut hostfwd_udp = Vec::new();
        let mut bound_hostfwd_ports = Vec::with_capacity(cfg.host_fwds.len());

        for fwd in &cfg.host_fwds {
            if fwd.udp {
                let (fd, bound_port) = open_udp_bound(fwd.host_port)?;
                let idx = hostfwd_udp.len();
                kq.add_read(fd.as_raw_fd(), make_tag(TAG_HOSTFWD_UDP, idx))?;
                bound_hostfwd_ports.push((bound_port, true));
                hostfwd_udp.push(HostFwdUdpSocket {
                    fd,
                    guest_port: fwd.guest_port,
                    sessions: HashMap::new(),
                });
            } else {
                let (fd, bound_port) = open_tcp_listener(fwd.host_port)?;
                let idx = hostfwd_tcp.len();
                kq.add_read(fd.as_raw_fd(), make_tag(TAG_HOSTFWD_TCP, idx))?;
                bound_hostfwd_ports.push((bound_port, false));
                hostfwd_tcp.push(HostFwdTcpListener {
                    fd,
                    guest_port: fwd.guest_port,
                });
            }
        }

        let start_time = Instant::now();
        let mut dev = SmolShmDevice::new(mtu as usize, rings);
        let iface = build_smoltcp_iface(&mut dev, SmolInstant::from_micros(0));

        let guest_fwd_ips: Vec<Ipv4Addr> = cfg
            .guest_fwds
            .iter()
            .map(|g| Ipv4Addr::from_bits(g.guest_ipv4))
            .collect();

        let upstream_dns = discover_upstream_dns();

        let mut engine = Self {
            kq,
            stop_pipe,
            doorbells,
            reset_flag,
            stats,
            mtu,
            host_loopback: cfg.host_loopback,
            guest_mac,
            guest_ipv6: None,
            guest_fwds: cfg.guest_fwds.clone(),
            guest_fwd_ips,
            start_time,
            ip_id: 1,
            next_id: 1,
            next_ephemeral_port: 49_152,
            last_neighbor_refresh: start_time - NEIGHBOR_REFRESH_INTERVAL,
            last_dns_refresh: start_time,
            upstream_dns,
            dev,
            iface,
            sockets: SocketSet::new(Vec::new()),
            hostfwd_tcp,
            hostfwd_udp,
            tcp_conns: HashMap::new(),
            tcp_tuples: HashMap::new(),
            udp_by_id: HashMap::new(),
            udp_by_key: HashMap::new(),
            dns_pending: HashMap::new(),
            icmp_by_id: HashMap::new(),
            icmp_by_key: HashMap::new(),
            tx_scratch: Vec::with_capacity(65_568),
            seg_scratch: Vec::with_capacity(65_568),
            dgram_scratch: vec![0u8; 65_536],
        };

        engine.refresh_guest_neighbor(true);

        Ok(PreparedNetEngine { engine, bound_hostfwd_ports })
    }

    #[inline]
    fn smol_now(&self) -> SmolInstant {
        SmolInstant::from_micros(self.start_time.elapsed().as_micros() as i64)
    }

    #[inline]
    fn alloc_id(&mut self) -> usize {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        id
    }

    fn alloc_ephemeral_port(&mut self) -> u16 {
        for _ in 0..16_384 {
            let port = self.next_ephemeral_port;
            self.next_ephemeral_port = if port >= 65_534 { 49_152 } else { port + 1 };
            let used = self
                .tcp_tuples
                .keys()
                .any(|t| t.remote_ip == IpAddr::V4(GW_IPV4) && t.remote_port == port);
            if !used {
                return port;
            }
        }
        self.next_ephemeral_port
    }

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

    /// Injects a synthetic ARP Reply `(GUEST_IPV4 -> guest_mac)` into `smoltcp` so its
    /// internal neighbor cache never misses or stalls on ARP expiry for the guest NIC.
    fn refresh_guest_neighbor(&mut self, force: bool) {
        let now_std = Instant::now();
        if !force && now_std.duration_since(self.last_neighbor_refresh) < NEIGHBOR_REFRESH_INTERVAL
        {
            return;
        }
        self.last_neighbor_refresh = now_std;
        let arp = build_arp_reply(self.guest_mac, GUEST_IPV4, GW_MAC, GW_IPV4);
        self.dev.push_ingress(&arp);
        let now = self.smol_now();
        let _ = self.iface.poll_ingress_single(now, &mut self.dev, &mut self.sockets);
    }

    /// Injects a synthetic ICMPv6 Neighbor Advertisement so `smoltcp` knows the guest's
    /// IPv6 link-layer address immediately.
    fn seed_ipv6_neighbor(&mut self, guest_ip6: Ipv6Addr) {
        if guest_ip6.is_unspecified() || guest_ip6.is_multicast() {
            return;
        }
        let mut na = [0u8; 32];
        na[0] = 136; // Neighbor Advertisement
        na[4] = 0x20; // OVERRIDE
        na[8..24].copy_from_slice(&guest_ip6.octets());
        na[24] = 2; // Target LLADDR
        na[25] = 1;
        na[26..32].copy_from_slice(&self.guest_mac.0);
        if let Some(frame) =
            build_ipv6_icmp_frame(self.guest_mac, GW_MAC, guest_ip6, GW_IPV6_LL, 255, &na)
        {
            self.dev.push_ingress(&frame);
            let now = self.smol_now();
            let _ = self.iface.poll_ingress_single(now, &mut self.dev, &mut self.sockets);
        }
    }

    /// Main `kqueue` event loop running on the dedicated `kosm-net-io` thread.
    pub(crate) fn run(mut self) {
        // SAFETY: zero-initialized `libc::kevent` array is valid output storage for `kevent()`.
        let mut events = [unsafe { std::mem::zeroed::<libc::kevent>() }; 64];

        loop {
            if self.reset_flag.swap(false, Ordering::AcqRel) {
                self.perform_reset();
            }

            // 1. Flush any deferred RX frames before processing new work.
            self.dev.tx_sink.drain_deferred();

            // 2. Drain guest TX rings (clear cons_sleeping first).
            self.dev.tx_sink.rings.clear_tx_sleeping();
            let drained_tx = self.drain_guest_tx_batch();

            // 3. Poll smoltcp ingress + egress to process guest TCP segments.
            let now = self.smol_now();
            let _ = self.iface.poll(now, &mut self.dev, &mut self.sockets);

            // 4. Pump all active TCP connections (smoltcp RX -> host, host -> smoltcp TX).
            let pumped = self.pump_all_tcp_conns();

            // 5. Burst-flush newly-queued host->guest TCP segments & window updates into SHM.
            if pumped || drained_tx > 0 {
                let now2 = self.smol_now();
                for _ in 0..64 {
                    if self.iface.poll_egress(now2, &mut self.dev, &mut self.sockets)
                        == PollResult::None
                    {
                        break;
                    }
                }
            }

            // 6. Reap closed TCP connections and expired UDP/DNS/ICMP entries.
            self.reap_closed_tcp();
            self.reap_expired_dgrams();

            // 7. Coalesced RX MSI-X raise for all frames pushed in this turn.
            self.dev.tx_sink.rings.flush_rx_irqs();

            // If a full TX batch was drained or progress was made and more TX work is waiting,
            // keep spinning without blocking in kevent to sustain multi-Gbit/s streaming.
            if (drained_tx > 0 || pumped) && self.has_immediate_tx_work() {
                continue;
            }

            // 8. Dekker sleep protocol: arm cons_sleeping = 1 and re-check TX rings before sleep.
            if self.dev.tx_sink.rings.prepare_sleep_check_tx() {
                continue;
            }

            // 9. Compute exact kqueue sleep timeout (None = 0 idle wakeups/s when idle!).
            let timeout = self.compute_wait_timeout();

            let n = match self.kq.wait(&mut events, timeout) {
                Ok(n) => n,
                Err(_) => break,
            };

            let mut should_stop = false;
            for ev in &events[..n] {
                let (kind, id) = split_tag(ev.udata as usize);
                match kind {
                    TAG_STOP => {
                        self.stop_pipe.drain();
                        should_stop = true;
                        break;
                    }
                    TAG_DOORBELL => {
                        if let Some(Some(pipe)) = self.doorbells.get(id) {
                            pipe.drain();
                        }
                        if id >= 4 {
                            self.dev.tx_sink.rings.on_rx_replenish(id - 4);
                        }
                    }
                    TAG_HOSTFWD_TCP => {
                        self.accept_hostfwd_tcp(id);
                    }
                    TAG_HOSTFWD_UDP => {
                        self.read_hostfwd_udp(id);
                    }
                    TAG_TCP_CONN => {
                        self.handle_tcp_host_event(id, ev.filter, ev.flags);
                    }
                    TAG_UDP_NAT => {
                        self.read_udp_nat(id);
                    }
                    TAG_DNS_UDP => {
                        self.read_dns_udp(id);
                    }
                    TAG_ICMP_PING => {
                        self.read_icmp_ping(id);
                    }
                    _ => {}
                }
            }

            if should_stop {
                break;
            }
        }

        self.shutdown_all_sockets();
    }

    fn has_immediate_tx_work(&mut self) -> bool {
        // Check if smoltcp itself wants immediate egress and RX ring has space.
        let now = self.smol_now();
        let smol_immediate = self.dev.tx_sink.has_space_for(self.mtu as usize + ETH_HLEN)
            && self
                .iface
                .poll_delay(now, &self.sockets)
                .is_some_and(|d| d == SmolDuration::ZERO);
        smol_immediate || !self.dev.ingress.is_empty()
    }

    fn compute_wait_timeout(&mut self) -> Option<Duration> {
        let mut timeout: Option<Duration> = None;

        // smoltcp TCP timers (retransmit, keepalive, close, etc.)
        let now = self.smol_now();
        if let Some(d) = self.iface.poll_delay(now, &self.sockets) {
            let std_d = Duration::from_micros(d.total_micros());
            timeout = Some(timeout.map_or(std_d, |cur| cur.min(std_d)));
        }

        // Only schedule periodic timeout if transient UDP/DNS/ICMP NAT entries exist.
        let now_std = Instant::now();
        for entry in self.dns_pending.values() {
            let rem = DNS_IDLE_TIMEOUT.saturating_sub(now_std.duration_since(entry.created));
            timeout = Some(timeout.map_or(rem, |cur| cur.min(rem)));
        }
        for entry in self.udp_by_id.values() {
            let rem = UDP_IDLE_TIMEOUT.saturating_sub(now_std.duration_since(entry.last_used));
            timeout = Some(timeout.map_or(rem, |cur| cur.min(rem)));
        }
        for entry in self.icmp_by_id.values() {
            let rem = ICMP_IDLE_TIMEOUT.saturating_sub(now_std.duration_since(entry.last_used));
            timeout = Some(timeout.map_or(rem, |cur| cur.min(rem)));
        }

        timeout
    }

    fn perform_reset(&mut self) {
        self.shutdown_all_sockets();
        self.dev.clear_ingress();
        self.dev.tx_sink.deferred.clear();
        self.dev.tx_sink.rings.reset_all();
        let now = self.smol_now();
        self.iface = build_smoltcp_iface(&mut self.dev, now);
        self.refresh_guest_neighbor(true);
    }

    fn shutdown_all_sockets(&mut self) {
        for (_, conn) in self.tcp_conns.drain() {
            self.kq.delete_read(conn.host_fd.as_raw_fd());
            self.kq.delete_write(conn.host_fd.as_raw_fd());
            self.sockets.remove(conn.smol_handle);
        }
        self.tcp_tuples.clear();

        for (_, entry) in self.udp_by_id.drain() {
            self.kq.delete_read(entry.fd.as_raw_fd());
        }
        self.udp_by_key.clear();

        for (_, entry) in self.dns_pending.drain() {
            self.kq.delete_read(entry.fd.as_raw_fd());
        }

        for (_, entry) in self.icmp_by_id.drain() {
            self.kq.delete_read(entry.fd.as_raw_fd());
        }
        self.icmp_by_key.clear();
    }

    // -----------------------------------------------------------------------
    // Guest TX -> Host Dispatch
    // -----------------------------------------------------------------------

    fn drain_guest_tx_batch(&mut self) -> usize {
        // Temporarily swap scratch vectors out so `drain_tx` closure can borrow `&mut self`.
        let mut tx_scratch = std::mem::take(&mut self.tx_scratch);
        let mut seg_scratch = std::mem::take(&mut self.seg_scratch);
        let mut frames: Vec<Vec<u8>> = Vec::new();
        let mut pool = std::mem::take(&mut self.dev.buf_pool);

        let drained = self.dev.tx_sink.rings.drain_tx(&mut tx_scratch, |frame, meta| {
            segment_gso_frame(frame, meta, &mut seg_scratch, |seg| {
                let mut b = pool.pop().unwrap_or_else(|| Vec::with_capacity(seg.len()));
                b.clear();
                b.extend_from_slice(seg);
                frames.push(b);
            });
        });

        self.dev.buf_pool = pool;
        self.tx_scratch = tx_scratch;
        self.seg_scratch = seg_scratch;

        for frame in frames {
            self.process_guest_frame(&frame);
            if self.dev.buf_pool.len() < BUF_POOL_CAP {
                self.dev.buf_pool.push(frame);
            }
        }
        drained
    }

    fn process_guest_frame(&mut self, frame: &[u8]) {
        if frame.len() < ETH_HLEN {
            return;
        }
        let src_mac = EthernetAddress([frame[6], frame[7], frame[8], frame[9], frame[10], frame[11]]);
        if src_mac.is_unicast() && src_mac != self.guest_mac {
            self.guest_mac = src_mac;
            self.refresh_guest_neighbor(true);
        }

        let ethertype = u16::from_be_bytes([frame[12], frame[13]]);
        match ethertype {
            ETH_P_ARP => {
                let old_mac = self.guest_mac;
                if let Some(reply) = handle_arp(frame, &mut self.guest_mac, &self.guest_fwd_ips) {
                    self.dev.tx_sink.send_frame(&reply);
                }
                self.refresh_guest_neighbor(self.guest_mac != old_mac);
            }
            ETH_P_IP => self.process_guest_ipv4(frame),
            ETH_P_IPV6 => self.process_guest_ipv6(frame),
            _ => {}
        }
    }

    fn process_guest_ipv4(&mut self, frame: &[u8]) {
        let ip = &frame[ETH_HLEN..];
        if ip.len() < 20 || (ip[0] >> 4) != 4 {
            return;
        }
        let ihl = usize::from(ip[0] & 0x0f) * 4;
        let ip_len = usize::from(u16::from_be_bytes([ip[2], ip[3]]));
        if ihl < 20 || ip_len < ihl || ip_len > ip.len() {
            return;
        }
        let ip_proto = ip[9];
        let src_ip = Ipv4Addr::new(ip[12], ip[13], ip[14], ip[15]);
        let dst_ip = Ipv4Addr::new(ip[16], ip[17], ip[18], ip[19]);
        let l4 = &ip[ihl..ip_len];

        // 1. Built-in DHCPv4 server (UDP 68 -> 67): always allowed.
        if ip_proto == IPPROTO_UDP && l4.len() >= 8 {
            let src_port = u16::from_be_bytes([l4[0], l4[1]]);
            let dst_port = u16::from_be_bytes([l4[2], l4[3]]);
            if src_port == 68 && dst_port == 67 {
                let udp_len = usize::from(u16::from_be_bytes([l4[4], l4[5]])).min(l4.len());
                if udp_len >= 8 {
                    let old_mac = self.guest_mac;
                    if let Some(reply) = handle_dhcpv4(
                        &l4[8..udp_len],
                        self.mtu,
                        &mut self.ip_id,
                        &mut self.guest_mac,
                    ) {
                        self.dev.tx_sink.send_frame(&reply);
                    }
                    if self.guest_mac != old_mac {
                        self.refresh_guest_neighbor(true);
                    }
                }
                return;
            }
            // 2. Built-in DNS UDP proxy (10.0.2.3:53): always allowed.
            if dst_ip == DNS_IPV4 && dst_port == DNS_PORT {
                let udp_len = usize::from(u16::from_be_bytes([l4[4], l4[5]])).min(l4.len());
                if udp_len > 8 {
                    self.handle_dns_udp_query(IpAddr::V4(src_ip), src_port, &l4[8..udp_len], false);
                }
                return;
            }
        }

        // 3. Explicit guest_fwds (TCP -> Unix socket): checked BEFORE host-loopback filter!
        if ip_proto == IPPROTO_TCP && l4.len() >= 20 {
            let src_port = u16::from_be_bytes([l4[0], l4[1]]);
            let dst_port = u16::from_be_bytes([l4[2], l4[3]]);
            let dst_bits = u32::from(dst_ip);
            if let Some(unix_path) = self
                .guest_fwds
                .iter()
                .find(|g| g.guest_ipv4 == dst_bits && g.guest_port == dst_port)
                .map(|g| g.unix_path.clone())
            {
                let tuple = TcpFourTuple {
                    guest_ip: IpAddr::V4(src_ip),
                    guest_port: src_port,
                    remote_ip: IpAddr::V4(dst_ip),
                    remote_port: dst_port,
                };
                self.handle_guest_tcp_frame(frame, l4, tuple, TcpTarget::Unix(unix_path));
                return;
            }
        }

        // 4. Strict host-loopback=off frame guard (127.0.0.0/8, 0.0.0.0/8).
        if !self.host_loopback && is_frame_to_host_loopback(frame) {
            self.stats.blocked_loopback.fetch_add(1, Ordering::Relaxed);
            return;
        }

        // 5. Datagram PMTUD enforcement when link MTU > 1500.
        if let PmtudAction::Drop(reply) = check_dgram_pmtud(frame, self.mtu, &mut self.ip_id) {
            if let Some(icmp_frame) = reply {
                self.dev.tx_sink.send_frame(&icmp_frame);
            }
            return;
        }

        match ip_proto {
            IPPROTO_TCP if l4.len() >= 20 => {
                let src_port = u16::from_be_bytes([l4[0], l4[1]]);
                let dst_port = u16::from_be_bytes([l4[2], l4[3]]);
                let tuple = TcpFourTuple {
                    guest_ip: IpAddr::V4(src_ip),
                    guest_port: src_port,
                    remote_ip: IpAddr::V4(dst_ip),
                    remote_port: dst_port,
                };

                // Existing connection (including hostfwd from 10.0.2.2) always passes.
                if self.tcp_tuples.contains_key(&tuple) {
                    self.feed_tcp_into_smoltcp(frame);
                    return;
                }

                // TCP DNS proxy on 10.0.2.3:53
                if dst_ip == DNS_IPV4 && dst_port == DNS_PORT {
                    if let Some(target) = self.upstream_dns_tcp_target() {
                        self.handle_guest_tcp_frame(frame, l4, tuple, target);
                    }
                    return;
                }

                if is_blocked_outbound_ip(IpAddr::V4(dst_ip), self.host_loopback) {
                    self.stats.blocked_loopback.fetch_add(1, Ordering::Relaxed);
                    return;
                }

                let target_ip = if dst_ip == GW_IPV4 { Ipv4Addr::LOCALHOST } else { dst_ip };
                self.handle_guest_tcp_frame(frame, l4, tuple, TcpTarget::V4(target_ip, dst_port));
            }
            IPPROTO_UDP if l4.len() >= 8 => {
                let src_port = u16::from_be_bytes([l4[0], l4[1]]);
                let dst_port = u16::from_be_bytes([l4[2], l4[3]]);
                let udp_len = usize::from(u16::from_be_bytes([l4[4], l4[5]])).min(l4.len());
                if udp_len < 8 {
                    return;
                }
                let payload = &l4[8..udp_len];

                // Check hostfwd UDP reply (guest -> 10.0.2.2:ephemeral_port)
                if dst_ip == GW_IPV4 && self.try_send_hostfwd_udp_reply(dst_port, payload) {
                    return;
                }

                if is_blocked_outbound_ip(IpAddr::V4(dst_ip), self.host_loopback) {
                    self.stats.blocked_loopback.fetch_add(1, Ordering::Relaxed);
                    return;
                }

                let target_ip = if dst_ip == GW_IPV4 { Ipv4Addr::LOCALHOST } else { dst_ip };
                self.forward_guest_udp(
                    IpAddr::V4(src_ip),
                    src_port,
                    SocketAddr::new(IpAddr::V4(target_ip), dst_port),
                    payload,
                );
            }
            IPPROTO_ICMP if l4.len() >= 8 => {
                // ICMPv4 Echo Request (type 8, code 0)
                if l4[0] != 8 || l4[1] != 0 {
                    return;
                }
                if dst_ip == GW_IPV4 || dst_ip == DNS_IPV4 {
                    let mut reply_icmp = l4.to_vec();
                    reply_icmp[0] = 0; // Echo Reply
                    self.ip_id = self.ip_id.wrapping_add(1);
                    if let Some(pkt) = build_ipv4_icmp_frame(
                        GW_MAC,
                        self.guest_mac,
                        dst_ip,
                        src_ip,
                        self.ip_id,
                        0,
                        &reply_icmp,
                    ) {
                        self.dev.tx_sink.send_frame(&pkt);
                    }
                    return;
                }
                if is_blocked_outbound_ip(IpAddr::V4(dst_ip), self.host_loopback) {
                    self.stats.blocked_loopback.fetch_add(1, Ordering::Relaxed);
                    return;
                }
                self.forward_guest_icmp_v4(src_ip, dst_ip, l4);
            }
            _ => {}
        }
    }

    fn process_guest_ipv6(&mut self, frame: &[u8]) {
        let ip6 = &frame[ETH_HLEN..];
        if ip6.len() < 40 || (ip6[0] >> 4) != 6 {
            return;
        }
        let payload_len = usize::from(u16::from_be_bytes([ip6[4], ip6[5]]));
        if 40 + payload_len > ip6.len() {
            return;
        }
        let next_hdr = ip6[6];
        let mut src_oct = [0u8; 16];
        let mut dst_oct = [0u8; 16];
        src_oct.copy_from_slice(&ip6[8..24]);
        dst_oct.copy_from_slice(&ip6[24..40]);
        let src_ip = Ipv6Addr::from(src_oct);
        let dst_ip = Ipv6Addr::from(dst_oct);
        let l4 = &ip6[40..40 + payload_len];

        if !src_ip.is_unspecified() && !src_ip.is_multicast() && self.guest_ipv6 != Some(src_ip) {
            self.guest_ipv6 = Some(src_ip);
            self.seed_ipv6_neighbor(src_ip);
        }

        // 1. IPv6 NDISC (Router Solicitation / Neighbor Solicitation)
        if next_hdr == IPPROTO_ICMPV6
            && let Some(reply) = handle_ipv6_ndisc(frame, self.mtu, &mut self.guest_mac)
        {
            self.dev.tx_sink.send_frame(&reply);
            return;
        }

        // 2. DNS UDP over IPv6 (fec0::3:53)
        if next_hdr == IPPROTO_UDP && l4.len() >= 8 {
            let src_port = u16::from_be_bytes([l4[0], l4[1]]);
            let dst_port = u16::from_be_bytes([l4[2], l4[3]]);
            if dst_ip == DNS_IPV6_ULA && dst_port == DNS_PORT {
                let udp_len = usize::from(u16::from_be_bytes([l4[4], l4[5]])).min(l4.len());
                if udp_len > 8 {
                    self.handle_dns_udp_query(IpAddr::V6(src_ip), src_port, &l4[8..udp_len], true);
                }
                return;
            }
        }

        // 3. Strict host-loopback=off frame guard (::1, ::, ::ffff:127.0.0.0/104, ::ffff:0.0.0.0/104).
        if !self.host_loopback && is_frame_to_host_loopback(frame) {
            self.stats.blocked_loopback.fetch_add(1, Ordering::Relaxed);
            return;
        }

        // 4. Datagram PMTUD enforcement when link MTU > 1500.
        if let PmtudAction::Drop(reply) = check_dgram_pmtud(frame, self.mtu, &mut self.ip_id) {
            if let Some(icmp6_frame) = reply {
                self.dev.tx_sink.send_frame(&icmp6_frame);
            }
            return;
        }

        match next_hdr {
            IPPROTO_TCP if l4.len() >= 20 => {
                let src_port = u16::from_be_bytes([l4[0], l4[1]]);
                let dst_port = u16::from_be_bytes([l4[2], l4[3]]);
                let tuple = TcpFourTuple {
                    guest_ip: IpAddr::V6(src_ip),
                    guest_port: src_port,
                    remote_ip: IpAddr::V6(dst_ip),
                    remote_port: dst_port,
                };
                if self.tcp_tuples.contains_key(&tuple) {
                    self.feed_tcp_into_smoltcp(frame);
                    return;
                }
                if dst_ip == DNS_IPV6_ULA && dst_port == DNS_PORT {
                    if let Some(target) = self.upstream_dns_tcp_target() {
                        self.handle_guest_tcp_frame(frame, l4, tuple, target);
                    }
                    return;
                }
                if is_blocked_outbound_ip(IpAddr::V6(dst_ip), self.host_loopback) {
                    self.stats.blocked_loopback.fetch_add(1, Ordering::Relaxed);
                    return;
                }
                let target_ip = if dst_ip == GW_IPV6_ULA || dst_ip == GW_IPV6_LL {
                    Ipv6Addr::LOCALHOST
                } else {
                    dst_ip
                };
                self.handle_guest_tcp_frame(frame, l4, tuple, TcpTarget::V6(target_ip, dst_port));
            }
            IPPROTO_UDP if l4.len() >= 8 => {
                let src_port = u16::from_be_bytes([l4[0], l4[1]]);
                let dst_port = u16::from_be_bytes([l4[2], l4[3]]);
                let udp_len = usize::from(u16::from_be_bytes([l4[4], l4[5]])).min(l4.len());
                if udp_len < 8 {
                    return;
                }
                if is_blocked_outbound_ip(IpAddr::V6(dst_ip), self.host_loopback) {
                    self.stats.blocked_loopback.fetch_add(1, Ordering::Relaxed);
                    return;
                }
                let target_ip = if dst_ip == GW_IPV6_ULA || dst_ip == GW_IPV6_LL {
                    Ipv6Addr::LOCALHOST
                } else {
                    dst_ip
                };
                self.forward_guest_udp(
                    IpAddr::V6(src_ip),
                    src_port,
                    SocketAddr::new(IpAddr::V6(target_ip), dst_port),
                    &l4[8..udp_len],
                );
            }
            IPPROTO_ICMPV6 if l4.len() >= 8 => {
                // Local ICMPv6 Echo Request (type 128) to gateway/DNS
                if l4[0] == 128
                    && (dst_ip == GW_IPV6_LL || dst_ip == GW_IPV6_ULA || dst_ip == DNS_IPV6_ULA)
                {
                    let mut reply = l4.to_vec();
                    reply[0] = 129; // Echo Reply
                    if let Some(pkt) =
                        build_ipv6_icmp_frame(GW_MAC, self.guest_mac, dst_ip, src_ip, 64, &reply)
                    {
                        self.dev.tx_sink.send_frame(&pkt);
                    }
                }
            }
            _ => {}
        }
    }

    // -----------------------------------------------------------------------
    // TCP Transparent Proxy + HostFwd + GuestFwd
    // -----------------------------------------------------------------------

    fn feed_tcp_into_smoltcp(&mut self, frame: &[u8]) {
        self.dev.push_ingress(frame);
        let now = self.smol_now();
        let _ = self.iface.poll_ingress_single(now, &mut self.dev, &mut self.sockets);
    }

    fn handle_guest_tcp_frame(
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

    fn accept_hostfwd_tcp(&mut self, idx: usize) {
        let Some((listen_fd, guest_port)) =
            self.hostfwd_tcp.get(idx).map(|l| (l.fd.as_raw_fd(), l.guest_port))
        else {
            return;
        };

        loop {
            // SAFETY: null sockaddr/len is valid for `accept`.
            let raw = unsafe {
                libc::accept(listen_fd, std::ptr::null_mut(), std::ptr::null_mut())
            };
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

    fn handle_tcp_host_event(&mut self, id: usize, filter: i16, _flags: u16) {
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

    fn pump_all_tcp_conns(&mut self) -> bool {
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

    fn reap_closed_tcp(&mut self) {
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

    // -----------------------------------------------------------------------
    // DNS Proxy (UDP & TCP)
    // -----------------------------------------------------------------------

    fn refresh_upstream_dns(&mut self) {
        if self.last_dns_refresh.elapsed() >= DNS_REFRESH_INTERVAL {
            self.last_dns_refresh = Instant::now();
            self.upstream_dns = discover_upstream_dns();
        }
    }

    fn upstream_dns_tcp_target(&mut self) -> Option<TcpTarget> {
        self.refresh_upstream_dns();
        self.upstream_dns.first().map(|sa| match sa.ip() {
            IpAddr::V4(v4) => TcpTarget::V4(v4, sa.port()),
            IpAddr::V6(v6) => TcpTarget::V6(v6, sa.port()),
        })
    }

    fn handle_dns_udp_query(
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
            if let Some(oldest_id) = self
                .dns_pending
                .values()
                .min_by_key(|e| e.created)
                .map(|e| e.id)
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
            DnsUdpEntry {
                id,
                fd,
                guest_ip,
                guest_port,
                is_ipv6: guest_is_ipv6,
                created: Instant::now(),
            },
        );
    }

    fn read_dns_udp(&mut self, id: usize) {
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

    fn forward_guest_udp(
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
                && let Some(oldest_id) = self
                    .udp_by_id
                    .values()
                    .min_by_key(|e| e.last_used)
                    .map(|e| e.id)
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
            if self
                .kq
                .add_read(sock_fd.as_raw_fd(), make_tag(TAG_UDP_NAT, id))
                .is_err()
            {
                return;
            }
            let raw = sock_fd.as_raw_fd();
            self.udp_by_key.insert(key, id);
            self.udp_by_id.insert(
                id,
                UdpNatEntry {
                    id,
                    key,
                    fd: sock_fd,
                    is_ipv6,
                    last_used: Instant::now(),
                },
            );
            raw
        };

        if sendto_addr(fd, payload, target).is_ok() {
            self.stats.udp_packets_nat.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn read_udp_nat(&mut self, id: usize) {
        let Some((fd, key, is_ipv6)) = self
            .udp_by_id
            .get_mut(&id)
            .map(|e| {
                e.last_used = Instant::now();
                (e.fd.as_raw_fd(), e.key, e.is_ipv6)
            })
        else {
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

    fn read_hostfwd_udp(&mut self, idx: usize) {
        let Some((fd, guest_port)) =
            self.hostfwd_udp.get(idx).map(|u| (u.fd.as_raw_fd(), u.guest_port))
        else {
            return;
        };

        for _ in 0..32 {
            let Some((len, peer)) = recvfrom_addr(fd, &mut self.dgram_scratch) else {
                break;
            };
            let gw_port = {
                let u = &mut self.hostfwd_udp[idx];
                if let Some((&existing_port, _)) = u.sessions.iter().find(|(_, (sa, _))| *sa == peer)
                {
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

    fn try_send_hostfwd_udp_reply(&mut self, dst_port: u16, payload: &[u8]) -> bool {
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

    fn forward_guest_icmp_v4(&mut self, src_ip: Ipv4Addr, dst_ip: Ipv4Addr, icmp_pkt: &[u8]) {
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
                && let Some(oldest_id) = self
                    .icmp_by_id
                    .values()
                    .min_by_key(|e| e.last_used)
                    .map(|e| e.id)
                && let Some(old) = self.icmp_by_id.remove(&oldest_id)
            {
                self.kq.delete_read(old.fd.as_raw_fd());
                self.icmp_by_key.remove(&(old.guest_ip, old.orig_ident));
            }

            let Ok(sock_fd) = open_icmp_v4_dgram() else {
                return;
            };
            let id = self.alloc_id();
            if self
                .kq
                .add_read(sock_fd.as_raw_fd(), make_tag(TAG_ICMP_PING, id))
                .is_err()
            {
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
                    orig_ident,
                    last_used: Instant::now(),
                },
            );
            raw
        };

        let _ = sendto_addr(fd, icmp_pkt, SocketAddr::new(IpAddr::V4(dst_ip), 0));
    }

    fn read_icmp_ping(&mut self, id: usize) {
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
        if let Some(frame) = build_ipv4_icmp_frame(
            GW_MAC,
            self.guest_mac,
            *peer_v4.ip(),
            guest_ip,
            self.ip_id,
            0,
            &reply,
        ) {
            self.dev.tx_sink.send_frame(&frame);
        }
    }

    fn reap_expired_dgrams(&mut self) {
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
            u.sessions
                .retain(|_, (_, last)| now.duration_since(*last) < UDP_IDLE_TIMEOUT);
        }
    }
}

// ---------------------------------------------------------------------------
// smoltcp Interface & Socket Construction Helpers
// ---------------------------------------------------------------------------

fn build_smoltcp_iface(dev: &mut SmolShmDevice, now: SmolInstant) -> Interface {
    let mut cfg = IfaceConfig::new(HardwareAddress::Ethernet(GW_MAC));
    // Non-constant seed per boot to avoid TCP ISN reuse across VM restarts.
    cfg.random_seed = (std::process::id() as u64)
        .wrapping_mul(0x9e37_79b9_7f4a_7c15)
        ^ (std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(1, |d| d.as_nanos() as u64));

    let mut iface = Interface::new(cfg, dev, now);
    iface.set_any_ip(true);
    iface.update_ip_addrs(|addrs| {
        let _ = addrs.push(IpCidr::new(IpAddress::Ipv4(GW_IPV4), 24));
        let _ = addrs.push(IpCidr::new(IpAddress::Ipv6(GW_IPV6_LL), 64));
        let _ = addrs.push(IpCidr::new(IpAddress::Ipv6(GW_IPV6_ULA), 64));
    });
    iface
}

fn new_smoltcp_tcp_socket(buf_size: usize) -> tcp::Socket<'static> {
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
fn ip_addr_to_smol(ip: IpAddr) -> IpAddress {
    match ip {
        IpAddr::V4(v4) => IpAddress::Ipv4(v4),
        IpAddr::V6(v6) => IpAddress::Ipv6(v6),
    }
}

// ---------------------------------------------------------------------------
// Unprivileged Non-Blocking macOS BSD Socket Helpers
// ---------------------------------------------------------------------------

fn configure_tcp_stream_fd(fd: RawFd) -> io::Result<()> {
    set_cloexec(fd)?;
    set_nonblock(fd)?;
    set_nosigpipe(fd)?;
    let one: libc::c_int = 1;
    // SAFETY: `fd` is a valid TCP socket; `one` is a valid `c_int`.
    unsafe {
        let _ = libc::setsockopt(
            fd,
            libc::IPPROTO_TCP,
            libc::TCP_NODELAY,
            (&one as *const libc::c_int).cast(),
            size_of::<libc::c_int>() as libc::socklen_t,
        );
        let _ = libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_SNDBUF,
            (&HOST_SOCK_BUF_BYTES as *const libc::c_int).cast(),
            size_of::<libc::c_int>() as libc::socklen_t,
        );
        let _ = libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_RCVBUF,
            (&HOST_SOCK_BUF_BYTES as *const libc::c_int).cast(),
            size_of::<libc::c_int>() as libc::socklen_t,
        );
    }
    Ok(())
}

fn open_tcp_client(target: TcpTarget) -> io::Result<(OwnedFd, bool)> {
    match target {
        TcpTarget::V4(ip, port) => {
            // SAFETY: creating an AF_INET SOCK_STREAM socket.
            let raw = unsafe { libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0) };
            if raw < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: `raw` was just returned by `socket`.
            let fd = unsafe { OwnedFd::from_raw_fd(raw) };
            configure_tcp_stream_fd(fd.as_raw_fd())?;

            // SAFETY: zeroed sockaddr_in is valid.
            let mut sa: libc::sockaddr_in = unsafe { std::mem::zeroed() };
            sa.sin_len = size_of::<libc::sockaddr_in>() as u8;
            sa.sin_family = libc::AF_INET as libc::sa_family_t;
            sa.sin_port = port.to_be();
            sa.sin_addr = libc::in_addr { s_addr: u32::from_ne_bytes(ip.octets()) };

            // SAFETY: `sa` is initialized for `sizeof(sockaddr_in)` bytes.
            let rc = unsafe {
                libc::connect(
                    fd.as_raw_fd(),
                    (&sa as *const libc::sockaddr_in).cast(),
                    size_of::<libc::sockaddr_in>() as libc::socklen_t,
                )
            };
            if rc == 0 {
                Ok((fd, false))
            } else {
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::EINPROGRESS) {
                    Ok((fd, true))
                } else {
                    Err(err)
                }
            }
        }
        TcpTarget::V6(ip, port) => {
            // SAFETY: creating an AF_INET6 SOCK_STREAM socket.
            let raw = unsafe { libc::socket(libc::AF_INET6, libc::SOCK_STREAM, 0) };
            if raw < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: `raw` was just returned by `socket`.
            let fd = unsafe { OwnedFd::from_raw_fd(raw) };
            configure_tcp_stream_fd(fd.as_raw_fd())?;

            // SAFETY: zeroed sockaddr_in6 is valid.
            let mut sa: libc::sockaddr_in6 = unsafe { std::mem::zeroed() };
            sa.sin6_len = size_of::<libc::sockaddr_in6>() as u8;
            sa.sin6_family = libc::AF_INET6 as libc::sa_family_t;
            sa.sin6_port = port.to_be();
            sa.sin6_addr = libc::in6_addr { s6_addr: ip.octets() };

            // SAFETY: `sa` is initialized for `sizeof(sockaddr_in6)` bytes.
            let rc = unsafe {
                libc::connect(
                    fd.as_raw_fd(),
                    (&sa as *const libc::sockaddr_in6).cast(),
                    size_of::<libc::sockaddr_in6>() as libc::socklen_t,
                )
            };
            if rc == 0 {
                Ok((fd, false))
            } else {
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::EINPROGRESS) {
                    Ok((fd, true))
                } else {
                    Err(err)
                }
            }
        }
        TcpTarget::Unix(path) => open_unix_client(&path),
    }
}

fn open_unix_client(path: &Path) -> io::Result<(OwnedFd, bool)> {
    let _ = c_path(path)?; // validate no interior NUL
    let bytes = path.as_os_str().as_bytes();
    // SAFETY: zeroed sockaddr_un is valid.
    let mut sa: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    if bytes.is_empty() || bytes.len() >= sa.sun_path.len() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "unix path length invalid"));
    }

    // SAFETY: creating an AF_UNIX SOCK_STREAM socket.
    let raw = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `raw` was just returned by `socket`.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    set_cloexec(fd.as_raw_fd())?;
    set_nonblock(fd.as_raw_fd())?;
    set_nosigpipe(fd.as_raw_fd())?;

    sa.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (dst, &src) in sa.sun_path.iter_mut().zip(bytes.iter()) {
        *dst = src as libc::c_char;
    }
    let addr_len = (std::mem::offset_of!(libc::sockaddr_un, sun_path) + bytes.len() + 1)
        as libc::socklen_t;
    sa.sun_len = addr_len as u8;

    // SAFETY: `sa` is valid for `addr_len` bytes.
    let rc = unsafe {
        libc::connect(fd.as_raw_fd(), (&sa as *const libc::sockaddr_un).cast(), addr_len)
    };
    if rc == 0 {
        Ok((fd, false))
    } else {
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EINPROGRESS) {
            Ok((fd, true))
        } else {
            Err(err)
        }
    }
}

fn open_tcp_listener(host_port: u16) -> io::Result<(OwnedFd, u16)> {
    // SAFETY: creating an AF_INET SOCK_STREAM listener.
    let raw = unsafe { libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0) };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `raw` was returned by `socket`.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    set_cloexec(fd.as_raw_fd())?;
    set_nonblock(fd.as_raw_fd())?;
    set_nosigpipe(fd.as_raw_fd())?;

    let one: libc::c_int = 1;
    // SAFETY: `one` is a valid `c_int`.
    unsafe {
        let _ = libc::setsockopt(
            fd.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_REUSEADDR,
            (&one as *const libc::c_int).cast(),
            size_of::<libc::c_int>() as libc::socklen_t,
        );
    }

    // SAFETY: zeroed sockaddr_in is valid.
    let mut sa: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    sa.sin_len = size_of::<libc::sockaddr_in>() as u8;
    sa.sin_family = libc::AF_INET as libc::sa_family_t;
    sa.sin_port = host_port.to_be();
    sa.sin_addr = libc::in_addr { s_addr: u32::from_ne_bytes(Ipv4Addr::LOCALHOST.octets()) };

    // SAFETY: `sa` is initialized for `sizeof(sockaddr_in)` bytes.
    if unsafe {
        libc::bind(
            fd.as_raw_fd(),
            (&sa as *const libc::sockaddr_in).cast(),
            size_of::<libc::sockaddr_in>() as libc::socklen_t,
        )
    } < 0
    {
        return Err(io::Error::last_os_error());
    }

    // SAFETY: `fd` is a bound TCP socket.
    if unsafe { libc::listen(fd.as_raw_fd(), 128) } < 0 {
        return Err(io::Error::last_os_error());
    }

    let mut bound: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    let mut len = size_of::<libc::sockaddr_in>() as libc::socklen_t;
    // SAFETY: `bound` is writable for `len` bytes.
    if unsafe {
        libc::getsockname(fd.as_raw_fd(), (&mut bound as *mut libc::sockaddr_in).cast(), &mut len)
    } < 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok((fd, u16::from_be(bound.sin_port)))
}

fn open_udp_bound(host_port: u16) -> io::Result<(OwnedFd, u16)> {
    // SAFETY: creating an AF_INET SOCK_DGRAM socket.
    let raw = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM, 0) };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `raw` was returned by `socket`.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    set_cloexec(fd.as_raw_fd())?;
    set_nonblock(fd.as_raw_fd())?;

    let one: libc::c_int = 1;
    // SAFETY: `one` is a valid `c_int`.
    unsafe {
        let _ = libc::setsockopt(
            fd.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_REUSEADDR,
            (&one as *const libc::c_int).cast(),
            size_of::<libc::c_int>() as libc::socklen_t,
        );
    }

    // SAFETY: zeroed sockaddr_in is valid.
    let mut sa: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    sa.sin_len = size_of::<libc::sockaddr_in>() as u8;
    sa.sin_family = libc::AF_INET as libc::sa_family_t;
    sa.sin_port = host_port.to_be();
    sa.sin_addr = libc::in_addr { s_addr: u32::from_ne_bytes(Ipv4Addr::LOCALHOST.octets()) };

    // SAFETY: `sa` is initialized for `sizeof(sockaddr_in)` bytes.
    if unsafe {
        libc::bind(
            fd.as_raw_fd(),
            (&sa as *const libc::sockaddr_in).cast(),
            size_of::<libc::sockaddr_in>() as libc::socklen_t,
        )
    } < 0
    {
        return Err(io::Error::last_os_error());
    }

    let mut bound: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    let mut len = size_of::<libc::sockaddr_in>() as libc::socklen_t;
    // SAFETY: `bound` is writable for `len` bytes.
    if unsafe {
        libc::getsockname(fd.as_raw_fd(), (&mut bound as *mut libc::sockaddr_in).cast(), &mut len)
    } < 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok((fd, u16::from_be(bound.sin_port)))
}

fn open_udp_client(ipv6: bool) -> io::Result<OwnedFd> {
    let domain = if ipv6 { libc::AF_INET6 } else { libc::AF_INET };
    // SAFETY: creating a UDP socket.
    let raw = unsafe { libc::socket(domain, libc::SOCK_DGRAM, 0) };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `raw` was returned by `socket`.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    set_cloexec(fd.as_raw_fd())?;
    set_nonblock(fd.as_raw_fd())?;
    Ok(fd)
}

fn open_icmp_v4_dgram() -> io::Result<OwnedFd> {
    // macOS supports unprivileged SOCK_DGRAM IPPROTO_ICMP sockets without root/entitlements.
    // SAFETY: creating an unprivileged ICMP datagram socket.
    let raw = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM, libc::IPPROTO_ICMP) };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `raw` was returned by `socket`.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    set_cloexec(fd.as_raw_fd())?;
    set_nonblock(fd.as_raw_fd())?;
    Ok(fd)
}

fn sendto_addr(fd: RawFd, data: &[u8], addr: SocketAddr) -> io::Result<usize> {
    let rc = match addr {
        SocketAddr::V4(v4) => {
            // SAFETY: zeroed sockaddr_in is valid.
            let mut sa: libc::sockaddr_in = unsafe { std::mem::zeroed() };
            sa.sin_len = size_of::<libc::sockaddr_in>() as u8;
            sa.sin_family = libc::AF_INET as libc::sa_family_t;
            sa.sin_port = v4.port().to_be();
            sa.sin_addr = libc::in_addr { s_addr: u32::from_ne_bytes(v4.ip().octets()) };
            // SAFETY: `data` and `sa` are valid.
            unsafe {
                libc::sendto(
                    fd,
                    data.as_ptr().cast(),
                    data.len(),
                    0,
                    (&sa as *const libc::sockaddr_in).cast(),
                    size_of::<libc::sockaddr_in>() as libc::socklen_t,
                )
            }
        }
        SocketAddr::V6(v6) => {
            // SAFETY: zeroed sockaddr_in6 is valid.
            let mut sa: libc::sockaddr_in6 = unsafe { std::mem::zeroed() };
            sa.sin6_len = size_of::<libc::sockaddr_in6>() as u8;
            sa.sin6_family = libc::AF_INET6 as libc::sa_family_t;
            sa.sin6_port = v6.port().to_be();
            sa.sin6_addr = libc::in6_addr { s6_addr: v6.ip().octets() };
            // SAFETY: `data` and `sa` are valid.
            unsafe {
                libc::sendto(
                    fd,
                    data.as_ptr().cast(),
                    data.len(),
                    0,
                    (&sa as *const libc::sockaddr_in6).cast(),
                    size_of::<libc::sockaddr_in6>() as libc::socklen_t,
                )
            }
        }
    };
    if rc < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(rc as usize)
    }
}

fn recvfrom_addr(fd: RawFd, buf: &mut [u8]) -> Option<(usize, SocketAddr)> {
    // SAFETY: zeroed sockaddr_storage is valid output buffer for `recvfrom`.
    let mut storage: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    let mut slen = size_of::<libc::sockaddr_storage>() as libc::socklen_t;
    loop {
        // SAFETY: `buf` and `storage` are valid writable buffers.
        let n = unsafe {
            libc::recvfrom(
                fd,
                buf.as_mut_ptr().cast(),
                buf.len(),
                0,
                (&mut storage as *mut libc::sockaddr_storage).cast(),
                &mut slen,
            )
        };
        if n < 0 {
            if io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return None;
        }
        let sa = match i32::from(storage.ss_family) {
            libc::AF_INET => {
                // SAFETY: `ss_family == AF_INET`, storage holds a valid `sockaddr_in`.
                let sin = unsafe { &*(&storage as *const libc::sockaddr_storage).cast::<libc::sockaddr_in>() };
                let ip = Ipv4Addr::from(sin.sin_addr.s_addr.to_ne_bytes());
                SocketAddr::new(IpAddr::V4(ip), u16::from_be(sin.sin_port))
            }
            libc::AF_INET6 => {
                // SAFETY: `ss_family == AF_INET6`, storage holds a valid `sockaddr_in6`.
                let sin6 = unsafe { &*(&storage as *const libc::sockaddr_storage).cast::<libc::sockaddr_in6>() };
                let ip = Ipv6Addr::from(sin6.sin6_addr.s6_addr);
                SocketAddr::new(IpAddr::V6(ip), u16::from_be(sin6.sin6_port))
            }
            _ => return None,
        };
        return Some((n as usize, sa));
    }
}
