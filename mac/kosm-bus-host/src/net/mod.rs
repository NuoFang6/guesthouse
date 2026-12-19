// SPDX-License-Identifier: GPL-2.0-or-later
//! Service 5 (`KOSM_BUS_SVC_NET`): Kosm-Net host backend (`smoltcp 0.14` +
//! non-blocking `kqueue` BSD socket NAT proxy + multi-queue BAR 4 SHM rings).
//!
//! Operates strictly unprivileged (zero Apple restricted entitlements, no `vmnet.framework`)
//! on a dedicated `kosm-net-io` worker thread outside QEMU's main event loop.

mod dhcp_dns;
mod nat;
mod ring;

use crate::net::nat::{NetEngine, NetStats};
use crate::net::ring::{NetRingSet, init_net_ring};
use crate::shm::{PipePair, ShmRegion};
use crate::{HostCallbacks, NetConfig};
use guesthouse_kosm_bus_proto::{
    KOSM_BUS_BAR4_NET_SIZE, KOSM_BUS_MSIX_NET_RX_BASE, KOSM_BUS_MSIX_NET_TX_BASE,
    KOSM_BUS_PAGE_SIZE, KOSM_NET_ARENAS_BASE_OFF, KOSM_NET_DEFAULT_DNS_IPV4,
    KOSM_NET_DEFAULT_GUEST_IPV4, KOSM_NET_DEFAULT_GW_IPV4, KOSM_NET_DEFAULT_MASK_IPV4,
    KOSM_NET_DEFAULT_MTU, KOSM_NET_DEFAULT_QUEUES, KOSM_NET_F_CSUM, KOSM_NET_F_GRO,
    KOSM_NET_F_HOST_LOOPBACK_OFF, KOSM_NET_F_MTU, KOSM_NET_F_TSO4, KOSM_NET_F_TSO6,
    KOSM_NET_LINK_UP, KOSM_NET_MAGIC, KOSM_NET_MAX_DOORBELL_QUEUES, KOSM_NET_MAX_MTU,
    KOSM_NET_MAX_QUEUES, KOSM_NET_MIN_MTU, KOSM_NET_RING_ENTRIES, KOSM_NET_RING_REGION_SIZE,
    KOSM_NET_RINGS_BASE_OFF, KOSM_NET_VERSION, net_arena_size_for_queues, net_rx_queue,
    net_rx_ring_offset, net_tx_queue, net_tx_ring_offset,
};
use smoltcp::wire::EthernetAddress;
use std::io;
use std::os::fd::RawFd;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};

pub struct NetService {
    shm: Arc<ShmRegion>,
    doorbells: Arc<[Option<PipePair>; KOSM_NET_MAX_DOORBELL_QUEUES as usize]>,
    stop_pipe: Arc<PipePair>,
    reset_flag: Arc<AtomicBool>,
    #[cfg_attr(not(test), allow(dead_code))]
    stats: Arc<NetStats>,
    #[cfg_attr(not(test), allow(dead_code))]
    bound_hostfwd_ports: Vec<(u16, bool)>,
    worker: Option<JoinHandle<()>>,
    _mac: EthernetAddress,
    _callbacks: Arc<HostCallbacks>,
}

impl NetService {
    pub fn start(
        run_dir: &Path,
        cfg: &NetConfig,
        callbacks: Arc<HostCallbacks>,
    ) -> io::Result<Self> {
        let num_queues = if cfg.num_queues == 0 {
            KOSM_NET_DEFAULT_QUEUES as u16
        } else {
            cfg.num_queues.clamp(1, KOSM_NET_MAX_QUEUES as u16)
        };
        let mtu = if cfg.mtu == 0 {
            KOSM_NET_DEFAULT_MTU
        } else {
            cfg.mtu.clamp(KOSM_NET_MIN_MTU, KOSM_NET_MAX_MTU)
        };
        let mac_bytes = if cfg.mac == [0; 6] {
            NetConfig::default().mac
        } else {
            cfg.mac
        };
        let mac = EthernetAddress(mac_bytes);
        let arena_size = net_arena_size_for_queues(num_queues).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "invalid kosm-net queue count")
        })?;

        let shm = Arc::new(ShmRegion::create_anonymous_unlinked(
            run_dir,
            "kosm-net",
            KOSM_BUS_BAR4_NET_SIZE as usize,
        )?);

        // Zero Page 0 header and the 8 x 32 KiB ring control regions (keep 15 MiB data arenas sparse).
        shm.zero_range(
            0,
            (KOSM_BUS_PAGE_SIZE + KOSM_NET_MAX_DOORBELL_QUEUES * KOSM_NET_RING_REGION_SIZE)
                as usize,
        );

        let mut features = KOSM_NET_F_CSUM
            | KOSM_NET_F_TSO4
            | KOSM_NET_F_TSO6
            | KOSM_NET_F_GRO
            | KOSM_NET_F_MTU;
        if !cfg.host_loopback {
            features |= KOSM_NET_F_HOST_LOOPBACK_OFF;
        }

        let hdr = shm.net_header();
        hdr.version.store(KOSM_NET_VERSION, Ordering::Relaxed);
        hdr.features.store(features, Ordering::Relaxed);
        hdr.link_state.store(KOSM_NET_LINK_UP, Ordering::Relaxed);
        hdr.mtu.store(mtu, Ordering::Relaxed);
        hdr.num_queues.store(num_queues, Ordering::Relaxed);
        hdr.ring_entries.store(KOSM_NET_RING_ENTRIES, Ordering::Relaxed);
        hdr.set_mac(mac.0);
        hdr.tx_arena_size.store(arena_size, Ordering::Relaxed);
        hdr.rx_arena_size.store(arena_size, Ordering::Relaxed);
        hdr.guest_ipv4.store(KOSM_NET_DEFAULT_GUEST_IPV4, Ordering::Relaxed);
        hdr.gw_ipv4.store(KOSM_NET_DEFAULT_GW_IPV4, Ordering::Relaxed);
        hdr.dns_ipv4.store(KOSM_NET_DEFAULT_DNS_IPV4, Ordering::Relaxed);
        hdr.mask_ipv4.store(KOSM_NET_DEFAULT_MASK_IPV4, Ordering::Relaxed);

        let mut db_arr: [Option<PipePair>; KOSM_NET_MAX_DOORBELL_QUEUES as usize] =
            [const { None }; KOSM_NET_MAX_DOORBELL_QUEUES as usize];

        for q in 0..u32::from(num_queues) {
            let tx_ring = net_tx_ring_offset(q).unwrap_or(KOSM_NET_RINGS_BASE_OFF);
            let rx_ring = net_rx_ring_offset(q).unwrap_or(KOSM_NET_RINGS_BASE_OFF);
            let tx_arena = KOSM_NET_ARENAS_BASE_OFF + q * arena_size;
            let rx_arena = KOSM_NET_ARENAS_BASE_OFF + (u32::from(num_queues) + q) * arena_size;

            hdr.tx_ring_off[q as usize].store(tx_ring, Ordering::Relaxed);
            hdr.rx_ring_off[q as usize].store(rx_ring, Ordering::Relaxed);
            hdr.tx_arena_off[q as usize].store(tx_arena, Ordering::Relaxed);
            hdr.rx_arena_off[q as usize].store(rx_arena, Ordering::Relaxed);

            let tx_q = net_tx_queue(q).expect("valid tx queue");
            let rx_q = net_rx_queue(q).expect("valid rx queue");

            init_net_ring(
                &shm,
                tx_ring,
                tx_q,
                (u32::from(KOSM_BUS_MSIX_NET_TX_BASE) + q) as u16,
                true,
            );
            init_net_ring(
                &shm,
                rx_ring,
                rx_q,
                (u32::from(KOSM_BUS_MSIX_NET_RX_BASE) + q) as u16,
                false,
            );

            db_arr[tx_q as usize] = Some(PipePair::new()?);
            db_arr[rx_q as usize] = Some(PipePair::new()?);
        }

        hdr.magic.store(KOSM_NET_MAGIC, Ordering::Release);

        let doorbells = Arc::new(db_arr);
        let stop_pipe = Arc::new(PipePair::new()?);
        let reset_flag = Arc::new(AtomicBool::new(false));
        let stats = Arc::new(NetStats::default());

        let rings = NetRingSet::new(
            Arc::clone(&shm),
            Arc::clone(&callbacks),
            num_queues,
            arena_size,
        );

        let prepared = NetEngine::prepare(
            cfg,
            mtu,
            mac,
            rings,
            Arc::clone(&doorbells),
            Arc::clone(&stop_pipe),
            Arc::clone(&reset_flag),
            Arc::clone(&stats),
        )?;
        let bound_hostfwd_ports = prepared.bound_hostfwd_ports;
        let engine = prepared.engine;

        let worker = thread::Builder::new()
            .name("kosm-net-io".to_owned())
            .spawn(move || engine.run())?;

        Ok(Self {
            shm,
            doorbells,
            stop_pipe,
            reset_flag,
            stats,
            bound_hostfwd_ports,
            worker: Some(worker),
            _mac: mac,
            _callbacks: callbacks,
        })
    }

    #[inline]
    pub fn shm_fd(&self) -> RawFd {
        self.shm.as_raw_fd()
    }

    #[inline]
    pub fn doorbell_write_fd(&self, queue_id: u32) -> Option<RawFd> {
        self.doorbells
            .get(queue_id as usize)
            .and_then(|slot| slot.as_ref())
            .map(PipePair::write_fd)
    }

    #[inline]
    pub fn kick_doorbell(&self, queue_id: u32) {
        if let Some(Some(p)) = self.doorbells.get(queue_id as usize) {
            p.kick();
        }
    }

    pub fn reset(&self) {
        self.reset_flag.store(true, Ordering::Release);
        self.kick_doorbell(0);
    }

    #[cfg(test)]
    pub(crate) fn bound_hostfwd_ports(&self) -> &[(u16, bool)] {
        &self.bound_hostfwd_ports
    }

    #[cfg(test)]
    pub(crate) fn blocked_loopback_count(&self) -> u64 {
        self.stats.blocked_loopback.load(Ordering::Acquire)
    }
}

impl Drop for NetService {
    fn drop(&mut self) {
        self.shm.net_header().magic.store(0, Ordering::Release);
        self.stop_pipe.kick();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::dhcp_dns::{
        DHCP_CLIENT_PORT, DHCP_SERVER_PORT, DNS_IPV4, ETH_HLEN, ETH_P_ARP, ETH_P_IP, ETH_P_IPV6,
        EXT_WAN_MTU, GUEST_IPV4, GW_IPV4, GW_MAC, IPPROTO_ICMP, IPPROTO_TCP,
        MASK_IPV4, build_ipv4_icmp_frame, build_ipv4_udp_frame, build_ipv6_udp_frame,
        internet_checksum, is_blocked_outbound_ip, is_frame_to_host_loopback,
    };
    use crate::net::ring::{
        TxFrameMeta, align_arena_len, alloc_arena_slot, segment_gso_frame,
    };
    use crate::{NetGuestFwd, NetHostFwd, RaiseMsixHandler};
    use guesthouse_kosm_bus_proto::{
        KOSM_NET_DESC_F_DATA_VALID, KOSM_NET_DESC_F_GSO_TCPV4, KOSM_NET_DESC_F_GSO_TCPV6,
        KOSM_NET_DESC_F_WRAPPED, KOSM_NET_RING_CTRL_OFF, KOSM_NET_RING_DESC_OFF, KosmNetDesc,
        KosmNetHeader, KosmNetRingCtrl, KosmRingHdr,
    };
    use smoltcp::iface::{Config as IfaceConfig, Interface, SocketSet};
    use smoltcp::phy::{Checksum, ChecksumCapabilities, Device, DeviceCapabilities, Medium, RxToken, TxToken};
    use smoltcp::socket::tcp::{self, State as TcpState};
    use smoltcp::time::Instant as SmolInstant;
    use smoltcp::wire::{HardwareAddress, IpAddress, IpCidr, IpEndpoint};
    use std::collections::VecDeque;
    use std::io::{Read, Write};
    use std::mem::size_of;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, TcpListener, TcpStream};
    use std::os::unix::net::UnixListener;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let p = PathBuf::from(format!(
                "/tmp/knet_{}_{}_{}",
                tag,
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

    /// Guest-side SHM view simulating the Linux `kosm_net.ko` ring consumer/producer.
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
                libc::mmap(
                    std::ptr::null_mut(),
                    len,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_SHARED,
                    fd,
                    0,
                )
            };
            assert_ne!(ptr, libc::MAP_FAILED);
            let hdr = unsafe { &*ptr.cast::<KosmNetHeader>() };
            assert_eq!(hdr.magic.load(Ordering::Acquire), KOSM_NET_MAGIC);
            let nq = usize::from(hdr.num_queues.load(Ordering::Acquire));
            Self { ptr: ptr.cast(), len, num_queues: nq, tx_arena_head: [0; 4] }
        }

        fn hdr(&self) -> &KosmNetHeader {
            unsafe { &*self.ptr.cast::<KosmNetHeader>() }
        }

        fn ring_hdr(&self, off: u32) -> &KosmRingHdr {
            unsafe { &*self.ptr.add(off as usize).cast::<KosmRingHdr>() }
        }

        fn ring_ctrl(&self, ring_off: u32) -> &KosmNetRingCtrl {
            unsafe {
                &*self
                    .ptr
                    .add((ring_off + KOSM_NET_RING_CTRL_OFF) as usize)
                    .cast::<KosmNetRingCtrl>()
            }
        }

        fn send_tx(&mut self, svc: &NetService, q: usize, frame: &[u8], flags: u16, gso_size: u16) -> bool {
            let tx_ring_off = self.hdr().tx_ring_off[q].load(Ordering::Relaxed);
            let tx_arena_off = self.hdr().tx_arena_off[q].load(Ordering::Relaxed);
            let arena_size = self.hdr().tx_arena_size.load(Ordering::Relaxed);
            let cap = u64::from(KOSM_NET_RING_ENTRIES);
            let mask = cap - 1;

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
                flags: flags | if wrapped { KOSM_NET_DESC_F_WRAPPED } else { 0 },
                hdr_len: 0,
                csum_start: 0,
                csum_offset: 0,
                gso_size,
                _pad: 0,
                _reserved: 0,
            };
            let slot = (head & mask) as usize;
            let desc_off = (tx_ring_off + KOSM_NET_RING_DESC_OFF) as usize + slot * size_of::<KosmNetDesc>();
            unsafe {
                std::ptr::write_volatile(self.ptr.add(desc_off).cast::<KosmNetDesc>(), desc);
            }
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
                let slot = (tail & mask) as usize;
                let desc_off =
                    (rx_ring_off + KOSM_NET_RING_DESC_OFF) as usize + slot * size_of::<KosmNetDesc>();
                let desc = unsafe {
                    std::ptr::read_volatile(self.ptr.add(desc_off).cast::<KosmNetDesc>())
                };
                assert!(desc.data_off + desc.data_len <= arena_size);
                let mut out = vec![0u8; desc.data_len as usize];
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
            unsafe { libc::munmap(self.ptr.cast(), self.len) };
        }
    }

    /// Simulated guest `smoltcp` network stack driving the BAR 4 SHM rings.
    struct GuestSmolDevice {
        mtu: usize,
        rx_queue: VecDeque<Vec<u8>>,
        tx_queue: VecDeque<Vec<u8>>,
    }

    struct GRx(Vec<u8>);
    impl RxToken for GRx {
        fn consume<R, F>(self, f: F) -> R
        where
            F: FnOnce(&[u8]) -> R,
        {
            f(&self.0)
        }
    }

    struct GTx<'a>(&'a mut VecDeque<Vec<u8>>);
    impl TxToken for GTx<'_> {
        fn consume<R, F>(self, len: usize, f: F) -> R
        where
            F: FnOnce(&mut [u8]) -> R,
        {
            let mut buf = vec![0u8; len];
            let r = f(&mut buf);
            self.0.push_back(buf);
            r
        }
    }

    impl Device for GuestSmolDevice {
        type RxToken<'a> = GRx where Self: 'a;
        type TxToken<'a> = GTx<'a> where Self: 'a;

        fn receive(&mut self, _: SmolInstant) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
            let pkt = self.rx_queue.pop_front()?;
            Some((GRx(pkt), GTx(&mut self.tx_queue)))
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

    fn make_callbacks(rx_irqs: Arc<AtomicU64>) -> Arc<HostCallbacks> {
        Arc::new(HostCallbacks {
            raise_msix: RaiseMsixHandler::Rust(Arc::new(move |vec| {
                if (u32::from(KOSM_BUS_MSIX_NET_RX_BASE)..u32::from(KOSM_BUS_MSIX_NET_TX_BASE))
                    .contains(&vec)
                {
                    rx_irqs.fetch_add(1, Ordering::Relaxed);
                }
            })),
            clock_offset: crate::ClockOffsetHandler::None,
        })
    }

    #[test]
    fn ring_wraparound_and_malformed_bounds() {
        // 1. Pure circular arena wrap-around & empty-vs-full invariant tests
        let size = 1024u32;
        assert_eq!(alloc_arena_slot(0, 0, size, 256), Some((0, 256, false)));
        assert_eq!(alloc_arena_slot(768, 0, size, 256), None); // exact-end requires tail > 0
        assert_eq!(alloc_arena_slot(768, 64, size, 256), Some((768, 0, false)));
        assert_eq!(alloc_arena_slot(896, 256, size, 192), Some((0, 192, true))); // wrap
        assert_eq!(alloc_arena_slot(896, 192, size, 192), None); // strict < prevents collision
        assert_eq!(alloc_arena_slot(128, 256, size, 128), None); // strict < behind tail
        assert_eq!(alloc_arena_slot(128, 320, size, 128), Some((128, 256, false)));

        // 2. Malformed guest descriptors in SHM are dropped cleanly without panicking
        let dir = TempDir::new("ring_malformed");
        let shm = Arc::new(
            ShmRegion::create_anonymous_unlinked(
                dir.path(),
                "net-ring-test",
                KOSM_BUS_BAR4_NET_SIZE as usize,
            )
            .unwrap(),
        );
        shm.zero_range(0, (KOSM_BUS_PAGE_SIZE + 8 * KOSM_NET_RING_REGION_SIZE) as usize);
        let arena_size = net_arena_size_for_queues(2).unwrap();
        for q in 0..2u32 {
            init_net_ring(&shm, net_tx_ring_offset(q).unwrap(), q, 20 + q as u16, true);
            init_net_ring(&shm, net_rx_ring_offset(q).unwrap(), 4 + q, 16 + q as u16, false);
        }
        let mut rings = NetRingSet::new(Arc::clone(&shm), Arc::new(HostCallbacks::default()), 2, arena_size);

        let tx0_off = net_tx_ring_offset(0).unwrap();
        let tx0_hdr = shm.ring_hdr_at(tx0_off as usize);
        let tx0_ctrl = shm.net_ring_ctrl_at((tx0_off + KOSM_NET_RING_CTRL_OFF) as usize);

        let bad_descs = [
            // OOB data_off + data_len
            KosmNetDesc { data_off: arena_size - 32, data_len: 128, arena_next: 64, ..Default::default() },
            // Too short (< 14 B)
            KosmNetDesc { data_off: 0, data_len: 8, arena_next: 64, ..Default::default() },
            // OOB arena_next
            KosmNetDesc { data_off: 0, data_len: 64, arena_next: arena_size + 64, ..Default::default() },
        ];
        for (i, d) in bad_descs.iter().enumerate() {
            let slot_off = (tx0_off + KOSM_NET_RING_DESC_OFF) as usize + i * size_of::<KosmNetDesc>();
            let ptr = shm.ptr_at(slot_off, size_of::<KosmNetDesc>()).unwrap();
            unsafe { std::ptr::write_volatile(ptr.cast::<KosmNetDesc>(), *d) };
        }
        tx0_hdr.head.store(bad_descs.len() as u64, Ordering::Release);

        let mut scratch = Vec::new();
        let mut seen = 0usize;
        let drained = rings.drain_tx(&mut scratch, |_, _| seen += 1);
        assert_eq!(drained, 3);
        assert_eq!(seen, 0);
        assert_eq!(tx0_ctrl.drops.load(Ordering::Acquire), 3);
        assert_eq!(tx0_hdr.tail.load(Ordering::Acquire), 3);
    }

    #[test]
    fn gso_tcpv4_and_tcpv6_segmentation() {
        // Build a 3500-byte TCPv4 GSO super-frame (14 Eth + 20 IP + 20 TCP + 3446 payload), MSS = 1000
        let payload_len = 3446usize;
        let mut v4 = vec![0u8; 54 + payload_len];
        v4[12..14].copy_from_slice(&ETH_P_IP.to_be_bytes());
        v4[14] = 0x45;
        v4[18..20].copy_from_slice(&100u16.to_be_bytes()); // IP id = 100
        v4[23] = IPPROTO_TCP;
        v4[34 + 4..34 + 8].copy_from_slice(&10_000u32.to_be_bytes()); // seq = 10000
        v4[34 + 12] = 0x50; // TCP hdr len = 20
        v4[34 + 13] = 0x80 | 0x10 | 0x08 | 0x01; // CWR | ACK | PSH | FIN
        for (i, b) in v4[54..].iter_mut().enumerate() {
            *b = (i & 0xff) as u8;
        }

        let mut seg_buf = Vec::new();
        let mut segs: Vec<Vec<u8>> = Vec::new();
        segment_gso_frame(
            &v4,
            TxFrameMeta { flags: KOSM_NET_DESC_F_GSO_TCPV4, gso_size: 1000 },
            &mut seg_buf,
            |s| segs.push(s.to_vec()),
        );
        assert_eq!(segs.len(), 4);
        assert_eq!(segs[0].len(), 54 + 1000);
        assert_eq!(segs[3].len(), 54 + 446);
        assert_eq!(u16::from_be_bytes([segs[0][18], segs[0][19]]), 100);
        assert_eq!(u16::from_be_bytes([segs[3][18], segs[3][19]]), 103);
        assert_eq!(u32::from_be_bytes([segs[0][38], segs[0][39], segs[0][40], segs[0][41]]), 10_000);
        assert_eq!(u32::from_be_bytes([segs[2][38], segs[2][39], segs[2][40], segs[2][41]]), 12_000);
        // CWR only on first segment; PSH|FIN only on last segment
        assert_eq!(segs[0][47], 0x80 | 0x10);
        assert_eq!(segs[1][47], 0x10);
        assert_eq!(segs[3][47], 0x10 | 0x08 | 0x01);

        // IPv6 GSO: 14 Eth + 40 IPv6 + 20 TCP + 2500 payload, MSS = 1200 -> 3 segments
        let mut v6 = vec![0u8; 74 + 2500];
        v6[12..14].copy_from_slice(&ETH_P_IPV6.to_be_bytes());
        v6[14] = 0x60;
        v6[20] = IPPROTO_TCP;
        v6[54 + 4..54 + 8].copy_from_slice(&5000u32.to_be_bytes());
        v6[54 + 12] = 0x50;
        v6[54 + 13] = 0x18; // ACK | PSH
        let mut segs6: Vec<Vec<u8>> = Vec::new();
        segment_gso_frame(
            &v6,
            TxFrameMeta { flags: KOSM_NET_DESC_F_GSO_TCPV6, gso_size: 1200 },
            &mut seg_buf,
            |s| segs6.push(s.to_vec()),
        );
        assert_eq!(segs6.len(), 3);
        assert_eq!(u16::from_be_bytes([segs6[0][18], segs6[0][19]]), 1220);
        assert_eq!(u16::from_be_bytes([segs6[2][18], segs6[2][19]]), 120);
        assert_eq!(segs6[0][67], 0x10);
        assert_eq!(segs6[2][67], 0x18);
    }

    #[test]
    fn dhcpv4_discover_offer_request_ack_with_mtu() {
        let dir = TempDir::new("dhcp");
        let rx_irqs = Arc::new(AtomicU64::new(0));
        let cfg = NetConfig::default();
        let guest_mac = EthernetAddress(cfg.mac);
        let svc = NetService::start(dir.path(), &cfg, make_callbacks(Arc::clone(&rx_irqs))).unwrap();
        let mut shm = GuestShm::map(svc.shm_fd());

        let build_dhcp = |msg_type: u8, xid: [u8; 4]| -> Vec<u8> {
            let mut p = vec![0u8; 250];
            p[0] = 1; // BOOTREQUEST
            p[1] = 1;
            p[2] = 6;
            p[4..8].copy_from_slice(&xid);
            p[28..34].copy_from_slice(&guest_mac.0);
            p[236..240].copy_from_slice(&[0x63, 0x82, 0x53, 0x63]);
            p[240] = 53;
            p[241] = 1;
            p[242] = msg_type;
            p[243] = 255;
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
        };

        // 1. DHCPDISCOVER -> DHCPOFFER
        assert!(shm.send_tx(&svc, 0, &build_dhcp(1, [0x11, 0x22, 0x33, 0x44]), 0, 0));
        let (_, offer, flags) = shm
            .recv_rx_timeout(&svc, Duration::from_secs(2))
            .expect("expected DHCPOFFER");
        assert_ne!(flags & KOSM_NET_DESC_F_DATA_VALID, 0);
        assert!(rx_irqs.load(Ordering::Acquire) >= 1);

        let dhcp = &offer[ETH_HLEN + 20 + 8..];
        assert_eq!(dhcp[0], 2); // BOOTREPLY
        assert_eq!(&dhcp[4..8], &[0x11, 0x22, 0x33, 0x44]);
        assert_eq!(&dhcp[16..20], &GUEST_IPV4.octets());
        assert_eq!(&dhcp[20..24], &GW_IPV4.octets());

        // Parse DHCP options from OFFER
        let mut saw_type = None;
        let mut saw_router = None;
        let mut saw_dns = None;
        let mut saw_mask = None;
        let mut saw_mtu = None;
        let mut pos = 240;
        while pos < dhcp.len() {
            let code = dhcp[pos];
            pos += 1;
            if code == 255 {
                break;
            }
            if code == 0 {
                continue;
            }
            let len = usize::from(dhcp[pos]);
            pos += 1;
            let val = &dhcp[pos..pos + len];
            match code {
                53 => saw_type = Some(val[0]),
                1 => saw_mask = Some(Ipv4Addr::new(val[0], val[1], val[2], val[3])),
                3 => saw_router = Some(Ipv4Addr::new(val[0], val[1], val[2], val[3])),
                6 => saw_dns = Some(Ipv4Addr::new(val[0], val[1], val[2], val[3])),
                26 => saw_mtu = Some(u16::from_be_bytes([val[0], val[1]])),
                _ => {}
            }
            pos += len;
        }
        assert_eq!(saw_type, Some(2)); // DHCPOFFER
        assert_eq!(saw_mask, Some(MASK_IPV4));
        assert_eq!(saw_router, Some(GW_IPV4));
        assert_eq!(saw_dns, Some(DNS_IPV4));
        assert_eq!(saw_mtu, Some(KOSM_NET_DEFAULT_MTU as u16));

        // 2. DHCPREQUEST -> DHCPACK
        assert!(shm.send_tx(&svc, 0, &build_dhcp(3, [0xaa, 0xbb, 0xcc, 0xdd]), 0, 0));
        let (_, ack, _) = shm
            .recv_rx_timeout(&svc, Duration::from_secs(2))
            .expect("expected DHCPACK");
        let dhcp_ack = &ack[ETH_HLEN + 20 + 8..];
        assert_eq!(&dhcp_ack[4..8], &[0xaa, 0xbb, 0xcc, 0xdd]);
        assert_eq!(&dhcp_ack[16..20], &GUEST_IPV4.octets());
        assert_eq!(dhcp_ack[240], 53);
        assert_eq!(dhcp_ack[242], 5); // DHCPACK
    }

    #[test]
    fn arp_dad_and_local_icmp_ping() {
        let dir = TempDir::new("arp_icmp");
        let guest_fwd_ip = Ipv4Addr::new(10, 0, 2, 4);
        let cfg = NetConfig {
            guest_fwds: vec![NetGuestFwd {
                guest_ipv4: u32::from(guest_fwd_ip),
                guest_port: 80,
                unix_path: dir.path().join("share.sock"),
            }],
            ..NetConfig::default()
        };
        let guest_mac = EthernetAddress(cfg.mac);
        let svc = NetService::start(dir.path(), &cfg, Arc::new(HostCallbacks::default())).unwrap();
        let mut shm = GuestShm::map(svc.shm_fd());

        let make_arp_req = |spa: Ipv4Addr, tpa: Ipv4Addr| -> [u8; 42] {
            let mut f = [0u8; 42];
            f[0..6].copy_from_slice(&[0xff; 6]);
            f[6..12].copy_from_slice(&guest_mac.0);
            f[12..14].copy_from_slice(&ETH_P_ARP.to_be_bytes());
            f[14..16].copy_from_slice(&1u16.to_be_bytes());
            f[16..18].copy_from_slice(&ETH_P_IP.to_be_bytes());
            f[18] = 6;
            f[19] = 4;
            f[20..22].copy_from_slice(&1u16.to_be_bytes());
            f[22..28].copy_from_slice(&guest_mac.0);
            f[28..32].copy_from_slice(&spa.octets());
            f[38..42].copy_from_slice(&tpa.octets());
            f
        };

        // ARP for 10.0.2.2, 10.0.2.3, and guestfwd 10.0.2.4 -> reply GW_MAC
        for target in [GW_IPV4, DNS_IPV4, guest_fwd_ip] {
            assert!(shm.send_tx(&svc, 0, &make_arp_req(GUEST_IPV4, target), 0, 0));
            let (_, reply, _) = shm
                .recv_rx_timeout(&svc, Duration::from_secs(2))
                .expect("expected ARP reply");
            assert_eq!(u16::from_be_bytes([reply[12], reply[13]]), ETH_P_ARP);
            assert_eq!(&reply[22..28], &GW_MAC.0);
            assert_eq!(&reply[28..32], &target.octets());
        }

        // ARP DAD probe for guest's own IP 10.0.2.15 -> MUST NOT reply!
        assert!(shm.send_tx(&svc, 0, &make_arp_req(Ipv4Addr::UNSPECIFIED, GUEST_IPV4), 0, 0));
        assert!(shm.recv_rx_timeout(&svc, Duration::from_millis(80)).is_none());

        // Local ICMPv4 Echo Request to 10.0.2.2 -> Echo Reply!
        let mut echo = vec![0u8; 16];
        echo[0] = 8; // Echo Request
        echo[4..6].copy_from_slice(&0x1234u16.to_be_bytes());
        echo[6..8].copy_from_slice(&1u16.to_be_bytes());
        echo[8..16].copy_from_slice(b"kosmping");
        let ping_frame =
            build_ipv4_icmp_frame(guest_mac, GW_MAC, GUEST_IPV4, GW_IPV4, 7, 0, &echo).unwrap();
        assert!(shm.send_tx(&svc, 0, &ping_frame, 0, 0));
        let (_, pong, _) = shm
            .recv_rx_timeout(&svc, Duration::from_secs(2))
            .expect("expected ICMP echo reply");
        assert_eq!(pong[ETH_HLEN + 9], IPPROTO_ICMP);
        assert_eq!(pong[ETH_HLEN + 20], 0); // Echo Reply
        assert_eq!(&pong[ETH_HLEN + 28..ETH_HLEN + 36], b"kosmping");
    }

    #[test]
    fn host_loopback_off_blocks_all_loopback_and_unspec() {
        // Pure unit checks on all blocked address classes
        assert!(is_blocked_outbound_ip(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)), false));
        assert!(is_blocked_outbound_ip(IpAddr::V4(Ipv4Addr::new(127, 0, 1, 1)), false));
        assert!(is_blocked_outbound_ip(IpAddr::V4(Ipv4Addr::new(127, 255, 255, 254)), false));
        assert!(is_blocked_outbound_ip(IpAddr::V4(Ipv4Addr::new(0, 0, 0, 0)), false));
        assert!(is_blocked_outbound_ip(IpAddr::V4(Ipv4Addr::new(0, 1, 2, 3)), false));
        assert!(is_blocked_outbound_ip(IpAddr::V4(GW_IPV4), false));
        assert!(is_blocked_outbound_ip(IpAddr::V6(Ipv6Addr::LOCALHOST), false));
        assert!(is_blocked_outbound_ip(IpAddr::V6(Ipv6Addr::UNSPECIFIED), false));
        assert!(is_blocked_outbound_ip(
            IpAddr::V6(Ipv4Addr::new(127, 0, 0, 1).to_ipv6_mapped()),
            false
        ));
        assert!(is_blocked_outbound_ip(
            IpAddr::V6(Ipv4Addr::new(0, 0, 0, 0).to_ipv6_mapped()),
            false
        ));
        assert!(!is_blocked_outbound_ip(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)), false));

        // End-to-end verification: bind real Mac loopback listener and ensure guest SYNs are dropped!
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();

        let dir = TempDir::new("loopback_block");
        let cfg = NetConfig { host_loopback: false, ..NetConfig::default() };
        let guest_mac = EthernetAddress(cfg.mac);
        let svc = NetService::start(dir.path(), &cfg, Arc::new(HostCallbacks::default())).unwrap();
        let mut shm = GuestShm::map(svc.shm_fd());

        let make_tcp_v4_syn = |dst_ip: Ipv4Addr, src_port: u16, dst_port: u16| -> Vec<u8> {
            let mut f = vec![0u8; ETH_HLEN + 20 + 20];
            f[0..6].copy_from_slice(&GW_MAC.0);
            f[6..12].copy_from_slice(&guest_mac.0);
            f[12..14].copy_from_slice(&ETH_P_IP.to_be_bytes());
            let ip = &mut f[ETH_HLEN..ETH_HLEN + 20];
            ip[0] = 0x45;
            ip[2..4].copy_from_slice(&40u16.to_be_bytes());
            ip[8] = 64;
            ip[9] = IPPROTO_TCP;
            ip[12..16].copy_from_slice(&GUEST_IPV4.octets());
            ip[16..20].copy_from_slice(&dst_ip.octets());
            let csum = internet_checksum(ip);
            ip[10..12].copy_from_slice(&csum.to_be_bytes());
            let tcp = &mut f[ETH_HLEN + 20..];
            tcp[0..2].copy_from_slice(&src_port.to_be_bytes());
            tcp[2..4].copy_from_slice(&dst_port.to_be_bytes());
            tcp[12] = 0x50;
            tcp[13] = 0x02; // SYN
            f
        };

        let make_tcp_v6_syn = |dst_ip: Ipv6Addr, src_port: u16, dst_port: u16| -> Vec<u8> {
            let mut f = vec![0u8; ETH_HLEN + 40 + 20];
            f[0..6].copy_from_slice(&GW_MAC.0);
            f[6..12].copy_from_slice(&guest_mac.0);
            f[12..14].copy_from_slice(&ETH_P_IPV6.to_be_bytes());
            let ip6 = &mut f[ETH_HLEN..ETH_HLEN + 40];
            ip6[0] = 0x60;
            ip6[4..6].copy_from_slice(&20u16.to_be_bytes());
            ip6[6] = IPPROTO_TCP;
            ip6[7] = 64;
            ip6[8..24].copy_from_slice(&Ipv6Addr::new(0xfec0, 0, 0, 0, 0, 0, 0, 0x15).octets());
            ip6[24..40].copy_from_slice(&dst_ip.octets());
            let tcp = &mut f[ETH_HLEN + 40..];
            tcp[0..2].copy_from_slice(&src_port.to_be_bytes());
            tcp[2..4].copy_from_slice(&dst_port.to_be_bytes());
            tcp[12] = 0x50;
            tcp[13] = 0x02; // SYN
            f
        };

        let blocked_v4 = [
            Ipv4Addr::new(127, 0, 0, 1),
            Ipv4Addr::new(127, 0, 1, 1),
            Ipv4Addr::new(0, 0, 0, 0),
            GW_IPV4,
        ];
        for (i, dst) in blocked_v4.iter().enumerate() {
            let f = make_tcp_v4_syn(*dst, 40_000 + i as u16, port);
            if *dst != GW_IPV4 {
                assert!(is_frame_to_host_loopback(&f));
            }
            assert!(shm.send_tx(&svc, 0, &f, 0, 0));
        }
        let blocked_v6 = [
            Ipv6Addr::LOCALHOST,
            Ipv6Addr::UNSPECIFIED,
            Ipv4Addr::new(127, 0, 0, 1).to_ipv6_mapped(),
        ];
        for (i, dst) in blocked_v6.iter().enumerate() {
            let f = make_tcp_v6_syn(*dst, 41_000 + i as u16, port);
            assert!(is_frame_to_host_loopback(&f));
            assert!(shm.send_tx(&svc, 0, &f, 0, 0));
        }

        let deadline = Instant::now() + Duration::from_secs(2);
        while svc.blocked_loopback_count() < 7 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(svc.blocked_loopback_count(), 7);
        assert!(shm.recv_rx_timeout(&svc, Duration::from_millis(80)).is_none());
        assert!(listener.accept().is_err());
    }

    #[test]
    fn pmtud_enforces_1500_wan_mtu_on_oversized_udp() {
        let dir = TempDir::new("pmtud");
        let cfg = NetConfig::default(); // mtu = 32768
        let guest_mac = EthernetAddress(cfg.mac);
        let svc = NetService::start(dir.path(), &cfg, Arc::new(HostCallbacks::default())).unwrap();
        let mut shm = GuestShm::map(svc.shm_fd());

        // Oversized IPv4 UDP with DF=1 (2000 B payload -> IP len 2028 > 1500)
        let mut udp4 = build_ipv4_udp_frame(
            guest_mac,
            GW_MAC,
            GUEST_IPV4,
            Ipv4Addr::new(1, 1, 1, 1),
            50000,
            443,
            1,
            &vec![0xab; 2000],
        )
        .unwrap();
        // Set DF flag and recompute IPv4 header checksum
        udp4[ETH_HLEN + 6] = 0x40;
        udp4[ETH_HLEN + 10] = 0;
        udp4[ETH_HLEN + 11] = 0;
        let csum = internet_checksum(&udp4[ETH_HLEN..ETH_HLEN + 20]);
        udp4[ETH_HLEN + 10..ETH_HLEN + 12].copy_from_slice(&csum.to_be_bytes());

        assert!(shm.send_tx(&svc, 0, &udp4, 0, 0));
        let (_, icmp4, _) = shm
            .recv_rx_timeout(&svc, Duration::from_secs(2))
            .expect("expected ICMPv4 Fragmentation Needed");
        assert_eq!(icmp4[ETH_HLEN + 9], IPPROTO_ICMP);
        assert_eq!(icmp4[ETH_HLEN + 20], 3); // Dst Unreachable
        assert_eq!(icmp4[ETH_HLEN + 21], 4); // Fragmentation Needed
        assert_eq!(
            u16::from_be_bytes([icmp4[ETH_HLEN + 26], icmp4[ETH_HLEN + 27]]),
            EXT_WAN_MTU as u16
        );

        // Oversized IPv6 UDP (2000 B payload > 1500)
        let udp6 = build_ipv6_udp_frame(
            guest_mac,
            GW_MAC,
            Ipv6Addr::new(0xfec0, 0, 0, 0, 0, 0, 0, 0x15),
            Ipv6Addr::new(0x2606, 0x4700, 0x4700, 0, 0, 0, 0, 0x1111),
            50001,
            443,
            &vec![0xcd; 2000],
        )
        .unwrap();
        assert!(shm.send_tx(&svc, 0, &udp6, 0, 0));
        let (_, icmp6, _) = shm
            .recv_rx_timeout(&svc, Duration::from_secs(2))
            .expect("expected ICMPv6 Packet Too Big");
        assert_eq!(u16::from_be_bytes([icmp6[12], icmp6[13]]), ETH_P_IPV6);
        assert_eq!(icmp6[ETH_HLEN + 40], 2); // Packet Too Big
        assert_eq!(
            u32::from_be_bytes([
                icmp6[ETH_HLEN + 44],
                icmp6[ETH_HLEN + 45],
                icmp6[ETH_HLEN + 46],
                icmp6[ETH_HLEN + 47]
            ]),
            EXT_WAN_MTU as u32
        );
    }

    #[test]
    fn guestfwd_unix_socket_roundtrip() {
        let dir = TempDir::new("guestfwd");
        let sock_path = dir.path().join("share.sock");
        let listener = UnixListener::bind(&sock_path).unwrap();

        let echo_thread = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap();
            stream.write_all(&buf[..n]).unwrap();
        });

        let fwd_ip = Ipv4Addr::new(10, 0, 2, 4);
        let cfg = NetConfig {
            host_loopback: false,
            guest_fwds: vec![NetGuestFwd {
                guest_ipv4: u32::from(fwd_ip),
                guest_port: 80,
                unix_path: sock_path,
            }],
            ..NetConfig::default()
        };
        let guest_mac = EthernetAddress(cfg.mac);
        let svc = NetService::start(dir.path(), &cfg, Arc::new(HostCallbacks::default())).unwrap();
        let mut shm = GuestShm::map(svc.shm_fd());

        // Build simulated guest smoltcp client connecting to 10.0.2.4:80
        let mut gdev = GuestSmolDevice {
            mtu: cfg.mtu as usize,
            rx_queue: VecDeque::new(),
            tx_queue: VecDeque::new(),
        };
        let t0 = Instant::now();
        let mut giface = Interface::new(
            IfaceConfig::new(HardwareAddress::Ethernet(guest_mac)),
            &mut gdev,
            SmolInstant::from_micros(0),
        );
        giface.update_ip_addrs(|a| {
            a.push(IpCidr::new(IpAddress::Ipv4(GUEST_IPV4), 24))
                .unwrap();
        });
        let mut gsockets = SocketSet::new(Vec::new());
        let mut gsock = tcp::Socket::new(
            tcp::SocketBuffer::new(vec![0u8; 65_536]),
            tcp::SocketBuffer::new(vec![0u8; 65_536]),
        );
        gsock.set_nagle_enabled(false);
        gsock.set_ack_delay(None);
        gsock
            .connect(
                giface.context(),
                IpEndpoint::new(IpAddress::Ipv4(fwd_ip), 80),
                44_444,
            )
            .unwrap();
        let gh = gsockets.add(gsock);

        let payload = b"GET / HTTP/1.1\r\nHost: guesthouse-share\r\n\r\n";
        let mut sent = false;
        let mut received = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);

        while received.len() < payload.len() && Instant::now() < deadline {
            while let Some((_, pkt, _)) = shm.try_recv_rx(&svc) {
                gdev.rx_queue.push_back(pkt);
            }
            let now = SmolInstant::from_micros(t0.elapsed().as_micros() as i64);
            let _ = giface.poll(now, &mut gdev, &mut gsockets);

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
            let now2 = SmolInstant::from_micros(t0.elapsed().as_micros() as i64);
            let _ = giface.poll_egress(now2, &mut gdev, &mut gsockets);

            while let Some(pkt) = gdev.tx_queue.pop_front() {
                assert!(shm.send_tx(&svc, 0, &pkt, 0, 0));
            }
            thread::sleep(Duration::from_millis(1));
        }

        assert_eq!(received.as_slice(), payload);
        echo_thread.join().unwrap();
    }

    #[test]
    fn hostfwd_tcp_loopback_correctness_and_throughput() {
        let dir = TempDir::new("hostfwd_tcp");
        let cfg = NetConfig {
            host_loopback: false,
            host_fwds: vec![NetHostFwd { host_port: 0, guest_port: 5201, udp: false }],
            ..NetConfig::default()
        };
        let guest_mac = EthernetAddress(cfg.mac);
        let rx_irqs = Arc::new(AtomicU64::new(0));
        let svc = NetService::start(dir.path(), &cfg, make_callbacks(Arc::clone(&rx_irqs))).unwrap();
        let bound_port = svc.bound_hostfwd_ports()[0].0;
        assert_ne!(bound_port, 0);

        // Total bidirectional payload: 8 MiB Mac -> Guest AND 8 MiB Guest -> Mac.
        const TOTAL_BYTES: usize = 8 * 1024 * 1024;
        let send_pattern: Vec<u8> = (0..TOTAL_BYTES).map(|i| (i.wrapping_mul(31) ^ (i >> 8)) as u8).collect();
        let expected_echo = send_pattern.clone();

        // Host TCP client thread connecting to 127.0.0.1:<bound_port> (hostfwd!)
        let client_handle = thread::spawn(move || {
            let mut stream = TcpStream::connect(("127.0.0.1", bound_port)).expect("connect hostfwd");
            stream.set_nodelay(true).unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
            stream.set_write_timeout(Some(Duration::from_secs(15))).unwrap();

            let mut reader = stream.try_clone().unwrap();
            let writer_handle = thread::spawn(move || {
                stream.write_all(&send_pattern).expect("write_all hostfwd");
                let _ = stream.shutdown(std::net::Shutdown::Write);
            });

            let mut echoed = Vec::with_capacity(TOTAL_BYTES);
            let mut chunk = vec![0u8; 256 * 1024];
            while echoed.len() < TOTAL_BYTES {
                let n = reader.read(&mut chunk).expect("read hostfwd echo");
                assert!(n > 0, "unexpected EOF after {} bytes", echoed.len());
                echoed.extend_from_slice(&chunk[..n]);
            }
            writer_handle.join().unwrap();
            assert_eq!(echoed, expected_echo, "bidirectional TCP payload mismatch");
        });

        // Simulated guest smoltcp TCP echo server listening on 10.0.2.15:5201 over BAR 4 SHM!
        let mut shm = GuestShm::map(svc.shm_fd());
        let mut gdev = GuestSmolDevice {
            mtu: cfg.mtu as usize,
            rx_queue: VecDeque::new(),
            tx_queue: VecDeque::new(),
        };
        let t0 = Instant::now();
        let mut giface = Interface::new(
            IfaceConfig::new(HardwareAddress::Ethernet(guest_mac)),
            &mut gdev,
            SmolInstant::from_micros(0),
        );
        giface.update_ip_addrs(|a| {
            a.push(IpCidr::new(IpAddress::Ipv4(GUEST_IPV4), 24))
                .unwrap();
        });
        // Seed guest ARP entry for gateway 10.0.2.2
        let gw_arp = crate::net::dhcp_dns::build_arp_reply(GW_MAC, GW_IPV4, guest_mac, GUEST_IPV4);
        gdev.rx_queue.push_back(gw_arp.to_vec());

        let mut gsockets = SocketSet::new(Vec::new());
        let mut gsock = tcp::Socket::new(
            tcp::SocketBuffer::new(vec![0u8; 1024 * 1024]),
            tcp::SocketBuffer::new(vec![0u8; 1024 * 1024]),
        );
        gsock.set_nagle_enabled(false);
        gsock.set_ack_delay(None);
        gsock.listen(5201).unwrap();
        let gh = gsockets.add(gsock);

        let mut echoed_total = 0usize;
        let mut scratch = vec![0u8; 512 * 1024];
        let mut pending_echo = VecDeque::new();
        let bench_start = Instant::now();
        let deadline = bench_start + Duration::from_secs(15);

        while Instant::now() < deadline {
            let mut progress = false;
            for _ in 0..64 {
                if let Some((_, pkt, _)) = shm.try_recv_rx(&svc) {
                    gdev.rx_queue.push_back(pkt);
                    progress = true;
                } else {
                    break;
                }
            }

            let now = SmolInstant::from_micros(t0.elapsed().as_micros() as i64);
            let _ = giface.poll(now, &mut gdev, &mut gsockets);

            let sock = gsockets.get_mut::<tcp::Socket>(gh);
            if sock.can_recv() && pending_echo.len() < 1024 * 1024 {
                let n = sock
                    .recv_slice(&mut scratch)
                    .unwrap_or(0);
                if n > 0 {
                    pending_echo.extend(&scratch[..n]);
                    progress = true;
                }
            }
            if sock.can_send() && !pending_echo.is_empty() {
                let (a, _) = pending_echo.as_slices();
                let n = sock.send_slice(a).unwrap_or(0);
                if n > 0 {
                    pending_echo.drain(..n);
                    echoed_total += n;
                    progress = true;
                }
            }
            if echoed_total == TOTAL_BYTES
                && sock.send_queue() == 0
                && sock.state() == TcpState::CloseWait
            {
                sock.close();
            }

            let now2 = SmolInstant::from_micros(t0.elapsed().as_micros() as i64);
            let _ = giface.poll_egress(now2, &mut gdev, &mut gsockets);

            while let Some(pkt) = gdev.tx_queue.front() {
                if shm.send_tx(&svc, 0, pkt, 0, 0) {
                    gdev.tx_queue.pop_front();
                    progress = true;
                } else {
                    break;
                }
            }

            if echoed_total == TOTAL_BYTES
                && gsockets.get::<tcp::Socket>(gh).state() == TcpState::Closed
            {
                break;
            }
            if !progress {
                thread::yield_now();
            }
        }

        client_handle.join().unwrap();
        let elapsed = bench_start.elapsed().as_secs_f64();
        let gbps = ((TOTAL_BYTES * 2) as f64 * 8.0) / (elapsed * 1e9);
        assert_eq!(echoed_total, TOTAL_BYTES);
        assert!(rx_irqs.load(Ordering::Acquire) >= 1);
        eprintln!("kosm-net hostfwd bidirectional 16 MiB loopback: {gbps:.2} Gbit/s ({elapsed:.3}s)");
    }

    #[test]
    fn concurrent_guestfwd_same_destination_and_reset() {
        let dir = TempDir::new("guestfwd_multi");
        let sock_path = dir.path().join("multi.sock");
        let listener = UnixListener::bind(&sock_path).unwrap();

        let server = thread::spawn(move || {
            let mut workers = Vec::new();
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                workers.push(thread::spawn(move || {
                    let mut buf = [0u8; 256];
                    let n = stream.read(&mut buf).unwrap();
                    stream.write_all(&buf[..n]).unwrap();
                }));
            }
            for w in workers {
                w.join().unwrap();
            }
        });

        let fwd_ip = Ipv4Addr::new(10, 0, 2, 4);
        let cfg = NetConfig {
            host_loopback: false,
            guest_fwds: vec![NetGuestFwd {
                guest_ipv4: u32::from(fwd_ip),
                guest_port: 80,
                unix_path: sock_path,
            }],
            ..NetConfig::default()
        };
        let guest_mac = EthernetAddress(cfg.mac);
        let svc = NetService::start(dir.path(), &cfg, Arc::new(HostCallbacks::default())).unwrap();
        let mut shm = GuestShm::map(svc.shm_fd());

        // Two simultaneous guest connections to the EXACT same (10.0.2.4:80) from ports 45001 & 45002!
        let mut gdev = GuestSmolDevice {
            mtu: cfg.mtu as usize,
            rx_queue: VecDeque::new(),
            tx_queue: VecDeque::new(),
        };
        let t0 = Instant::now();
        let mut giface = Interface::new(
            IfaceConfig::new(HardwareAddress::Ethernet(guest_mac)),
            &mut gdev,
            SmolInstant::from_micros(0),
        );
        giface.update_ip_addrs(|a| {
            a.push(IpCidr::new(IpAddress::Ipv4(GUEST_IPV4), 24)).unwrap();
        });
        let gw_arp = crate::net::dhcp_dns::build_arp_reply(GW_MAC, GW_IPV4, guest_mac, GUEST_IPV4);
        let fwd_arp = crate::net::dhcp_dns::build_arp_reply(GW_MAC, fwd_ip, guest_mac, GUEST_IPV4);
        gdev.rx_queue.push_back(gw_arp.to_vec());
        gdev.rx_queue.push_back(fwd_arp.to_vec());

        let mut gsockets = SocketSet::new(Vec::new());
        let mut s1 = tcp::Socket::new(
            tcp::SocketBuffer::new(vec![0u8; 16_384]),
            tcp::SocketBuffer::new(vec![0u8; 16_384]),
        );
        let mut s2 = tcp::Socket::new(
            tcp::SocketBuffer::new(vec![0u8; 16_384]),
            tcp::SocketBuffer::new(vec![0u8; 16_384]),
        );
        s1.set_nagle_enabled(false);
        s2.set_nagle_enabled(false);
        s1.connect(giface.context(), IpEndpoint::new(IpAddress::Ipv4(fwd_ip), 80), 45_001)
            .unwrap();
        s2.connect(giface.context(), IpEndpoint::new(IpAddress::Ipv4(fwd_ip), 80), 45_002)
            .unwrap();
        let h1 = gsockets.add(s1);
        let h2 = gsockets.add(s2);

        let mut sent = [false; 2];
        let mut got: [Vec<u8>; 2] = [Vec::new(), Vec::new()];
        let msgs: [&[u8]; 2] = [b"stream-one-alpha", b"stream-two-omega"];
        let deadline = Instant::now() + Duration::from_secs(5);

        while (got[0].len() < msgs[0].len() || got[1].len() < msgs[1].len())
            && Instant::now() < deadline
        {
            while let Some((_, pkt, _)) = shm.try_recv_rx(&svc) {
                gdev.rx_queue.push_back(pkt);
            }
            let now = SmolInstant::from_micros(t0.elapsed().as_micros() as i64);
            let _ = giface.poll(now, &mut gdev, &mut gsockets);

            for (idx, h) in [h1, h2].iter().enumerate() {
                let sock = gsockets.get_mut::<tcp::Socket>(*h);
                if !sent[idx] && sock.can_send() {
                    sock.send_slice(msgs[idx]).unwrap();
                    sent[idx] = true;
                }
                if sock.can_recv() {
                    let _ = sock.recv(|b| {
                        got[idx].extend_from_slice(b);
                        (b.len(), ())
                    });
                }
            }

            let now2 = SmolInstant::from_micros(t0.elapsed().as_micros() as i64);
            let _ = giface.poll_egress(now2, &mut gdev, &mut gsockets);
            while let Some(pkt) = gdev.tx_queue.pop_front() {
                assert!(shm.send_tx(&svc, 0, &pkt, 0, 0));
            }
            thread::sleep(Duration::from_millis(1));
        }

        assert_eq!(got[0].as_slice(), msgs[0]);
        assert_eq!(got[1].as_slice(), msgs[1]);
        server.join().unwrap();

        // Exercise NetService::reset() and verify ring epoch bumps cleanly.
        let tx0_off = shm.hdr().tx_ring_off[0].load(Ordering::Relaxed);
        let prev_epoch = shm.ring_hdr(tx0_off).epoch.load(Ordering::Acquire);
        svc.reset();
        let deadline = Instant::now() + Duration::from_secs(2);
        while shm.ring_hdr(tx0_off).epoch.load(Ordering::Acquire) == prev_epoch {
            assert!(Instant::now() < deadline, "reset did not bump tx ring epoch");
            thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn hostfwd_udp_roundtrip() {
        let dir = TempDir::new("hostfwd_udp");
        let cfg = NetConfig {
            host_loopback: false,
            host_fwds: vec![NetHostFwd { host_port: 0, guest_port: 9999, udp: true }],
            ..NetConfig::default()
        };
        let guest_mac = EthernetAddress(cfg.mac);
        let svc = NetService::start(dir.path(), &cfg, Arc::new(HostCallbacks::default())).unwrap();
        let (bound_port, is_udp) = svc.bound_hostfwd_ports()[0];
        assert!(is_udp && bound_port != 0);

        let host_sock = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        host_sock.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        host_sock.send_to(b"hello-udp-guest", ("127.0.0.1", bound_port)).unwrap();

        let mut shm = GuestShm::map(svc.shm_fd());
        let (_, frame, _) = shm
            .recv_rx_timeout(&svc, Duration::from_secs(2))
            .expect("expected UDP frame in guest");
        let udp = &frame[ETH_HLEN + 20..];
        let gw_src_port = u16::from_be_bytes([udp[0], udp[1]]);
        let dst_port = u16::from_be_bytes([udp[2], udp[3]]);
        assert_eq!(dst_port, 9999);
        assert_eq!(&udp[8..], b"hello-udp-guest");

        // Guest sends UDP reply back to 10.0.2.2:<gw_src_port>
        let reply = build_ipv4_udp_frame(
            guest_mac,
            GW_MAC,
            GUEST_IPV4,
            GW_IPV4,
            9999,
            gw_src_port,
            42,
            b"pong-udp-host",
        )
        .unwrap();
        assert!(shm.send_tx(&svc, 0, &reply, 0, 0));

        let mut buf = [0u8; 64];
        let (n, _) = host_sock.recv_from(&mut buf).expect("expected UDP reply on host");
        assert_eq!(&buf[..n], b"pong-udp-host");
    }
}
