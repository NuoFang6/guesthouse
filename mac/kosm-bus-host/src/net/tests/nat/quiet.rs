// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What the NAT does while its guest does nothing.

use super::*;
use crate::net::ring::NetRingSet;
use guesthouse_kosm_bus_proto::KOSM_NET_RING_ENTRIES;

/// The guest's own TCP, which knows the gateway.
fn guest(cfg: &NetConfig) -> (GuestSmolDevice, Interface) {
    let mut dev =
        GuestSmolDevice { mtu: cfg.mtu as usize, rx_queue: VecDeque::new(), tx_queue: VecDeque::new() };
    let mac = EthernetAddress(cfg.mac);
    let config = IfaceConfig::new(HardwareAddress::Ethernet(mac));
    let mut iface = Interface::new(config, &mut dev, SmolInstant::from_micros(0));
    iface.update_ip_addrs(|addrs| addrs.push(IpCidr::new(IpAddress::Ipv4(GUEST_IPV4), 24)).unwrap());
    dev.rx_queue.push_back(build_arp_reply(GW_MAC, GW_IPV4, mac, GUEST_IPV4).to_vec());
    (dev, iface)
}

fn waits_for_a_connection() -> tcp::Socket<'static> {
    let mut socket = tcp::Socket::new(
        tcp::SocketBuffer::new(vec![0u8; 4 * 1024 * 1024]),
        tcp::SocketBuffer::new(vec![0u8; 65_536]),
    );
    socket.set_ack_delay(None);
    socket.listen(5201).unwrap();
    socket
}

/// A guest that takes no frames, as a paused machine, while downloads go on. The NAT has more for it than
/// the ring holds, and must neither turn in circles until there is room nor miss it when there is.
#[test]
fn a_guest_that_stands_still_costs_nothing_and_loses_nothing() {
    // Of each one, 1 MiB may be on the way, which in frames of this size is most of the ring.
    const CONNECTIONS: usize = 4;
    const SIZE: usize = 6 * 1024 * 1024;
    let dir = TempDir::new("quiet");
    let cfg = NetConfig {
        num_queues: 1,
        mtu: 1500,
        host_fwds: vec![NetHostFwd { host_port: 0, guest_port: 5201, udp: false }],
        ..NetConfig::default()
    };
    let svc = NetService::start(dir.path(), &cfg, Arc::new(HostCallbacks::default())).unwrap();
    let mut shm = GuestShm::map(svc.shm_fd());
    let port = svc.bound_hostfwd_ports()[0].0;
    let send = move || {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let data: Vec<u8> = (0..SIZE).map(|i| (i % 251) as u8).collect();
        stream.write_all(&data).unwrap();
        stream.shutdown(std::net::Shutdown::Write).unwrap();
        assert_eq!(stream.read(&mut [0; 1]).unwrap(), 0);
    };
    let senders: Vec<_> = (0..CONNECTIONS).map(|_| thread::spawn(send)).collect();

    let (mut dev, mut iface) = guest(&cfg);
    let mut sockets = SocketSet::new(Vec::new());
    let mut downloads: Vec<_> =
        (0..CONNECTIONS).map(|_| (sockets.add(waits_for_a_connection()), 0usize)).collect();

    let started = Instant::now();
    let mut stood_still = 0;
    while downloads.iter().any(|(handle, _)| sockets.get::<tcp::Socket>(*handle).state() != TcpState::Closed)
    {
        let got: usize = downloads.iter().map(|(_, got)| got).sum();
        assert!(started.elapsed() < Duration::from_secs(60), "{got} bytes came");
        if stood_still < 3 && got > (stood_still + 1) * 4 * 1024 * 1024 {
            stood_still += 1;
            // It answers what it got before it stops, or the NAT waits for that, and not for room.
            let stopped = Instant::now();
            while let Some(frame) = dev.tx_queue.front() {
                if shm.send_tx(&svc, 0, frame, 0, 0) {
                    dev.tx_queue.pop_front();
                } else {
                    assert!(stopped.elapsed() < Duration::from_secs(20), "the NAT takes nothing");
                    thread::sleep(Duration::from_millis(1));
                }
            }
            let ring = shm.ring_hdr(shm.hdr().rx_ring_off[0].load(Ordering::Relaxed));
            let waiting = || ring.head.load(Ordering::Acquire) - ring.tail.load(Ordering::Acquire);
            // On a busy PC neither the NAT nor the senders may get to run for a while.
            while waiting() < u64::from(KOSM_NET_RING_ENTRIES) {
                assert!(stopped.elapsed() < Duration::from_secs(20), "{} frames in the ring", waiting());
                thread::sleep(Duration::from_millis(5));
            }
            // Until everything on the way has come.
            thread::sleep(Duration::from_millis(500));
            let before = svc.smol_poll_count();
            thread::sleep(Duration::from_millis(300));
            let turns = svc.smol_poll_count() - before;
            assert!(turns < 20, "the NAT went round {turns} times for a guest that stands still");
            // The guest takes what is there and sends nothing, so that the NAT only hears of the room if it
            // asked to. There is more that it may send without an answer.
            while let Some((_, frame, _)) = shm.try_recv_rx(&svc) {
                dev.rx_queue.push_back(frame);
            }
            let more = shm.recv_rx_timeout(&svc, Duration::from_secs(5));
            dev.rx_queue.push_back(more.expect("the NAT sleeps on, with room in the ring").1);
        }
        while let Some((_, frame, _)) = shm.try_recv_rx(&svc) {
            dev.rx_queue.push_back(frame);
        }
        let now = SmolInstant::from_micros(started.elapsed().as_micros() as i64);
        iface.poll(now, &mut dev, &mut sockets);
        for (handle, got) in &mut downloads {
            let socket = sockets.get_mut::<tcp::Socket>(*handle);
            if socket.can_recv() {
                socket
                    .recv(|data| {
                        assert!(data.iter().zip(*got..).all(|(byte, at)| usize::from(*byte) == at % 251));
                        *got += data.len();
                        (data.len(), ())
                    })
                    .unwrap();
            } else if socket.state() == TcpState::CloseWait {
                socket.close();
            }
        }
        while let Some(frame) = dev.tx_queue.front() {
            if !shm.send_tx(&svc, 0, frame, 0, 0) {
                break;
            }
            dev.tx_queue.pop_front();
        }
        thread::yield_now();
    }
    assert!(downloads.iter().all(|(_, got)| *got == SIZE), "{downloads:?}");
    assert_eq!(stood_still, 3);
    senders.into_iter().for_each(|sender| sender.join().unwrap());
}

/// Its FIN comes while downloads have filled the ring, so the answer has to wait for room. The guest's clock stands
/// still here, so it doesn't ask again.
#[test]
fn a_connection_that_ends_while_the_ring_is_full_ends_in_the_guest_too() {
    const DOWNLOADS: usize = 4;
    const SIZE: usize = 3 * 1024 * 1024;
    let dir = TempDir::new("last_answer");
    let cfg = NetConfig {
        num_queues: 1,
        mtu: 1500,
        host_fwds: vec![NetHostFwd { host_port: 0, guest_port: 5201, udp: false }],
        ..NetConfig::default()
    };
    let svc = NetService::start(dir.path(), &cfg, Arc::new(HostCallbacks::default())).unwrap();
    let mut shm = GuestShm::map(svc.shm_fd());
    let port = svc.bound_hostfwd_ports()[0].0;
    let (mut dev, mut iface) = guest(&cfg);
    let mut sockets = SocketSet::new(Vec::new());
    let handles: Vec<_> = (0..=DOWNLOADS).map(|_| sockets.add(waits_for_a_connection())).collect();
    let (ends, downloads) = handles.split_first().unwrap();
    let started = Instant::now();
    let in_time = |what: &str| assert!(started.elapsed() < Duration::from_secs(60), "{what}");
    let mut turn = |sockets: &mut SocketSet<'static>, takes_frames: bool| {
        while takes_frames && let Some((_, frame, _)) = shm.try_recv_rx(&svc) {
            dev.rx_queue.push_back(frame);
        }
        iface.poll(SmolInstant::from_micros(0), &mut dev, sockets);
        while let Some(frame) = dev.tx_queue.front()
            && shm.send_tx(&svc, 0, frame, 0, 0)
        {
            dev.tx_queue.pop_front();
        }
        let ring = shm.ring_hdr(shm.hdr().rx_ring_off[0].load(Ordering::Relaxed));
        let waiting = ring.head.load(Ordering::Acquire) - ring.tail.load(Ordering::Acquire);
        thread::yield_now();
        (dev.tx_queue.is_empty(), waiting == u64::from(KOSM_NET_RING_ENTRIES))
    };

    // The host has nothing to say on this one, and the guest has yet to close its own side.
    let mut quiet = TcpStream::connect(("127.0.0.1", port)).unwrap();
    // Now, as macOS refuses it once both ends have closed.
    quiet.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    quiet.shutdown(std::net::Shutdown::Write).unwrap();
    while sockets.get::<tcp::Socket>(*ends).state() != TcpState::CloseWait {
        in_time("the host's end never came");
        turn(&mut sockets, true);
    }
    let send = move || TcpStream::connect(("127.0.0.1", port)).unwrap().write_all(&vec![7; SIZE]).unwrap();
    let senders: Vec<_> = (0..DOWNLOADS).map(|_| thread::spawn(send)).collect();
    while !downloads.iter().all(|&handle| sockets.get::<tcp::Socket>(handle).can_recv()) {
        in_time("not all downloads began");
        turn(&mut sockets, true);
    }
    while turn(&mut sockets, false) != (true, true) {
        in_time("the ring never got full");
    }
    // Then the NAT has filled its own queue behind the ring too.
    thread::sleep(Duration::from_millis(300));

    sockets.get_mut::<tcp::Socket>(*ends).close();
    turn(&mut sockets, false);
    assert_eq!(sockets.get::<tcp::Socket>(*ends).state(), TcpState::LastAck);
    assert_eq!(quiet.read(&mut [0; 1]).unwrap(), 0, "the guest's end came to the host");
    thread::sleep(Duration::from_millis(300));

    while sockets.get::<tcp::Socket>(*ends).state() != TcpState::Closed {
        in_time("the guest waits for the answer to its FIN");
        turn(&mut sockets, true);
        for &handle in downloads {
            let _ = sockets.get_mut::<tcp::Socket>(handle).recv(|data| (data.len(), ()));
        }
    }
    drop(svc);
    senders.into_iter().for_each(|sender| _ = sender.join());
}

/// The guest only rings when it was asked to, and nothing else may come from it for a long time.
#[test]
fn a_guest_with_a_full_ring_is_asked_to_ring() {
    const LEN: usize = 1514;
    let dir = TempDir::new("full_ring");
    let cfg = NetConfig { num_queues: 1, ..NetConfig::default() };
    let shm = crate::net::init_net_shm(dir.path(), &cfg).unwrap();
    let callbacks = Arc::new(HostCallbacks::default());
    let (_, mut rings) = NetRingSet::new(Arc::clone(&shm.shm), callbacks, 1, shm.arena_size).into_parts();
    let ring = shm.shm.ring_hdr_at(shm.shm.net_header().rx_ring_off[0].load(Ordering::Relaxed) as usize);
    for _ in 0..KOSM_NET_RING_ENTRIES {
        assert!(rings.can_push_rx_or_asks(LEN));
        rings.push_rx(0, &[0; LEN]).unwrap();
    }
    assert_eq!(ring.prod_sleeping.load(Ordering::Acquire), 0, "not while there was room");
    assert!(!rings.can_push_rx_or_asks(LEN));
    assert_ne!(ring.prod_sleeping.load(Ordering::Acquire), 0);
    ring.tail.fetch_add(1, Ordering::AcqRel);
    assert!(rings.can_push_rx_or_asks(LEN));
}

/// `127.0.0.1` answers pings on every PC, and a ping of it never leaves this one.
#[cfg(windows)]
#[test]
fn a_ping_goes_out_without_elevation_and_the_answer_comes_back() {
    use crate::net::dhcp_dns::build_ipv4_icmp_frame;
    let dir = TempDir::new("ping");
    let ping = |host_loopback: bool| {
        let cfg = NetConfig { host_loopback, ..NetConfig::default() };
        let svc = NetService::start(dir.path(), &cfg, Arc::new(HostCallbacks::default())).unwrap();
        let mut shm = GuestShm::map(svc.shm_fd());
        let mac = EthernetAddress(cfg.mac);
        let mut request = vec![8, 0, 0, 0, 0x12, 0x34, 0, 7];
        request.extend((0..1000u32).map(|n| n as u8));
        let checksum = internet_checksum(&request);
        request[2..4].copy_from_slice(&checksum.to_be_bytes());
        let frame = build_ipv4_icmp_frame(mac, GW_MAC, GUEST_IPV4, Ipv4Addr::LOCALHOST, 1, 0, &request);
        assert!(shm.send_tx(&svc, 0, &frame.unwrap(), 0, 0));
        let patience = Duration::from_millis(if host_loopback { 5000 } else { 200 });
        (request, shm.recv_rx_timeout(&svc, patience).map(|(_, frame, _)| frame))
    };
    let (request, answer) = ping(true);
    let answer = answer.expect("an answer");
    assert_eq!(answer[ETH_HLEN + 12..ETH_HLEN + 16], Ipv4Addr::LOCALHOST.octets());
    assert_eq!(answer[ETH_HLEN + 16..ETH_HLEN + 20], GUEST_IPV4.octets());
    let icmp = &answer[ETH_HLEN + 20..];
    assert_eq!((icmp[0], icmp[1]), (0, 0));
    assert_eq!(icmp[4..], request[4..], "the number, the count and the data");
    assert_eq!(internet_checksum(icmp), 0);
    assert_eq!(ping(false).1, None, "and none of the host unless that is allowed");
}
