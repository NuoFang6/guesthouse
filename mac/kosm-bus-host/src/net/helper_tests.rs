// SPDX-License-Identifier: GPL-2.0-or-later
//! End-to-end, security, and macOS `(deny default)` Seatbelt tests for the out-of-process
//! Kosm-Net helper (`BoundNetHelper` / `NetHelperServer` <-> `NetService::start_with_helper`).

use super::dhcp_dns::{
    DHCP_CLIENT_PORT, DHCP_SERVER_PORT, DNS_IPV4, ETH_HLEN, ETH_P_IP, ETH_P_IPV6, GUEST_IPV4, GW_IPV4,
    GW_MAC, IPPROTO_TCP, MASK_IPV4, build_arp_reply, build_ipv4_udp_frame, internet_checksum,
};
use super::helper::{BoundNetHelper, NetHelperConfig, NetHelperServer};
use super::helper_client::spawn_irq_thread;
use super::helper_proto::{
    NET_REP_ERR, NET_REQ_HELLO, NetHelperRep, NetHelperReq, recv_frame_timeout, send_frame_timeout,
};
use super::ring::{align_arena_len, alloc_arena_slot};
use super::*;
use crate::{NetGuestFwd, NetHostFwd, RaiseMsixHandler};
use guesthouse_kosm_bus_proto::{
    KOSM_NET_DESC_F_DATA_VALID, KOSM_NET_DESC_F_WRAPPED, KOSM_NET_RING_CTRL_OFF, KOSM_NET_RING_DESC_OFF,
    KosmNetDesc, KosmNetHeader, KosmNetRingCtrl, KosmRingHdr,
};
use smoltcp::iface::{Config as IfaceConfig, Interface, SocketSet};
use smoltcp::phy::{Checksum, ChecksumCapabilities, Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::socket::tcp::{self, State as TcpState};
use smoltcp::time::Instant as SmolInstant;
use smoltcp::wire::{EthernetAddress, HardwareAddress, IpAddress, IpCidr, IpEndpoint};
use std::collections::VecDeque;
use std::ffi::{c_char, c_int, c_void};
use std::io::{Read, Write};
use std::mem::size_of;
use std::net::{Ipv4Addr, Ipv6Addr, TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const SUBPROC_SOCK_ENV: &str = "GH_KNET_HELPER_SUBPROC_SOCK";

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let p = PathBuf::from(format!(
            "/tmp/knh_{tag}_{}_{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).expect("create temp dir");
        Self(p)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Guest-side BAR 4 SHM view mimicking `kosm_net.ko`.
struct GuestShm {
    ptr: *mut u8,
    len: usize,
    num_queues: usize,
    tx_arena_head: [u32; 4],
}

impl GuestShm {
    fn map(fd: RawFd) -> Self {
        let len = KOSM_BUS_BAR4_NET_SIZE as usize;
        // SAFETY: mapping our anonymous net SHM fd for test verification.
        let ptr = unsafe {
            libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd, 0)
        };
        assert_ne!(ptr, libc::MAP_FAILED);
        // SAFETY: page 0 holds `KosmNetHeader`.
        let hdr = unsafe { &*ptr.cast::<KosmNetHeader>() };
        assert_eq!(hdr.magic.load(Ordering::Acquire), KOSM_NET_MAGIC);
        Self {
            ptr: ptr.cast(),
            len,
            num_queues: usize::from(hdr.num_queues.load(Ordering::Acquire)),
            tx_arena_head: [0; 4],
        }
    }

    fn hdr(&self) -> &KosmNetHeader {
        // SAFETY: page 0 holds `KosmNetHeader`.
        unsafe { &*self.ptr.cast::<KosmNetHeader>() }
    }

    fn ring_hdr(&self, off: u32) -> &KosmRingHdr {
        // SAFETY: `off` points to an 8-byte-aligned `KosmRingHdr` inside the 16 MiB mapping.
        unsafe { &*self.ptr.add(off as usize).cast::<KosmRingHdr>() }
    }

    fn ring_ctrl(&self, ring_off: u32) -> &KosmNetRingCtrl {
        // SAFETY: `ring_off + KOSM_NET_RING_CTRL_OFF` is aligned inside the 16 MiB mapping.
        unsafe { &*self.ptr.add((ring_off + KOSM_NET_RING_CTRL_OFF) as usize).cast::<KosmNetRingCtrl>() }
    }

    fn send_tx(&mut self, svc: &NetService, q: usize, frame: &[u8]) -> bool {
        let tx_ring_off = self.hdr().tx_ring_off[q].load(Ordering::Relaxed);
        let tx_arena_off = self.hdr().tx_arena_off[q].load(Ordering::Relaxed);
        let arena_size = self.hdr().tx_arena_size.load(Ordering::Relaxed);
        let cap = u64::from(KOSM_NET_RING_ENTRIES);
        let head = self.ring_hdr(tx_ring_off).head.load(Ordering::Relaxed);
        let tail = self.ring_hdr(tx_ring_off).tail.load(Ordering::Acquire);
        if head.wrapping_sub(tail) >= cap {
            return false;
        }
        let aligned = align_arena_len(frame.len()).unwrap();
        let arena_tail = self.ring_ctrl(tx_ring_off).arena_tail.load(Ordering::Acquire);
        let Some((data_off, arena_next, wrapped)) =
            alloc_arena_slot(self.tx_arena_head[q], arena_tail, arena_size, aligned)
        else {
            return false;
        };
        // SAFETY: copying `frame` into producer-owned arena span inside 16 MiB SHM.
        unsafe {
            std::ptr::copy_nonoverlapping(
                frame.as_ptr(),
                self.ptr.add((tx_arena_off + data_off) as usize),
                frame.len(),
            );
        }
        let desc = KosmNetDesc {
            data_off,
            data_len: frame.len() as u32,
            arena_next,
            flags: if wrapped { KOSM_NET_DESC_F_WRAPPED } else { 0 },
            ..Default::default()
        };
        let slot = (head & (cap - 1)) as usize;
        let desc_off = (tx_ring_off + KOSM_NET_RING_DESC_OFF) as usize + slot * size_of::<KosmNetDesc>();
        // SAFETY: publishing descriptor into ring slot before releasing `head`.
        unsafe { std::ptr::write_volatile(self.ptr.add(desc_off).cast::<KosmNetDesc>(), desc) };
        self.tx_arena_head[q] = arena_next;
        let ring = self.ring_hdr(tx_ring_off);
        ring.head.store(head.wrapping_add(1), Ordering::Release);
        std::sync::atomic::fence(Ordering::SeqCst);
        if ring.cons_sleeping.load(Ordering::Acquire) != 0 {
            svc.kick_doorbell(q as u32);
        }
        true
    }

    fn try_recv_rx(&self, svc: &NetService) -> Option<(usize, Vec<u8>, u16)> {
        let hdr = self.hdr();
        let arena_size = hdr.rx_arena_size.load(Ordering::Relaxed);
        let mask = u64::from(KOSM_NET_RING_ENTRIES) - 1;
        for q in 0..self.num_queues {
            let rx_ring_off = hdr.rx_ring_off[q].load(Ordering::Relaxed);
            let rx_arena_off = hdr.rx_arena_off[q].load(Ordering::Relaxed);
            let ring = self.ring_hdr(rx_ring_off);
            let ctrl = self.ring_ctrl(rx_ring_off);
            let tail = ring.tail.load(Ordering::Relaxed);
            let head = ring.head.load(Ordering::Acquire);
            if head == tail {
                continue;
            }
            let desc_off = (rx_ring_off + KOSM_NET_RING_DESC_OFF) as usize
                + (tail & mask) as usize * size_of::<KosmNetDesc>();
            // SAFETY: reading host-published RX descriptor within bounds.
            let desc = unsafe { std::ptr::read_volatile(self.ptr.add(desc_off).cast::<KosmNetDesc>()) };
            assert!(desc.data_off + desc.data_len <= arena_size);
            let mut out = vec![0u8; desc.data_len as usize];
            // SAFETY: copying completed RX frame bytes out of mapped SHM.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    self.ptr.add((rx_arena_off + desc.data_off) as usize),
                    out.as_mut_ptr(),
                    desc.data_len as usize,
                );
            }
            ctrl.arena_tail.store(desc.arena_next, Ordering::Release);
            ring.tail.store(tail.wrapping_add(1), Ordering::Release);
            std::sync::atomic::fence(Ordering::SeqCst);
            if ring.prod_sleeping.load(Ordering::Acquire) != 0 {
                svc.kick_doorbell((4 + q) as u32);
            }
            return Some((q, out, desc.flags));
        }
        None
    }

    fn recv_rx_timeout(&self, svc: &NetService, timeout: Duration) -> Option<(usize, Vec<u8>, u16)> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Some(pkt) = self.try_recv_rx(svc) {
                return Some(pkt);
            }
            thread::sleep(Duration::from_millis(1));
        }
        None
    }
}

impl Drop for GuestShm {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` and `self.len` were returned by `mmap`.
        unsafe { libc::munmap(self.ptr.cast(), self.len) };
    }
}

struct GuestSmolDevice {
    mtu: usize,
    rx_queue: VecDeque<Vec<u8>>,
    tx_queue: VecDeque<Vec<u8>>,
}

struct GRx(Vec<u8>);
impl RxToken for GRx {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(&self.0)
    }
}

struct GTx<'a>(&'a mut VecDeque<Vec<u8>>);
impl TxToken for GTx<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let mut buf = vec![0u8; len];
        let r = f(&mut buf);
        self.0.push_back(buf);
        r
    }
}

impl Device for GuestSmolDevice {
    type RxToken<'a>
        = GRx
    where
        Self: 'a;
    type TxToken<'a>
        = GTx<'a>
    where
        Self: 'a;

    fn receive(&mut self, _: SmolInstant) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        Some((GRx(self.rx_queue.pop_front()?), GTx(&mut self.tx_queue)))
    }

    fn transmit(&mut self, _: SmolInstant) -> Option<Self::TxToken<'_>> {
        Some(GTx(&mut self.tx_queue))
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ethernet;
        caps.max_transmission_unit = self.mtu + ETH_HLEN;
        let mut csum = ChecksumCapabilities::default();
        csum.ipv4 = Checksum::Both;
        csum.tcp = Checksum::None;
        csum.udp = Checksum::Both;
        caps.checksum = csum;
        caps
    }
}

fn new_guest_tcp_socket(buf_len: usize) -> tcp::Socket<'static> {
    let mut s = tcp::Socket::new(
        tcp::SocketBuffer::new(vec![0u8; buf_len]),
        tcp::SocketBuffer::new(vec![0u8; buf_len]),
    );
    s.set_nagle_enabled(false);
    s.set_ack_delay(None);
    s
}

fn new_guest_iface(guest_mac: EthernetAddress, mtu: usize) -> (GuestSmolDevice, Interface) {
    let mut gdev = GuestSmolDevice { mtu, rx_queue: VecDeque::new(), tx_queue: VecDeque::new() };
    let mut giface = Interface::new(
        IfaceConfig::new(HardwareAddress::Ethernet(guest_mac)),
        &mut gdev,
        SmolInstant::from_micros(0),
    );
    giface.update_ip_addrs(|a| {
        a.push(IpCidr::new(IpAddress::Ipv4(GUEST_IPV4), 24)).unwrap();
    });
    (gdev, giface)
}

fn smol_now(t0: Instant) -> SmolInstant {
    SmolInstant::from_micros(t0.elapsed().as_micros() as i64)
}

fn make_rx_irq_callbacks(rx_irqs: Arc<AtomicU64>) -> Arc<HostCallbacks> {
    Arc::new(HostCallbacks {
        raise_msix: RaiseMsixHandler::Rust(Arc::new(move |vec| {
            if (u32::from(KOSM_BUS_MSIX_NET_RX_BASE)..u32::from(KOSM_BUS_MSIX_NET_TX_BASE)).contains(&vec) {
                rx_irqs.fetch_add(1, Ordering::AcqRel);
            }
        })),
        clock_offset: crate::ClockOffsetHandler::None,
    })
}

fn wait_until(msg: &str, timeout: Duration, mut pred: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while !pred() {
        assert!(Instant::now() < deadline, "{msg}");
        thread::sleep(Duration::from_millis(2));
    }
}

fn build_dhcp_frame(guest_mac: EthernetAddress, msg_type: u8, xid: [u8; 4]) -> Vec<u8> {
    let mut p = vec![0u8; 250];
    (p[0], p[1], p[2]) = (1, 1, 6);
    p[4..8].copy_from_slice(&xid);
    p[28..34].copy_from_slice(&guest_mac.0);
    p[236..244].copy_from_slice(&[0x63, 0x82, 0x53, 0x63, 53, 1, msg_type, 255]);
    build_ipv4_udp_frame(
        guest_mac,
        EthernetAddress::BROADCAST,
        Ipv4Addr::UNSPECIFIED,
        Ipv4Addr::BROADCAST,
        DHCP_CLIENT_PORT,
        DHCP_SERVER_PORT,
        1,
        &p,
    )
    .unwrap()
}

fn run_dhcpv4_roundtrip(
    svc: &NetService,
    shm: &mut GuestShm,
    tx_queue: usize,
    guest_mac: EthernetAddress,
    rx_irqs: &AtomicU64,
) {
    let irqs_before = rx_irqs.load(Ordering::Acquire);
    assert!(shm.send_tx(svc, tx_queue, &build_dhcp_frame(guest_mac, 1, [0x11, 0x22, 0x33, 0x44])));
    let (_, offer, flags) = shm.recv_rx_timeout(svc, Duration::from_secs(3)).expect("expected DHCPOFFER");
    assert_ne!(flags & KOSM_NET_DESC_F_DATA_VALID, 0);

    let dhcp = &offer[ETH_HLEN + 28..];
    assert_eq!(dhcp[0], 2);
    assert_eq!(&dhcp[4..8], &[0x11, 0x22, 0x33, 0x44]);
    assert_eq!(&dhcp[16..20], &GUEST_IPV4.octets());
    assert_eq!(&dhcp[20..24], &GW_IPV4.octets());

    let (mut saw_type, mut saw_mask, mut saw_router, mut saw_dns) = (None, None, None, None);
    let mut pos = 240;
    while pos < dhcp.len() && dhcp[pos] != 255 {
        let code = dhcp[pos];
        pos += 1;
        if code == 0 {
            continue;
        }
        let len = usize::from(dhcp[pos]);
        let val = &dhcp[pos + 1..pos + 1 + len];
        pos += 1 + len;
        match code {
            53 => saw_type = Some(val[0]),
            1 => saw_mask = Some(Ipv4Addr::new(val[0], val[1], val[2], val[3])),
            3 => saw_router = Some(Ipv4Addr::new(val[0], val[1], val[2], val[3])),
            6 => saw_dns = Some(Ipv4Addr::new(val[0], val[1], val[2], val[3])),
            _ => {}
        }
    }
    assert_eq!(
        (saw_type, saw_mask, saw_router, saw_dns),
        (Some(2), Some(MASK_IPV4), Some(GW_IPV4), Some(DNS_IPV4))
    );

    assert!(shm.send_tx(svc, tx_queue, &build_dhcp_frame(guest_mac, 3, [0xaa, 0xbb, 0xcc, 0xdd])));
    let (_, ack, _) = shm.recv_rx_timeout(svc, Duration::from_secs(3)).expect("expected DHCPACK");
    let dhcp_ack = &ack[ETH_HLEN + 28..];
    assert_eq!(&dhcp_ack[4..8], &[0xaa, 0xbb, 0xcc, 0xdd]);
    assert_eq!(&dhcp_ack[16..20], &GUEST_IPV4.octets());
    assert_eq!((dhcp_ack[240], dhcp_ack[242]), (53, 5));

    wait_until("irq_pipe did not deliver RX MSI-X", Duration::from_secs(2), || {
        rx_irqs.load(Ordering::Acquire) > irqs_before
    });
}

#[test]
fn helper_e2e_dhcpv4_max_queues_ping_reset_and_clean_teardown() {
    let dir = TempDir::new("e2e_dhcp");
    let sock_path = dir.path().join("net-sup.sock");
    // Exercise max 4 TX/RX queues -> 10 SCM_RIGHTS FDs in HELLO!
    let cfg = NetConfig { num_queues: 4, ..NetConfig::default() };
    let guest_mac = EthernetAddress(cfg.mac);

    let helper = NetHelperServer::start(NetHelperConfig { socket_path: sock_path.clone(), net: cfg.clone() })
        .expect("start NetHelperServer");
    assert_eq!(helper.socket_path(), sock_path.as_path());
    assert_eq!(std::fs::symlink_metadata(&sock_path).unwrap().permissions().mode() & 0o777, 0o600);

    let rx_irqs = Arc::new(AtomicU64::new(0));
    let svc = NetService::start_with_helper(
        dir.path(),
        &cfg,
        &sock_path,
        make_rx_irq_callbacks(Arc::clone(&rx_irqs)),
    )
    .expect("start_with_helper 4 queues");
    assert!(helper.active_client_connected());
    for q in 0..8u32 {
        assert!(svc.doorbell_write_fd(q).is_some(), "missing doorbell write fd for queue {q}");
    }
    svc.ping_helper().expect("PING RPC must succeed");

    let mut shm = GuestShm::map(svc.shm_fd());
    assert_eq!(shm.num_queues, 4);
    for q in 0..4 {
        run_dhcpv4_roundtrip(&svc, &mut shm, q, guest_mac, &rx_irqs);
    }

    // RESET RPC bumps BAR 4 TX ring epoch and keeps traffic working afterwards.
    let tx0_off = shm.hdr().tx_ring_off[0].load(Ordering::Relaxed);
    let prev_epoch = shm.ring_hdr(tx0_off).epoch.load(Ordering::Acquire);
    svc.reset();
    wait_until("RESET RPC did not bump BAR 4 TX ring epoch", Duration::from_secs(2), || {
        shm.ring_hdr(tx0_off).epoch.load(Ordering::Acquire) != prev_epoch
    });
    assert_eq!(helper.reset_count(), 1);
    shm.tx_arena_head = [0; 4];
    run_dhcpv4_roundtrip(&svc, &mut shm, 0, guest_mac, &rx_irqs);

    drop(shm);
    drop(svc);
    wait_until("helper did not tear down session on VMM drop", Duration::from_secs(2), || {
        !helper.active_client_connected()
    });
    drop(helper);
    assert!(!sock_path.exists(), "NetHelperServer::drop must unlink net-sup.sock");
}

#[test]
fn helper_e2e_tcp_hostfwd_loopback_roundtrip() {
    let dir = TempDir::new("e2e_hostfwd");
    let sock_path = dir.path().join("net-sup.sock");
    let helper = NetHelperServer::start(NetHelperConfig {
        socket_path: sock_path.clone(),
        net: NetConfig {
            host_loopback: false,
            host_fwds: vec![NetHostFwd { host_port: 0, guest_port: 5201, udp: false }],
            ..NetConfig::default()
        },
    })
    .expect("start NetHelperServer");

    let vmm_cfg = NetConfig::default();
    let guest_mac = EthernetAddress(vmm_cfg.mac);
    let rx_irqs = Arc::new(AtomicU64::new(0));
    let svc = NetService::start_with_helper(
        dir.path(),
        &vmm_cfg,
        &sock_path,
        make_rx_irq_callbacks(Arc::clone(&rx_irqs)),
    )
    .expect("start_with_helper");

    let [(bound_port, is_udp)] = helper.bound_hostfwd_ports().try_into().expect("1 bound hostfwd");
    assert!(!is_udp && bound_port != 0);

    let payload: Vec<u8> = (0..131_072usize).map(|i| (i.wrapping_mul(17) ^ (i >> 7)) as u8).collect();
    let (send_copy, expected) = (payload.clone(), payload.clone());

    let client = thread::spawn(move || {
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, bound_port)).expect("connect hostfwd");
        stream.set_nodelay(true).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        stream.set_write_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut reader = stream.try_clone().unwrap();
        let writer = thread::spawn(move || {
            stream.write_all(&send_copy).expect("write hostfwd");
            let _ = stream.shutdown(std::net::Shutdown::Write);
        });
        let mut got = Vec::with_capacity(expected.len());
        reader.read_to_end(&mut got).expect("read echoed hostfwd");
        writer.join().unwrap();
        assert_eq!(got, expected);
    });

    let mut shm = GuestShm::map(svc.shm_fd());
    run_guest_tcp_echo_server::<fn()>(
        &svc,
        &mut shm,
        guest_mac,
        vmm_cfg.mtu as usize,
        5201,
        payload.len(),
        None,
    );
    client.join().unwrap();
    assert!(rx_irqs.load(Ordering::Acquire) >= 1);
}

#[test]
fn helper_e2e_tcp_guestfwd_unix_socket_roundtrip() {
    let dir = TempDir::new("e2e_guestfwd");
    let sock_path = dir.path().join("net-sup.sock");
    let unix_target = dir.path().join("share.sock");
    let listener = UnixListener::bind(&unix_target).expect("bind guestfwd target");

    let echo = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buf = [0u8; 4096];
        let n = stream.read(&mut buf).unwrap();
        stream.write_all(&buf[..n]).unwrap();
    });

    let fwd_ip = Ipv4Addr::new(10, 0, 2, 4);
    let _helper = NetHelperServer::start(NetHelperConfig {
        socket_path: sock_path.clone(),
        net: NetConfig {
            host_loopback: false,
            guest_fwds: vec![NetGuestFwd {
                guest_ipv4: u32::from(fwd_ip),
                guest_port: 80,
                unix_path: unix_target,
            }],
            ..NetConfig::default()
        },
    })
    .expect("start NetHelperServer");

    let vmm_cfg = NetConfig::default();
    let guest_mac = EthernetAddress(vmm_cfg.mac);
    let rx_irqs = Arc::new(AtomicU64::new(0));
    let svc = NetService::start_with_helper(
        dir.path(),
        &vmm_cfg,
        &sock_path,
        make_rx_irq_callbacks(Arc::clone(&rx_irqs)),
    )
    .expect("start_with_helper");

    let mut shm = GuestShm::map(svc.shm_fd());
    let (mut gdev, mut giface) = new_guest_iface(guest_mac, vmm_cfg.mtu as usize);
    let t0 = Instant::now();
    let mut gsockets = SocketSet::new(Vec::new());
    let mut gsock = new_guest_tcp_socket(65_536);
    gsock.connect(giface.context(), IpEndpoint::new(IpAddress::Ipv4(fwd_ip), 80), 44_555).unwrap();
    let gh = gsockets.add(gsock);

    let payload = b"GET /helper-guestfwd HTTP/1.1\r\nHost: share\r\n\r\n";
    let (mut sent, mut received) = (false, Vec::new());
    let deadline = Instant::now() + Duration::from_secs(5);
    while received.len() < payload.len() && Instant::now() < deadline {
        while let Some((_, pkt, _)) = shm.try_recv_rx(&svc) {
            gdev.rx_queue.push_back(pkt);
        }
        let _ = giface.poll(smol_now(t0), &mut gdev, &mut gsockets);
        let sock = gsockets.get_mut::<tcp::Socket>(gh);
        if !sent && sock.can_send() {
            sock.send_slice(payload).unwrap();
            sent = true;
        }
        if sock.can_recv() {
            let _ = sock.recv(|b| {
                received.extend_from_slice(b);
                (b.len(), ())
            });
        }
        let _ = giface.poll_egress(smol_now(t0), &mut gdev, &mut gsockets);
        while let Some(pkt) = gdev.tx_queue.pop_front() {
            assert!(shm.send_tx(&svc, 0, &pkt));
        }
        thread::sleep(Duration::from_millis(1));
    }

    assert_eq!(received.as_slice(), payload);
    assert!(rx_irqs.load(Ordering::Acquire) >= 1);
    echo.join().unwrap();
}

#[test]
fn helper_egress_policy_blocks_host_loopback_even_if_vmm_requests_true() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();

    let dir = TempDir::new("e2e_egress");
    let sock_path = dir.path().join("net-sup.sock");
    let helper = NetHelperServer::start(NetHelperConfig {
        socket_path: sock_path.clone(),
        net: NetConfig { host_loopback: false, ..NetConfig::default() },
    })
    .expect("start NetHelperServer");

    // VMM asks for host_loopback=true, but helper enforces launcher policy host_loopback=false.
    let vmm_cfg = NetConfig { host_loopback: true, ..NetConfig::default() };
    let guest_mac = EthernetAddress(vmm_cfg.mac);
    let svc =
        NetService::start_with_helper(dir.path(), &vmm_cfg, &sock_path, Arc::new(HostCallbacks::default()))
            .expect("start_with_helper");
    let mut shm = GuestShm::map(svc.shm_fd());

    let fill_eth_tcp = |f: &mut [u8], etype: u16, l4_off: usize, src_port: u16| {
        f[0..6].copy_from_slice(&GW_MAC.0);
        f[6..12].copy_from_slice(&guest_mac.0);
        f[12..14].copy_from_slice(&etype.to_be_bytes());
        f[l4_off..l4_off + 2].copy_from_slice(&src_port.to_be_bytes());
        f[l4_off + 2..l4_off + 4].copy_from_slice(&port.to_be_bytes());
        (f[l4_off + 12], f[l4_off + 13]) = (0x50, 0x02);
    };
    let make_v4_syn = |dst: Ipv4Addr, src_port: u16| -> Vec<u8> {
        let mut f = vec![0u8; ETH_HLEN + 40];
        fill_eth_tcp(&mut f, ETH_P_IP, ETH_HLEN + 20, src_port);
        let ip = &mut f[ETH_HLEN..ETH_HLEN + 20];
        (ip[0], ip[8], ip[9]) = (0x45, 64, IPPROTO_TCP);
        ip[2..4].copy_from_slice(&40u16.to_be_bytes());
        ip[12..16].copy_from_slice(&GUEST_IPV4.octets());
        ip[16..20].copy_from_slice(&dst.octets());
        let csum = internet_checksum(ip);
        ip[10..12].copy_from_slice(&csum.to_be_bytes());
        f
    };
    let make_v6_syn = |dst: Ipv6Addr, src_port: u16| -> Vec<u8> {
        let mut f = vec![0u8; ETH_HLEN + 60];
        fill_eth_tcp(&mut f, ETH_P_IPV6, ETH_HLEN + 40, src_port);
        (f[ETH_HLEN], f[ETH_HLEN + 6], f[ETH_HLEN + 7]) = (0x60, IPPROTO_TCP, 64);
        f[ETH_HLEN + 4..ETH_HLEN + 6].copy_from_slice(&20u16.to_be_bytes());
        f[ETH_HLEN + 8..ETH_HLEN + 24]
            .copy_from_slice(&Ipv6Addr::new(0xfec0, 0, 0, 0, 0, 0, 0, 0x15).octets());
        f[ETH_HLEN + 24..ETH_HLEN + 40].copy_from_slice(&dst.octets());
        f
    };

    for (i, dst) in
        [Ipv4Addr::LOCALHOST, Ipv4Addr::new(127, 0, 1, 1), Ipv4Addr::UNSPECIFIED, GW_IPV4].iter().enumerate()
    {
        assert!(shm.send_tx(&svc, 0, &make_v4_syn(*dst, 40_000 + i as u16)));
    }
    for (i, dst) in
        [Ipv6Addr::LOCALHOST, Ipv6Addr::UNSPECIFIED, Ipv4Addr::LOCALHOST.to_ipv6_mapped()].iter().enumerate()
    {
        assert!(shm.send_tx(&svc, 0, &make_v6_syn(*dst, 41_000 + i as u16)));
    }

    wait_until("expected 7 blocked loopback SYNs", Duration::from_secs(2), || {
        helper.blocked_loopback_count() >= 7
    });
    assert_eq!(helper.blocked_loopback_count(), 7);
    assert!(shm.recv_rx_timeout(&svc, Duration::from_millis(80)).is_none());
    assert!(listener.accept().is_err());
}

#[test]
fn helper_security_symlink_bad_fds_single_client_irq_filter_and_bound_split() {
    let dir = TempDir::new("sec");

    // 1. Symlink & regular-file rejection on bind.
    let target = dir.path().join("keep.txt");
    std::fs::write(&target, b"preserve").unwrap();
    let sym_sock = dir.path().join("link.sock");
    std::os::unix::fs::symlink(&target, &sym_sock).unwrap();
    for bad_path in [sym_sock, target.clone()] {
        let cfg = NetHelperConfig { socket_path: bad_path, net: NetConfig::default() };
        assert_eq!(BoundNetHelper::bind(cfg).err().unwrap().kind(), io::ErrorKind::PermissionDenied);
    }
    assert_eq!(std::fs::read(&target).unwrap(), b"preserve");

    // 2. Client symlink rejection.
    let sock_path = dir.path().join("net-sup.sock");
    let helper =
        NetHelperServer::start(NetHelperConfig { socket_path: sock_path.clone(), net: NetConfig::default() })
            .expect("start NetHelperServer");
    let alias_sock = dir.path().join("alias.sock");
    std::os::unix::fs::symlink(&sock_path, &alias_sock).unwrap();
    let cli_err = NetService::start_with_helper(
        dir.path(),
        &NetConfig::default(),
        &alias_sock,
        Arc::new(HostCallbacks::default()),
    );
    assert_eq!(cli_err.err().unwrap().kind(), io::ErrorKind::PermissionDenied);

    // 3. Reject non-PSHM FD, wrong-size PSHM FD, non-pipe IRQ FD, and invalid num_queues in HELLO.
    let mac = NetConfig::default().mac;
    let expect_hello_err = |nq: u16, fds: &[RawFd]| {
        let req = NetHelperReq::hello(nq, KOSM_NET_DEFAULT_MTU, mac, false, KOSM_BUS_BAR4_NET_SIZE);
        let peer = UnixStream::connect(&sock_path).expect("connect raw peer");
        send_frame_timeout(peer.as_raw_fd(), &req.to_bytes(), fds, Duration::from_secs(2)).unwrap();
        let (raw_rep, rep_fds) = recv_frame_timeout(peer.as_raw_fd(), 0, Duration::from_secs(2)).unwrap();
        let rep = NetHelperRep::from_bytes(&raw_rep);
        assert!(
            rep_fds.is_empty()
                && rep.has_valid_header()
                && rep.op == NET_REQ_HELLO
                && rep.status == NET_REP_ERR
        );
        assert!(!helper.active_client_connected());
    };

    let (p_fake, p_irq, p_tx, p_rx) = (
        PipePair::new().unwrap(),
        PipePair::new().unwrap(),
        PipePair::new().unwrap(),
        PipePair::new().unwrap(),
    );
    let small_shm = ShmRegion::create_anonymous_unlinked(dir.path(), "small", 64 * 1024).unwrap();
    let full_shm =
        ShmRegion::create_anonymous_unlinked(dir.path(), "full", KOSM_BUS_BAR4_NET_SIZE as usize).unwrap();

    for (nq, fds) in [
        (1, [p_fake.read_fd(), p_irq.write_fd(), p_tx.read_fd(), p_rx.read_fd()]),
        (1, [small_shm.as_raw_fd(), p_irq.write_fd(), p_tx.read_fd(), p_rx.read_fd()]),
        (1, [full_shm.as_raw_fd(), small_shm.as_raw_fd(), p_tx.read_fd(), p_rx.read_fd()]),
        (0, [full_shm.as_raw_fd(), p_irq.write_fd(), p_tx.read_fd(), p_rx.read_fd()]),
        (5, [full_shm.as_raw_fd(), p_irq.write_fd(), p_tx.read_fd(), p_rx.read_fd()]),
    ] {
        expect_hello_err(nq, &fds);
    }

    // 4. Single active client enforcement.
    let rx_irqs = Arc::new(AtomicU64::new(0));
    let svc = NetService::start_with_helper(
        dir.path(),
        &NetConfig::default(),
        &sock_path,
        make_rx_irq_callbacks(Arc::clone(&rx_irqs)),
    )
    .expect("connect primary NetService");
    let mut second = UnixStream::connect(&sock_path).expect("connect second peer");
    second.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    assert_eq!(second.read(&mut [0u8; 1]).unwrap_or(0), 0, "second peer must be immediately closed");
    drop(second);

    let mut shm = GuestShm::map(svc.shm_fd());
    run_dhcpv4_roundtrip(&svc, &mut shm, 0, EthernetAddress(mac), &rx_irqs);
    drop((shm, svc, helper));

    // 5. Forged MSI-X vector filtering in kosm-net-irq (only RX 16..18 and TX 20..22 allowed for nq=2).
    let (irq_rd, irq_wr) = PipePair::new().unwrap().into_fds();
    let seen_mask = Arc::new(AtomicU64::new(0));
    let seen_cb = Arc::clone(&seen_mask);
    let irq_thr = spawn_irq_thread(
        irq_rd,
        Arc::new(PipePair::new().unwrap()),
        2,
        Arc::new(HostCallbacks {
            raise_msix: RaiseMsixHandler::Rust(Arc::new(move |v| {
                seen_cb.fetch_or(1u64 << v, Ordering::AcqRel);
            })),
            ..HostCallbacks::default()
        }),
    )
    .unwrap();
    let vecs: [u8; 8] = [0, 6, 18, 22, 255, 16, 16, 21];
    // SAFETY: writing 8 bytes to our non-blocking test pipe write end.
    assert_eq!(unsafe { libc::write(irq_wr.as_raw_fd(), vecs.as_ptr().cast(), vecs.len()) }, 8);
    drop(irq_wr);
    irq_thr.join().unwrap();
    assert_eq!(seen_mask.load(Ordering::Acquire), (1u64 << 16) | (1u64 << 21));

    // 6. BoundNetHelper pre-sandbox bind split: clean stop before connect + auto-exit on VMM EOF.
    let (s1, s2) = (dir.path().join("bound1.sock"), dir.path().join("bound2.sock"));
    let b1 =
        BoundNetHelper::bind(NetHelperConfig { socket_path: s1.clone(), net: NetConfig::default() }).unwrap();
    let stop1 = b1.stop_handle();
    let t1 = thread::spawn(move || b1.run());
    stop1.stop();
    t1.join().unwrap().expect("BoundNetHelper #1 stopped cleanly");
    assert!(!s1.exists());

    let b2 =
        BoundNetHelper::bind(NetHelperConfig { socket_path: s2.clone(), net: NetConfig::default() }).unwrap();
    let t2 = thread::spawn(move || b2.run());
    let svc2 = NetService::start_with_helper(
        dir.path(),
        &NetConfig::default(),
        &s2,
        Arc::new(HostCallbacks::default()),
    )
    .unwrap();
    svc2.ping_helper().unwrap();
    drop(svc2);
    t2.join().unwrap().expect("BoundNetHelper #2 exited cleanly on VMM EOF");
    assert!(!s2.exists());
}

#[test]
fn helper_net_service_operates_inside_deny_default_seatbelt() {
    let dir = TempDir::new("seatbelt");
    let sock_path = dir.path().join("net-sup.sock");
    let helper = NetHelperServer::start(NetHelperConfig {
        socket_path: sock_path.clone(),
        net: NetConfig {
            host_loopback: false,
            host_fwds: vec![NetHostFwd { host_port: 0, guest_port: 5201, udp: false }],
            ..NetConfig::default()
        },
    })
    .expect("start unconfined NetHelperServer");

    let mut child = Command::new(std::env::current_exe().expect("current_exe"))
        .args(["--exact", "net::helper_tests::helper_seatbelt_child_proc", "--nocapture"])
        .env(SUBPROC_SOCK_ENV, &sock_path)
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn sandboxed child");

    let mut child_out = child.stdout.take().expect("child stdout");
    let (mut acc, mut chunk, mut saw_ready) = (Vec::new(), [0u8; 256], false);
    while acc.len() < 8192 {
        let n = child_out.read(&mut chunk).unwrap_or(0);
        if n == 0 {
            break;
        }
        acc.extend_from_slice(&chunk[..n]);
        if acc.windows(b"SEATBELT_ACTIVE".len()).any(|w| w == b"SEATBELT_ACTIVE") {
            saw_ready = true;
            break;
        }
    }
    assert!(saw_ready, "sandboxed child did not report SEATBELT_ACTIVE");

    let [(bound_port, _)] = helper.bound_hostfwd_ports().try_into().expect("1 bound hostfwd");
    let payload = b"hello-through-deny-default-seatbelt-kosm-net-helper";
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, bound_port)).expect("connect hostfwd");
    stream.set_nodelay(true).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    stream.set_write_timeout(Some(Duration::from_secs(5))).unwrap();
    stream.write_all(payload).expect("write payload");
    let _ = stream.shutdown(std::net::Shutdown::Write);

    let mut echoed = Vec::new();
    stream.read_to_end(&mut echoed).expect("read echoed payload");
    assert_eq!(echoed.as_slice(), payload);

    let status = child.wait().expect("wait sandboxed child");
    assert!(status.success(), "sandboxed NetService child failed: {status}");
    assert!(helper.reset_count() >= 1, "child RESET RPC inside Seatbelt did not reach helper");
}

#[test]
fn helper_seatbelt_child_proc() {
    let Ok(sock_env) = std::env::var(SUBPROC_SOCK_ENV) else {
        return;
    };
    let sock_path = PathBuf::from(sock_env);
    let cfg = NetConfig::default();
    let guest_mac = EthernetAddress(cfg.mac);

    let rx_irqs = Arc::new(AtomicU64::new(0));
    let svc = NetService::start_with_helper(
        sock_path.parent().unwrap(),
        &cfg,
        &sock_path,
        make_rx_irq_callbacks(Arc::clone(&rx_irqs)),
    )
    .expect("start_with_helper in child");
    let mut shm = GuestShm::map(svc.shm_fd());

    // Enter raw `(version 1)(deny default)` Seatbelt sandbox via libSystem FFI.
    type InitWithParams =
        unsafe extern "C" fn(*const c_char, u64, *const *const c_char, *mut *mut c_char) -> c_int;
    // SAFETY: looking up libSystem's `sandbox_init_with_parameters`.
    let sym = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"sandbox_init_with_parameters".as_ptr()) };
    assert!(!sym.is_null(), "sandbox_init_with_parameters unavailable");
    // SAFETY: symbol signature is stable across macOS versions.
    let init: InitWithParams = unsafe { std::mem::transmute::<*mut c_void, InitWithParams>(sym) };
    let params: [*const c_char; 1] = [std::ptr::null()];
    let mut err_buf: *mut c_char = std::ptr::null_mut();
    // SAFETY: static NUL-terminated profile and null-terminated params array.
    let rc = unsafe { init(c"(version 1)\n(deny default)\n".as_ptr(), 0, params.as_ptr(), &raw mut err_buf) };
    assert_eq!(rc, 0, "entering (deny default) Seatbelt failed");

    // Verify `/etc/passwd`, TCP connect, and `posix_spawn` are all EPERM inside `(deny default)`.
    assert_eq!(std::fs::File::open("/etc/passwd").unwrap_err().raw_os_error(), Some(libc::EPERM));
    assert_eq!(TcpStream::connect((Ipv4Addr::LOCALHOST, 80)).unwrap_err().raw_os_error(), Some(libc::EPERM));
    let bin = c"/usr/bin/true";
    let argv: [*mut c_char; 2] = [bin.as_ptr().cast_mut(), std::ptr::null_mut()];
    let envp: [*mut c_char; 1] = [std::ptr::null_mut()];
    let mut spawn_pid: libc::pid_t = -1;
    // SAFETY: static path and null-terminated argv/envp.
    let spawn_rc = unsafe {
        libc::posix_spawn(
            &raw mut spawn_pid,
            bin.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            argv.as_ptr(),
            envp.as_ptr(),
        )
    };
    assert_eq!(spawn_rc, libc::EPERM, "posix_spawn must fail with EPERM inside (deny default)");

    // Live DHCPv4 + TCP hostfwd + PING + RESET strictly inside `(deny default)`!
    run_dhcpv4_roundtrip(&svc, &mut shm, 0, guest_mac, &rx_irqs);
    let expected_len = b"hello-through-deny-default-seatbelt-kosm-net-helper".len();
    run_guest_tcp_echo_server(
        &svc,
        &mut shm,
        guest_mac,
        cfg.mtu as usize,
        5201,
        expected_len,
        Some(|| {
            println!("SEATBELT_ACTIVE");
            let _ = std::io::stdout().flush();
        }),
    );

    svc.ping_helper().expect("PING RPC inside Seatbelt");
    let tx0_off = shm.hdr().tx_ring_off[0].load(Ordering::Relaxed);
    let prev_epoch = shm.ring_hdr(tx0_off).epoch.load(Ordering::Acquire);
    svc.reset();
    wait_until("RESET RPC inside Seatbelt did not bump epoch", Duration::from_secs(2), || {
        shm.ring_hdr(tx0_off).epoch.load(Ordering::Acquire) != prev_epoch
    });
}

fn run_guest_tcp_echo_server<F: FnOnce()>(
    svc: &NetService,
    shm: &mut GuestShm,
    guest_mac: EthernetAddress,
    mtu: usize,
    listen_port: u16,
    total_bytes: usize,
    on_listening: Option<F>,
) {
    let (mut gdev, mut giface) = new_guest_iface(guest_mac, mtu);
    let t0 = Instant::now();
    gdev.rx_queue.push_back(build_arp_reply(GW_MAC, GW_IPV4, guest_mac, GUEST_IPV4).to_vec());

    let mut gsockets = SocketSet::new(Vec::new());
    let mut gsock = new_guest_tcp_socket(256 * 1024);
    gsock.listen(listen_port).unwrap();
    let gh = gsockets.add(gsock);
    if let Some(cb) = on_listening {
        cb();
    }

    let (mut echoed_total, mut scratch, mut pending) = (0usize, vec![0u8; 64 * 1024], VecDeque::new());
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        let mut progress = false;
        for _ in 0..64 {
            if let Some((_, pkt, _)) = shm.try_recv_rx(svc) {
                gdev.rx_queue.push_back(pkt);
                progress = true;
            } else {
                break;
            }
        }
        let _ = giface.poll(smol_now(t0), &mut gdev, &mut gsockets);
        let sock = gsockets.get_mut::<tcp::Socket>(gh);
        if sock.can_recv() && pending.len() < 256 * 1024 {
            let n = sock.recv_slice(&mut scratch).unwrap_or(0);
            if n > 0 {
                pending.extend(&scratch[..n]);
                progress = true;
            }
        }
        if sock.can_send() && !pending.is_empty() {
            let (a, _) = pending.as_slices();
            let n = sock.send_slice(a).unwrap_or(0);
            if n > 0 {
                pending.drain(..n);
                echoed_total += n;
                progress = true;
            }
        }
        if echoed_total == total_bytes && sock.send_queue() == 0 && sock.state() == TcpState::CloseWait {
            sock.close();
        }
        let _ = giface.poll_egress(smol_now(t0), &mut gdev, &mut gsockets);
        while let Some(pkt) = gdev.tx_queue.front() {
            if shm.send_tx(svc, 0, pkt) {
                gdev.tx_queue.pop_front();
                progress = true;
            } else {
                break;
            }
        }
        if echoed_total == total_bytes && gsockets.get::<tcp::Socket>(gh).state() == TcpState::Closed {
            break;
        }
        if !progress {
            thread::sleep(Duration::from_millis(1));
        }
    }
    assert_eq!(echoed_total, total_bytes, "guest TCP echo server did not echo all bytes");
}
