// SPDX-License-Identifier: GPL-2.0-or-later
//! Modern VirtIO 1.0 Network device (`virtio-net-pci`, `1af4:1041`) powered by
//! `smoltcp 0.14` and a quiescent `kqueue` BSD socket proxy (0 idle wakeups/s).
//!
//! Virtual subnet (`10.0.2.0/24`):
//! - Guest IP: `10.0.2.15` (assigned via built-in DHCPv4 server)
//! - Gateway IP: `10.0.2.2` (ARP, DHCPv4, ICMPv4 Echo, `hostfwd` peer)
//! - DNS IP: `10.0.2.3` (UDP DNS proxy forwarding to host `/etc/resolv.conf`)
//! - `host_loopback = false` by default: drops guest frames to `127.0.0.0/8`, `0.0.0.0/8`,
//!   `::1`, `::`, IPv4-mapped loopback, and blocks outbound NAT to `10.0.2.2`.

use std::collections::{HashMap, VecDeque};
use std::io::{self, ErrorKind, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream, UdpSocket};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use smoltcp::iface::{Config as IfaceConfig, Interface, SocketHandle, SocketSet};
use smoltcp::phy::{ChecksumCapabilities, Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::socket::tcp::{self, Socket as TcpSocket, State as TcpState};
use smoltcp::time::Instant as SmolInstant;
use smoltcp::wire::{
    ArpOperation, ArpPacket, ArpRepr, DhcpMessageType, DhcpOption, DhcpPacket, DhcpRepr,
    EthernetAddress, EthernetFrame, EthernetProtocol, EthernetRepr, HardwareAddress,
    Icmpv4Packet, Icmpv4Repr, IpAddress, IpCidr, IpEndpoint, IpListenEndpoint, IpProtocol,
    Ipv4Address, Ipv4Packet, Ipv4Repr, TcpPacket, UdpPacket, UdpRepr,
};

use crate::mem::GuestMemory;
use crate::virtio::VIRTIO_COMMON_FEATURES;
use crate::virtio::pci::{VirtioActivateContext, VirtioDevice, VirtioInterrupt};
use crate::virtio::queue::Virtqueue;

const VIRTIO_ID_NET: u16 = 1;
const PCI_CLASS_NET_ETHERNET: u32 = 0x02_00_00;

// VirtIO-Net feature bits (VirtIO 1.0 spec 5.1.3).
const VIRTIO_NET_F_MTU: u64 = 1 << 3;
const VIRTIO_NET_F_MAC: u64 = 1 << 5;
const VIRTIO_NET_F_STATUS: u64 = 1 << 16;

const VIRTIO_NET_S_LINK_UP: u16 = 1;
/// Modern VirtIO 1.0 `struct virtio_net_hdr_v1` is always 12 bytes.
pub const VIRTIO_NET_HDR_LEN: usize = 12;
const NET_QUEUE_SIZE: u16 = 256;

/// Default virtual LAN addresses matching QEMU user-mode networking.
pub const GUEST_IP: Ipv4Address = Ipv4Address::new(10, 0, 2, 15);
pub const GATEWAY_IP: Ipv4Address = Ipv4Address::new(10, 0, 2, 2);
pub const DNS_IP: Ipv4Address = Ipv4Address::new(10, 0, 2, 3);
pub const SUBNET_MASK: Ipv4Address = Ipv4Address::new(255, 255, 255, 0);
pub const GATEWAY_MAC: EthernetAddress = EthernetAddress([0x52, 0x55, 0x0a, 0x00, 0x02, 0x02]);
pub const DEFAULT_GUEST_MAC: [u8; 6] = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];

const TCP_BUF_SIZE: usize = 65_536;
const UDP_NAT_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const DNS_IDLE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_TCP_CONNS: usize = 256;
const MAX_UDP_FLOWS: usize = 256;

/// Inbound TCP port forward rule (`127.0.0.1:<host_port> -> 10.0.2.15:<guest_port>`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct HostFwd {
    pub host_port: u16,
    pub guest_port: u16,
}

impl HostFwd {
    /// Parse `--hostfwd tcp:<host_port>:<guest_port>`.
    pub fn parse(spec: &str) -> Result<Self, String> {
        let parts: Vec<&str> = spec.split(':').collect();
        match parts.as_slice() {
            ["tcp", host_s, guest_s] => {
                let host_port = host_s
                    .parse::<u16>()
                    .map_err(|_| format!("invalid hostfwd host port '{host_s}'"))?;
                let guest_port = guest_s
                    .parse::<u16>()
                    .map_err(|_| format!("invalid hostfwd guest port '{guest_s}'"))?;
                Ok(Self { host_port, guest_port })
            }
            _ => Err(format!("invalid --hostfwd '{spec}' (expected tcp:<host_port>:<guest_port>)")),
        }
    }
}

/// Configuration for [`VirtioNetDevice`] and [`NetStack`].
#[derive(Clone, Debug)]
pub struct VirtioNetConfig {
    pub mac: [u8; 6],
    pub mtu: u16,
    pub host_loopback: bool,
    pub hostfwds: Vec<HostFwd>,
}

impl Default for VirtioNetConfig {
    fn default() -> Self {
        Self {
            mac: DEFAULT_GUEST_MAC,
            mtu: 1500,
            host_loopback: false,
            hostfwds: Vec::new(),
        }
    }
}

/// Parse a `xx:xx:xx:xx:xx:xx` MAC address string.
pub fn parse_mac(s: &str) -> Result<[u8; 6], String> {
    let parts: Vec<&str> = s.split(':').collect();
    if parts.len() != 6 {
        return Err(format!("invalid MAC address '{s}' (expected xx:xx:xx:xx:xx:xx)"));
    }
    let mut mac = [0u8; 6];
    for (dst, part) in mac.iter_mut().zip(parts) {
        *dst = u8::from_str_radix(part, 16)
            .map_err(|_| format!("invalid hex octet '{part}' in MAC address '{s}'"))?;
    }
    // Reject multicast / all-zero MACs.
    if (mac[0] & 1) != 0 || mac == [0; 6] {
        return Err(format!("MAC address '{s}' must be unicast and non-zero"));
    }
    Ok(mac)
}

/// Returns `true` if `frame` targets a host loopback or unspecified address
/// (`127.0.0.0/8`, `0.0.0.0/8`, `::`, `::1`, or IPv4-mapped loopback), matching
/// `qemu/mac/patches/0007-host-loopback.patch`.
pub fn frame_targets_host_loopback(frame: &[u8]) -> bool {
    const IPV4_MAPPED_PREFIX: [u8; 12] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff];
    if frame.len() < 14 {
        return false;
    }
    let ethertype = u16::from_be_bytes([frame[12], frame[13]]);
    match ethertype {
        0x0800 => {
            if frame.len() < 34 {
                return false;
            }
            let dst = &frame[30..34];
            dst[0] == 127 || dst[0] == 0
        }
        0x86dd => {
            if frame.len() < 54 {
                return false;
            }
            let dst = &frame[38..54];
            if dst[..12] == IPV4_MAPPED_PREFIX {
                return dst[12] == 127 || dst[12] == 0;
            }
            dst[..15].iter().all(|&b| b == 0) && (dst[15] == 0 || dst[15] == 1)
        }
        _ => false,
    }
}

/// Read the first IPv4 nameserver from `/etc/resolv.conf` (fallback `1.1.1.1:53`).
fn resolve_host_dns_server() -> SocketAddrV4 {
    if let Ok(content) = std::fs::read_to_string("/etc/resolv.conf") {
        for line in content.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("nameserver")
                && let Some(tok) = rest.split_whitespace().next()
                && let Ok(ip) = tok.parse::<Ipv4Addr>()
                && !ip.is_unspecified()
            {
                return SocketAddrV4::new(ip, 53);
            }
        }
    }
    SocketAddrV4::new(Ipv4Addr::new(1, 1, 1, 1), 53)
}

// ---------------------------------------------------------------------------
// smoltcp Virtual Ethernet Phy
// ---------------------------------------------------------------------------

struct VirtioPhy {
    mtu: usize,
    rx_from_guest: VecDeque<Vec<u8>>,
    tx_to_guest: VecDeque<Vec<u8>>,
}

impl VirtioPhy {
    fn new(mtu: u16) -> Self {
        Self {
            mtu: usize::from(mtu) + 14,
            rx_from_guest: VecDeque::with_capacity(64),
            tx_to_guest: VecDeque::with_capacity(64),
        }
    }
}

struct VecRxToken(Vec<u8>);

impl RxToken for VecRxToken {
    fn consume<R, F>(self, f: F) -> R
    where
        F: FnOnce(&[u8]) -> R,
    {
        f(&self.0)
    }
}

struct VecTxToken<'a>(&'a mut VecDeque<Vec<u8>>);

impl TxToken for VecTxToken<'_> {
    fn consume<R, F>(self, len: usize, f: F) -> R
    where
        F: FnOnce(&mut [u8]) -> R,
    {
        let mut buf = vec![0u8; len];
        let res = f(&mut buf);
        self.0.push_back(buf);
        res
    }
}

impl Device for VirtioPhy {
    type RxToken<'a> = VecRxToken;
    type TxToken<'a> = VecTxToken<'a>;

    fn receive(&mut self, _timestamp: SmolInstant) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        let pkt = self.rx_from_guest.pop_front()?;
        Some((VecRxToken(pkt), VecTxToken(&mut self.tx_to_guest)))
    }

    fn transmit(&mut self, _timestamp: SmolInstant) -> Option<Self::TxToken<'_>> {
        Some(VecTxToken(&mut self.tx_to_guest))
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ethernet;
        caps.max_transmission_unit = self.mtu;
        caps
    }
}

// ---------------------------------------------------------------------------
// kqueue Helpers (macOS)
// ---------------------------------------------------------------------------

struct KqueueFd(OwnedFd);

impl KqueueFd {
    fn new() -> io::Result<Self> {
        // SAFETY: `kqueue()` takes no pointers and returns a new fd or -1.
        let fd = unsafe { libc::kqueue() };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `fd` is a newly created kqueue descriptor.
        let owned = unsafe { OwnedFd::from_raw_fd(fd) };
        let _ = unsafe { libc::fcntl(owned.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
        Ok(Self(owned))
    }

    fn raw(&self) -> RawFd {
        self.0.as_raw_fd()
    }

    fn add(&self, fd: RawFd, filter: i16, flags: u16) {
        let ev = libc::kevent {
            ident: fd as usize,
            filter,
            flags: libc::EV_ADD | flags,
            fflags: 0,
            data: 0,
            udata: core::ptr::null_mut(),
        };
        // SAFETY: single valid kevent entry, no output buffer.
        unsafe {
            libc::kevent(self.raw(), &ev, 1, core::ptr::null_mut(), 0, core::ptr::null());
        }
    }

    fn del(&self, fd: RawFd, filter: i16) {
        let ev = libc::kevent {
            ident: fd as usize,
            filter,
            flags: libc::EV_DELETE,
            fflags: 0,
            data: 0,
            udata: core::ptr::null_mut(),
        };
        // SAFETY: single valid kevent delete entry.
        unsafe {
            libc::kevent(self.raw(), &ev, 1, core::ptr::null_mut(), 0, core::ptr::null());
        }
    }

    fn wait(&self, events: &mut [libc::kevent], timeout: Option<Duration>) -> usize {
        let ts = timeout.map(|d| libc::timespec {
            tv_sec: d.as_secs() as libc::time_t,
            tv_nsec: d.subsec_nanos() as libc::c_long,
        });
        let ts_ptr = match &ts {
            Some(t) => t as *const libc::timespec,
            None => core::ptr::null(),
        };
        // SAFETY: `events` is a valid writable array and `ts_ptr` is either NULL or a valid timespec.
        let n = unsafe {
            libc::kevent(
                self.raw(),
                core::ptr::null(),
                0,
                events.as_mut_ptr(),
                events.len() as libc::c_int,
                ts_ptr,
            )
        };
        if n < 0 { 0 } else { n as usize }
    }
}

struct WakePipe {
    read_fd: OwnedFd,
    write_fd: OwnedFd,
    notified: AtomicBool,
}

impl WakePipe {
    fn new() -> io::Result<Self> {
        let mut fds = [0 as libc::c_int; 2];
        // SAFETY: `fds` is a valid 2-int array.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: both fds were returned by `pipe()`.
        let read_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        let write_fd = unsafe { OwnedFd::from_raw_fd(fds[1]) };
        for fd in [read_fd.as_raw_fd(), write_fd.as_raw_fd()] {
            unsafe {
                let flags = libc::fcntl(fd, libc::F_GETFL);
                libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
                libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            }
        }
        Ok(Self { read_fd, write_fd, notified: AtomicBool::new(false) })
    }

    fn read_raw(&self) -> RawFd {
        self.read_fd.as_raw_fd()
    }

    fn wake(&self) {
        if !self.notified.swap(true, Ordering::AcqRel) {
            let byte = [1u8; 1];
            // SAFETY: non-blocking write of 1 byte to owned pipe end.
            let _ = unsafe { libc::write(self.write_fd.as_raw_fd(), byte.as_ptr().cast(), 1) };
        }
    }

    fn drain(&self) {
        self.notified.store(false, Ordering::Release);
        let mut buf = [0u8; 64];
        loop {
            // SAFETY: non-blocking read into valid stack buffer.
            let n = unsafe { libc::read(self.read_fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                break;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Core NAT + DHCP + ARP + DNS + hostfwd Network Stack (directly testable)
// ---------------------------------------------------------------------------

struct TcpProxy {
    handle: SocketHandle,
    host: TcpStream,
    host_fd: RawFd,
    connecting: bool,
    host_eof: bool,
    guest_eof: bool,
    read_interest: bool,
    write_interest: bool,
}

struct UdpFlow {
    sock: UdpSocket,
    guest_port: u16,
    remote_ip: Ipv4Address,
    remote_port: u16,
    is_dns: bool,
    last_active: Instant,
}

struct HostFwdListener {
    listener: TcpListener,
    bound_port: u16,
    guest_port: u16,
}

/// Complete user-mode NAT/DHCP/ARP/ICMP/DNS/`hostfwd` Ethernet stack powered by `smoltcp 0.14`.
pub struct NetStack {
    cfg: VirtioNetConfig,
    guest_mac: EthernetAddress,
    start: Instant,
    phy: VirtioPhy,
    iface: Interface,
    sockets: SocketSet<'static>,
    kq: KqueueFd,
    listeners: Vec<HostFwdListener>,
    tcp_proxies: Vec<TcpProxy>,
    udp_flows: HashMap<(u16, Ipv4Address, u16), UdpFlow>,
    dns_server: SocketAddrV4,
    next_ephemeral_port: u16,
    ipv4_id: u16,
}

impl NetStack {
    /// Construct a new virtual Ethernet stack and bind any configured `hostfwd` TCP listeners.
    pub fn new(cfg: VirtioNetConfig) -> io::Result<Self> {
        let start = Instant::now();
        let mut phy = VirtioPhy::new(cfg.mtu);
        let mut iface_cfg = IfaceConfig::new(HardwareAddress::Ethernet(GATEWAY_MAC));
        iface_cfg.random_seed = 0x5258_4b42_0000_0001;
        let mut iface = Interface::new(iface_cfg, &mut phy, SmolInstant::from_millis(0));
        iface.update_ip_addrs(|addrs| {
            let _ = addrs.push(IpCidr::new(IpAddress::Ipv4(GATEWAY_IP), 24));
            let _ = addrs.push(IpCidr::new(IpAddress::Ipv4(DNS_IP), 24));
        });
        iface.set_any_ip(true);

        let kq = KqueueFd::new()?;
        let mut listeners = Vec::with_capacity(cfg.hostfwds.len());
        for fwd in &cfg.hostfwds {
            let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, fwd.host_port))?;
            listener.set_nonblocking(true)?;
            let bound_port = listener.local_addr()?.port();
            kq.add(listener.as_raw_fd(), libc::EVFILT_READ, 0);
            listeners.push(HostFwdListener { listener, bound_port, guest_port: fwd.guest_port });
        }

        let guest_mac = EthernetAddress(cfg.mac);
        let mut stack = Self {
            cfg,
            guest_mac,
            start,
            phy,
            iface,
            sockets: SocketSet::new(Vec::new()),
            kq,
            listeners,
            tcp_proxies: Vec::new(),
            udp_flows: HashMap::new(),
            dns_server: resolve_host_dns_server(),
            next_ephemeral_port: 40_000,
            ipv4_id: 1,
        };
        // Pre-warm smoltcp's ARP neighbor cache with (GUEST_IP -> configured guest MAC)
        // so inbound `hostfwd` SYNs can be sent immediately without waiting for an ARP roundtrip.
        stack.seed_guest_neighbor(guest_mac);
        Ok(stack)
    }

    /// Return the actual bound host TCP ports for configured `hostfwd` listeners (useful when port=0).
    pub fn hostfwd_bound_ports(&self) -> Vec<(u16, u16)> {
        self.listeners.iter().map(|l| (l.bound_port, l.guest_port)).collect()
    }

    /// Raw kqueue descriptor for external wake registration.
    pub fn kq_raw(&self) -> RawFd {
        self.kq.raw()
    }

    fn now_smol(&self) -> SmolInstant {
        SmolInstant::from_millis(self.start.elapsed().as_millis() as i64)
    }

    fn alloc_ephemeral_port(&mut self) -> u16 {
        let p = self.next_ephemeral_port;
        self.next_ephemeral_port = if p >= 60_000 { 40_000 } else { p + 1 };
        p
    }

    fn next_ip_id(&mut self) -> u16 {
        let id = self.ipv4_id;
        self.ipv4_id = self.ipv4_id.wrapping_add(1);
        id
    }

    fn seed_guest_neighbor(&mut self, mac: EthernetAddress) {
        let arp = ArpRepr::EthernetIpv4 {
            operation: ArpOperation::Reply,
            source_hardware_addr: mac,
            source_protocol_addr: GUEST_IP,
            target_hardware_addr: GATEWAY_MAC,
            target_protocol_addr: GATEWAY_IP,
        };
        let mut frame = vec![0u8; EthernetFrame::<&[u8]>::buffer_len(arp.buffer_len())];
        let mut eth = EthernetFrame::new_unchecked(&mut frame);
        eth.set_dst_addr(GATEWAY_MAC);
        eth.set_src_addr(mac);
        eth.set_ethertype(EthernetProtocol::Arp);
        let mut pkt = ArpPacket::new_unchecked(eth.payload_mut());
        arp.emit(&mut pkt);
        self.phy.rx_from_guest.push_back(frame);
        let now = self.now_smol();
        self.iface.poll(now, &mut self.phy, &mut self.sockets);
        self.phy.tx_to_guest.clear();
    }

    /// Enqueue an Ethernet frame transmitted by the guest for immediate processing.
    pub fn ingest_guest_frame(&mut self, frame: &[u8]) {
        if frame.len() < 14 {
            return;
        }
        // Enforce `host_loopback = false` (drop 127.0.0.0/8, 0.0.0.0/8, ::1, ::, mapped).
        if !self.cfg.host_loopback && frame_targets_host_loopback(frame) {
            return;
        }

        let Ok(eth) = EthernetFrame::new_checked(frame) else {
            return;
        };
        if eth.src_addr().is_unicast() {
            self.guest_mac = eth.src_addr();
        }

        match eth.ethertype() {
            EthernetProtocol::Arp => self.handle_arp(frame, &eth),
            EthernetProtocol::Ipv4 => self.handle_ipv4(frame, &eth),
            _ => {}
        }
    }

    /// Pop the next Ethernet frame destined for the guest RX virtqueue, if any.
    pub fn pop_tx_to_guest(&mut self) -> Option<Vec<u8>> {
        self.phy.tx_to_guest.pop_front()
    }

    /// Drain all pending Ethernet frames destined for the guest.
    pub fn drain_tx_to_guest(&mut self) -> Vec<Vec<u8>> {
        self.phy.tx_to_guest.drain(..).collect()
    }

    /// Advance `smoltcp`, accept incoming `hostfwd` TCP clients, and pump all active TCP/UDP sockets.
    pub fn poll(&mut self) {
        self.accept_hostfwds();
        self.poll_udp_reads();
        self.reap_idle_udp();

        let now = self.now_smol();
        self.iface.poll(now, &mut self.phy, &mut self.sockets);
        self.pump_tcp_proxies();
        let now2 = self.now_smol();
        self.iface.poll(now2, &mut self.phy, &mut self.sockets);
    }

    /// Recommended kqueue timeout (`None` when completely idle -> 0 idle wakeups/s!).
    pub fn poll_timeout(&mut self) -> Option<Duration> {
        let now = self.now_smol();
        let smol_delay = self
            .iface
            .poll_delay(now, &self.sockets)
            .map(|d| Duration::from_micros(d.total_micros().max(1000)));
        if smol_delay.is_some() {
            return smol_delay;
        }
        if !self.udp_flows.is_empty() {
            return Some(Duration::from_secs(10));
        }
        None
    }

    fn handle_arp(&mut self, frame: &[u8], eth: &EthernetFrame<&[u8]>) {
        let Ok(arp_pkt) = ArpPacket::new_checked(eth.payload()) else {
            return;
        };
        let Ok(ArpRepr::EthernetIpv4 {
            operation,
            source_hardware_addr,
            source_protocol_addr,
            target_protocol_addr,
            ..
        }) = ArpRepr::parse(&arp_pkt)
        else {
            return;
        };

        if operation == ArpOperation::Request {
            // Never answer ARP DAD probes for the guest's own IP (10.0.2.15)!
            if target_protocol_addr == GUEST_IP {
                return;
            }
            if target_protocol_addr == GATEWAY_IP || target_protocol_addr == DNS_IP {
                // If probe source IP is 0.0.0.0, smoltcp ignores it, so answer directly.
                if source_protocol_addr.is_unspecified() {
                    self.emit_arp_reply(source_hardware_addr, source_protocol_addr, target_protocol_addr);
                    return;
                }
                // Normal ARP request for gateway/DNS: pass to smoltcp so it both replies AND
                // updates its neighbor cache with (source_protocol_addr -> source_hardware_addr).
                self.phy.rx_from_guest.push_back(frame.to_vec());
            }
        } else if operation == ArpOperation::Reply {
            // Pass guest ARP replies directly to smoltcp to populate neighbor cache.
            self.phy.rx_from_guest.push_back(frame.to_vec());
        }
    }

    fn emit_arp_reply(&mut self, dst_mac: EthernetAddress, dst_ip: Ipv4Address, src_ip: Ipv4Address) {
        let repr = ArpRepr::EthernetIpv4 {
            operation: ArpOperation::Reply,
            source_hardware_addr: GATEWAY_MAC,
            source_protocol_addr: src_ip,
            target_hardware_addr: dst_mac,
            target_protocol_addr: dst_ip,
        };
        let mut buf = vec![0u8; EthernetFrame::<&[u8]>::buffer_len(repr.buffer_len())];
        let mut eth = EthernetFrame::new_unchecked(&mut buf);
        eth.set_dst_addr(dst_mac);
        eth.set_src_addr(GATEWAY_MAC);
        eth.set_ethertype(EthernetProtocol::Arp);
        let mut arp = ArpPacket::new_unchecked(eth.payload_mut());
        repr.emit(&mut arp);
        self.phy.tx_to_guest.push_back(buf);
    }

    fn handle_ipv4(&mut self, frame: &[u8], eth: &EthernetFrame<&[u8]>) {
        let Ok(ip_pkt) = Ipv4Packet::new_checked(eth.payload()) else {
            return;
        };
        let dst_ip = ip_pkt.dst_addr();
        let src_ip = ip_pkt.src_addr();
        let proto = ip_pkt.next_header();

        match proto {
            IpProtocol::Udp => {
                let Ok(udp) = UdpPacket::new_checked(ip_pkt.payload()) else {
                    return;
                };
                let sport = udp.src_port();
                let dport = udp.dst_port();
                let payload = udp.payload();

                // 1. Built-in DHCPv4 Server (68 -> 67).
                if sport == 68 && dport == 67 {
                    self.handle_dhcp(eth.src_addr(), payload);
                    return;
                }
                // 2. DNS UDP Proxy (10.0.2.3:53).
                if dst_ip == DNS_IP && dport == 53 {
                    self.handle_udp_outbound(sport, dst_ip, dport, payload, true);
                    return;
                }
                // 3. Outbound UDP NAT (block gateway IP when host_loopback = false).
                if !self.cfg.host_loopback && (dst_ip == GATEWAY_IP || dst_ip == DNS_IP) {
                    return;
                }
                if dst_ip.is_broadcast() || dst_ip.is_multicast() {
                    return;
                }
                self.handle_udp_outbound(sport, dst_ip, dport, payload, false);
            }
            IpProtocol::Icmp => {
                let Ok(icmp_pkt) = Icmpv4Packet::new_checked(ip_pkt.payload()) else {
                    return;
                };
                if let Ok(Icmpv4Repr::EchoRequest { ident, seq_no, data }) =
                    Icmpv4Repr::parse(&icmp_pkt, &ChecksumCapabilities::default())
                    && (dst_ip == GATEWAY_IP || dst_ip == DNS_IP)
                {
                    self.emit_icmp_echo_reply(eth.src_addr(), src_ip, dst_ip, ident, seq_no, data);
                }
            }
            IpProtocol::Tcp => {
                let Ok(tcp_pkt) = TcpPacket::new_checked(ip_pkt.payload()) else {
                    return;
                };
                let sport = tcp_pkt.src_port();
                let dport = tcp_pkt.dst_port();
                let is_syn = tcp_pkt.syn() && !tcp_pkt.ack();

                if is_syn {
                    // Check if a smoltcp TCP proxy already exists for this 4-tuple.
                    let already = self.tcp_proxies.iter().any(|p| {
                        let s = self.sockets.get::<TcpSocket>(p.handle);
                        s.local_endpoint() == Some(IpEndpoint::new(IpAddress::Ipv4(dst_ip), dport))
                            && s.remote_endpoint() == Some(IpEndpoint::new(IpAddress::Ipv4(src_ip), sport))
                    });
                    if !already {
                        // Refuse outbound TCP to gateway/DNS/loopback when host_loopback = false.
                        if (!self.cfg.host_loopback && (dst_ip == GATEWAY_IP || dst_ip == DNS_IP))
                            || dst_ip.is_broadcast()
                            || dst_ip.is_multicast()
                        {
                            // Feed to smoltcp with no listener -> smoltcp emits clean TCP RST!
                            self.phy.rx_from_guest.push_back(frame.to_vec());
                            return;
                        }
                        if self.tcp_proxies.len() < MAX_TCP_CONNS {
                            self.open_outbound_tcp(dst_ip, dport);
                        }
                    }
                }

                self.phy.rx_from_guest.push_back(frame.to_vec());
                if is_syn {
                    // Process the SYN immediately so the new listening socket binds its 4-tuple
                    // before any subsequent SYN in the same TX batch is inspected.
                    let now = self.now_smol();
                    self.iface.poll(now, &mut self.phy, &mut self.sockets);
                }
            }
            _ => {}
        }
    }

    fn handle_dhcp(&mut self, client_mac: EthernetAddress, payload: &[u8]) {
        let Ok(pkt) = DhcpPacket::new_checked(payload) else {
            return;
        };
        let Ok(req) = DhcpRepr::parse(&pkt) else {
            return;
        };

        let reply_type = match req.message_type {
            DhcpMessageType::Discover => DhcpMessageType::Offer,
            DhcpMessageType::Request => DhcpMessageType::Ack,
            _ => return,
        };

        // Warm smoltcp neighbor cache with the client's MAC on DHCP request.
        self.guest_mac = client_mac;
        self.seed_guest_neighbor(client_mac);

        let dns_bytes = DNS_IP.octets();
        let mtu_bytes = self.cfg.mtu.to_be_bytes();
        let extra_opts = [
            DhcpOption { kind: 6, data: &dns_bytes },  // OPT_DOMAIN_NAME_SERVER
            DhcpOption { kind: 26, data: &mtu_bytes }, // OPT_INTERFACE_MTU
        ];

        let reply = DhcpRepr {
            message_type: reply_type,
            transaction_id: req.transaction_id,
            secs: 0,
            client_hardware_address: req.client_hardware_address,
            client_ip: Ipv4Address::UNSPECIFIED,
            your_ip: GUEST_IP,
            server_ip: GATEWAY_IP,
            router: Some(GATEWAY_IP),
            subnet_mask: Some(SUBNET_MASK),
            relay_agent_ip: Ipv4Address::UNSPECIFIED,
            broadcast: req.broadcast,
            requested_ip: None,
            client_identifier: None,
            server_identifier: Some(GATEWAY_IP),
            parameter_request_list: None,
            dns_servers: None,
            max_size: None,
            lease_duration: Some(86_400),
            renew_duration: Some(43_200),
            rebind_duration: Some(75_600),
            additional_options: &extra_opts,
        };

        let mut dhcp_buf = vec![0u8; reply.buffer_len().max(300)];
        let mut dhcp_pkt = DhcpPacket::new_unchecked(&mut dhcp_buf);
        if reply.emit(&mut dhcp_pkt).is_err() {
            return;
        }

        let (dst_mac, dst_ip) = if req.broadcast {
            (EthernetAddress::BROADCAST, Ipv4Address::BROADCAST)
        } else {
            (client_mac, GUEST_IP)
        };
        self.emit_udp_frame(dst_mac, GATEWAY_IP, 67, dst_ip, 68, &dhcp_buf);
    }

    fn emit_icmp_echo_reply(
        &mut self,
        dst_mac: EthernetAddress,
        dst_ip: Ipv4Address,
        src_ip: Ipv4Address,
        ident: u16,
        seq_no: u16,
        data: &[u8],
    ) {
        let icmp_repr = Icmpv4Repr::EchoReply { ident, seq_no, data };
        let ip_repr = Ipv4Repr {
            src_addr: src_ip,
            dst_addr: dst_ip,
            next_header: IpProtocol::Icmp,
            payload_len: icmp_repr.buffer_len(),
            hop_limit: 64,
        };
        let eth_repr = EthernetRepr {
            src_addr: GATEWAY_MAC,
            dst_addr: dst_mac,
            ethertype: EthernetProtocol::Ipv4,
        };
        let total = eth_repr.buffer_len() + ip_repr.buffer_len() + icmp_repr.buffer_len();
        let mut buf = vec![0u8; total];
        let mut eth = EthernetFrame::new_unchecked(&mut buf);
        eth_repr.emit(&mut eth);
        let mut ip = Ipv4Packet::new_unchecked(eth.payload_mut());
        ip_repr.emit(&mut ip, &ChecksumCapabilities::default());
        ip.set_ident(self.next_ip_id());
        ip.fill_checksum();
        let mut icmp = Icmpv4Packet::new_unchecked(ip.payload_mut());
        icmp_repr.emit(&mut icmp, &ChecksumCapabilities::default());
        self.phy.tx_to_guest.push_back(buf);
    }

    fn emit_udp_frame(
        &mut self,
        dst_mac: EthernetAddress,
        src_ip: Ipv4Address,
        src_port: u16,
        dst_ip: Ipv4Address,
        dst_port: u16,
        payload: &[u8],
    ) {
        let udp_repr = UdpRepr { src_port, dst_port };
        let udp_len = udp_repr.header_len() + payload.len();
        let ip_repr = Ipv4Repr {
            src_addr: src_ip,
            dst_addr: dst_ip,
            next_header: IpProtocol::Udp,
            payload_len: udp_len,
            hop_limit: 64,
        };
        let eth_repr = EthernetRepr {
            src_addr: GATEWAY_MAC,
            dst_addr: dst_mac,
            ethertype: EthernetProtocol::Ipv4,
        };
        let total = eth_repr.buffer_len() + ip_repr.buffer_len() + udp_len;
        let mut buf = vec![0u8; total];
        let mut eth = EthernetFrame::new_unchecked(&mut buf);
        eth_repr.emit(&mut eth);
        let mut ip = Ipv4Packet::new_unchecked(eth.payload_mut());
        ip_repr.emit(&mut ip, &ChecksumCapabilities::default());
        ip.set_ident(self.next_ip_id());
        ip.fill_checksum();
        let mut udp = UdpPacket::new_unchecked(ip.payload_mut());
        udp_repr.emit(
            &mut udp,
            &IpAddress::Ipv4(src_ip),
            &IpAddress::Ipv4(dst_ip),
            payload.len(),
            |dst| dst.copy_from_slice(payload),
            &ChecksumCapabilities::default(),
        );
        self.phy.tx_to_guest.push_back(buf);
    }

    fn handle_udp_outbound(
        &mut self,
        guest_port: u16,
        dst_ip: Ipv4Address,
        dst_port: u16,
        payload: &[u8],
        is_dns: bool,
    ) {
        let key = (guest_port, dst_ip, dst_port);
        if !self.udp_flows.contains_key(&key) {
            if self.udp_flows.len() >= MAX_UDP_FLOWS {
                self.reap_idle_udp();
                if self.udp_flows.len() >= MAX_UDP_FLOWS {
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
                    is_dns,
                    last_active: Instant::now(),
                },
            );
        }

        if let Some(flow) = self.udp_flows.get_mut(&key) {
            flow.last_active = Instant::now();
            let target = if is_dns {
                SocketAddr::V4(self.dns_server)
            } else {
                let o = dst_ip.octets();
                SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(o[0], o[1], o[2], o[3]), dst_port))
            };
            let _ = flow.sock.send_to(payload, target);
        }
    }

    fn poll_udp_reads(&mut self) {
        let mut buf = vec![0u8; usize::from(self.cfg.mtu).max(2048)];
        let mut replies: Vec<(Ipv4Address, u16, u16, Vec<u8>)> = Vec::new();
        for flow in self.udp_flows.values_mut() {
            loop {
                match flow.sock.recv_from(&mut buf) {
                    Ok((n, _from)) => {
                        flow.last_active = Instant::now();
                        let src_ip = if flow.is_dns { DNS_IP } else { flow.remote_ip };
                        replies.push((src_ip, flow.remote_port, flow.guest_port, buf[..n].to_vec()));
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(_) => break,
                }
            }
        }
        let dst_mac = self.guest_mac;
        for (src_ip, src_port, dst_port, payload) in replies {
            self.emit_udp_frame(dst_mac, src_ip, src_port, GUEST_IP, dst_port, &payload);
        }
    }

    fn reap_idle_udp(&mut self) {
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

    fn open_outbound_tcp(&mut self, dst_ip: Ipv4Address, dport: u16) {
        let o = dst_ip.octets();
        let Ok((stream, connecting)) = connect_nonblocking_ipv4(Ipv4Addr::new(o[0], o[1], o[2], o[3]), dport) else {
            return;
        };
        let host_fd = stream.as_raw_fd();
        let mut sock = TcpSocket::new(
            tcp::SocketBuffer::new(vec![0u8; TCP_BUF_SIZE]),
            tcp::SocketBuffer::new(vec![0u8; TCP_BUF_SIZE]),
        );
        if sock
            .listen(IpListenEndpoint { addr: Some(IpAddress::Ipv4(dst_ip)), port: dport })
            .is_err()
        {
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
        });
    }

    fn accept_hostfwds(&mut self) {
        let mut accepted: Vec<(TcpStream, u16)> = Vec::new();
        for l in &self.listeners {
            loop {
                match l.listener.accept() {
                    Ok((stream, _peer)) => {
                        let _ = stream.set_nonblocking(true);
                        let _ = stream.set_nodelay(true);
                        accepted.push((stream, l.guest_port));
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(_) => break,
                }
            }
        }

        for (stream, guest_port) in accepted {
            if self.tcp_proxies.len() >= MAX_TCP_CONNS {
                continue;
            }
            let local_port = self.alloc_ephemeral_port();
            let mut sock = TcpSocket::new(
                tcp::SocketBuffer::new(vec![0u8; TCP_BUF_SIZE]),
                tcp::SocketBuffer::new(vec![0u8; TCP_BUF_SIZE]),
            );
            if sock
                .connect(
                    self.iface.context(),
                    (GUEST_IP, guest_port),
                    (GATEWAY_IP, local_port),
                )
                .is_err()
            {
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
            });
        }
    }

    fn pump_tcp_proxies(&mut self) {
        let mut tmp = [0u8; 16_384];
        let mut remove_indices = Vec::new();

        for (idx, proxy) in self.tcp_proxies.iter_mut().enumerate() {
            if proxy.connecting {
                match check_connect_status(proxy.host_fd) {
                    ConnectStatus::Pending => continue,
                    ConnectStatus::Connected => {
                        proxy.connecting = false;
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
                if !wrote_any {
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
                    TcpState::CloseWait | TcpState::LastAck | TcpState::Closing | TcpState::TimeWait | TcpState::Closed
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
            if final_state == TcpState::Closed {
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

enum ConnectStatus {
    Pending,
    Connected,
    Failed,
}

fn connect_nonblocking_ipv4(ip: Ipv4Addr, port: u16) -> io::Result<(TcpStream, bool)> {
    // SAFETY: creating a standard IPv4 TCP socket.
    let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` is a newly created socket descriptor.
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };
    unsafe {
        let flags = libc::fcntl(owned.as_raw_fd(), libc::F_GETFL);
        libc::fcntl(owned.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK);
        libc::fcntl(owned.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC);
        let one: libc::c_int = 1;
        libc::setsockopt(
            owned.as_raw_fd(),
            libc::IPPROTO_TCP,
            libc::TCP_NODELAY,
            (&raw const one).cast(),
            core::mem::size_of::<libc::c_int>() as libc::socklen_t,
        );
    }

    let mut addr: libc::sockaddr_in = unsafe { core::mem::zeroed() };
    #[cfg(target_os = "macos")]
    {
        addr.sin_len = core::mem::size_of::<libc::sockaddr_in>() as u8;
    }
    addr.sin_family = libc::AF_INET as libc::sa_family_t;
    addr.sin_port = port.to_be();
    addr.sin_addr = libc::in_addr { s_addr: u32::from_ne_bytes(ip.octets()) };

    // SAFETY: `addr` is a properly initialized IPv4 sockaddr_in.
    let rc = unsafe {
        libc::connect(
            owned.as_raw_fd(),
            (&raw const addr).cast::<libc::sockaddr>(),
            core::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
        )
    };
    let connecting = if rc == 0 {
        false
    } else {
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EINPROGRESS) {
            true
        } else {
            return Err(err);
        }
    };

    let stream = TcpStream::from(owned);
    Ok((stream, connecting))
}

fn check_connect_status(fd: RawFd) -> ConnectStatus {
    let mut err: libc::c_int = 0;
    let mut len = core::mem::size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: `err` and `len` are valid writable locals.
    let rc = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_ERROR,
            (&raw mut err).cast(),
            &mut len,
        )
    };
    if rc != 0 {
        return ConnectStatus::Failed;
    }
    match err {
        0 => {
            // Confirm peer address is actually connected (not still pending).
            let mut peer: libc::sockaddr_in = unsafe { core::mem::zeroed() };
            let mut plen = core::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t;
            let prc = unsafe {
                libc::getpeername(fd, (&raw mut peer).cast::<libc::sockaddr>(), &mut plen)
            };
            if prc == 0 {
                ConnectStatus::Connected
            } else {
                let pe = io::Error::last_os_error().raw_os_error();
                if pe == Some(libc::ENOTCONN) { ConnectStatus::Pending } else { ConnectStatus::Failed }
            }
        }
        libc::EINPROGRESS => ConnectStatus::Pending,
        _ => ConnectStatus::Failed,
    }
}

// ---------------------------------------------------------------------------
// Modern VirtIO 1.0 Network Device
// ---------------------------------------------------------------------------

struct NetWorker {
    wake: Arc<WakePipe>,
    stop: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

/// Modern VirtIO 1.0 Network device (`1af4:1041`) running a quiescent `kqueue` + `smoltcp` thread.
pub struct VirtioNetDevice {
    cfg: VirtioNetConfig,
    wake: Mutex<Option<Arc<WakePipe>>>,
    worker: Mutex<Option<NetWorker>>,
}

impl VirtioNetDevice {
    pub fn new(cfg: VirtioNetConfig) -> Self {
        Self { cfg, wake: Mutex::new(None), worker: Mutex::new(None) }
    }

    fn build_config_bytes(&self) -> [u8; 12] {
        let mut buf = [0u8; 12];
        buf[0..6].copy_from_slice(&self.cfg.mac);
        buf[6..8].copy_from_slice(&VIRTIO_NET_S_LINK_UP.to_le_bytes());
        buf[8..10].copy_from_slice(&1u16.to_le_bytes()); // max_virtqueue_pairs = 1
        buf[10..12].copy_from_slice(&self.cfg.mtu.to_le_bytes());
        buf
    }
}

impl Drop for VirtioNetDevice {
    fn drop(&mut self) {
        self.reset();
    }
}

impl VirtioDevice for VirtioNetDevice {
    fn device_id(&self) -> u16 {
        VIRTIO_ID_NET
    }

    fn pci_class(&self) -> u32 {
        PCI_CLASS_NET_ETHERNET
    }

    fn device_features(&self) -> u64 {
        VIRTIO_COMMON_FEATURES | VIRTIO_NET_F_MAC | VIRTIO_NET_F_STATUS | VIRTIO_NET_F_MTU
    }

    fn num_queues(&self) -> u16 {
        2 // 0 = RX, 1 = TX
    }

    fn queue_max_size(&self, _q: u16) -> u16 {
        NET_QUEUE_SIZE
    }

    fn read_config(&self, offset: u64, data: &mut [u8]) {
        let cfg = self.build_config_bytes();
        for (i, dst) in data.iter_mut().enumerate() {
            let pos = (offset as usize).saturating_add(i);
            *dst = cfg.get(pos).copied().unwrap_or(0);
        }
    }

    fn activate(&self, ctx: VirtioActivateContext) {
        self.reset();
        if ctx.queues.len() < 2 {
            return;
        }
        let mut it = ctx.queues.into_iter();
        let rx_q = it.next().unwrap();
        let tx_q = it.next().unwrap();

        let Ok(wake) = WakePipe::new().map(Arc::new) else {
            return;
        };
        let stop = Arc::new(AtomicBool::new(false));
        let cfg = self.cfg.clone();
        let mem = ctx.mem;
        let interrupt = ctx.interrupt;
        let wake_t = Arc::clone(&wake);
        let stop_t = Arc::clone(&stop);

        let thread = thread::Builder::new()
            .name("virtio-net".into())
            .spawn(move || {
                net_worker_main(cfg, rx_q, tx_q, mem, interrupt, wake_t, stop_t);
            })
            .expect("spawn virtio-net worker thread");

        *self.wake.lock().unwrap() = Some(Arc::clone(&wake));
        *self.worker.lock().unwrap() = Some(NetWorker { wake, stop, thread });
    }

    fn notify_queue(&self, _queue_idx: u16) {
        if let Some(wake) = self.wake.lock().unwrap().as_ref() {
            wake.wake();
        }
    }

    fn reset(&self) {
        self.wake.lock().unwrap().take();
        if let Some(w) = self.worker.lock().unwrap().take() {
            w.stop.store(true, Ordering::Release);
            w.wake.wake();
            let _ = w.thread.join();
        }
    }
}

fn net_worker_main(
    cfg: VirtioNetConfig,
    mut rx_q: Virtqueue,
    mut tx_q: Virtqueue,
    mem: Arc<GuestMemory>,
    interrupt: Arc<VirtioInterrupt>,
    wake: Arc<WakePipe>,
    stop: Arc<AtomicBool>,
) {
    let mut stack = match NetStack::new(cfg) {
        Ok(s) => s,
        Err(err) => {
            eprintln!("guesthouse-vmm: virtio-net failed to initialize stack: {err}");
            return;
        }
    };

    // Register wake pipe on NetStack's kqueue so doorbell kicks wake kevent immediately.
    stack.kq.add(wake.read_raw(), libc::EVFILT_READ, 0);

    let mut events = [libc::kevent {
        ident: 0,
        filter: 0,
        flags: 0,
        fflags: 0,
        data: 0,
        udata: core::ptr::null_mut(),
    }; 64];
    let mut tx_frame = Vec::with_capacity(usize::from(stack.cfg.mtu) + 64);

    while !stop.load(Ordering::Acquire) {
        wake.drain();

        // 1. Drain guest TX virtqueue -> NetStack.
        let old_tx_used = tx_q.next_used;
        let mut tx_count = 0u32;
        while let Some(chain) = tx_q.pop_avail(&mem) {
            tx_frame.clear();
            for d in &chain.descs {
                if d.write || d.len == 0 {
                    continue;
                }
                let start = tx_frame.len();
                tx_frame.resize(start + d.len as usize, 0);
                if mem.read_bytes(d.addr, &mut tx_frame[start..]).is_none() {
                    tx_frame.truncate(start);
                    break;
                }
            }
            if tx_frame.len() > VIRTIO_NET_HDR_LEN {
                stack.ingest_guest_frame(&tx_frame[VIRTIO_NET_HDR_LEN..]);
            }
            tx_q.push_used_no_notify(&mem, chain.head, 0);
            tx_count += 1;
        }
        if tx_count > 0 && tx_q.should_notify_since(&mem, old_tx_used) {
            interrupt.notify_queue(1);
        }

        // 2. Poll smoltcp + host sockets + hostfwd listeners.
        stack.poll();

        // 3. Deliver queued host->guest frames into RX virtqueue (with 12-byte virtio_net_hdr_v1).
        let old_rx_used = rx_q.next_used;
        let mut rx_count = 0u32;
        while !stack.phy.tx_to_guest.is_empty() {
            let Some(chain) = rx_q.pop_avail(&mem) else {
                break;
            };
            let frame = stack.pop_tx_to_guest().unwrap();
            let written = write_rx_chain(&mem, &chain.descs, &frame);
            rx_q.push_used_no_notify(&mem, chain.head, written);
            rx_count += 1;
        }
        if rx_count > 0 && rx_q.should_notify_since(&mem, old_rx_used) {
            interrupt.notify_queue(0);
        }

        if stop.load(Ordering::Acquire) {
            break;
        }

        // Re-arm EVENT_IDX notifications and verify no late TX/RX arrived before sleeping.
        tx_q.arm_notification(&mem);
        rx_q.arm_notification(&mem);
        if tx_q.has_avail(&mem) || (!stack.phy.tx_to_guest.is_empty() && rx_q.has_avail(&mem)) {
            continue;
        }

        // Sleep in kqueue with timeout = NULL when idle -> 0 idle wakeups/s!
        let timeout = stack.poll_timeout();
        let _ = stack.kq.wait(&mut events, timeout);
    }
}

fn write_rx_chain(mem: &GuestMemory, descs: &[crate::virtio::queue::Descriptor], frame: &[u8]) -> u32 {
    let hdr = [0u8; VIRTIO_NET_HDR_LEN];
    let mut hdr_off = 0usize;
    let mut frame_off = 0usize;
    let mut total_written = 0usize;

    for d in descs {
        if !d.write || d.len == 0 {
            continue;
        }
        let mut desc_off = 0usize;
        let cap = d.len as usize;

        if hdr_off < hdr.len() {
            let n = (hdr.len() - hdr_off).min(cap);
            if mem.write_bytes(d.addr, &hdr[hdr_off..hdr_off + n]).is_none() {
                break;
            }
            hdr_off += n;
            desc_off += n;
            total_written += n;
        }

        if desc_off < cap && frame_off < frame.len() {
            let n = (frame.len() - frame_off).min(cap - desc_off);
            if mem
                .write_bytes(d.addr + desc_off as u64, &frame[frame_off..frame_off + n])
                .is_none()
            {
                break;
            }
            frame_off += n;
            total_written += n;
        }

        if frame_off >= frame.len() && hdr_off >= hdr.len() {
            break;
        }
    }
    total_written as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    use smoltcp::wire::{TcpControl, TcpRepr};

    fn build_guest_udp(
        src_mac: EthernetAddress,
        dst_mac: EthernetAddress,
        src_ip: Ipv4Address,
        src_port: u16,
        dst_ip: Ipv4Address,
        dst_port: u16,
        payload: &[u8],
    ) -> Vec<u8> {
        let udp_repr = UdpRepr { src_port, dst_port };
        let udp_len = udp_repr.header_len() + payload.len();
        let ip_repr = Ipv4Repr {
            src_addr: src_ip,
            dst_addr: dst_ip,
            next_header: IpProtocol::Udp,
            payload_len: udp_len,
            hop_limit: 64,
        };
        let eth_repr = EthernetRepr { src_addr: src_mac, dst_addr: dst_mac, ethertype: EthernetProtocol::Ipv4 };
        let mut buf = vec![0u8; eth_repr.buffer_len() + ip_repr.buffer_len() + udp_len];
        let mut eth = EthernetFrame::new_unchecked(&mut buf);
        eth_repr.emit(&mut eth);
        let mut ip = Ipv4Packet::new_unchecked(eth.payload_mut());
        ip_repr.emit(&mut ip, &ChecksumCapabilities::default());
        let mut udp = UdpPacket::new_unchecked(ip.payload_mut());
        udp_repr.emit(
            &mut udp,
            &IpAddress::Ipv4(src_ip),
            &IpAddress::Ipv4(dst_ip),
            payload.len(),
            |d| d.copy_from_slice(payload),
            &ChecksumCapabilities::default(),
        );
        buf
    }

    fn build_guest_tcp(
        src_mac: EthernetAddress,
        dst_mac: EthernetAddress,
        src_ip: Ipv4Address,
        dst_ip: Ipv4Address,
        tcp_repr: TcpRepr<'_>,
    ) -> Vec<u8> {
        let ip_repr = Ipv4Repr {
            src_addr: src_ip,
            dst_addr: dst_ip,
            next_header: IpProtocol::Tcp,
            payload_len: tcp_repr.buffer_len(),
            hop_limit: 64,
        };
        let eth_repr = EthernetRepr { src_addr: src_mac, dst_addr: dst_mac, ethertype: EthernetProtocol::Ipv4 };
        let mut buf = vec![0u8; eth_repr.buffer_len() + ip_repr.buffer_len() + tcp_repr.buffer_len()];
        let mut eth = EthernetFrame::new_unchecked(&mut buf);
        eth_repr.emit(&mut eth);
        let mut ip = Ipv4Packet::new_unchecked(eth.payload_mut());
        ip_repr.emit(&mut ip, &ChecksumCapabilities::default());
        let mut tcp = TcpPacket::new_unchecked(ip.payload_mut());
        tcp_repr.emit(
            &mut tcp,
            &IpAddress::Ipv4(src_ip),
            &IpAddress::Ipv4(dst_ip),
            &ChecksumCapabilities::default(),
        );
        buf
    }

    #[test]
    fn net_stack_dhcpv4_offer_ack_arp_reply_and_host_loopback_blocking() {
        let guest_mac = EthernetAddress(DEFAULT_GUEST_MAC);
        let mut stack = NetStack::new(VirtioNetConfig {
            mac: DEFAULT_GUEST_MAC,
            mtu: 1500,
            host_loopback: false,
            hostfwds: Vec::new(),
        })
        .unwrap();

        // 1. DHCP Discover -> Offer, DHCP Request -> Ack.
        for (req_type, expect_type) in [
            (DhcpMessageType::Discover, DhcpMessageType::Offer),
            (DhcpMessageType::Request, DhcpMessageType::Ack),
        ] {
            let req = DhcpRepr {
                message_type: req_type,
                transaction_id: 0x1122_3344,
                secs: 0,
                client_hardware_address: guest_mac,
                client_ip: Ipv4Address::UNSPECIFIED,
                your_ip: Ipv4Address::UNSPECIFIED,
                server_ip: Ipv4Address::UNSPECIFIED,
                router: None,
                subnet_mask: None,
                relay_agent_ip: Ipv4Address::UNSPECIFIED,
                broadcast: true,
                requested_ip: Some(GUEST_IP),
                client_identifier: None,
                server_identifier: None,
                parameter_request_list: None,
                dns_servers: None,
                max_size: None,
                lease_duration: None,
                renew_duration: None,
                rebind_duration: None,
                additional_options: &[],
            };
            let mut dhcp_bytes = vec![0u8; req.buffer_len().max(300)];
            let mut pkt = DhcpPacket::new_unchecked(&mut dhcp_bytes);
            req.emit(&mut pkt).unwrap();
            let frame = build_guest_udp(
                guest_mac,
                EthernetAddress::BROADCAST,
                Ipv4Address::UNSPECIFIED,
                68,
                Ipv4Address::BROADCAST,
                67,
                &dhcp_bytes,
            );
            stack.ingest_guest_frame(&frame);
            stack.poll();

            let reply_frame = stack.pop_tx_to_guest().expect("DHCP reply frame");
            let eth = EthernetFrame::new_checked(&reply_frame).unwrap();
            let ip = Ipv4Packet::new_checked(eth.payload()).unwrap();
            assert_eq!(ip.src_addr(), GATEWAY_IP);
            let udp = UdpPacket::new_checked(ip.payload()).unwrap();
            assert_eq!(udp.src_port(), 67);
            assert_eq!(udp.dst_port(), 68);
            let dpkt = DhcpPacket::new_checked(udp.payload()).unwrap();
            let drepr = DhcpRepr::parse(&dpkt).unwrap();
            assert_eq!(drepr.message_type, expect_type);
            assert_eq!(drepr.your_ip, GUEST_IP);
            assert_eq!(drepr.router, Some(GATEWAY_IP));
            assert_eq!(drepr.subnet_mask, Some(SUBNET_MASK));
        }

        // 2. ARP Request for 10.0.2.2 -> ARP Reply with GATEWAY_MAC; DAD probe for 10.0.2.15 -> silent.
        let arp_gw = ArpRepr::EthernetIpv4 {
            operation: ArpOperation::Request,
            source_hardware_addr: guest_mac,
            source_protocol_addr: GUEST_IP,
            target_hardware_addr: EthernetAddress([0; 6]),
            target_protocol_addr: GATEWAY_IP,
        };
        let mut arp_buf = vec![0u8; EthernetFrame::<&[u8]>::buffer_len(arp_gw.buffer_len())];
        let mut eth = EthernetFrame::new_unchecked(&mut arp_buf);
        eth.set_dst_addr(EthernetAddress::BROADCAST);
        eth.set_src_addr(guest_mac);
        eth.set_ethertype(EthernetProtocol::Arp);
        arp_gw.emit(&mut ArpPacket::new_unchecked(eth.payload_mut()));
        stack.ingest_guest_frame(&arp_buf);
        stack.poll();

        let arp_reply = stack.pop_tx_to_guest().expect("ARP reply for gateway");
        let reth = EthernetFrame::new_checked(&arp_reply).unwrap();
        assert_eq!(reth.ethertype(), EthernetProtocol::Arp);
        let rarp = ArpRepr::parse(&ArpPacket::new_checked(reth.payload()).unwrap()).unwrap();
        assert_eq!(
            rarp,
            ArpRepr::EthernetIpv4 {
                operation: ArpOperation::Reply,
                source_hardware_addr: GATEWAY_MAC,
                source_protocol_addr: GATEWAY_IP,
                target_hardware_addr: guest_mac,
                target_protocol_addr: GUEST_IP,
            }
        );

        // DAD probe for 10.0.2.15 must NOT produce a conflict reply.
        let arp_dad = ArpRepr::EthernetIpv4 {
            operation: ArpOperation::Request,
            source_hardware_addr: guest_mac,
            source_protocol_addr: Ipv4Address::UNSPECIFIED,
            target_hardware_addr: EthernetAddress([0; 6]),
            target_protocol_addr: GUEST_IP,
        };
        let mut dad_buf = vec![0u8; EthernetFrame::<&[u8]>::buffer_len(arp_dad.buffer_len())];
        let mut deth = EthernetFrame::new_unchecked(&mut dad_buf);
        deth.set_dst_addr(EthernetAddress::BROADCAST);
        deth.set_src_addr(guest_mac);
        deth.set_ethertype(EthernetProtocol::Arp);
        arp_dad.emit(&mut ArpPacket::new_unchecked(deth.payload_mut()));
        stack.ingest_guest_frame(&dad_buf);
        stack.poll();
        assert!(stack.pop_tx_to_guest().is_none());

        // 3. `host_loopback = false` drops TCP SYN to 127.0.0.1 completely.
        let syn_lo = build_guest_tcp(
            guest_mac,
            GATEWAY_MAC,
            GUEST_IP,
            Ipv4Address::new(127, 0, 0, 1),
            TcpRepr {
                src_port: 50000,
                dst_port: 22,
                control: TcpControl::Syn,
                seq_number: smoltcp::wire::TcpSeqNumber(100),
                ack_number: None,
                window_len: 65535,
                window_scale: None,
                max_seg_size: Some(1460),
                sack_permitted: false,
                sack_ranges: [None, None, None],
                timestamp: None,
                payload: &[],
            },
        );
        assert!(frame_targets_host_loopback(&syn_lo));
        stack.ingest_guest_frame(&syn_lo);
        stack.poll();
        assert!(stack.pop_tx_to_guest().is_none());
        assert!(stack.tcp_proxies.is_empty());
    }

    #[test]
    fn net_stack_hostfwd_tcp_handshake_and_bidirectional_data() {
        let guest_mac = EthernetAddress(DEFAULT_GUEST_MAC);
        let mut stack = NetStack::new(VirtioNetConfig {
            mac: DEFAULT_GUEST_MAC,
            mtu: 1500,
            host_loopback: false,
            hostfwds: vec![HostFwd { host_port: 0, guest_port: 22 }],
        })
        .unwrap();
        let (host_port, guest_port) = stack.hostfwd_bound_ports()[0];
        assert_eq!(guest_port, 22);
        assert!(host_port > 0);

        // Host client connects to 127.0.0.1:<host_port>.
        let mut client = TcpStream::connect(SocketAddrV4::new(Ipv4Addr::LOCALHOST, host_port)).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        client.write_all(b"SSH-2.0-client\n").unwrap();

        // Poll stack -> accepts client and emits TCP SYN from 10.0.2.2:<ephemeral> to 10.0.2.15:22.
        let mut syn_info = None;
        for _ in 0..20 {
            stack.poll();
            for frame in stack.drain_tx_to_guest() {
                let eth = EthernetFrame::new_checked(&frame).unwrap();
                if eth.ethertype() == EthernetProtocol::Ipv4 {
                    let ip = Ipv4Packet::new_checked(eth.payload()).unwrap();
                    if ip.next_header() == IpProtocol::Tcp {
                        let tcp = TcpPacket::new_checked(ip.payload()).unwrap();
                        if tcp.syn() && !tcp.ack() {
                            syn_info = Some((tcp.src_port(), tcp.dst_port(), tcp.seq_number()));
                        }
                    }
                }
            }
            if syn_info.is_some() {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        let (host_ephem, dst_port, host_isn) = syn_info.expect("hostfwd emitted TCP SYN");
        assert_eq!(dst_port, 22);

        // Guest sends SYN-ACK back.
        let guest_isn = smoltcp::wire::TcpSeqNumber(5000);
        let syn_ack = build_guest_tcp(
            guest_mac,
            GATEWAY_MAC,
            GUEST_IP,
            GATEWAY_IP,
            TcpRepr {
                src_port: 22,
                dst_port: host_ephem,
                control: TcpControl::Syn,
                seq_number: guest_isn,
                ack_number: Some(host_isn + 1),
                window_len: 65535,
                window_scale: None,
                max_seg_size: Some(1460),
                sack_permitted: false,
                sack_ranges: [None, None, None],
                timestamp: None,
                payload: &[],
            },
        );
        stack.ingest_guest_frame(&syn_ack);
        stack.poll();

        // Expect host->guest ACK + payload "SSH-2.0-client\n".
        let mut guest_received = Vec::new();
        for _ in 0..20 {
            stack.poll();
            for frame in stack.drain_tx_to_guest() {
                let eth = EthernetFrame::new_checked(&frame).unwrap();
                if eth.ethertype() == EthernetProtocol::Ipv4 {
                    let ip = Ipv4Packet::new_checked(eth.payload()).unwrap();
                    if ip.next_header() == IpProtocol::Tcp {
                        let tcp = TcpPacket::new_checked(ip.payload()).unwrap();
                        guest_received.extend_from_slice(tcp.payload());
                    }
                }
            }
            if guest_received == b"SSH-2.0-client\n" {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(guest_received, b"SSH-2.0-client\n");

        // Guest sends reply banner "SSH-2.0-guest\n" back to host client!
        let guest_reply = build_guest_tcp(
            guest_mac,
            GATEWAY_MAC,
            GUEST_IP,
            GATEWAY_IP,
            TcpRepr {
                src_port: 22,
                dst_port: host_ephem,
                control: TcpControl::None,
                seq_number: guest_isn + 1,
                ack_number: Some(host_isn + 1 + guest_received.len()),
                window_len: 65535,
                window_scale: None,
                max_seg_size: None,
                sack_permitted: false,
                sack_ranges: [None, None, None],
                timestamp: None,
                payload: b"SSH-2.0-guest\n",
            },
        );
        stack.ingest_guest_frame(&guest_reply);
        stack.poll();

        let mut host_buf = [0u8; 64];
        let n = client.read(&mut host_buf).unwrap();
        assert_eq!(&host_buf[..n], b"SSH-2.0-guest\n");
    }
}
