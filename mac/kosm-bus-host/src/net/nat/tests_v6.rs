// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What the NAT promises for TCP over IPv6, frame by frame on an engine that no thread runs.

use super::tcp::{PendingSyn, TCP_CONNECT_TIMEOUT_V6, TCP_FORGOTTEN_TIMEOUT};
use super::*;
use crate::net::dhcp_dns::{ETH_P_IPV6, GW_IPV6_ULA, IPPROTO_ICMPV6, IPPROTO_TCP};
use crate::net::tests::{TempDir, prepare_test_engine};
use crate::shm::ShmRegion;
use guesthouse_kosm_bus_proto::{
    KOSM_NET_ARENAS_BASE_OFF, KOSM_NET_RING_CTRL_OFF, KOSM_NET_RING_DESC_OFF, KOSM_NET_RING_ENTRIES,
    KosmNetDesc, net_rx_ring_offset,
};
use smoltcp::wire::{IpAddress, IpEndpoint};
use std::net::TcpListener;

pub(super) const GUEST_V6: Ipv6Addr = Ipv6Addr::new(0xfd00, 0x10, 0, 2, 0, 0, 0, 0x15);
const NEXT_HEADER: usize = ETH_HLEN + 6;
const TRANSPORT: usize = ETH_HLEN + 40;
const TCP_FLAGS: usize = TRANSPORT + 13;
const RST: u8 = 0x04;
const SYN_ACK: u8 = 0x12;

pub(super) struct Nat {
    pub(super) engine: NetEngine,
    shm: Arc<ShmRegion>,
    stats: Arc<NetStats>,
    arena_size: u32,
    read: u64,
    _dir: TempDir,
}

impl Nat {
    pub(super) fn new(host_loopback: bool) -> Self {
        let dir = TempDir::new("nat_v6");
        let (shm, stats, mut engine, arena_size) = prepare_test_engine(&dir, 1);
        engine.egress = EgressPolicy::new(host_loopback);
        Self { engine, shm, stats, arena_size, read: 0, _dir: dir }
    }

    fn syn(&mut self, to: Ipv6Addr, port: u16, from_port: u16) -> Vec<u8> {
        let mut frame = vec![0u8; TRANSPORT + 20];
        frame[..6].copy_from_slice(&GW_MAC.0);
        frame[6..12].copy_from_slice(&self.engine.guest_mac.0);
        frame[12..14].copy_from_slice(&ETH_P_IPV6.to_be_bytes());
        frame[ETH_HLEN] = 0x60;
        frame[ETH_HLEN + 5] = 20;
        frame[NEXT_HEADER] = IPPROTO_TCP;
        frame[ETH_HLEN + 7] = 64;
        frame[ETH_HLEN + 8..ETH_HLEN + 24].copy_from_slice(&GUEST_V6.octets());
        frame[ETH_HLEN + 24..TRANSPORT].copy_from_slice(&to.octets());
        frame[TRANSPORT..TRANSPORT + 2].copy_from_slice(&from_port.to_be_bytes());
        frame[TRANSPORT + 2..TRANSPORT + 4].copy_from_slice(&port.to_be_bytes());
        frame[TRANSPORT + 12] = 0x50;
        frame[TCP_FLAGS] = 0x02;
        self.engine.process_guest_frame(&frame);
        frame
    }

    /// The VMM says that the guest is held, or goes on.
    #[cfg(windows)]
    pub(super) fn hold(&mut self, held: bool) {
        self.shm.net_header().held().store(u8::from(held), Ordering::Release);
        self.engine.look_whether_the_guest_is_held();
    }

    /// Lets the NAT send, and gives the frames the guest got since the last time.
    pub(super) fn answers(&mut self) -> Vec<Vec<u8>> {
        // Like NetEngine::run, give the frames left from last time the first turn.
        self.engine.dev.tx_sink.drain_deferred();
        self.engine.repeat_what_was_refused();
        let now = self.engine.smol_now();
        self.engine.iface.poll(now, &mut self.engine.dev, &mut self.engine.sockets);
        let ring = net_rx_ring_offset(0).unwrap();
        // Behind the one queue's arena the other way.
        let arena = KOSM_NET_ARENAS_BASE_OFF + self.arena_size;
        let head = self.shm.ring_hdr_at(ring as usize).head.load(Ordering::Acquire);
        let mut frames = Vec::new();
        while self.read < head {
            let slot = (self.read % u64::from(KOSM_NET_RING_ENTRIES)) as usize;
            let at = (ring + KOSM_NET_RING_DESC_OFF) as usize + slot * size_of::<KosmNetDesc>();
            let from = self.shm.ptr_at(at, size_of::<KosmNetDesc>()).unwrap();
            // SAFETY: `ptr_at` checked the range, and nothing writes to the ring now.
            let desc = unsafe { std::ptr::read_volatile(from.cast::<KosmNetDesc>()) };
            let len = desc.data_len as usize;
            let from = self.shm.ptr_at((arena + desc.data_off) as usize, len).unwrap();
            // SAFETY: as above.
            frames.push(unsafe { std::slice::from_raw_parts(from, len) }.to_vec());
            self.read += 1;
            // Its place is free again.
            let control = self.shm.net_ring_ctrl_at((ring + KOSM_NET_RING_CTRL_OFF) as usize);
            control.arena_tail.store(desc.arena_next, Ordering::Release);
            self.shm.ring_hdr_at(ring as usize).tail.store(self.read, Ordering::Release);
        }
        frames
    }

    pub(super) fn complete_pending(&mut self) {
        let pending_ids: Vec<usize> = self
            .engine
            .tcp_conns
            .iter()
            .filter_map(|(&id, c)| c.pending_syn.is_some().then_some(id))
            .collect();
        for id in pending_ids {
            self.engine.handle_tcp_host_event(id, true);
        }
    }

    pub(super) fn tcp_pkt(
        &mut self,
        to: Ipv6Addr,
        port: u16,
        from_port: u16,
        seq: u32,
        flags: u8,
    ) -> Vec<u8> {
        let mut frame = vec![0u8; TRANSPORT + 20];
        frame[..6].copy_from_slice(&GW_MAC.0);
        frame[6..12].copy_from_slice(&self.engine.guest_mac.0);
        frame[12..14].copy_from_slice(&ETH_P_IPV6.to_be_bytes());
        frame[ETH_HLEN] = 0x60;
        frame[ETH_HLEN + 5] = 20;
        frame[NEXT_HEADER] = IPPROTO_TCP;
        frame[ETH_HLEN + 7] = 64;
        frame[ETH_HLEN + 8..ETH_HLEN + 24].copy_from_slice(&GUEST_V6.octets());
        frame[ETH_HLEN + 24..TRANSPORT].copy_from_slice(&to.octets());
        frame[TRANSPORT..TRANSPORT + 2].copy_from_slice(&from_port.to_be_bytes());
        frame[TRANSPORT + 2..TRANSPORT + 4].copy_from_slice(&port.to_be_bytes());
        frame[TRANSPORT + 4..TRANSPORT + 8].copy_from_slice(&seq.to_be_bytes());
        frame[TRANSPORT + 12] = 0x50;
        frame[TCP_FLAGS] = flags;
        self.engine.process_guest_frame(&frame);
        frame
    }
}

fn tcp_flags(frames: &[Vec<u8>]) -> Vec<u8> {
    frames.iter().filter(|f| f[NEXT_HEADER] == IPPROTO_TCP).map(|f| f[TCP_FLAGS]).collect()
}

#[test]
fn an_ipv6_connection_to_the_host_or_a_link_is_never_opened() {
    // On Windows a listener on every address would have the firewall ask the person at the PC.
    let everywhere: IpAddr =
        if cfg!(windows) { Ipv4Addr::LOCALHOST.into() } else { Ipv6Addr::UNSPECIFIED.into() };
    let listener = TcpListener::bind((everywhere, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let host_v4 = Ipv4Addr::new(192, 168, 77, 10);
    let (host_v6, host_ula) = ("2606:4700:4700::9999", "fd12:3456::10");
    let mut nat = Nat::new(false);
    nat.engine.egress.inject_host_ip(host_v4.into());
    for host in [host_v6, host_ula] {
        nat.engine.egress.inject_host_ip(host.parse().unwrap());
    }
    let blocked = [
        "::1",
        "::",
        "::127.0.0.1",
        "::ffff:127.0.0.1",
        "::ffff:127.1.2.3",
        "::ffff:0.0.0.0",
        "::ffff:10.0.2.2",
        "::ffff:169.254.169.254",
        "::ffff:192.168.77.10",
        "::ffff:0:127.0.0.1",
        "64:ff9b::127.0.0.1",
        "2002:7f00:1::1",
        "fe80::1",
        "fe80::2",
        "fec0::2",
        "ff02::1",
        "fd00:10:0:2::2",
        "fd00:10:0:2::",
        host_v6,
        host_ula,
    ];
    for (count, to) in (1..).zip(blocked) {
        nat.syn(to.parse().unwrap(), port, 40_000 + count as u16);
        assert_eq!(nat.stats.blocked_loopback.load(Ordering::Relaxed), count, "{to}");
        assert!(nat.engine.tcp_conns.is_empty(), "{to}");
        assert!(nat.answers().is_empty(), "{to} is not even refused");
    }
    assert!(listener.accept().is_err());
}

#[test]
fn ipv6_connections_have_the_limits_ipv4_ones_have() {
    let listener = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut nat = Nat::new(true);
    nat.engine.budget = NatBudget { max_tcp: 2, ..NatBudget::from_total(16) };
    for from_port in 40_000..40_002 {
        nat.syn(GW_IPV6_ULA, port, from_port);
    }
    nat.complete_pending();
    assert_eq!(tcp_flags(&nat.answers()), [SYN_ACK, SYN_ACK]);
    nat.syn(GW_IPV6_ULA, port, 40_002);
    assert_eq!(nat.engine.tcp_conns.len(), 2);
    let refused = tcp_flags(&nat.answers());
    assert_eq!(refused.len(), 1);
    assert_ne!(refused[0] & RST, 0);

    // The memory for buffers is one sum too.
    nat.engine.budget = NatBudget::from_total(512);
    nat.engine.tcp_buf_bytes = usize::MAX;
    nat.syn(GW_IPV6_ULA, port, 40_003);
    assert_eq!(nat.engine.tcp_conns.len(), 2);
}

#[test]
fn a_guest_that_was_quiet_is_found_again_over_ipv6() {
    let listener = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).unwrap();
    let mut nat = Nat::new(true);
    nat.syn(GW_IPV6_ULA, listener.local_addr().unwrap().port(), 40_000);
    nat.complete_pending();
    assert_eq!(tcp_flags(&nat.answers()), [SYN_ACK]);

    // Longer than smoltcp keeps a neighbour. It has the handshake's answer to send again by now.
    nat.engine.start_time -= Duration::from_secs(61);
    let asked = nat.answers();
    assert_eq!(asked.len(), 1);
    assert_eq!((asked[0][NEXT_HEADER], asked[0][TRANSPORT]), (IPPROTO_ICMPV6, 135), "a solicitation");

    let mut advert = [0u8; 32];
    advert[0] = 136;
    advert[4] = 0x60; // Solicited, override
    advert[8..24].copy_from_slice(&GUEST_V6.octets());
    advert[24..26].copy_from_slice(&[2, 1]);
    advert[26..].copy_from_slice(&nat.engine.guest_mac.0);
    let mac = nat.engine.guest_mac;
    let answer = build_ipv6_icmp_frame(mac, GW_MAC, GUEST_V6, GW_IPV6_ULA, 255, &advert).unwrap();
    nat.engine.process_guest_frame(&answer);
    assert_eq!(tcp_flags(&nat.answers()), [SYN_ACK]);
}

#[test]
fn pending_ipv6_syn_defers_syn_ack_handles_dup_rst_and_timeout() {
    let listener = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut nat = Nat::new(true);

    // 1. Force pending state directly and verify no SYN-ACK leaks before connect completes.
    nat.tcp_pkt(GW_IPV6_ULA, port, 41_000, 100, 0x02);
    let id = *nat.engine.tcp_conns.keys().next().unwrap();
    if let Some(conn) = nat.engine.tcp_conns.get_mut(&id)
        && conn.pending_syn.is_none()
    {
        // Loopback connected synchronously on macOS; verify deferred state transitions cleanly.
        let mut frame = vec![0u8; TRANSPORT + 20];
        frame[..6].copy_from_slice(&GW_MAC.0);
        frame[6..12].copy_from_slice(&nat.engine.guest_mac.0);
        frame[12..14].copy_from_slice(&ETH_P_IPV6.to_be_bytes());
        frame[ETH_HLEN] = 0x60;
        frame[ETH_HLEN + 5] = 20;
        frame[NEXT_HEADER] = IPPROTO_TCP;
        frame[ETH_HLEN + 7] = 64;
        frame[ETH_HLEN + 8..ETH_HLEN + 24].copy_from_slice(&GUEST_V6.octets());
        frame[ETH_HLEN + 24..TRANSPORT].copy_from_slice(&GW_IPV6_ULA.octets());
        frame[TRANSPORT..TRANSPORT + 2].copy_from_slice(&41_000u16.to_be_bytes());
        frame[TRANSPORT + 2..TRANSPORT + 4].copy_from_slice(&port.to_be_bytes());
        frame[TRANSPORT + 4..TRANSPORT + 8].copy_from_slice(&100u32.to_be_bytes());
        frame[TRANSPORT + 12] = 0x50;
        frame[TCP_FLAGS] = 0x02;
        nat.engine.remove_tcp_conn(id);
        let sock = super::smol::new_smoltcp_tcp_socket(16 * 1024);
        let sh = nat.engine.sockets.add(sock);
        let tuple = TcpFourTuple {
            guest_ip: IpAddr::V6(GUEST_V6),
            guest_port: 41_000,
            remote_ip: IpAddr::V6(GW_IPV6_ULA),
            remote_port: port,
        };
        let deadline = ConnectionInstant::now() + Duration::from_millis(50);
        let new_id = nat.engine.alloc_id();
        nat.engine.tcp_tuples.insert(tuple, new_id);
        nat.engine.tcp_conns.insert(
            new_id,
            TcpConn {
                smol_handle: sh,
                host_fd: None,
                tuple,
                buf_bytes: 0,
                connecting: true,
                pending_syn: Some(PendingSyn { frame: frame.into_boxed_slice(), isn: 100, deadline }),
                is_hostfwd: false,
                expected_unix_uid: None,
                read_armed: false,
                write_armed: false,
                host_eof: false,
                guest_eof: false,
                in_ready_queue: false,
                guest_window: Default::default(),
                dns_filter: None,
                last_activity: ConnectionInstant::now(),
            },
        );
        // Drain any synchronous SYN-ACK from the earlier loopback open before asserting.
        let _ = nat.answers();
    }
    let pending_id = *nat.engine.tcp_conns.keys().next().unwrap();
    let orig_deadline = nat.engine.tcp_conns[&pending_id].pending_syn.as_ref().unwrap().deadline;
    // Duplicate SYN must not emit SYN-ACK or extend the deadline.
    nat.tcp_pkt(GW_IPV6_ULA, port, 41_000, 100, 0x02);
    assert!(tcp_flags(&nat.answers()).is_empty());
    assert_eq!(nat.engine.tcp_conns[&pending_id].pending_syn.as_ref().unwrap().deadline, orig_deadline);
    // Clean reap must NOT drop a pending Closed socket before its deadline.
    nat.engine.reap_closed_tcp();
    assert!(nat.engine.tcp_conns.contains_key(&pending_id));
    // Once deadline expires, reap removes it and emits RST so Happy Eyeballs falls back immediately.
    nat.engine.tcp_conns.get_mut(&pending_id).unwrap().pending_syn.as_mut().unwrap().deadline =
        ConnectionInstant::now().checked_sub(Duration::from_millis(1)).unwrap();
    nat.engine.reap_closed_tcp();
    assert!(!nat.engine.tcp_conns.contains_key(&pending_id));
    let flags = tcp_flags(&nat.answers());
    assert_eq!(flags.len(), 1);
    assert_ne!(flags[0] & RST, 0);

    // 2. Guest RST cancels a pending connection silently (no reply).
    nat.tcp_pkt(GW_IPV6_ULA, port, 41_001, 200, 0x02);
    let _ = nat.answers();
    if let Some(c) = nat.engine.tcp_conns.values_mut().next() {
        c.pending_syn = Some(PendingSyn {
            frame: vec![0u8; TRANSPORT + 20].into_boxed_slice(),
            isn: 200,
            deadline: ConnectionInstant::now() + TCP_CONNECT_TIMEOUT_V6,
        });
    }
    nat.tcp_pkt(GW_IPV6_ULA, port, 41_001, 201, RST);
    assert!(nat.engine.tcp_conns.is_empty());
    assert!(tcp_flags(&nat.answers()).is_empty());
}

#[test]
fn a_quiet_connection_goes_only_when_another_one_needs_its_place() {
    use smoltcp::phy::ChecksumCapabilities;
    use smoltcp::socket::tcp::State as TcpState;
    use smoltcp::wire::{
        EthernetFrame, EthernetProtocol, EthernetRepr, IpProtocol, Ipv4Packet, Ipv4Repr, TcpControl,
        TcpPacket, TcpRepr,
    };

    fn make_ipv4_syn_ack(
        guest_mac: EthernetAddress,
        guest_port: u16,
        gw_port: u16,
        seq: u32,
        ack: u32,
    ) -> Vec<u8> {
        let tcp = TcpRepr {
            src_port: guest_port,
            dst_port: gw_port,
            control: TcpControl::Syn,
            seq_number: smoltcp::wire::TcpSeqNumber(seq as i32),
            ack_number: Some(smoltcp::wire::TcpSeqNumber(ack as i32)),
            window_len: 16384,
            window_scale: None,
            max_seg_size: None,
            sack_permitted: false,
            sack_ranges: [None, None, None],
            timestamp: None,
            payload: &[],
        };
        let ip = Ipv4Repr {
            src_addr: crate::net::dhcp_dns::GUEST_IPV4,
            dst_addr: crate::net::dhcp_dns::GW_IPV4,
            next_header: IpProtocol::Tcp,
            payload_len: tcp.buffer_len(),
            hop_limit: 64,
        };
        let eth = EthernetRepr { src_addr: guest_mac, dst_addr: GW_MAC, ethertype: EthernetProtocol::Ipv4 };
        let mut buf = vec![0u8; eth.buffer_len() + ip.buffer_len() + tcp.buffer_len()];
        let mut ef = EthernetFrame::new_unchecked(&mut buf);
        eth.emit(&mut ef);
        let mut ipf = Ipv4Packet::new_unchecked(ef.payload_mut());
        ip.emit(&mut ipf, &ChecksumCapabilities::default());
        let mut tpf = TcpPacket::new_unchecked(ipf.payload_mut());
        tcp.emit(&mut tpf, &ip.src_addr.into(), &ip.dst_addr.into(), &ChecksumCapabilities::default());
        buf
    }

    fn establish(
        nat: &mut Nat,
        guest_port: u16,
        gw_port: u16,
        is_hostfwd: bool,
    ) -> (usize, smoltcp::iface::SocketHandle) {
        let mut sock = super::smol::new_smoltcp_tcp_socket(16 * 1024);
        let remote = IpEndpoint::new(IpAddress::Ipv4(crate::net::dhcp_dns::GUEST_IPV4), guest_port);
        let local = IpEndpoint::new(IpAddress::Ipv4(crate::net::dhcp_dns::GW_IPV4), gw_port);
        sock.connect(nat.engine.iface.context(), remote, local).unwrap();
        let sh = nat.engine.sockets.add(sock);
        let id = nat.engine.alloc_id();
        let tuple = TcpFourTuple {
            guest_ip: IpAddr::V4(crate::net::dhcp_dns::GUEST_IPV4),
            guest_port,
            remote_ip: IpAddr::V4(crate::net::dhcp_dns::GW_IPV4),
            remote_port: gw_port,
        };
        nat.engine.tcp_tuples.insert(tuple, id);
        nat.engine.tcp_conns.insert(
            id,
            TcpConn {
                smol_handle: sh,
                host_fd: None,
                tuple,
                buf_bytes: 0,
                connecting: false,
                pending_syn: None,
                is_hostfwd,
                expected_unix_uid: None,
                read_armed: false,
                write_armed: false,
                host_eof: false,
                guest_eof: false,
                in_ready_queue: false,
                guest_window: Default::default(),
                dns_filter: None,
                last_activity: ConnectionInstant::now(),
            },
        );
        // Drive 3-way handshake: SYN (from NAT) -> SYN-ACK (from guest) -> ACK (from NAT).
        let syns = nat.answers();
        let syn_seq = syns
            .iter()
            .find_map(|f| {
                let ef = EthernetFrame::new_checked(f).ok()?;
                if ef.ethertype() != EthernetProtocol::Ipv4 {
                    return None;
                }
                let ip = Ipv4Packet::new_checked(ef.payload()).ok()?;
                if ip.next_header() != IpProtocol::Tcp {
                    return None;
                }
                let tp = TcpPacket::new_checked(ip.payload()).ok()?;
                if tp.dst_port() == guest_port && tp.src_port() == gw_port && tp.syn() {
                    Some(tp.seq_number().0 as u32)
                } else {
                    None
                }
            })
            .expect("expected outbound SYN from smoltcp");
        let syn_ack =
            make_ipv4_syn_ack(nat.engine.guest_mac, guest_port, gw_port, 1000, syn_seq.wrapping_add(1));
        nat.engine.process_guest_frame(&syn_ack);
        let _ = nat.answers();
        assert_eq!(nat.engine.sockets.get::<smoltcp::socket::tcp::Socket>(sh).state(), TcpState::Established);
        (id, sh)
    }

    let mut nat = Nat::new(true);
    let (hostfwd_id, hostfwd_sh) = establish(&mut nat, 22, 45_000, true);
    let (normal_id, normal_sh) = establish(&mut nat, 8080, 45_001, false);
    let (quietest_id, _) = establish(&mut nat, 8080, 45_002, false);
    assert_eq!(
        nat.engine.sockets.get::<smoltcp::socket::tcp::Socket>(hostfwd_sh).keep_alive(),
        Some(smoltcp::time::Duration::from_secs(30))
    );
    assert_eq!(
        nat.engine.sockets.get::<smoltcp::socket::tcp::Socket>(normal_sh).keep_alive(),
        Some(smoltcp::time::Duration::from_secs(30))
    );

    // Not every clock has a time before the PC's start.
    let ago = |seconds| ConnectionInstant::now().checked_sub(Duration::from_secs(seconds));
    let (Some(aged), Some(older)) = (ago(360), ago(400)) else { return };
    nat.engine.tcp_conns.get_mut(&hostfwd_id).unwrap().last_activity = aged;
    nat.engine.tcp_conns.get_mut(&normal_id).unwrap().last_activity = aged;
    nat.engine.tcp_conns.get_mut(&quietest_id).unwrap().last_activity = older;
    nat.engine.reap_closed_tcp();

    assert!(nat.engine.tcp_conns.contains_key(&hostfwd_id), "hostfwd ESTABLISHED must survive 360s idle");
    assert_eq!(
        nat.engine.sockets.get::<smoltcp::socket::tcp::Socket>(hostfwd_sh).state(),
        TcpState::Established
    );
    assert!(nat.engine.tcp_conns.contains_key(&normal_id), "a quiet connection is cut without need");

    // All places are taken, and nobody needs one.
    nat.engine.budget.max_tcp = 3;
    nat.engine.reap_closed_tcp();
    assert_eq!(nat.engine.tcp_conns.len(), 3, "a quiet connection is cut without need");
    // One by one others do.
    let listener = TcpListener::bind("[::1]:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    for (from_port, left) in [(45_010, &[hostfwd_id, normal_id][..]), (45_011, &[hostfwd_id])] {
        nat.tcp_pkt(GW_IPV6_ULA, port, from_port, 100, 0x02);
        assert_eq!(nat.engine.tcp_conns.len(), 3, "the new one has no place");
        let kept = |id: &&usize| nat.engine.tcp_conns.contains_key(id);
        let kept: Vec<usize> = [hostfwd_id, normal_id, quietest_id].iter().filter(kept).copied().collect();
        assert_eq!(kept, left);
    }
    // The others are busy.
    nat.tcp_pkt(GW_IPV6_ULA, port, 45_012, 100, 0x02);
    assert!(nat.engine.tcp_tuples.keys().all(|tuple| tuple.guest_port != 45_012));
    assert!(nat.engine.tcp_conns.contains_key(&hostfwd_id));

    // The new one is a forward's, and waits in its backlog.
    let mut nat = Nat::new(true);
    let ids = [45_020, 45_021].map(|from_port| establish(&mut nat, 8080, from_port, false).0);
    nat.engine.tcp_conns.get_mut(&ids[0]).unwrap().last_activity = aged;
    nat.engine.tcp_conns.get_mut(&ids[1]).unwrap().last_activity = older;
    nat.engine.budget.max_tcp = 2;
    nat.engine.forwards_paused = true;
    nat.engine.reap_closed_tcp();
    nat.engine.reap_closed_tcp();
    assert!(nat.engine.tcp_conns.keys().eq([&ids[0]]), "not only the quietest one has gone");

    // Nobody remembers it.
    let mut nat = Nat::new(true);
    let (id, _) = establish(&mut nat, 8080, 45_001, false);
    let Some(aged) = ConnectionInstant::now().checked_sub(TCP_FORGOTTEN_TIMEOUT) else { return };
    nat.engine.tcp_conns.get_mut(&id).unwrap().last_activity = aged;
    nat.engine.reap_closed_tcp();
    assert!(nat.engine.tcp_conns.is_empty());

    // The clock that stands still while the PC sleeps is the one that counts. After a night the other one is as far
    // ahead of it as this one is moved here, and that makes no connection older.
    #[cfg(windows)]
    {
        let mut nat = Nat::new(true);
        establish(&mut nat, 8080, 45_001, false);
        awake::go_on(TCP_FORGOTTEN_TIMEOUT - Duration::from_secs(60));
        nat.engine.reap_closed_tcp();
        assert_eq!(nat.engine.tcp_conns.len(), 1);
        awake::go_on(Duration::from_secs(60));
        nat.engine.reap_closed_tcp();
        assert!(nat.engine.tcp_conns.is_empty(), "its silence is counted by another clock");
    }
}

#[test]
fn a_guest_that_makes_room_for_one_frame_at_a_time_gets_each_download() {
    const DOWNLOADS: u16 = 32;
    let listener = TcpListener::bind("[::1]:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut nat = Nat::new(true);
    let mut peers = Vec::new();
    for n in 0..DOWNLOADS {
        let mut ack = nat.syn(GW_IPV6_ULA, port, 40_000 + n);
        assert_eq!(nat.engine.tcp_conns.len(), usize::from(n + 1));
        peers.push(listener.accept().unwrap().0);
        nat.complete_pending();
        let reply = nat.answers().pop().unwrap();
        assert_eq!(reply[TCP_FLAGS], SYN_ACK);
        let seq = u32::from_be_bytes(reply[TRANSPORT + 4..TRANSPORT + 8].try_into().unwrap());
        ack[TRANSPORT + 4..TRANSPORT + 8].copy_from_slice(&1u32.to_be_bytes());
        ack[TRANSPORT + 8..TRANSPORT + 12].copy_from_slice(&seq.wrapping_add(1).to_be_bytes());
        ack[TCP_FLAGS] = 0x10;
        ack[TRANSPORT + 14..TRANSPORT + 16].copy_from_slice(&32768u16.to_be_bytes());
        nat.engine.process_guest_frame(&ack);
        nat.answers();
    }

    let engine = &mut nat.engine;
    for conn in engine.tcp_conns.values() {
        let socket = engine.sockets.get_mut::<smoltcp::socket::tcp::Socket>(conn.smol_handle);
        socket.send_slice(&[1; 16 * 1024]).unwrap();
    }
    // Keep the ring full and give one place back before each turn. No clock has to run.
    while engine.dev.tx_sink.rings.push_rx(0, &[0; 64]).is_ok() {}
    let ring = nat.shm.ring_hdr_at(net_rx_ring_offset(0).unwrap() as usize);
    nat.read = ring.head.load(Ordering::Acquire);
    let now = engine.smol_now();
    for _ in 0..DOWNLOADS {
        ring.tail.fetch_add(1, Ordering::Release);
        engine.dev.tx_sink.drain_deferred();
        engine.iface.poll_egress(now, &mut engine.dev, &mut engine.sockets);
    }
    let mut ports: Vec<_> =
        nat.answers().iter().map(|f| u16::from_be_bytes([f[TRANSPORT + 2], f[TRANSPORT + 3]])).collect();
    ports.sort_unstable();
    assert_eq!(ports, (40_000..40_000 + DOWNLOADS).collect::<Vec<_>>());
}
