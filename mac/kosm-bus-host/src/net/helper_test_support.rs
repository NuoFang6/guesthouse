// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Shared test harness structs and helpers for out-of-process `NetHelper` tests.

use super::dhcp_dns::{
    DHCP_CLIENT_PORT, DHCP_SERVER_PORT, DNS_IPV4, ETH_HLEN, GUEST_IPV4, GW_IPV4, GW_MAC, MASK_IPV4,
    build_arp_reply, build_ipv4_udp_frame,
};
use super::ring::{align_arena_len, alloc_arena_slot};
use super::*;
use crate::RaiseMsixHandler;
use guesthouse_kosm_bus_proto::{
    KOSM_NET_DESC_F_DATA_VALID, KOSM_NET_DESC_F_WRAPPED, KOSM_NET_RING_CTRL_OFF, KOSM_NET_RING_DESC_OFF,
    KosmNetDesc, KosmNetHeader, KosmNetRingCtrl, KosmRingHdr,
};
use smoltcp::iface::{Config as IfaceConfig, Interface, SocketSet};
use smoltcp::phy::{Checksum, ChecksumCapabilities, Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::socket::tcp::{self, State as TcpState};
use smoltcp::time::Instant as SmolInstant;
use smoltcp::wire::{EthernetAddress, HardwareAddress, IpAddress, IpCidr};
use std::collections::VecDeque;
use std::mem::size_of;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

pub(super) struct TempDir(PathBuf);

impl TempDir {
    pub(super) fn new(tag: &str) -> Self {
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

    pub(super) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Guest-side BAR 4 SHM view mimicking `kosm_net.ko`.
pub(super) struct GuestShm {
    ptr: *mut u8,
    len: usize,
    pub(super) num_queues: usize,
    pub(super) tx_arena_head: [u32; 4],
}

impl GuestShm {
    pub(super) fn map(fd: RawFd) -> Self {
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

    pub(super) fn hdr(&self) -> &KosmNetHeader {
        // SAFETY: page 0 holds `KosmNetHeader`.
        unsafe { &*self.ptr.cast::<KosmNetHeader>() }
    }

    pub(super) fn ring_hdr(&self, off: u32) -> &KosmRingHdr {
        // SAFETY: `off` points to an 8-byte-aligned `KosmRingHdr` inside the 16 MiB mapping.
        unsafe { &*self.ptr.add(off as usize).cast::<KosmRingHdr>() }
    }

    pub(super) fn ring_ctrl(&self, ring_off: u32) -> &KosmNetRingCtrl {
        // SAFETY: `ring_off + KOSM_NET_RING_CTRL_OFF` is aligned inside the 16 MiB mapping.
        unsafe { &*self.ptr.add((ring_off + KOSM_NET_RING_CTRL_OFF) as usize).cast::<KosmNetRingCtrl>() }
    }

    pub(super) fn send_tx(&mut self, svc: &NetService, q: usize, frame: &[u8]) -> bool {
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

    pub(super) fn try_recv_rx(&self, svc: &NetService) -> Option<(usize, Vec<u8>, u16)> {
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

    pub(super) fn recv_rx_timeout(
        &self,
        svc: &NetService,
        timeout: Duration,
    ) -> Option<(usize, Vec<u8>, u16)> {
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

pub(super) struct GuestSmolDevice {
    pub(super) mtu: usize,
    pub(super) rx_queue: VecDeque<Vec<u8>>,
    pub(super) tx_queue: VecDeque<Vec<u8>>,
}

pub(super) struct GRx(Vec<u8>);
impl RxToken for GRx {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(&self.0)
    }
}

pub(super) struct GTx<'a>(&'a mut VecDeque<Vec<u8>>);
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

pub(super) fn new_guest_tcp_socket(buf_len: usize) -> tcp::Socket<'static> {
    let mut s = tcp::Socket::new(
        tcp::SocketBuffer::new(vec![0u8; buf_len]),
        tcp::SocketBuffer::new(vec![0u8; buf_len]),
    );
    s.set_nagle_enabled(false);
    s.set_ack_delay(None);
    s
}

pub(super) fn new_guest_iface(guest_mac: EthernetAddress, mtu: usize) -> (GuestSmolDevice, Interface) {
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

pub(super) fn smol_now(t0: Instant) -> SmolInstant {
    SmolInstant::from_micros(t0.elapsed().as_micros() as i64)
}

pub(super) fn make_rx_irq_callbacks(rx_irqs: Arc<AtomicU64>) -> Arc<HostCallbacks> {
    Arc::new(HostCallbacks {
        raise_msix: RaiseMsixHandler::Rust(Arc::new(move |vec| {
            if (u32::from(KOSM_BUS_MSIX_NET_RX_BASE)..u32::from(KOSM_BUS_MSIX_NET_TX_BASE)).contains(&vec) {
                rx_irqs.fetch_add(1, Ordering::AcqRel);
            }
        })),
        clock_offset: crate::ClockOffsetHandler::None,
    })
}

pub(super) fn wait_until(msg: &str, timeout: Duration, mut pred: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while !pred() {
        assert!(Instant::now() < deadline, "{msg}");
        thread::sleep(Duration::from_millis(2));
    }
}

pub(super) fn build_dhcp_frame(guest_mac: EthernetAddress, msg_type: u8, xid: [u8; 4]) -> Vec<u8> {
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

pub(super) fn run_dhcpv4_roundtrip(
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

pub(super) fn run_guest_tcp_echo_server<F: FnOnce()>(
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
