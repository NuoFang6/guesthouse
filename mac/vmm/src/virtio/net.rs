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

mod proxy;
mod stack;
mod sys;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use smoltcp::wire::{EthernetAddress, Ipv4Address};
pub use stack::NetStack;
use sys::WakePipe;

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
                let host_port =
                    host_s.parse::<u16>().map_err(|_| format!("invalid hostfwd host port '{host_s}'"))?;
                let guest_port =
                    guest_s.parse::<u16>().map_err(|_| format!("invalid hostfwd guest port '{guest_s}'"))?;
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
        Self { mac: DEFAULT_GUEST_MAC, mtu: 1500, host_loopback: false, hostfwds: Vec::new() }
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

    let mut events =
        [libc::kevent { ident: 0, filter: 0, flags: 0, fflags: 0, data: 0, udata: core::ptr::null_mut() };
            64];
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
            if mem.write_bytes(d.addr + desc_off as u64, &frame[frame_off..frame_off + n]).is_none() {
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
mod tests;
