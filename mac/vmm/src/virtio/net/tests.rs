// SPDX-License-Identifier: GPL-2.0-or-later
//! Unit tests for `virtio-net` and `NetStack`.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpStream};
use std::thread;
use std::time::Duration;

use smoltcp::phy::ChecksumCapabilities;
use smoltcp::wire::{
    ArpOperation, ArpPacket, ArpRepr, DhcpMessageType, DhcpPacket, DhcpRepr, EthernetAddress, EthernetFrame,
    EthernetProtocol, EthernetRepr, IpAddress, IpProtocol, Ipv4Address, Ipv4Packet, Ipv4Repr, TcpControl,
    TcpPacket, TcpRepr, UdpPacket, UdpRepr,
};

use super::*;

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
