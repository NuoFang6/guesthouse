// SPDX-License-Identifier: GPL-2.0-or-later
//! Service 5 (`KOSM_BUS_SVC_NET`): Kosm-Net host backend (`smoltcp 0.14` +
//! non-blocking `kqueue` BSD socket NAT proxy + multi-queue BAR 4 SHM rings).
//!
//! Operates strictly unprivileged (zero Apple restricted entitlements, no `vmnet.framework`)
//! on a dedicated `kosm-net-io` worker thread outside QEMU's main event loop.

mod dhcp_dns;
pub mod egress;
mod gso;
mod nat;
mod ring;

#[cfg(test)]
mod tests;

use crate::net::nat::{NetEngine, NetStats};
use crate::net::ring::{NetRingSet, init_net_ring};
use crate::shm::{PipePair, ShmRegion};
use crate::{HostCallbacks, NetConfig};
use guesthouse_kosm_bus_proto::{
    KOSM_BUS_BAR4_NET_SIZE, KOSM_BUS_MSIX_NET_RX_BASE, KOSM_BUS_MSIX_NET_TX_BASE, KOSM_BUS_PAGE_SIZE,
    KOSM_NET_ARENAS_BASE_OFF, KOSM_NET_DEFAULT_DNS_IPV4, KOSM_NET_DEFAULT_GUEST_IPV4,
    KOSM_NET_DEFAULT_GW_IPV4, KOSM_NET_DEFAULT_MASK_IPV4, KOSM_NET_DEFAULT_MTU, KOSM_NET_DEFAULT_QUEUES,
    KOSM_NET_F_CSUM, KOSM_NET_F_GRO, KOSM_NET_F_HOST_LOOPBACK_OFF, KOSM_NET_F_MTU, KOSM_NET_F_TSO4,
    KOSM_NET_F_TSO6, KOSM_NET_LINK_UP, KOSM_NET_MAGIC, KOSM_NET_MAX_DOORBELL_QUEUES, KOSM_NET_MAX_MTU,
    KOSM_NET_MAX_QUEUES, KOSM_NET_MIN_MTU, KOSM_NET_RING_ENTRIES, KOSM_NET_RING_REGION_SIZE,
    KOSM_NET_RINGS_BASE_OFF, KOSM_NET_VERSION, net_arena_size_for_queues, net_rx_queue, net_rx_ring_offset,
    net_tx_queue, net_tx_ring_offset,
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
    pub fn start(run_dir: &Path, cfg: &NetConfig, callbacks: Arc<HostCallbacks>) -> io::Result<Self> {
        Self::start_inner(run_dir, cfg, callbacks, |_| {})
    }

    #[cfg(test)]
    pub(crate) fn start_with_test_overrides(
        run_dir: &Path,
        cfg: &NetConfig,
        callbacks: Arc<HostCallbacks>,
        extra_host_ips: Vec<std::net::IpAddr>,
        upstream_dns_override: Option<Vec<std::net::SocketAddr>>,
    ) -> io::Result<Self> {
        Self::start_inner(run_dir, cfg, callbacks, move |engine| {
            engine.apply_test_overrides(extra_host_ips, upstream_dns_override);
        })
    }

    fn start_inner<F>(
        run_dir: &Path,
        cfg: &NetConfig,
        callbacks: Arc<HostCallbacks>,
        configure_engine: F,
    ) -> io::Result<Self>
    where
        F: FnOnce(&mut NetEngine),
    {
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
        let mac_bytes = if cfg.mac == [0; 6] { NetConfig::default().mac } else { cfg.mac };
        let mac = EthernetAddress(mac_bytes);
        let arena_size = net_arena_size_for_queues(num_queues)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid kosm-net queue count"))?;

        let shm = Arc::new(ShmRegion::create_anonymous_unlinked(
            run_dir,
            "kosm-net",
            KOSM_BUS_BAR4_NET_SIZE as usize,
        )?);

        // Zero Page 0 header and the 8 x 32 KiB ring control regions (keep 15 MiB data arenas sparse).
        shm.zero_range(
            0,
            (KOSM_BUS_PAGE_SIZE + KOSM_NET_MAX_DOORBELL_QUEUES * KOSM_NET_RING_REGION_SIZE) as usize,
        );

        let mut features =
            KOSM_NET_F_CSUM | KOSM_NET_F_TSO4 | KOSM_NET_F_TSO6 | KOSM_NET_F_GRO | KOSM_NET_F_MTU;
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

            init_net_ring(&shm, tx_ring, tx_q, (u32::from(KOSM_BUS_MSIX_NET_TX_BASE) + q) as u16, true);
            init_net_ring(&shm, rx_ring, rx_q, (u32::from(KOSM_BUS_MSIX_NET_RX_BASE) + q) as u16, false);

            db_arr[tx_q as usize] = Some(PipePair::new()?);
            db_arr[rx_q as usize] = Some(PipePair::new()?);
        }

        hdr.magic.store(KOSM_NET_MAGIC, Ordering::Release);

        let doorbells = Arc::new(db_arr);
        let stop_pipe = Arc::new(PipePair::new()?);
        let reset_flag = Arc::new(AtomicBool::new(false));
        let stats = Arc::new(NetStats::default());

        let rings = NetRingSet::new(Arc::clone(&shm), Arc::clone(&callbacks), num_queues, arena_size);

        let mut prepared = NetEngine::prepare(
            cfg,
            mtu,
            mac,
            rings,
            Arc::clone(&doorbells),
            Arc::clone(&stop_pipe),
            Arc::clone(&reset_flag),
            Arc::clone(&stats),
        )?;
        configure_engine(&mut prepared.engine);
        let bound_hostfwd_ports = prepared.bound_hostfwd_ports;
        let engine = prepared.engine;

        let worker = thread::Builder::new().name("kosm-net-io".to_owned()).spawn(move || engine.run())?;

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
        self.doorbells.get(queue_id as usize).and_then(|slot| slot.as_ref()).map(PipePair::write_fd)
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

    #[cfg(test)]
    pub(crate) fn gso_drop_count(&self) -> u64 {
        self.stats.gso_drops.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(crate) fn dns_invalid_drop_count(&self) -> u64 {
        self.stats.dns_invalid_dropped.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(crate) fn udp_spoof_drop_count(&self) -> u64 {
        self.stats.udp_spoof_dropped.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(crate) fn tcp_pump_count(&self) -> u64 {
        self.stats.tcp_pumps.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(crate) fn smol_poll_count(&self) -> u64 {
        self.stats.smol_polls.load(Ordering::Acquire)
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
