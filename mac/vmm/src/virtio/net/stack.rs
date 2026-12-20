// SPDX-License-Identifier: GPL-2.0-or-later
//! Core `smoltcp` virtual Ethernet stack: ARP, DHCPv4 server, ICMPv4 Echo, and IPv4 dispatch
//! enforcing the shared `EgressPolicy` and bounded TX/RX queues.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream, UdpSocket};
use std::os::fd::{AsRawFd, RawFd};
use std::time::{Duration, Instant};

use kosm_bus_host::net::egress::{EgressPolicy, NatBudget, random_u64};
use smoltcp::iface::{Config as IfaceConfig, Interface, SocketHandle, SocketSet};
use smoltcp::phy::ChecksumCapabilities;
use smoltcp::socket::tcp::{Socket as TcpSocket, State as TcpState};
use smoltcp::time::Instant as SmolInstant;
use smoltcp::wire::{
    ArpOperation, ArpPacket, ArpRepr, DhcpMessageType, DhcpOption, DhcpPacket, DhcpRepr, EthernetAddress,
    EthernetFrame, EthernetProtocol, EthernetRepr, HardwareAddress, Icmpv4Packet, Icmpv4Repr, IpAddress,
    IpCidr, IpEndpoint, IpProtocol, Ipv4Address, Ipv4Packet, Ipv4Repr, TcpPacket, UdpPacket, UdpRepr,
};

use super::proxy::TCP_HALF_OPEN_TIMEOUT;
use super::sys::{KqueueFd, VirtioPhy, resolve_host_dns_server};
use super::{DNS_IP, GATEWAY_IP, GATEWAY_MAC, GUEST_IP, SUBNET_MASK, VirtioNetConfig};

pub(super) struct TcpProxy {
    pub(super) handle: SocketHandle,
    pub(super) host: TcpStream,
    pub(super) host_fd: RawFd,
    pub(super) connecting: bool,
    pub(super) host_eof: bool,
    pub(super) guest_eof: bool,
    pub(super) read_interest: bool,
    pub(super) write_interest: bool,
    pub(super) last_activity: Instant,
}

pub(super) struct UdpFlow {
    pub(super) sock: UdpSocket,
    pub(super) guest_port: u16,
    pub(super) remote_ip: Ipv4Address,
    pub(super) remote_port: u16,
    pub(super) expected_peer: SocketAddrV4,
    pub(super) is_dns: bool,
    pub(super) pending_dns_ids: VecDeque<u16>,
    pub(super) last_active: Instant,
}

pub(super) struct HostFwdListener {
    pub(super) listener: TcpListener,
    pub(super) bound_port: u16,
    pub(super) guest_port: u16,
}

/// Complete user-mode NAT/DHCP/ARP/ICMP/DNS/`hostfwd` Ethernet stack powered by `smoltcp 0.14`.
pub struct NetStack {
    pub(super) cfg: VirtioNetConfig,
    pub(super) egress: EgressPolicy,
    pub(super) budget: NatBudget,
    pub(super) guest_mac: EthernetAddress,
    start: Instant,
    pub(super) phy: VirtioPhy,
    pub(super) iface: Interface,
    pub(super) sockets: SocketSet<'static>,
    pub(super) kq: KqueueFd,
    pub(super) listeners: Vec<HostFwdListener>,
    pub(super) tcp_proxies: Vec<TcpProxy>,
    pub(super) udp_flows: HashMap<(u16, Ipv4Address, u16), UdpFlow>,
    pub(super) dns_server: SocketAddrV4,
    next_ephemeral_port: u16,
    ipv4_id: u16,
    pub(super) tx_oversized_dropped: u64,
    pub(super) egress_blocked: u64,
    pub(super) dns_invalid_dropped: u64,
    pub(super) udp_spoof_dropped: u64,
}

impl NetStack {
    /// Construct a new virtual Ethernet stack and bind any configured `hostfwd` TCP listeners.
    pub fn new(cfg: VirtioNetConfig) -> io::Result<Self> {
        let start = Instant::now();
        let mut phy = VirtioPhy::new(cfg.mtu);
        let mut iface_cfg = IfaceConfig::new(HardwareAddress::Ethernet(GATEWAY_MAC));
        iface_cfg.random_seed = random_u64();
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

        let egress = EgressPolicy::new(cfg.host_loopback);
        let budget = NatBudget::for_current_rlimit(256);
        let guest_mac = EthernetAddress(cfg.mac);
        let mut stack = Self {
            cfg,
            egress,
            budget,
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
            tx_oversized_dropped: 0,
            egress_blocked: 0,
            dns_invalid_dropped: 0,
            udp_spoof_dropped: 0,
        };
        // Pre-warm smoltcp's ARP neighbor cache with (GUEST_IP -> configured guest MAC)
        // so inbound `hostfwd` SYNs can be sent immediately without waiting for an ARP roundtrip.
        stack.seed_guest_neighbor(guest_mac);
        Ok(stack)
    }

    #[inline]
    pub(super) fn total_nat_sockets(&self) -> usize {
        self.tcp_proxies.len() + self.udp_flows.len()
    }

    /// Return the actual bound host TCP ports for configured `hostfwd` listeners (useful when port=0).
    pub fn hostfwd_bound_ports(&self) -> Vec<(u16, u16)> {
        self.listeners.iter().map(|l| (l.bound_port, l.guest_port)).collect()
    }

    /// Raw kqueue descriptor for external wake registration.
    pub fn kq_raw(&self) -> RawFd {
        self.kq.raw()
    }

    /// Number of host->guest frames currently queued for the RX virtqueue.
    pub fn tx_to_guest_len(&self) -> usize {
        self.phy.tx_to_guest.len()
    }

    /// Returns `true` when no host->guest frames are pending for the RX virtqueue.
    pub fn tx_to_guest_is_empty(&self) -> bool {
        self.phy.tx_to_guest.is_empty()
    }

    /// Count of host->guest frames dropped because `tx_to_guest` hit its frame or byte cap.
    pub fn tx_dropped_count(&self) -> u64 {
        self.phy.tx_to_guest.dropped()
    }

    /// Count of guest->host frames dropped because `rx_from_guest` hit its frame or byte cap.
    pub fn rx_dropped_count(&self) -> u64 {
        self.phy.rx_from_guest.dropped()
    }

    /// Count of oversized/unreadable guest TX descriptor chains dropped before allocation.
    pub fn tx_oversized_dropped_count(&self) -> u64 {
        self.tx_oversized_dropped
    }

    /// Count of outbound guest packets blocked by the shared `EgressPolicy`.
    pub fn egress_blocked_count(&self) -> u64 {
        self.egress_blocked
    }

    /// Count of invalid / non-DNS payloads rejected by the DNS proxy.
    pub fn dns_invalid_dropped_count(&self) -> u64 {
        self.dns_invalid_dropped
    }

    /// Count of spoofed third-party UDP datagrams dropped by peer pinning.
    pub fn udp_spoof_dropped_count(&self) -> u64 {
        self.udp_spoof_dropped
    }

    /// Record a dropped oversized guest TX chain.
    pub fn record_tx_oversized_drop(&mut self) {
        self.tx_oversized_dropped = self.tx_oversized_dropped.saturating_add(1);
    }

    #[cfg(test)]
    pub(super) fn egress_mut(&mut self) -> &mut EgressPolicy {
        &mut self.egress
    }

    #[cfg(test)]
    pub(super) fn set_dns_server(&mut self, addr: SocketAddrV4) {
        self.dns_server = addr;
    }

    #[cfg(test)]
    pub(super) fn udp_flow_local_addr(&self, key: (u16, Ipv4Address, u16)) -> Option<SocketAddrV4> {
        self.udp_flows.get(&key).and_then(|f| match f.sock.local_addr().ok()? {
            std::net::SocketAddr::V4(v4) => Some(v4),
            std::net::SocketAddr::V6(_) => None,
        })
    }

    fn now_smol(&self) -> SmolInstant {
        SmolInstant::from_millis(self.start.elapsed().as_millis() as i64)
    }

    pub(super) fn alloc_ephemeral_port(&mut self) -> u16 {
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
        let _ = self.phy.rx_from_guest.push(frame);
        let now = self.now_smol();
        self.iface.poll(now, &mut self.phy, &mut self.sockets);
        self.phy.tx_to_guest.clear();
    }

    /// Enqueue an Ethernet frame transmitted by the guest for immediate processing.
    pub fn ingest_guest_frame(&mut self, frame: &[u8]) {
        if frame.len() < 14 {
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
        self.phy.tx_to_guest.pop()
    }

    /// Drain all pending Ethernet frames destined for the guest.
    pub fn drain_tx_to_guest(&mut self) -> Vec<Vec<u8>> {
        self.phy.tx_to_guest.drain_all()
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
        let mut timeout = self
            .iface
            .poll_delay(now, &self.sockets)
            .map(|d| Duration::from_micros(d.total_micros().max(1000)));

        let now_std = Instant::now();
        for proxy in &self.tcp_proxies {
            let state = self.sockets.get::<TcpSocket>(proxy.handle).state();
            if proxy.connecting
                || matches!(state, TcpState::Listen | TcpState::SynSent | TcpState::SynReceived)
            {
                let rem = TCP_HALF_OPEN_TIMEOUT.saturating_sub(now_std.duration_since(proxy.last_activity));
                timeout = Some(timeout.map_or(rem, |cur| cur.min(rem)));
            }
        }
        if !self.udp_flows.is_empty() {
            let udp_tick = Duration::from_secs(10);
            timeout = Some(timeout.map_or(udp_tick, |cur| cur.min(udp_tick)));
        }
        timeout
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
                let _ = self.phy.rx_from_guest.push(frame.to_vec());
            }
        } else if operation == ArpOperation::Reply {
            // Pass guest ARP replies directly to smoltcp to populate neighbor cache.
            let _ = self.phy.rx_from_guest.push(frame.to_vec());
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
        let _ = self.phy.tx_to_guest.push(buf);
    }

    fn handle_ipv4(&mut self, frame: &[u8], eth: &EthernetFrame<&[u8]>) {
        let Ok(ip_pkt) = Ipv4Packet::new_checked(eth.payload()) else {
            return;
        };
        let dst_ip = ip_pkt.dst_addr();
        let src_ip = ip_pkt.src_addr();
        let proto = ip_pkt.next_header();

        // 1. Built-in DHCPv4 Server (68 -> 67): allowed with src_ip == 0.0.0.0 or GUEST_IP.
        if proto == IpProtocol::Udp
            && let Ok(udp) = UdpPacket::new_checked(ip_pkt.payload())
            && udp.src_port() == 68
            && udp.dst_port() == 67
        {
            self.handle_dhcp(eth.src_addr(), udp.payload());
            return;
        }

        // Reject spoofed guest source IPs on all non-DHCP IPv4 frames.
        if src_ip != GUEST_IP {
            return;
        }

        let dst_std = Ipv4Addr::from(dst_ip.octets());

        match proto {
            IpProtocol::Udp => {
                let Ok(udp) = UdpPacket::new_checked(ip_pkt.payload()) else {
                    return;
                };
                let sport = udp.src_port();
                let dport = udp.dst_port();
                let payload = udp.payload();

                // 2. Wire-validated DNS UDP Proxy (10.0.2.3:53).
                if dst_ip == DNS_IP && dport == 53 {
                    self.handle_udp_outbound(sport, dst_ip, dport, payload, true);
                    return;
                }
                // 3. Outbound UDP NAT gated by shared EgressPolicy.
                if self.egress.is_blocked_v4(dst_std) {
                    self.egress_blocked = self.egress_blocked.saturating_add(1);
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

                // Existing TCP connection (including inbound hostfwd from 10.0.2.2) passes directly.
                let already = self.tcp_proxies.iter().any(|p| {
                    let s = self.sockets.get::<TcpSocket>(p.handle);
                    s.local_endpoint() == Some(IpEndpoint::new(IpAddress::Ipv4(dst_ip), dport))
                        && s.remote_endpoint() == Some(IpEndpoint::new(IpAddress::Ipv4(src_ip), sport))
                });
                if !already {
                    // Enforce shared EgressPolicy on all new outbound TCP destinations.
                    if self.egress.is_blocked_v4(dst_std) {
                        self.egress_blocked = self.egress_blocked.saturating_add(1);
                        return;
                    }
                    if is_syn {
                        self.open_outbound_tcp(dst_ip, dport);
                    }
                }

                let _ = self.phy.rx_from_guest.push(frame.to_vec());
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
        let eth_repr =
            EthernetRepr { src_addr: GATEWAY_MAC, dst_addr: dst_mac, ethertype: EthernetProtocol::Ipv4 };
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
        let _ = self.phy.tx_to_guest.push(buf);
    }

    pub(super) fn emit_udp_frame(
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
        let eth_repr =
            EthernetRepr { src_addr: GATEWAY_MAC, dst_addr: dst_mac, ethertype: EthernetProtocol::Ipv4 };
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
        let _ = self.phy.tx_to_guest.push(buf);
    }
}
