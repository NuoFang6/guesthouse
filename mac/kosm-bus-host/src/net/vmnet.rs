// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Bridged networking backend for `net-helper` backed by macOS `vmnet.framework`
//! (`VMNET_BRIDGED_MODE`) via `src/net/vmnet_bridged.c`.
//!
//! Bypasses `smoltcp` NAT entirely and relays raw Ethernet frames directly between
//! the BAR 4 SHM packet rings (`NetTxRings` / `NetRxRings`) and the physical LAN
//! interface. GSO/TSO super-frames are segmented in software and L3/L4 checksums
//! are completed for offloaded descriptors before calling `vmnet_write()`.

use super::dhcp_dns::{
    ETH_HLEN, ETH_P_IP, ETH_P_IPV6, IPPROTO_TCP, IPPROTO_UDP, checksum_add, checksum_finish,
    internet_checksum, ipv6_pseudo_checksum, udp_v4_checksum,
};
use super::nat::{NetKqueue, NetStats};
use super::ring::{
    NetRingSet, NetRxRings, NetTxRings, RX_BATCH_LIMIT, TxDrainAction, segment_gso_frame,
    validate_gso_segment_count,
};
use crate::shm::{PipePair, drain_pipe_fd};
use guesthouse_kosm_bus_proto::{
    KOSM_NET_DESC_F_GSO_TCPV4, KOSM_NET_DESC_F_GSO_TCPV6, KOSM_NET_DESC_F_NEEDS_CSUM,
    KOSM_NET_MAX_DOORBELL_QUEUES, KOSM_NET_MIN_FRAME_LEN, KOSM_NET_RX_QUEUE_BASE,
};
use std::ffi::{CString, c_char, c_int};
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::os::fd::RawFd;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

const TAG_STOP: usize = 1;
const TAG_VMNET_WAKE: usize = 2;
const TAG_DB_BASE: usize = 16; // 16..24 map to queue_id 0..8

const VMNET_SUCCESS: u32 = 1000;
const VMNET_FAILURE: u32 = 1001;
const VMNET_MEM_FAILURE: u32 = 1002;
const VMNET_INVALID_ARGUMENT: u32 = 1003;
const VMNET_SETUP_INCOMPLETE: u32 = 1004;
const VMNET_INVALID_ACCESS: u32 = 1005;
const VMNET_PACKET_TOO_BIG: u32 = 1006;
const VMNET_BUFFER_EXHAUSTED: u32 = 1007;
const VMNET_TOO_MANY_PACKETS: u32 = 1008;
const VMNET_SHARING_SERVICE_BUSY: u32 = 1009;
const VMNET_NOT_AUTHORIZED: u32 = 1010;

const MIN_RX_BUF_LEN: usize = 2048;

#[repr(C)]
struct GhVmnetHandle {
    _private: [u8; 0],
}

unsafe extern "C" {
    fn gh_vmnet_open_bridged(
        ifname: *const c_char,
        wake_wr_fd: c_int,
        out_handle: *mut *mut GhVmnetHandle,
        out_mtu: *mut u32,
        out_max_pkt_size: *mut u32,
        out_status: *mut u32,
    ) -> c_int;
    fn gh_vmnet_read(handle: *mut GhVmnetHandle, buf: *mut u8, buf_len: usize, out_status: *mut u32)
    -> isize;
    fn gh_vmnet_write(handle: *mut GhVmnetHandle, buf: *const u8, len: usize, out_status: *mut u32) -> c_int;
    fn gh_vmnet_close(handle: *mut GhVmnetHandle);
}

fn vmnet_error(op: &str, ifname: Option<&str>, status: u32) -> io::Error {
    let target = ifname.map(|s| format!(" on interface '{s}'")).unwrap_or_default();
    match status {
        VMNET_INVALID_ACCESS | VMNET_NOT_AUTHORIZED => io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "vmnet {op}{target} denied (status {status}): bridged networking requires the com.apple.vm.networking entitlement or root privileges"
            ),
        ),
        VMNET_INVALID_ARGUMENT => io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "vmnet {op}{target} rejected argument (status {status}): verify the host network interface name exists and supports bridging"
            ),
        ),
        VMNET_SHARING_SERVICE_BUSY => io::Error::new(
            io::ErrorKind::ResourceBusy,
            format!("vmnet {op}{target} failed (status {status}): conflicting macOS sharing service is busy"),
        ),
        VMNET_MEM_FAILURE => io::Error::new(
            io::ErrorKind::OutOfMemory,
            format!("vmnet {op}{target} failed (status {status}): memory allocation failure"),
        ),
        VMNET_SETUP_INCOMPLETE => {
            io::Error::other(format!("vmnet {op}{target} failed (status {status}): setup incomplete"))
        }
        VMNET_PACKET_TOO_BIG => io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("vmnet {op}{target} failed (status {status}): packet larger than interface MTU"),
        ),
        VMNET_BUFFER_EXHAUSTED => io::Error::new(
            io::ErrorKind::WouldBlock,
            format!("vmnet {op}{target} failed (status {status}): kernel buffers exhausted"),
        ),
        VMNET_TOO_MANY_PACKETS => io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("vmnet {op}{target} failed (status {status}): too many packets"),
        ),
        VMNET_FAILURE => io::Error::other(format!(
            "vmnet {op}{target} failed (status {status}): check that the interface exists and the binary has com.apple.vm.networking entitlement or root privileges"
        )),
        other => io::Error::other(format!("vmnet {op}{target} failed (status {other})")),
    }
}

/// Abstract L2 packet backend for [`BridgedNetEngine`] (real `vmnet.framework` in production,
/// in-memory queues in unit tests).
pub(crate) trait BridgedBackend: Send + 'static {
    fn wake_fd(&self) -> RawFd;
    fn drain_wake(&self);
    fn read_packet(&mut self, buf: &mut [u8]) -> io::Result<Option<usize>>;
    fn write_packet(&mut self, frame: &[u8]) -> io::Result<()>;
    fn max_packet_size(&self) -> usize;
    #[allow(dead_code)]
    fn mtu(&self) -> u32;
}

/// Real macOS `vmnet.framework` bridged interface handle.
pub(crate) struct VmnetBridgedBackend {
    handle: *mut GhVmnetHandle,
    wake_pipe: PipePair,
    mtu: u32,
    max_packet_size: usize,
}

// SAFETY: `GhVmnetHandle` is exclusively accessed via `&mut self` (read/write) or `Drop`
// (close), and its internal dispatch queue only writes a single wake byte to `wake_pipe`'s
// write fd, which stays open until after `gh_vmnet_close` returns in `Drop`.
unsafe impl Send for VmnetBridgedBackend {}

impl VmnetBridgedBackend {
    pub(crate) fn open(ifname: &str) -> io::Result<Self> {
        let trimmed = ifname.trim();
        if trimmed.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "vmnet bridged interface name must not be empty",
            ));
        }
        let c_ifname = CString::new(trimmed).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "vmnet bridged interface name must not contain NUL bytes",
            )
        })?;
        let wake_pipe = PipePair::new()?;
        let mut handle: *mut GhVmnetHandle = std::ptr::null_mut();
        let mut mtu: u32 = 0;
        let mut max_pkt_size: u32 = 0;
        let mut status: u32 = VMNET_FAILURE;

        // SAFETY: `c_ifname` is a valid NUL-terminated string, `wake_pipe.write_fd()` is valid
        // for the lifetime of the handle (closed after `gh_vmnet_close`), and all out-pointers
        // are valid aligned stack locals.
        let rc = unsafe {
            gh_vmnet_open_bridged(
                c_ifname.as_ptr(),
                wake_pipe.write_fd(),
                &mut handle,
                &mut mtu,
                &mut max_pkt_size,
                &mut status,
            )
        };
        if rc != 0 || handle.is_null() {
            return Err(vmnet_error("start", Some(trimmed), status));
        }
        let max_packet_size = (max_pkt_size as usize).max(MIN_RX_BUF_LEN);
        Ok(Self { handle, wake_pipe, mtu: mtu.max(576), max_packet_size })
    }
}

impl BridgedBackend for VmnetBridgedBackend {
    #[inline]
    fn wake_fd(&self) -> RawFd {
        self.wake_pipe.read_fd()
    }

    #[inline]
    fn drain_wake(&self) {
        let _ = drain_pipe_fd(self.wake_pipe.read_fd());
    }

    fn read_packet(&mut self, buf: &mut [u8]) -> io::Result<Option<usize>> {
        let mut status: u32 = VMNET_SUCCESS;
        // SAFETY: `self.handle` is a live handle returned by `gh_vmnet_open_bridged`, and
        // `buf` is valid writable memory of length `buf.len()`.
        let n = unsafe { gh_vmnet_read(self.handle, buf.as_mut_ptr(), buf.len(), &mut status) };
        if n < 0 {
            return Err(vmnet_error("read", None, status));
        }
        if n == 0 { Ok(None) } else { Ok(Some(n as usize)) }
    }

    fn write_packet(&mut self, frame: &[u8]) -> io::Result<()> {
        let mut status: u32 = VMNET_SUCCESS;
        // SAFETY: `self.handle` is a live handle returned by `gh_vmnet_open_bridged`, and
        // `frame` is valid readable memory of length `frame.len()`.
        let rc = unsafe { gh_vmnet_write(self.handle, frame.as_ptr(), frame.len(), &mut status) };
        if rc != 0 {
            return Err(vmnet_error("write", None, status));
        }
        Ok(())
    }

    #[inline]
    fn max_packet_size(&self) -> usize {
        self.max_packet_size
    }

    #[inline]
    fn mtu(&self) -> u32 {
        self.mtu
    }
}

impl Drop for VmnetBridgedBackend {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: `self.handle` is owned exclusively and `self.wake_pipe` is still alive
            // until after `gh_vmnet_close` returns (stopping callbacks and draining the queue).
            unsafe {
                gh_vmnet_close(self.handle);
            }
            self.handle = std::ptr::null_mut();
        }
    }
}

/// Computes RFC 1071 TCP checksum over an IPv4 pseudo-header and TCP segment.
#[inline]
fn tcp_v4_checksum(src: Ipv4Addr, dst: Ipv4Addr, tcp_pkt: &[u8]) -> u16 {
    let mut sum = 0u32;
    sum = checksum_add(sum, &src.octets());
    sum = checksum_add(sum, &dst.octets());
    sum = sum.wrapping_add(u32::from(IPPROTO_TCP));
    sum = sum.wrapping_add(tcp_pkt.len() as u32);
    sum = checksum_add(sum, tcp_pkt);
    checksum_finish(sum)
}

/// Recomputes IPv4 header checksum and IPv4/IPv6 TCP/UDP checksums in place so
/// GSO-segmented or `KOSM_NET_DESC_F_NEEDS_CSUM` frames carry valid L3/L4 checksums
/// before transmission onto a bridged physical interface.
pub(crate) fn complete_l3_l4_checksums(frame: &mut [u8]) {
    if frame.len() < ETH_HLEN + 20 {
        return;
    }
    let ethertype = u16::from_be_bytes([frame[12], frame[13]]);
    match ethertype {
        ETH_P_IP => {
            let ip_off = ETH_HLEN;
            if (frame[ip_off] >> 4) != 4 {
                return;
            }
            let ihl = usize::from(frame[ip_off] & 0x0f) * 4;
            let total_len = usize::from(u16::from_be_bytes([frame[ip_off + 2], frame[ip_off + 3]]));
            if ihl < 20 || total_len < ihl || ip_off + total_len > frame.len() {
                return;
            }
            let proto = frame[ip_off + 9];
            let frag_field = u16::from_be_bytes([frame[ip_off + 6], frame[ip_off + 7]]);
            let is_fragment = (frag_field & 0x3fff) != 0;
            let src =
                Ipv4Addr::new(frame[ip_off + 12], frame[ip_off + 13], frame[ip_off + 14], frame[ip_off + 15]);
            let dst =
                Ipv4Addr::new(frame[ip_off + 16], frame[ip_off + 17], frame[ip_off + 18], frame[ip_off + 19]);

            frame[ip_off + 10] = 0;
            frame[ip_off + 11] = 0;
            let hdr_csum = internet_checksum(&frame[ip_off..ip_off + ihl]);
            frame[ip_off + 10..ip_off + 12].copy_from_slice(&hdr_csum.to_be_bytes());

            if is_fragment {
                return;
            }
            let l4 = &mut frame[ip_off + ihl..ip_off + total_len];
            match proto {
                IPPROTO_TCP if l4.len() >= 20 => {
                    l4[16] = 0;
                    l4[17] = 0;
                    let csum = tcp_v4_checksum(src, dst, l4);
                    l4[16..18].copy_from_slice(&csum.to_be_bytes());
                }
                IPPROTO_UDP if l4.len() >= 8 => {
                    l4[6] = 0;
                    l4[7] = 0;
                    let csum = udp_v4_checksum(src, dst, l4);
                    l4[6..8].copy_from_slice(&csum.to_be_bytes());
                }
                _ => {}
            }
        }
        ETH_P_IPV6 => {
            if frame.len() < ETH_HLEN + 40 {
                return;
            }
            let ip_off = ETH_HLEN;
            if (frame[ip_off] >> 4) != 6 {
                return;
            }
            let plen = usize::from(u16::from_be_bytes([frame[ip_off + 4], frame[ip_off + 5]]));
            let l4_off = ip_off + 40;
            if l4_off + plen > frame.len() {
                return;
            }
            let next_hdr = frame[ip_off + 6];
            let src = Ipv6Addr::from(<[u8; 16]>::try_from(&frame[ip_off + 8..ip_off + 24]).unwrap());
            let dst = Ipv6Addr::from(<[u8; 16]>::try_from(&frame[ip_off + 24..ip_off + 40]).unwrap());
            let l4 = &mut frame[l4_off..l4_off + plen];
            match next_hdr {
                IPPROTO_TCP if l4.len() >= 20 => {
                    l4[16] = 0;
                    l4[17] = 0;
                    let csum = ipv6_pseudo_checksum(src, dst, IPPROTO_TCP, l4);
                    l4[16..18].copy_from_slice(&csum.to_be_bytes());
                }
                IPPROTO_UDP if l4.len() >= 8 => {
                    l4[6] = 0;
                    l4[7] = 0;
                    let csum = ipv6_pseudo_checksum(src, dst, IPPROTO_UDP, l4);
                    l4[6..8].copy_from_slice(&csum.to_be_bytes());
                }
                _ => {}
            }
        }
        _ => {}
    }
}

/// Raw L2 bridged packet pump connecting BAR 4 SHM rings to a [`BridgedBackend`].
pub(crate) struct BridgedNetEngine {
    kq: NetKqueue,
    stop_pipe: Arc<PipePair>,
    doorbells: Arc<[Option<PipePair>; KOSM_NET_MAX_DOORBELL_QUEUES as usize]>,
    reset_flag: Arc<AtomicBool>,
    stats: Arc<NetStats>,
    tx_rings: NetTxRings,
    rx_rings: NetRxRings,
    backend: Box<dyn BridgedBackend>,
    tx_scratch: Vec<u8>,
    seg_scratch: Vec<u8>,
    csum_scratch: Vec<u8>,
    rx_scratch: Vec<u8>,
}

impl BridgedNetEngine {
    pub(crate) fn new(
        rings: NetRingSet,
        doorbells: Arc<[Option<PipePair>; KOSM_NET_MAX_DOORBELL_QUEUES as usize]>,
        stop_pipe: Arc<PipePair>,
        reset_flag: Arc<AtomicBool>,
        stats: Arc<NetStats>,
        backend: Box<dyn BridgedBackend>,
    ) -> Result<Self, (Box<dyn BridgedBackend>, io::Error)> {
        let kq = match NetKqueue::new() {
            Ok(k) => k,
            Err(e) => return Err((backend, e)),
        };
        if let Err(e) = kq.add_read(stop_pipe.read_fd(), TAG_STOP) {
            return Err((backend, e));
        }
        if let Err(e) = kq.add_read(backend.wake_fd(), TAG_VMNET_WAKE) {
            return Err((backend, e));
        }
        for (q, slot) in doorbells.iter().enumerate() {
            if let Some(db) = slot
                && let Err(e) = kq.add_read(db.read_fd(), TAG_DB_BASE + q)
            {
                return Err((backend, e));
            }
        }

        let (tx_rings, rx_rings) = rings.into_parts();
        let rx_buf_len = backend.max_packet_size().max(MIN_RX_BUF_LEN);
        Ok(Self {
            kq,
            stop_pipe,
            doorbells,
            reset_flag,
            stats,
            tx_rings,
            rx_rings,
            backend,
            tx_scratch: Vec::with_capacity(MIN_RX_BUF_LEN),
            seg_scratch: Vec::with_capacity(MIN_RX_BUF_LEN),
            csum_scratch: Vec::with_capacity(MIN_RX_BUF_LEN),
            rx_scratch: vec![0u8; rx_buf_len],
        })
    }

    pub(crate) fn into_backend(self) -> Box<dyn BridgedBackend> {
        self.backend
    }

    pub(crate) fn run(mut self) -> Box<dyn BridgedBackend> {
        // SAFETY: zeroed `kevent` array is valid output storage for `kevent`.
        let mut events = [unsafe { std::mem::zeroed::<libc::kevent>() }; 16];

        loop {
            if self.reset_flag.swap(false, Ordering::AcqRel) {
                self.tx_rings.reset_all();
                self.rx_rings.reset_all();
            }

            self.tx_rings.clear_tx_sleeping();
            let (_drained, tx_truncated) = self.drain_guest_tx_batch();
            let rx_truncated = self.drain_host_rx_batch();
            self.rx_rings.flush_rx_irqs();

            if tx_truncated || rx_truncated || self.reset_flag.load(Ordering::Acquire) {
                continue;
            }
            if self.tx_rings.prepare_sleep_check_tx() {
                continue;
            }

            let Ok(n) = self.kq.wait(&mut events, None) else {
                break;
            };
            let mut should_stop = false;
            for ev in &events[..n] {
                let tag = ev.udata as usize;
                match tag {
                    TAG_STOP => {
                        self.stop_pipe.drain();
                        should_stop = true;
                        break;
                    }
                    TAG_VMNET_WAKE => {
                        self.backend.drain_wake();
                    }
                    t if (TAG_DB_BASE..TAG_DB_BASE + KOSM_NET_MAX_DOORBELL_QUEUES as usize).contains(&t) => {
                        let q = t - TAG_DB_BASE;
                        if let Some(Some(db)) = self.doorbells.get(q) {
                            db.drain();
                        }
                        if q >= KOSM_NET_RX_QUEUE_BASE as usize {
                            let rx_idx = q - KOSM_NET_RX_QUEUE_BASE as usize;
                            self.rx_rings.on_rx_replenish(rx_idx);
                        }
                    }
                    _ => {}
                }
            }
            if should_stop {
                break;
            }
        }
        self.backend
    }

    fn drain_guest_tx_batch(&mut self) -> (usize, bool) {
        let mut tx_scratch = std::mem::take(&mut self.tx_scratch);
        let mut seg_scratch = std::mem::take(&mut self.seg_scratch);
        let mut csum_scratch = std::mem::take(&mut self.csum_scratch);
        let stats = Arc::clone(&self.stats);
        let backend = &mut self.backend;

        let (drained, hit_stop) = self.tx_rings.drain_tx(&mut tx_scratch, |frame, meta| {
            if validate_gso_segment_count(frame, meta).is_err() {
                stats.gso_drops.fetch_add(1, Ordering::Relaxed);
                return TxDrainAction::DropInvalid;
            }
            let is_gso = (meta.flags & (KOSM_NET_DESC_F_GSO_TCPV4 | KOSM_NET_DESC_F_GSO_TCPV6)) != 0;
            let needs_csum = (meta.flags & KOSM_NET_DESC_F_NEEDS_CSUM) != 0 || is_gso;

            let res = segment_gso_frame(frame, meta, &mut seg_scratch, |seg| {
                if needs_csum {
                    csum_scratch.clear();
                    csum_scratch.extend_from_slice(seg);
                    complete_l3_l4_checksums(&mut csum_scratch);
                    let _ = backend.write_packet(&csum_scratch);
                } else {
                    let _ = backend.write_packet(seg);
                }
            });
            if res.is_err() {
                stats.gso_drops.fetch_add(1, Ordering::Relaxed);
                return TxDrainAction::DropInvalid;
            }
            TxDrainAction::Consumed
        });

        self.tx_scratch = tx_scratch;
        self.seg_scratch = seg_scratch;
        self.csum_scratch = csum_scratch;
        (drained, hit_stop)
    }

    fn drain_host_rx_batch(&mut self) -> bool {
        let mut count = 0usize;
        while count < RX_BATCH_LIMIT {
            match self.backend.read_packet(&mut self.rx_scratch) {
                Ok(Some(len)) => {
                    if len < KOSM_NET_MIN_FRAME_LEN as usize {
                        continue;
                    }
                    let frame = &self.rx_scratch[..len];
                    let q = self.rx_rings.select_rx_queue(frame);
                    let _ = self.rx_rings.push_rx(q, frame);
                    count += 1;
                }
                Ok(None) => return false,
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => return false,
                Err(_) => return false,
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NetConfig;
    use crate::net::bridge::NetHelperFrameBridge;
    use crate::net::helper::{BoundNetHelper, NetHelperConfig};
    use crate::net::helper_test_support::{TempDir, wait_until};
    use std::collections::VecDeque;
    use std::sync::Mutex;
    use std::thread;
    use std::time::Duration;

    struct MockShared {
        rx_from_lan: Mutex<VecDeque<Vec<u8>>>,
        tx_to_lan: Mutex<VecDeque<Vec<u8>>>,
        wake_wr: PipePair,
    }

    struct MockBridgedBackend {
        shared: Arc<MockShared>,
        max_pkt: usize,
        mtu: u32,
    }

    impl MockBridgedBackend {
        fn new_pair() -> (Arc<MockShared>, Box<dyn BridgedBackend>) {
            let wake_wr = PipePair::new().expect("mock wake pipe");
            let shared = Arc::new(MockShared {
                rx_from_lan: Mutex::new(VecDeque::new()),
                tx_to_lan: Mutex::new(VecDeque::new()),
                wake_wr,
            });
            let backend = Box::new(Self { shared: Arc::clone(&shared), max_pkt: 1514, mtu: 1500 });
            (shared, backend)
        }
    }

    impl BridgedBackend for MockBridgedBackend {
        fn wake_fd(&self) -> RawFd {
            self.shared.wake_wr.read_fd()
        }

        fn drain_wake(&self) {
            self.shared.wake_wr.drain();
        }

        fn read_packet(&mut self, buf: &mut [u8]) -> io::Result<Option<usize>> {
            let Some(pkt) = self.shared.rx_from_lan.lock().unwrap().pop_front() else {
                return Ok(None);
            };
            let n = pkt.len().min(buf.len());
            buf[..n].copy_from_slice(&pkt[..n]);
            Ok(Some(n))
        }

        fn write_packet(&mut self, frame: &[u8]) -> io::Result<()> {
            self.shared.tx_to_lan.lock().unwrap().push_back(frame.to_vec());
            Ok(())
        }

        fn max_packet_size(&self) -> usize {
            self.max_pkt
        }

        fn mtu(&self) -> u32 {
            self.mtu
        }
    }

    fn build_ipv4_frame(proto: u8, payload: &[u8]) -> Vec<u8> {
        let total_len = (20 + payload.len()) as u16;
        let mut frame = vec![0u8; ETH_HLEN + 20 + payload.len()];
        frame[12..14].copy_from_slice(&ETH_P_IP.to_be_bytes());
        frame[ETH_HLEN] = 0x45;
        frame[ETH_HLEN + 2..ETH_HLEN + 4].copy_from_slice(&total_len.to_be_bytes());
        frame[ETH_HLEN + 8] = 64;
        frame[ETH_HLEN + 9] = proto;
        frame[ETH_HLEN + 12..ETH_HLEN + 16].copy_from_slice(&[192, 168, 1, 10]);
        frame[ETH_HLEN + 16..ETH_HLEN + 20].copy_from_slice(&[192, 168, 1, 1]);
        frame[ETH_HLEN + 20..].copy_from_slice(payload);
        frame
    }

    fn build_ipv6_frame(next_hdr: u8, payload: &[u8]) -> Vec<u8> {
        let plen = payload.len() as u16;
        let mut frame = vec![0u8; ETH_HLEN + 40 + payload.len()];
        frame[12..14].copy_from_slice(&ETH_P_IPV6.to_be_bytes());
        frame[ETH_HLEN] = 0x60;
        frame[ETH_HLEN + 4..ETH_HLEN + 6].copy_from_slice(&plen.to_be_bytes());
        frame[ETH_HLEN + 6] = next_hdr;
        frame[ETH_HLEN + 7] = 64;
        frame[ETH_HLEN + 8..ETH_HLEN + 24].copy_from_slice(&Ipv6Addr::LOCALHOST.octets());
        frame[ETH_HLEN + 24..ETH_HLEN + 40].copy_from_slice(&Ipv6Addr::LOCALHOST.octets());
        frame[ETH_HLEN + 40..].copy_from_slice(payload);
        frame
    }

    #[test]
    fn checksum_completion_produces_valid_v4_and_v6_tcp_udp_checksums() {
        let mut tcp_hdr = vec![0u8; 24];
        tcp_hdr[0..2].copy_from_slice(&12345u16.to_be_bytes());
        tcp_hdr[2..4].copy_from_slice(&80u16.to_be_bytes());
        tcp_hdr[12] = 0x50;
        tcp_hdr[20..24].copy_from_slice(b"test");

        let mut v4_tcp = build_ipv4_frame(IPPROTO_TCP, &tcp_hdr);
        complete_l3_l4_checksums(&mut v4_tcp);
        assert_eq!(internet_checksum(&v4_tcp[ETH_HLEN..ETH_HLEN + 20]), 0);
        let src4 = Ipv4Addr::new(192, 168, 1, 10);
        let dst4 = Ipv4Addr::new(192, 168, 1, 1);
        assert_eq!(tcp_v4_checksum(src4, dst4, &v4_tcp[ETH_HLEN + 20..]), 0);

        let mut udp_hdr = vec![0u8; 12];
        udp_hdr[0..2].copy_from_slice(&5000u16.to_be_bytes());
        udp_hdr[2..4].copy_from_slice(&53u16.to_be_bytes());
        udp_hdr[4..6].copy_from_slice(&12u16.to_be_bytes());
        udp_hdr[8..12].copy_from_slice(b"ping");

        let mut v4_udp = build_ipv4_frame(IPPROTO_UDP, &udp_hdr);
        complete_l3_l4_checksums(&mut v4_udp);
        assert_eq!(internet_checksum(&v4_udp[ETH_HLEN..ETH_HLEN + 20]), 0);
        let udp_csum = u16::from_be_bytes([v4_udp[ETH_HLEN + 26], v4_udp[ETH_HLEN + 27]]);
        assert_ne!(udp_csum, 0);
        let mut verify = 0u32;
        verify = checksum_add(verify, &src4.octets());
        verify = checksum_add(verify, &dst4.octets());
        verify = verify.wrapping_add(u32::from(IPPROTO_UDP));
        verify = verify.wrapping_add(udp_hdr.len() as u32);
        verify = checksum_add(verify, &v4_udp[ETH_HLEN + 20..]);
        assert_eq!(checksum_finish(verify), 0);

        let mut v6_tcp = build_ipv6_frame(IPPROTO_TCP, &tcp_hdr);
        complete_l3_l4_checksums(&mut v6_tcp);
        assert_eq!(
            ipv6_pseudo_checksum(
                Ipv6Addr::LOCALHOST,
                Ipv6Addr::LOCALHOST,
                IPPROTO_TCP,
                &v6_tcp[ETH_HLEN + 40..]
            ),
            0
        );

        let mut v6_udp = build_ipv6_frame(IPPROTO_UDP, &udp_hdr);
        complete_l3_l4_checksums(&mut v6_udp);
        assert_eq!(
            ipv6_pseudo_checksum(
                Ipv6Addr::LOCALHOST,
                Ipv6Addr::LOCALHOST,
                IPPROTO_UDP,
                &v6_udp[ETH_HLEN + 40..]
            ),
            0xffff
        );
    }

    #[test]
    fn real_vmnet_shim_rejects_nonexistent_interface_cleanly() {
        let err = match VmnetBridgedBackend::open("nonexistent_if_99") {
            Ok(_) => panic!("nonexistent interface must fail"),
            Err(e) => e,
        };
        let msg = err.to_string();
        assert!(msg.contains("vmnet"), "expected descriptive vmnet error, got: {msg}");
    }

    #[test]
    fn bridged_helper_relays_tx_rx_and_reset_end_to_end() {
        let dir = TempDir::new("bridged_e2e");
        let sock_path = dir.path().join("net-sup.sock");
        let (shared, backend) = MockBridgedBackend::new_pair();

        let bound = BoundNetHelper::bind_with_bridged(
            NetHelperConfig {
                socket_path: sock_path.clone(),
                net: NetConfig { num_queues: 1, ..NetConfig::default() },
                bridge_interface: Some("mock0".to_owned()),
            },
            backend,
        )
        .expect("bind bridged helper");
        assert!(bound.is_bridged());
        let stop = bound.stop_handle();
        let worker = thread::spawn(move || bound.run());

        let rx_wakes = Arc::new(AtomicBool::new(false));
        let rx_wakes_cb = Arc::clone(&rx_wakes);
        let bridge = NetHelperFrameBridge::connect(
            dir.path(),
            &sock_path,
            [0x52, 0x54, 0x00, 0xaa, 0xbb, 0xcc],
            1500,
            false,
            Arc::new(move || rx_wakes_cb.store(true, Ordering::Release)),
        )
        .expect("connect frame bridge to bridged helper");

        // TX guest -> LAN
        let tx_frame = vec![0xaa; 64];
        assert!(bridge.send_frame(&tx_frame));
        wait_until("tx frame reaches mock backend", Duration::from_secs(2), || {
            shared.tx_to_lan.lock().unwrap().front().is_some()
        });
        assert_eq!(shared.tx_to_lan.lock().unwrap().pop_front().unwrap(), tx_frame);

        // RX LAN -> guest
        let rx_frame = vec![0xbb; 64];
        shared.rx_from_lan.lock().unwrap().push_back(rx_frame.clone());
        shared.wake_wr.kick();
        wait_until("rx frame reaches guest bridge", Duration::from_secs(2), || bridge.has_rx_frames());
        let mut got = Vec::new();
        assert!(bridge.recv_frame(&mut got));
        assert_eq!(got, rx_frame);

        // Reset bumps epochs cleanly and helper stays operational.
        bridge.reset();
        let tx_after = vec![0xcc; 64];
        assert!(bridge.send_frame(&tx_after));
        wait_until("post-reset tx frame reaches mock backend", Duration::from_secs(2), || {
            shared.tx_to_lan.lock().unwrap().front().is_some()
        });
        assert_eq!(shared.tx_to_lan.lock().unwrap().pop_front().unwrap(), tx_after);

        drop(bridge);
        stop.stop();
        assert!(worker.join().expect("join helper").is_ok());
    }
}
