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
/// Maximum total bytes transferred by a single IN/OUT request (32 MiB).
const MAX_TRANSFER_BYTES: usize = 32 * 1024 * 1024;
const MAX_DISCARD_SECTORS: u32 = (64 * 1024 * 1024) / 512; // 64 MiB
const MAX_DISCARD_SEG: u32 = 16;
const MAX_DISCARD_PAYLOAD_BYTES: usize = (MAX_DISCARD_SEG as usize) * 16;
const MAX_DISCARD_TOTAL_SECTORS: u64 = MAX_DISCARD_SECTORS as u64;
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

    #[inline]
    fn is_stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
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
    failed: AtomicBool,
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
            failed: AtomicBool::new(false),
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

            match thread::Builder::new().name(name.clone()).spawn(move || {
                blk_queue_worker(q_idx as u16, queue, wake, backend, mem, interrupt, rd_bytes, wr_bytes);
            }) {
                Ok(handle) => threads.push(handle),
                Err(err) => {
                    eprintln!("guesthouse-vmm: virtio-blk failed to spawn worker thread {name}: {err}");
                    for w in &wakes {
                        w.request_stop();
                    }
                    for h in threads {
                        let _ = h.join();
                    }
                    self.failed.store(true, Ordering::Release);
                    return;
                }
            }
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
        self.failed.store(false, Ordering::Release);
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

    fn needs_reset(&self) -> bool {
        self.failed.load(Ordering::Acquire)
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
    let max_batch = queue.max_batch_size();
    while wake.wait_for_work(&queue, &mem) {
        let old_used = queue.next_used;
        let processed = queue.drain_avail_bounded(
            &mem,
            max_batch,
            || wake.is_stopped(),
            |q, chain| {
                let head = chain.head;
                let written = process_blk_request(&chain, backend.as_ref(), &mem, &rd_bytes, &wr_bytes);
                q.push_used_no_notify(&mem, head, written);
            },
        );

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
        VIRTIO_BLK_T_IN => handle_blk_in(sector, data_descs, first_data_skip, backend, mem, rd_bytes),
        VIRTIO_BLK_T_OUT => handle_blk_out(sector, data_descs, first_data_skip, backend, mem, wr_bytes),
        VIRTIO_BLK_T_FLUSH => match backend.flush() {
            Ok(()) => (VIRTIO_BLK_S_OK, 0),
            Err(_) => (VIRTIO_BLK_S_IOERR, 0),
        },
        VIRTIO_BLK_T_GET_ID => handle_blk_get_id(data_descs, first_data_skip, backend, mem),
        VIRTIO_BLK_T_DISCARD | VIRTIO_BLK_T_WRITE_ZEROES => {
            handle_blk_discard_or_zeroes(req_type, data_descs, first_data_skip, backend, mem)
        }
        _ => (VIRTIO_BLK_S_UNSUPP, 0),
    };

    let _ = mem.write_bytes(status_desc.addr, &[status]);
    bytes_written.saturating_add(1)
}

fn handle_blk_in(
    sector: u64,
    data_descs: &[crate::virtio::queue::Descriptor],
    first_data_skip: usize,
    backend: &dyn BlockBackend,
    mem: &GuestMemory,
    rd_bytes: &AtomicU64,
) -> (u8, u32) {
    let Some(offset) = sector.checked_mul(SECTOR_SIZE) else {
        return (VIRTIO_BLK_S_IOERR, 0);
    };
    if data_descs.len() > MAX_SEGMENTS as usize {
        return (VIRTIO_BLK_S_IOERR, 0);
    }
    let mut slices = [(core::ptr::null_mut::<u8>(), 0usize); MAX_SEGMENTS as usize];
    let mut n_slices = 0usize;
    let mut total = 0usize;
    for (idx, d) in data_descs.iter().enumerate() {
        if !d.write {
            return (VIRTIO_BLK_S_IOERR, 0);
        }
        let skip = if idx == 0 { first_data_skip } else { 0 };
        let Some(len) = (d.len as usize).checked_sub(skip) else {
            return (VIRTIO_BLK_S_IOERR, 0);
        };
        if len > MAX_SIZE_PER_SEG as usize {
            return (VIRTIO_BLK_S_IOERR, 0);
        }
        let Some(next_total) = total.checked_add(len) else {
            return (VIRTIO_BLK_S_IOERR, 0);
        };
        if next_total > MAX_TRANSFER_BYTES {
            return (VIRTIO_BLK_S_IOERR, 0);
        }
        let Some(gpa) = d.addr.checked_add(skip as u64) else {
            return (VIRTIO_BLK_S_IOERR, 0);
        };
        let Some(slice) = mem.resolve_slices(gpa, len) else {
            return (VIRTIO_BLK_S_IOERR, 0);
        };
        total = next_total;
        slices[n_slices] = slice;
        n_slices += 1;
    }
    if offset.checked_add(total as u64).is_none_or(|end| end > backend.capacity_bytes()) {
        return (VIRTIO_BLK_S_IOERR, 0);
    }
    // SAFETY: all slices were bounds-checked against `GuestMemory`.
    match unsafe { backend.readv(offset, &mut slices[..n_slices]) } {
        Ok(()) => {
            rd_bytes.fetch_add(total as u64, Ordering::Relaxed);
            (VIRTIO_BLK_S_OK, total as u32)
        }
        Err(_) => (VIRTIO_BLK_S_IOERR, 0),
    }
}

fn handle_blk_out(
    sector: u64,
    data_descs: &[crate::virtio::queue::Descriptor],
    first_data_skip: usize,
    backend: &dyn BlockBackend,
    mem: &GuestMemory,
    wr_bytes: &AtomicU64,
) -> (u8, u32) {
    if backend.read_only() {
        return (VIRTIO_BLK_S_IOERR, 0);
    }
    let Some(offset) = sector.checked_mul(SECTOR_SIZE) else {
        return (VIRTIO_BLK_S_IOERR, 0);
    };
    if data_descs.len() > MAX_SEGMENTS as usize {
        return (VIRTIO_BLK_S_IOERR, 0);
    }
    let mut slices = [(core::ptr::null::<u8>(), 0usize); MAX_SEGMENTS as usize];
    let mut n_slices = 0usize;
    let mut total = 0usize;
    for (idx, d) in data_descs.iter().enumerate() {
        if d.write {
            return (VIRTIO_BLK_S_IOERR, 0);
        }
        let skip = if idx == 0 { first_data_skip } else { 0 };
        let Some(len) = (d.len as usize).checked_sub(skip) else {
            return (VIRTIO_BLK_S_IOERR, 0);
        };
        if len > MAX_SIZE_PER_SEG as usize {
            return (VIRTIO_BLK_S_IOERR, 0);
        }
        let Some(next_total) = total.checked_add(len) else {
            return (VIRTIO_BLK_S_IOERR, 0);
        };
        if next_total > MAX_TRANSFER_BYTES {
            return (VIRTIO_BLK_S_IOERR, 0);
        }
        let Some(gpa) = d.addr.checked_add(skip as u64) else {
            return (VIRTIO_BLK_S_IOERR, 0);
        };
        let Some((ptr, l)) = mem.resolve_slices(gpa, len) else {
            return (VIRTIO_BLK_S_IOERR, 0);
        };
        total = next_total;
        slices[n_slices] = (ptr.cast_const(), l);
        n_slices += 1;
    }
    if offset.checked_add(total as u64).is_none_or(|end| end > backend.capacity_bytes()) {
        return (VIRTIO_BLK_S_IOERR, 0);
    }
    // SAFETY: all slices were bounds-checked against `GuestMemory`.
    match unsafe { backend.writev(offset, &slices[..n_slices]) } {
        Ok(()) => {
            wr_bytes.fetch_add(total as u64, Ordering::Relaxed);
            (VIRTIO_BLK_S_OK, 0)
        }
        Err(_) => (VIRTIO_BLK_S_IOERR, 0),
    }
}

fn handle_blk_get_id(
    data_descs: &[crate::virtio::queue::Descriptor],
    first_data_skip: usize,
    backend: &dyn BlockBackend,
    mem: &GuestMemory,
) -> (u8, u32) {
    let mut id_buf = [0u8; 20];
    let s = backend.serial().as_bytes();
    let copy_len = s.len().min(id_buf.len());
    id_buf[..copy_len].copy_from_slice(&s[..copy_len]);
    let mut copied = 0usize;
    for (idx, d) in data_descs.iter().enumerate() {
        if !d.write {
            return (VIRTIO_BLK_S_IOERR, 0);
        }
        let skip = if idx == 0 { first_data_skip } else { 0 };
        let Some(avail) = (d.len as usize).checked_sub(skip) else {
            return (VIRTIO_BLK_S_IOERR, 0);
        };
        let remain = id_buf.len().saturating_sub(copied);
        let n = avail.min(remain);
        if n > 0 {
            let Some(gpa) = d.addr.checked_add(skip as u64) else {
                return (VIRTIO_BLK_S_IOERR, 0);
            };
            if mem.write_bytes(gpa, &id_buf[copied..copied + n]).is_none() {
                return (VIRTIO_BLK_S_IOERR, 0);
            }
        }
        copied += n;
    }
    (VIRTIO_BLK_S_OK, copied as u32)
}

fn handle_blk_discard_or_zeroes(
    req_type: u32,
    data_descs: &[crate::virtio::queue::Descriptor],
    first_data_skip: usize,
    backend: &dyn BlockBackend,
    mem: &GuestMemory,
) -> (u8, u32) {
    if backend.read_only() {
        return (VIRTIO_BLK_S_IOERR, 0);
    }
    let mut raw = [0u8; MAX_DISCARD_PAYLOAD_BYTES];
    let mut total = 0usize;
    for (idx, d) in data_descs.iter().enumerate() {
        if d.write {
            return (VIRTIO_BLK_S_IOERR, 0);
        }
        let skip = if idx == 0 { first_data_skip } else { 0 };
        let Some(len) = (d.len as usize).checked_sub(skip) else {
            return (VIRTIO_BLK_S_IOERR, 0);
        };
        let Some(next_total) = total.checked_add(len) else {
            return (VIRTIO_BLK_S_IOERR, 0);
        };
        if next_total > MAX_DISCARD_PAYLOAD_BYTES {
            return (VIRTIO_BLK_S_IOERR, 0);
        }
        let Some(gpa) = d.addr.checked_add(skip as u64) else {
            return (VIRTIO_BLK_S_IOERR, 0);
        };
        if len > 0 && mem.read_bytes(gpa, &mut raw[total..next_total]).is_none() {
            return (VIRTIO_BLK_S_IOERR, 0);
        }
        total = next_total;
    }
    if total == 0 || !total.is_multiple_of(16) {
        return (VIRTIO_BLK_S_IOERR, 0);
    }

    let capacity = backend.capacity_bytes();
    let segs = raw[..total].as_chunks::<16>().0;
    let mut total_sectors = 0u64;
    for seg in segs {
        let seg_sector = u64::from_le_bytes(seg[0..8].try_into().unwrap());
        let seg_num_sectors = u32::from_le_bytes(seg[8..12].try_into().unwrap());
        if seg_num_sectors > MAX_DISCARD_SECTORS {
            return (VIRTIO_BLK_S_IOERR, 0);
        }
        let Some(next_sectors) = total_sectors.checked_add(u64::from(seg_num_sectors)) else {
            return (VIRTIO_BLK_S_IOERR, 0);
        };
        if next_sectors > MAX_DISCARD_TOTAL_SECTORS {
            return (VIRTIO_BLK_S_IOERR, 0);
        }
        let Some(off) = seg_sector.checked_mul(SECTOR_SIZE) else {
            return (VIRTIO_BLK_S_IOERR, 0);
        };
        let len = u64::from(seg_num_sectors) * SECTOR_SIZE;
        if off.checked_add(len).is_none_or(|end| end > capacity) {
            return (VIRTIO_BLK_S_IOERR, 0);
        }
        total_sectors = next_sectors;
    }

    for seg in segs {
        let seg_sector = u64::from_le_bytes(seg[0..8].try_into().unwrap());
        let seg_num_sectors = u32::from_le_bytes(seg[8..12].try_into().unwrap());
        let seg_flags = u32::from_le_bytes(seg[12..16].try_into().unwrap());
        let off = seg_sector * SECTOR_SIZE;
        let len = u64::from(seg_num_sectors) * SECTOR_SIZE;
        let op = if req_type == VIRTIO_BLK_T_DISCARD {
            backend.discard(off, len)
        } else {
            backend.write_zeroes(off, len, (seg_flags & 1) != 0)
        };
        if op.is_err() {
            return (VIRTIO_BLK_S_IOERR, 0);
        }
    }
    (VIRTIO_BLK_S_OK, 0)
}

#[cfg(test)]
mod tests;
