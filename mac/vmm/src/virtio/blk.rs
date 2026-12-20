// SPDX-License-Identifier: GPL-2.0-or-later
//! High-performance multi-queue Modern VirtIO 1.0 Block device (`virtio-blk-pci`, `1af4:1042`)
//! with dedicated per-queue worker threads (0 idle wakeups/s), zero-copy `preadv`/`pwritev`
//! directly on `GuestMemory`, Darwin `F_BARRIERFSYNC`/`F_FULLFSYNC` flush modes, and
//! `F_PUNCHHOLE` APFS discard/write-zeroes.

mod backend;

use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering, fence};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

pub use backend::{BlockBackend, BlockFlushMode, FileBlockBackend};

use crate::mem::GuestMemory;
use crate::virtio::VIRTIO_COMMON_FEATURES;
use crate::virtio::pci::{VirtioActivateContext, VirtioDevice, VirtioInterrupt};
use crate::virtio::queue::{DescriptorChain, Virtqueue};

const VIRTIO_ID_BLOCK: u16 = 2;
const PCI_CLASS_STORAGE_SCSI: u32 = 0x01_00_00;

// VirtIO-Blk feature bits (VirtIO 1.0 spec 5.2.3).
const VIRTIO_BLK_F_SIZE_MAX: u64 = 1 << 1;
const VIRTIO_BLK_F_SEG_MAX: u64 = 1 << 2;
const VIRTIO_BLK_F_RO: u64 = 1 << 5;
const VIRTIO_BLK_F_BLK_SIZE: u64 = 1 << 6;
const VIRTIO_BLK_F_FLUSH: u64 = 1 << 9;
const VIRTIO_BLK_F_TOPOLOGY: u64 = 1 << 10;
const VIRTIO_BLK_F_CONFIG_WCE: u64 = 1 << 11;
const VIRTIO_BLK_F_MQ: u64 = 1 << 12;
const VIRTIO_BLK_F_DISCARD: u64 = 1 << 13;
const VIRTIO_BLK_F_WRITE_ZEROES: u64 = 1 << 14;

// VirtIO-Blk request types.
const VIRTIO_BLK_T_IN: u32 = 0;
const VIRTIO_BLK_T_OUT: u32 = 1;
const VIRTIO_BLK_T_FLUSH: u32 = 4;
const VIRTIO_BLK_T_GET_ID: u32 = 8;
const VIRTIO_BLK_T_DISCARD: u32 = 11;
const VIRTIO_BLK_T_WRITE_ZEROES: u32 = 13;

// VirtIO-Blk status codes.
const VIRTIO_BLK_S_OK: u8 = 0;
const VIRTIO_BLK_S_IOERR: u8 = 1;
const VIRTIO_BLK_S_UNSUPP: u8 = 2;

const SECTOR_SIZE: u64 = 512;
const MAX_SEGMENTS: u32 = 128;
const MAX_SIZE_PER_SEG: u32 = 1 << 20; // 1 MiB
const MAX_DISCARD_SECTORS: u32 = (64 * 1024 * 1024) / 512; // 64 MiB
const MAX_DISCARD_SEG: u32 = 16;
const DEFAULT_QUEUE_SIZE: u16 = 256;

// ---------------------------------------------------------------------------
// Per-Queue Quiescent Wake Mechanism (0 idle wakeups/s)
// ---------------------------------------------------------------------------

struct QueueWake {
    kicked: AtomicBool,
    sleeping: AtomicBool,
    stop: AtomicBool,
    mu: Mutex<()>,
    cv: Condvar,
}

impl QueueWake {
    fn new() -> Self {
        Self {
            kicked: AtomicBool::new(false),
            sleeping: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            mu: Mutex::new(()),
            cv: Condvar::new(),
        }
    }

    #[inline]
    fn kick(&self) {
        self.kicked.store(true, Ordering::Release);
        fence(Ordering::SeqCst);
        if self.sleeping.load(Ordering::Acquire) {
            let _g = self.mu.lock().unwrap();
            self.cv.notify_one();
        }
    }

    fn request_stop(&self) {
        self.stop.store(true, Ordering::Release);
        let _g = self.mu.lock().unwrap();
        self.cv.notify_all();
    }

    fn wait_for_work(&self, queue: &Virtqueue, mem: &GuestMemory) -> bool {
        if self.stop.load(Ordering::Acquire) {
            return false;
        }
        if self.kicked.swap(false, Ordering::AcqRel) || queue.has_avail(mem) {
            return true;
        }
        let mut g = self.mu.lock().unwrap();
        loop {
            if self.stop.load(Ordering::Acquire) {
                return false;
            }
            self.sleeping.store(true, Ordering::Release);
            queue.arm_notification(mem);
            fence(Ordering::SeqCst);
            if self.kicked.swap(false, Ordering::AcqRel) || queue.has_avail(mem) {
                self.sleeping.store(false, Ordering::Relaxed);
                return true;
            }
            g = self.cv.wait(g).unwrap();
            self.sleeping.store(false, Ordering::Relaxed);
        }
    }
}

struct ActiveWorkers {
    wakes: Vec<Arc<QueueWake>>,
    threads: Vec<JoinHandle<()>>,
}

/// Multi-queue VirtIO 1.0 Block Device (`1af4:1042`).
pub struct VirtioBlkDevice {
    backend: Arc<dyn BlockBackend>,
    num_queues: u16,
    rd_bytes: Arc<AtomicU64>,
    wr_bytes: Arc<AtomicU64>,
    /// Fast lock-free snapshot of per-queue wake handles for doorbell kicks.
    wakes: Mutex<Vec<Arc<QueueWake>>>,
    workers: Mutex<Option<ActiveWorkers>>,
}

impl VirtioBlkDevice {
    pub fn new(backend: Arc<dyn BlockBackend>, num_queues: u16) -> Self {
        let num_queues = num_queues.clamp(1, 8);
        Self {
            backend,
            num_queues,
            rd_bytes: Arc::new(AtomicU64::new(0)),
            wr_bytes: Arc::new(AtomicU64::new(0)),
            wakes: Mutex::new(Vec::new()),
            workers: Mutex::new(None),
        }
    }

    /// Cumulative guest bytes read (reported by `blockstats`).
    pub fn rd_bytes(&self) -> u64 {
        self.rd_bytes.load(Ordering::Relaxed)
    }

    /// Cumulative guest bytes written (reported by `blockstats`).
    pub fn wr_bytes(&self) -> u64 {
        self.wr_bytes.load(Ordering::Relaxed)
    }

    /// Flush the underlying block backend synchronously (used on VM `stop` / shutdown).
    pub fn flush_sync(&self) -> io::Result<()> {
        self.backend.flush()
    }

    /// Underlying block backend reference.
    pub fn backend(&self) -> &Arc<dyn BlockBackend> {
        &self.backend
    }

    fn build_config_bytes(&self) -> [u8; 60] {
        let mut cfg = [0u8; 60];
        let sectors = self.backend.capacity_bytes() / SECTOR_SIZE;
        let blk_size = self.backend.logical_block_size().max(512);
        let phys_size = self.backend.physical_block_size().max(blk_size);
        let phys_exp = (phys_size / blk_size).trailing_zeros() as u8;
        let discard_align_sectors = (self.backend.discard_granularity() / 512).max(1);

        cfg[0x00..0x08].copy_from_slice(&sectors.to_le_bytes());
        cfg[0x08..0x0c].copy_from_slice(&MAX_SIZE_PER_SEG.to_le_bytes());
        cfg[0x0c..0x10].copy_from_slice(&MAX_SEGMENTS.to_le_bytes());
        cfg[0x14..0x18].copy_from_slice(&blk_size.to_le_bytes());
        cfg[0x18] = phys_exp;
        cfg[0x19] = 0; // alignment_offset
        cfg[0x1a..0x1c].copy_from_slice(&1u16.to_le_bytes()); // min_io_size
        cfg[0x1c..0x20].copy_from_slice(&0u32.to_le_bytes()); // opt_io_size
        cfg[0x20] = u8::from(self.backend.writeback());
        cfg[0x22..0x24].copy_from_slice(&self.num_queues.to_le_bytes());
        cfg[0x24..0x28].copy_from_slice(&MAX_DISCARD_SECTORS.to_le_bytes());
        cfg[0x28..0x2c].copy_from_slice(&MAX_DISCARD_SEG.to_le_bytes());
        cfg[0x2c..0x30].copy_from_slice(&discard_align_sectors.to_le_bytes());
        cfg[0x30..0x34].copy_from_slice(&MAX_DISCARD_SECTORS.to_le_bytes());
        cfg[0x34..0x38].copy_from_slice(&MAX_DISCARD_SEG.to_le_bytes());
        cfg[0x38] = 1; // write_zeroes_may_unmap
        cfg
    }
}

impl Drop for VirtioBlkDevice {
    fn drop(&mut self) {
        self.reset();
    }
}

impl VirtioDevice for VirtioBlkDevice {
    fn device_id(&self) -> u16 {
        VIRTIO_ID_BLOCK
    }

    fn pci_class(&self) -> u32 {
        PCI_CLASS_STORAGE_SCSI
    }

    fn device_features(&self) -> u64 {
        let mut feats = VIRTIO_COMMON_FEATURES
            | VIRTIO_BLK_F_SIZE_MAX
            | VIRTIO_BLK_F_SEG_MAX
            | VIRTIO_BLK_F_BLK_SIZE
            | VIRTIO_BLK_F_FLUSH
            | VIRTIO_BLK_F_TOPOLOGY
            | VIRTIO_BLK_F_CONFIG_WCE
            | VIRTIO_BLK_F_MQ
            | VIRTIO_BLK_F_DISCARD
            | VIRTIO_BLK_F_WRITE_ZEROES;
        if self.backend.read_only() {
            feats |= VIRTIO_BLK_F_RO;
        }
        feats
    }

    fn num_queues(&self) -> u16 {
        self.num_queues
    }

    fn queue_max_size(&self, _q: u16) -> u16 {
        DEFAULT_QUEUE_SIZE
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

        let mut wakes = Vec::with_capacity(ctx.queues.len());
        let mut threads = Vec::with_capacity(ctx.queues.len());

        for (q_idx, queue) in ctx.queues.into_iter().enumerate() {
            let wake = Arc::new(QueueWake::new());
            wakes.push(Arc::clone(&wake));

            if !queue.ready {
                continue;
            }

            let backend = Arc::clone(&self.backend);
            let mem = Arc::clone(&ctx.mem);
            let interrupt = Arc::clone(&ctx.interrupt);
            let rd_bytes = Arc::clone(&self.rd_bytes);
            let wr_bytes = Arc::clone(&self.wr_bytes);
            let name = format!("blk-{}-q{q_idx}", backend.serial());

            let handle = thread::Builder::new()
                .name(name)
                .spawn(move || {
                    blk_queue_worker(q_idx as u16, queue, wake, backend, mem, interrupt, rd_bytes, wr_bytes);
                })
                .expect("spawn virtio-blk worker thread");
            threads.push(handle);
        }

        *self.wakes.lock().unwrap() = wakes.clone();
        *self.workers.lock().unwrap() = Some(ActiveWorkers { wakes, threads });
    }

    fn notify_queue(&self, queue_idx: u16) {
        let wake = self.wakes.lock().unwrap().get(usize::from(queue_idx)).cloned();
        if let Some(w) = wake {
            w.kick();
        }
    }

    fn reset(&self) {
        self.wakes.lock().unwrap().clear();
        let active = self.workers.lock().unwrap().take();
        if let Some(active) = active {
            for w in &active.wakes {
                w.request_stop();
            }
            for h in active.threads {
                let _ = h.join();
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn blk_queue_worker(
    queue_idx: u16,
    mut queue: Virtqueue,
    wake: Arc<QueueWake>,
    backend: Arc<dyn BlockBackend>,
    mem: Arc<GuestMemory>,
    interrupt: Arc<VirtioInterrupt>,
    rd_bytes: Arc<AtomicU64>,
    wr_bytes: Arc<AtomicU64>,
) {
    while wake.wait_for_work(&queue, &mem) {
        let old_used = queue.next_used;
        let mut processed = 0u32;

        while let Some(chain) = queue.pop_avail(&mem) {
            let head = chain.head;
            let written = process_blk_request(&chain, backend.as_ref(), &mem, &rd_bytes, &wr_bytes);
            queue.push_used_no_notify(&mem, head, written);
            processed += 1;
        }

        if processed > 0 && queue.should_notify_since(&mem, old_used) {
            interrupt.notify_queue(queue_idx);
        }
    }
}

fn process_blk_request(
    chain: &DescriptorChain,
    backend: &dyn BlockBackend,
    mem: &GuestMemory,
    rd_bytes: &AtomicU64,
    wr_bytes: &AtomicU64,
) -> u32 {
    if chain.descs.len() < 2 {
        return 0;
    }

    // Last descriptor must be a device-writable status byte.
    let status_desc = match chain.descs.last() {
        Some(d) if d.write && d.len >= 1 => *d,
        _ => return 0,
    };

    // Read 16-byte virtio_blk_req header across leading device-readable descriptors.
    let mut hdr = [0u8; 16];
    let mut hdr_filled = 0usize;
    let mut data_start_idx = 0usize;
    let mut first_data_skip = 0usize;

    for (i, d) in chain.descs[..chain.descs.len() - 1].iter().enumerate() {
        if d.write {
            break;
        }
        let need = 16 - hdr_filled;
        let take = need.min(d.len as usize);
        if mem.read_bytes(d.addr, &mut hdr[hdr_filled..hdr_filled + take]).is_none() {
            let _ = mem.write_bytes(status_desc.addr, &[VIRTIO_BLK_S_IOERR]);
            return 1;
        }
        hdr_filled += take;
        if hdr_filled == 16 {
            if take < d.len as usize {
                data_start_idx = i;
                first_data_skip = take;
            } else {
                data_start_idx = i + 1;
                first_data_skip = 0;
            }
            break;
        }
    }

    if hdr_filled < 16 {
        let _ = mem.write_bytes(status_desc.addr, &[VIRTIO_BLK_S_IOERR]);
        return 1;
    }

    let req_type = u32::from_le_bytes(hdr[0..4].try_into().unwrap());
    let sector = u64::from_le_bytes(hdr[8..16].try_into().unwrap());
    let data_descs = &chain.descs[data_start_idx..chain.descs.len() - 1];

    let (status, bytes_written) = match req_type {
        VIRTIO_BLK_T_IN => {
            let Some(offset) = sector.checked_mul(SECTOR_SIZE) else {
                let _ = mem.write_bytes(status_desc.addr, &[VIRTIO_BLK_S_IOERR]);
                return 1;
            };
            let mut slices = Vec::with_capacity(data_descs.len());
            let mut total = 0usize;
            let mut ok = true;
            for (idx, d) in data_descs.iter().enumerate() {
                if !d.write {
                    ok = false;
                    break;
                }
                let skip = if idx == 0 { first_data_skip } else { 0 };
                let len = (d.len as usize).saturating_sub(skip);
                let Some(slice) = mem.resolve_slices(d.addr + skip as u64, len) else {
                    ok = false;
                    break;
                };
                total = total.saturating_add(len);
                slices.push(slice);
            }
            if !ok {
                (VIRTIO_BLK_S_IOERR, 0u32)
            } else {
                // SAFETY: all slices were bounds-checked against `GuestMemory`.
                match unsafe { backend.readv(offset, &mut slices) } {
                    Ok(()) => {
                        rd_bytes.fetch_add(total as u64, Ordering::Relaxed);
                        (VIRTIO_BLK_S_OK, total as u32)
                    }
                    Err(_) => (VIRTIO_BLK_S_IOERR, 0),
                }
            }
        }
        VIRTIO_BLK_T_OUT => {
            let Some(offset) = sector.checked_mul(SECTOR_SIZE) else {
                let _ = mem.write_bytes(status_desc.addr, &[VIRTIO_BLK_S_IOERR]);
                return 1;
            };
            let mut slices = Vec::with_capacity(data_descs.len());
            let mut total = 0usize;
            let mut ok = true;
            for (idx, d) in data_descs.iter().enumerate() {
                if d.write {
                    ok = false;
                    break;
                }
                let skip = if idx == 0 { first_data_skip } else { 0 };
                let len = (d.len as usize).saturating_sub(skip);
                let Some((ptr, l)) = mem.resolve_slices(d.addr + skip as u64, len) else {
                    ok = false;
                    break;
                };
                total = total.saturating_add(l);
                slices.push((ptr.cast_const(), l));
            }
            if !ok {
                (VIRTIO_BLK_S_IOERR, 0u32)
            } else {
                // SAFETY: all slices were bounds-checked against `GuestMemory`.
                match unsafe { backend.writev(offset, &slices) } {
                    Ok(()) => {
                        wr_bytes.fetch_add(total as u64, Ordering::Relaxed);
                        (VIRTIO_BLK_S_OK, 0)
                    }
                    Err(_) => (VIRTIO_BLK_S_IOERR, 0),
                }
            }
        }
        VIRTIO_BLK_T_FLUSH => match backend.flush() {
            Ok(()) => (VIRTIO_BLK_S_OK, 0),
            Err(_) => (VIRTIO_BLK_S_IOERR, 0),
        },
        VIRTIO_BLK_T_GET_ID => {
            let mut id_buf = [0u8; 20];
            let s = backend.serial().as_bytes();
            let copy_len = s.len().min(id_buf.len());
            id_buf[..copy_len].copy_from_slice(&s[..copy_len]);
            let mut copied = 0usize;
            let mut ok = true;
            for (idx, d) in data_descs.iter().enumerate() {
                if !d.write {
                    ok = false;
                    break;
                }
                let skip = if idx == 0 { first_data_skip } else { 0 };
                let avail = (d.len as usize).saturating_sub(skip);
                let remain = id_buf.len().saturating_sub(copied);
                let n = avail.min(remain);
                if n > 0 && mem.write_bytes(d.addr + skip as u64, &id_buf[copied..copied + n]).is_none() {
                    ok = false;
                    break;
                }
                copied += n;
            }
            if ok { (VIRTIO_BLK_S_OK, copied as u32) } else { (VIRTIO_BLK_S_IOERR, 0) }
        }
        VIRTIO_BLK_T_DISCARD | VIRTIO_BLK_T_WRITE_ZEROES => {
            let mut raw = Vec::new();
            let mut ok = true;
            for (idx, d) in data_descs.iter().enumerate() {
                if d.write {
                    ok = false;
                    break;
                }
                let skip = if idx == 0 { first_data_skip } else { 0 };
                let len = (d.len as usize).saturating_sub(skip);
                let base = raw.len();
                raw.resize(base + len, 0);
                if mem.read_bytes(d.addr + skip as u64, &mut raw[base..]).is_none() {
                    ok = false;
                    break;
                }
            }
            if !ok || raw.is_empty() || !raw.len().is_multiple_of(16) {
                (VIRTIO_BLK_S_IOERR, 0)
            } else {
                let mut res = VIRTIO_BLK_S_OK;
                for seg in raw.as_chunks::<16>().0 {
                    let seg_sector = u64::from_le_bytes(seg[0..8].try_into().unwrap());
                    let seg_num_sectors = u32::from_le_bytes(seg[8..12].try_into().unwrap());
                    let seg_flags = u32::from_le_bytes(seg[12..16].try_into().unwrap());
                    let Some(off) = seg_sector.checked_mul(SECTOR_SIZE) else {
                        res = VIRTIO_BLK_S_IOERR;
                        break;
                    };
                    let len = u64::from(seg_num_sectors) * SECTOR_SIZE;
                    let op = if req_type == VIRTIO_BLK_T_DISCARD {
                        backend.discard(off, len)
                    } else {
                        backend.write_zeroes(off, len, (seg_flags & 1) != 0)
                    };
                    if op.is_err() {
                        res = VIRTIO_BLK_S_IOERR;
                        break;
                    }
                }
                (res, 0)
            }
        }
        _ => (VIRTIO_BLK_S_UNSUPP, 0),
    };

    let _ = mem.write_bytes(status_desc.addr, &[status]);
    bytes_written.saturating_add(1)
}

#[cfg(test)]
mod tests;
