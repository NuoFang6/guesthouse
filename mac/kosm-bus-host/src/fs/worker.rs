// SPDX-License-Identifier: GPL-2.0-or-later
//! Dedicated `kqueue` worker (`kosm-fs-io`) bridging BAR 4 rings and `guesthouse-fsd --shm`.

use super::child::{FsdChild, FsdSpawnSpec};
use super::limiter::{FsKqueue, RestartDecision, RestartLimiter};
use super::shm::{
    CtrlShmRegion, FUSE_BATCH_FORGET_OP, FUSE_FORGET_OP, FUSE_IN_HEADER_LEN, FUSE_OUT_HEADER_LEN,
    FsCtrlAuthority, FuseOutHeader, GHFS_DB_FLAG_FORGET, GHFS_DB_FLAG_FULL_INVAL, GHFS_DB_FLAG_JUMBO,
    GHFS_DB_INVAL, GHFS_DB_NOTIFY, GHFS_DB_REP, GHFS_DB_REQ, GHFS_MAX_REQ_LEN, GhfsDoorbell, LINUX_EBUSY,
    LINUX_ECONNRESET, LINUX_EINVAL, LINUX_ENODEV, PshmRegion, restore_fs_ring_headers,
};
use super::watcher::{InvalEvent, InvalQueue};
use crate::HostCallbacks;
use crate::shm::PipePair;
use guesthouse_kosm_bus_proto::{
    KOSM_BUS_MSIX_ADMIN, KOSM_BUS_MSIX_FS_NOTIFY, KOSM_BUS_MSIX_FS_REP, KOSM_FS_DEPTH,
    KOSM_FS_INVAL_PATH_MAX, KOSM_FS_INVAL_RING, KOSM_FS_MAX_READ, KOSM_FS_NOTIFY_BYTES, KOSM_FS_NOTIFY_RING,
    KOSM_FS_NOTIFY_RING_OFF, KOSM_FS_NUM_QUEUES, KOSM_FS_QUEUE_NOTIFY, KOSM_FS_QUEUE_REQ,
    KOSM_FS_REP_F_JUMBO, KOSM_FS_REP_RING_OFF, KOSM_FS_REQ_F_FORGET, KOSM_FS_REQ_F_JUMBO,
    KOSM_FS_REQ_RING_OFF, KOSM_FS_RING_CAPACITY, KOSM_FS_SLOT_BYTES, KOSM_IRQ_ARMED, KosmFsNotifyDesc,
    KosmFsRepDesc, dekker_clear_sleeping, dekker_mark_sleeping, irq_try_fire,
};
use std::collections::VecDeque;
use std::io;
use std::mem::size_of;
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering, fence};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

// kqueue udata tags
pub(super) const TAG_STOP: usize = 1;
pub(super) const TAG_DB_REQ: usize = 2;
pub(super) const TAG_DB_NOTIFY: usize = 3;
pub(super) const TAG_INVAL: usize = 4;
pub(super) const TAG_FSD_REP: usize = 5;
const TAG_FSD_REQ: usize = 6;

const TX_QUEUE_CAP: usize = (KOSM_FS_DEPTH + KOSM_FS_INVAL_RING + 32) as usize;
const DOORBELL_BYTES: usize = size_of::<GhfsDoorbell>();
/// Pack up to 32 × 24 B = 768 B doorbells (<= 4096 B `PIPE_BUF`) into a single `write()` syscall.
const TX_WRITE_BATCH_MAX: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TxFlushOutcome {
    Done,
    WouldBlock,
    Closed,
}

/// Flushes queued 24-byte `GhfsDoorbell` entries into `tx_fd` in contiguous stack-packed
/// batches of up to 32 doorbells (768 bytes) per `libc::write()` syscall.
/// Returns `(outcome, write_syscalls)`.
fn flush_doorbell_queue(
    tx_fd: std::os::fd::RawFd,
    tx_queue: &mut VecDeque<GhfsDoorbell>,
    tx_partial_off: &mut usize,
) -> (TxFlushOutcome, usize) {
    let mut buf = [0u8; TX_WRITE_BATCH_MAX * DOORBELL_BYTES];
    let mut writes = 0usize;

    while !tx_queue.is_empty() {
        let mut packed = 0usize;
        let mut skip = *tx_partial_off;
        for db in tx_queue.iter().take(TX_WRITE_BATCH_MAX) {
            // SAFETY: `GhfsDoorbell` is `#[repr(C)]` POD of 24 bytes with no padding holes.
            let raw = unsafe {
                std::slice::from_raw_parts((db as *const GhfsDoorbell).cast::<u8>(), DOORBELL_BYTES)
            };
            let rem = &raw[skip..];
            buf[packed..packed + rem.len()].copy_from_slice(rem);
            packed += rem.len();
            skip = 0;
        }

        writes += 1;
        // SAFETY: `tx_fd` is a valid non-blocking pipe with `F_SETNOSIGPIPE`; `buf[..packed]` is readable.
        let n = unsafe { libc::write(tx_fd, buf.as_ptr().cast(), packed) };
        if n > 0 {
            let total = *tx_partial_off + n as usize;
            let completed = total / DOORBELL_BYTES;
            *tx_partial_off = total % DOORBELL_BYTES;
            for _ in 0..completed {
                tx_queue.pop_front();
            }
            continue;
        }
        if n < 0 {
            match io::Error::last_os_error().raw_os_error() {
                Some(libc::EINTR) => continue,
                Some(libc::EAGAIN) => return (TxFlushOutcome::WouldBlock, writes),
                _ => return (TxFlushOutcome::Closed, writes),
            }
        }
        return (TxFlushOutcome::Closed, writes);
    }
    (TxFlushOutcome::Done, writes)
}

#[derive(Clone, Copy, Debug)]
struct InFlightSlot {
    token: u64,
    jumbo: bool,
    forget: bool,
}

pub(super) struct FsWorkerTelemetry {
    pub(super) fsd_epoch: Arc<AtomicU64>,
    pub(super) current_fsd_pid: Arc<AtomicI32>,
    pub(super) spawn_count: Arc<AtomicU64>,
}

pub(super) struct FsWorker {
    kq: FsKqueue,
    shm: Arc<PshmRegion>,
    ctrl_shm: Arc<CtrlShmRegion>,
    ctrl_auth: FsCtrlAuthority,
    doorbells: Arc<[PipePair; KOSM_FS_NUM_QUEUES as usize]>,
    stop_pipe: Arc<PipePair>,
    inval_pipe: Arc<PipePair>,
    inval_queue: Arc<Mutex<InvalQueue>>,
    reset_pending: Arc<AtomicBool>,
    telemetry: FsWorkerTelemetry,
    callbacks: Arc<HostCallbacks>,
    on_epoch_bump: Option<Arc<dyn Fn() + Send + Sync>>,
    spawn_spec: Option<FsdSpawnSpec>,
    child: Option<FsdChild>,
    tx_queue: VecDeque<GhfsDoorbell>,
    tx_partial_off: usize,
    tx_write_armed: bool,
    inval_batch: Vec<InvalEvent>,
    rx_buf: [u8; 4096],
    rx_used: usize,
    in_flight: [Option<InFlightSlot>; KOSM_FS_DEPTH as usize],
    jumbo_busy: bool,
    // Host-private ring cursors and counters (never reloaded from guest-writable BAR 4).
    req_tail: u64,
    rep_head: u64,
    notify_head: u64,
    notify_acked_tail: u64,
    notify_epoch_floor: u64,
    inval_prod: u64,
    host_restarts: u64,
    // Unified restart rate-limiter and in-loop respawn deadline.
    limiter: RestartLimiter,
    respawn_at: Option<Instant>,
    restart_throttled: bool,
}

impl FsWorker {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        kq: FsKqueue,
        shm: Arc<PshmRegion>,
        ctrl_shm: Arc<CtrlShmRegion>,
        ctrl_auth: FsCtrlAuthority,
        doorbells: Arc<[PipePair; KOSM_FS_NUM_QUEUES as usize]>,
        stop_pipe: Arc<PipePair>,
        inval_pipe: Arc<PipePair>,
        inval_queue: Arc<Mutex<InvalQueue>>,
        reset_pending: Arc<AtomicBool>,
        telemetry: FsWorkerTelemetry,
        callbacks: Arc<HostCallbacks>,
        on_epoch_bump: Option<Arc<dyn Fn() + Send + Sync>>,
        spawn_spec: Option<FsdSpawnSpec>,
        child: Option<FsdChild>,
    ) -> Self {
        Self {
            kq,
            shm,
            ctrl_shm,
            ctrl_auth,
            doorbells,
            stop_pipe,
            inval_pipe,
            inval_queue,
            reset_pending,
            telemetry,
            callbacks,
            on_epoch_bump,
            spawn_spec,
            child,
            tx_queue: VecDeque::with_capacity(TX_QUEUE_CAP),
            tx_partial_off: 0,
            tx_write_armed: false,
            inval_batch: Vec::with_capacity(64),
            rx_buf: [0u8; 4096],
            rx_used: 0,
            in_flight: [const { None }; KOSM_FS_DEPTH as usize],
            jumbo_busy: false,
            req_tail: 0,
            rep_head: 0,
            notify_head: 0,
            notify_acked_tail: 0,
            notify_epoch_floor: 0,
            inval_prod: 0,
            host_restarts: 0,
            limiter: RestartLimiter::new(),
            respawn_at: None,
            restart_throttled: false,
        }
    }

    pub(super) fn run(mut self) {
        // SAFETY: zeroed kevent array is valid storage for `kevent` output.
        let mut events = [unsafe { std::mem::zeroed::<libc::kevent>() }; 32];

        loop {
            let wait_budget = if let Some(deadline) = self.respawn_at {
                let now = Instant::now();
                if now >= deadline {
                    self.try_respawn_child();
                    self.respawn_at.map(|d| d.saturating_duration_since(Instant::now()))
                } else {
                    Some(deadline.saturating_duration_since(now))
                }
            } else {
                None
            };

            let n = match self.kq.wait_timeout(&mut events, wait_budget) {
                Ok(n) => n,
                Err(_) => break,
            };

            if self.reset_pending.swap(false, Ordering::AcqRel) {
                self.handle_host_reset();
            }

            let mut should_stop = false;
            for ev in &events[..n] {
                let tag = ev.udata as usize;
                match tag {
                    TAG_STOP => {
                        self.stop_pipe.drain();
                        should_stop = true;
                        break;
                    }
                    TAG_DB_REQ => {
                        self.doorbells[KOSM_FS_QUEUE_REQ as usize].drain();
                        self.drain_req_ring();
                    }
                    TAG_DB_NOTIFY => {
                        self.doorbells[KOSM_FS_QUEUE_NOTIFY as usize].drain();
                        self.sync_notify_consumed();
                    }
                    TAG_INVAL => {
                        self.inval_pipe.drain();
                        if self.reset_pending.swap(false, Ordering::AcqRel) {
                            self.handle_host_reset();
                        }
                        self.drain_inval_queue();
                    }
                    TAG_FSD_REP => {
                        let is_cur = self
                            .child
                            .as_ref()
                            .is_some_and(|c| c.rep_rx.as_raw_fd() as libc::uintptr_t == ev.ident);
                        if is_cur {
                            self.read_fsd_replies();
                        }
                    }
                    TAG_FSD_REQ => {
                        let is_cur = self
                            .child
                            .as_ref()
                            .is_some_and(|c| c.req_tx.as_raw_fd() as libc::uintptr_t == ev.ident);
                        if is_cur {
                            self.flush_tx_queue();
                        }
                    }
                    _ => {}
                }
            }

            if should_stop {
                break;
            }
        }

        // Clean shutdown: detach FDs and terminate child without triggering crash recovery.
        if let Some(child) = self.child.take() {
            self.telemetry.current_fsd_pid.store(0, Ordering::Release);
            self.kq.delete_read(child.rep_rx.as_raw_fd());
            if self.tx_write_armed {
                self.kq.delete_write(child.req_tx.as_raw_fd());
                self.tx_write_armed = false;
            }
            child.terminate_and_reap();
        }
    }

    fn drain_req_ring(&mut self) {
        // Hold pending guest requests during brief normal respawn backoff; if the
        // restart circuit-breaker is tripped, drain and reply with -ECONNRESET.
        if self.child.is_none() && self.spawn_spec.is_some() && !self.restart_throttled {
            return;
        }

        let mut flushed_any = false;
        let mut pushed_err_rep = false;

        loop {
            let mut tail = self.req_tail;
            let avail = {
                let req_hdr = self.shm.ring_hdr_at(KOSM_FS_REQ_RING_OFF);
                dekker_clear_sleeping(&req_hdr.cons_sleeping);
                let head = req_hdr.head.load(Ordering::Acquire);
                let avail = head.wrapping_sub(tail);
                if avail == 0 {
                    dekker_mark_sleeping(&req_hdr.cons_sleeping);
                    req_hdr.irq_state.store(KOSM_IRQ_ARMED, Ordering::Release);
                    fence(Ordering::SeqCst);
                    if req_hdr.head.load(Ordering::Acquire) != tail {
                        continue;
                    }
                    break;
                }
                if avail > u64::from(KOSM_FS_RING_CAPACITY) {
                    // Corrupt untrusted guest indices: park safely without panicking.
                    dekker_mark_sleeping(&req_hdr.cons_sleeping);
                    break;
                }
                avail
            };

            let mut consumed = 0u64;
            while consumed < avail {
                // Stop draining if tx_queue is full (wait for EVFILT_WRITE to free room).
                if self.child.is_some() && self.tx_queue.len() >= TX_QUEUE_CAP {
                    break;
                }

                // SAFETY: `tail` is within ring capacity and `head` was loaded with Acquire.
                let desc = unsafe { std::ptr::read_volatile(self.shm.req_desc_at(tail)) };
                tail = tail.wrapping_add(1);
                consumed += 1;

                if self.child.is_none() {
                    let err = if self.spawn_spec.is_some() { LINUX_ECONNRESET } else { LINUX_ENODEV };
                    self.push_error_reply(desc.token, desc.slot, err);
                    pushed_err_rep = true;
                    continue;
                }

                let slot_idx = usize::from(desc.slot);
                let want_jumbo = (desc.flags & KOSM_FS_REQ_F_JUMBO) != 0;
                let is_forget = (desc.flags & KOSM_FS_REQ_F_FORGET) != 0;

                if slot_idx >= KOSM_FS_DEPTH as usize
                    || desc.len < FUSE_IN_HEADER_LEN
                    || desc.len > GHFS_MAX_REQ_LEN
                {
                    self.push_error_reply(desc.token, desc.slot, LINUX_EINVAL);
                    pushed_err_rep = true;
                    continue;
                }

                if self.in_flight[slot_idx].is_some() || (want_jumbo && self.jumbo_busy) {
                    self.push_error_reply(desc.token, desc.slot, LINUX_EBUSY);
                    pushed_err_rep = true;
                    continue;
                }

                let Some(slot_base) = self.shm.slot_ptr(desc.slot) else {
                    self.push_error_reply(desc.token, desc.slot, LINUX_EINVAL);
                    pushed_err_rep = true;
                    continue;
                };
                // `req_hdr.head.load(Ordering::Acquire)` already establishes Acquire ordering
                // for all descriptors and slot headers published in this batch.
                // SAFETY: `slot_base` has `KOSM_FS_SLOT_BYTES >= 8` readable bytes (16 KiB aligned).
                let wire_len = unsafe { std::ptr::read_volatile(slot_base.cast::<u32>()) };
                // SAFETY: offset +4 is 4-byte aligned within `slot_base`.
                let wire_opcode = unsafe { std::ptr::read_volatile(slot_base.add(4).cast::<u32>()) };
                if wire_len != desc.len {
                    self.push_error_reply(desc.token, desc.slot, LINUX_EINVAL);
                    pushed_err_rep = true;
                    continue;
                }
                if is_forget && wire_opcode != FUSE_FORGET_OP && wire_opcode != FUSE_BATCH_FORGET_OP {
                    self.push_error_reply(desc.token, desc.slot, LINUX_EINVAL);
                    pushed_err_rep = true;
                    continue;
                }

                self.in_flight[slot_idx] =
                    Some(InFlightSlot { token: desc.token, jumbo: want_jumbo, forget: is_forget });
                if want_jumbo {
                    self.jumbo_busy = true;
                }

                let mut db_flags = 0u8;
                if want_jumbo {
                    db_flags |= GHFS_DB_FLAG_JUMBO;
                }
                if is_forget {
                    db_flags |= GHFS_DB_FLAG_FORGET;
                }
                self.tx_queue.push_back(GhfsDoorbell {
                    token: desc.token,
                    len: desc.len,
                    error: 0,
                    slot: desc.slot,
                    kind: GHFS_DB_REQ,
                    flags: db_flags,
                    aux: desc.aux,
                });
                flushed_any = true;
            }

            if consumed > 0 {
                self.req_tail = tail;
                let req_hdr = self.shm.ring_hdr_at(KOSM_FS_REQ_RING_OFF);
                req_hdr.tail.store(tail, Ordering::Release);
                req_hdr.cons_batches.fetch_add(1, Ordering::Relaxed);
            }
            if consumed < avail {
                break;
            }
        }

        if pushed_err_rep {
            self.signal_rep_irq(false);
        }
        if flushed_any {
            fence(Ordering::Release);
            self.flush_tx_queue();
        }
    }

    fn drain_inval_queue(&mut self) {
        self.inval_batch.clear();
        let mut overflow = false;
        if let Ok(mut q) = self.inval_queue.lock() {
            overflow = q.overflow;
            q.overflow = false;
            while let Some(ev) = q.events.pop_front() {
                self.inval_batch.push(ev);
            }
        }

        if self.child.is_none() || (self.inval_batch.is_empty() && !overflow) {
            self.inval_batch.clear();
            return;
        }

        let ghfs_hdr = self.ctrl_shm.hdr();
        let epoch = ghfs_hdr.host_epoch.load(Ordering::Acquire);
        let mut need_full = overflow;
        let mut queued_any = false;

        for idx in 0..self.inval_batch.len() {
            let consumed = ghfs_hdr.inval_consumed.load(Ordering::Acquire);
            if self.inval_prod.wrapping_sub(consumed) >= u64::from(KOSM_FS_INVAL_RING) {
                ghfs_hdr.inval_dropped.fetch_add(1, Ordering::Relaxed);
                need_full = true;
                break;
            }
            if self.tx_queue.len() >= TX_QUEUE_CAP {
                need_full = true;
                break;
            }
            let slot = (self.inval_prod % u64::from(KOSM_FS_INVAL_RING)) as u16;
            let Some(dst) = self.ctrl_shm.inval_path_ptr(slot) else {
                need_full = true;
                break;
            };
            let ev = &self.inval_batch[idx];
            let len = ev.path.len();
            if len == 0 || len >= KOSM_FS_INVAL_PATH_MAX as usize {
                need_full = true;
                break;
            }
            // SAFETY: `dst` points to `KOSM_FS_INVAL_PATH_MAX` bytes in host-private
            // `ctrl_shm` (never mapped into guest BAR 4) and `len + 1 <= 1024`.
            unsafe {
                std::ptr::copy_nonoverlapping(ev.path.as_ptr(), dst, len);
                *dst.add(len) = 0;
            }
            self.inval_prod = self.inval_prod.wrapping_add(1);

            self.tx_queue.push_back(GhfsDoorbell {
                token: epoch,
                len: len as u32,
                error: 0,
                slot,
                kind: GHFS_DB_INVAL,
                flags: ev.flags,
                aux: 0,
            });
            queued_any = true;
        }
        self.inval_batch.clear();

        if need_full && self.tx_queue.len() < TX_QUEUE_CAP {
            self.tx_queue.push_back(GhfsDoorbell {
                token: epoch,
                len: 0,
                error: 0,
                slot: 0,
                kind: GHFS_DB_INVAL,
                flags: GHFS_DB_FLAG_FULL_INVAL,
                aux: 0,
            });
            queued_any = true;
        }

        if queued_any {
            fence(Ordering::Release);
            self.flush_tx_queue();
        }
    }

    fn flush_tx_queue(&mut self) {
        let Some(tx_fd) = self.child.as_ref().map(|c| c.req_tx.as_raw_fd()) else {
            return;
        };

        let (outcome, _) = flush_doorbell_queue(tx_fd, &mut self.tx_queue, &mut self.tx_partial_off);
        if outcome == TxFlushOutcome::Closed {
            self.handle_fsd_crash();
            return;
        }

        let want_write = !self.tx_queue.is_empty();
        if want_write && !self.tx_write_armed {
            if self.kq.add_write(tx_fd, TAG_FSD_REQ).is_ok() {
                self.tx_write_armed = true;
            }
        } else if !want_write && self.tx_write_armed {
            self.kq.delete_write(tx_fd);
            self.tx_write_armed = false;
            // Free TX queue room may allow draining more guest requests.
            self.drain_req_ring();
        }
    }

    fn read_fsd_replies(&mut self) {
        let Some(rx_fd) = self.child.as_ref().map(|c| c.rep_rx.as_raw_fd()) else {
            return;
        };

        let mut pushed_rep = false;
        let mut pushed_notify = false;
        let mut crashed = false;

        loop {
            let dst = &mut self.rx_buf[self.rx_used..];
            // SAFETY: `rx_fd` is a valid non-blocking pipe; `dst` is writable.
            let n = unsafe { libc::read(rx_fd, dst.as_mut_ptr().cast(), dst.len()) };
            if n > 0 {
                self.rx_used += n as usize;
                let mut pos = 0usize;
                while self.rx_used - pos >= size_of::<GhfsDoorbell>() {
                    let mut db = GhfsDoorbell::default();
                    // SAFETY: copying 24 aligned bytes into `GhfsDoorbell`.
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            self.rx_buf.as_ptr().add(pos),
                            (&mut db as *mut GhfsDoorbell).cast::<u8>(),
                            size_of::<GhfsDoorbell>(),
                        );
                    }
                    pos += size_of::<GhfsDoorbell>();

                    match db.kind {
                        GHFS_DB_REP => {
                            if !self.handle_fsd_rep(db) {
                                crashed = true;
                                break;
                            }
                            pushed_rep = true;
                        }
                        GHFS_DB_NOTIFY => {
                            if !self.handle_fsd_notify(db, &mut pushed_notify) {
                                crashed = true;
                                break;
                            }
                        }
                        _ => {
                            crashed = true;
                            break;
                        }
                    }
                }
                if crashed {
                    break;
                }
                self.rx_used -= pos;
                if self.rx_used > 0 {
                    self.rx_buf.copy_within(pos..pos + self.rx_used, 0);
                }
                continue;
            }
            if n == 0 {
                crashed = true;
                break;
            }
            let err = io::Error::last_os_error();
            match err.raw_os_error() {
                Some(libc::EINTR) => continue,
                Some(libc::EAGAIN) => break,
                _ => {
                    crashed = true;
                    break;
                }
            }
        }

        if pushed_rep {
            self.signal_rep_irq(false);
        }
        if pushed_notify {
            self.signal_notify_irq();
        }
        if crashed {
            self.handle_fsd_crash();
        }
    }

    fn handle_fsd_rep(&mut self, db: GhfsDoorbell) -> bool {
        let slot_idx = usize::from(db.slot);
        if slot_idx >= KOSM_FS_DEPTH as usize || db.error > 0 {
            return false;
        }
        let Some(slot_state) = self.in_flight[slot_idx] else {
            return false;
        };
        let db_jumbo = (db.flags & GHFS_DB_FLAG_JUMBO) != 0;
        let max_rep =
            if slot_state.jumbo { FUSE_OUT_HEADER_LEN + KOSM_FS_MAX_READ } else { KOSM_FS_SLOT_BYTES };
        if db.token != slot_state.token
            || db_jumbo != slot_state.jumbo
            || db.len < FUSE_OUT_HEADER_LEN
            || db.len > max_rep
            || (db.error != 0 && db.len != FUSE_OUT_HEADER_LEN)
        {
            return false;
        }

        fence(Ordering::Acquire);
        self.in_flight[slot_idx] = None;
        if slot_state.jumbo {
            self.jumbo_busy = false;
        }

        // A guest-supplied FORGET flag paired with a non-empty reply must fail
        // only this request, never kill/respawn guesthouse-fsd.
        if slot_state.forget && db.len != FUSE_OUT_HEADER_LEN {
            self.push_error_reply(db.token, db.slot, LINUX_EINVAL);
            return true;
        }

        let rep_flags = if db_jumbo { KOSM_FS_REP_F_JUMBO } else { 0 };
        self.push_rep_desc(KosmFsRepDesc {
            token: db.token,
            len: db.len,
            error: db.error,
            slot: db.slot,
            flags: rep_flags,
            _pad: 0,
            _reserved: 0,
        });
        true
    }

    fn handle_fsd_notify(&mut self, db: GhfsDoorbell, pushed_notify: &mut bool) -> bool {
        if u32::from(db.slot) >= KOSM_FS_NOTIFY_RING
            || db.len < FUSE_OUT_HEADER_LEN
            || db.len > KOSM_FS_NOTIFY_BYTES
            || db.error <= 0
        {
            return false;
        }

        // First credit any notify slots the guest already consumed.
        self.sync_notify_consumed();

        let notify_hdr = self.shm.ring_hdr_at(KOSM_FS_NOTIFY_RING_OFF);
        let head = self.notify_head;
        let tail = notify_hdr.tail.load(Ordering::Acquire);
        let used = head.wrapping_sub(tail);

        if used >= u64::from(KOSM_FS_RING_CAPACITY) {
            // Guest notify ring full: release the host-private notify slot immediately
            // so fsd does not stall permanently, and count the drop.
            let ghfs_hdr = self.ctrl_shm.hdr();
            ghfs_hdr.notify_consumed.fetch_add(1, Ordering::Release);
            ghfs_hdr.notify_dropped.fetch_add(1, Ordering::Relaxed);
            notify_hdr.prod_full.fetch_add(1, Ordering::Relaxed);
            return true;
        }

        let desc = KosmFsNotifyDesc {
            seq: db.token,
            len: db.len,
            notify_code: db.error,
            slot: db.slot,
            flags: u16::from(db.flags),
            _pad: 0,
            _reserved: 0,
        };
        // SAFETY: `head` is host-private producer-owned and unoccupied (`used < capacity`).
        unsafe { std::ptr::write_volatile(self.shm.notify_desc_at(head), desc) };
        let new_head = head.wrapping_add(1);
        self.notify_head = new_head;
        notify_hdr.head.store(new_head, Ordering::Release);
        notify_hdr.prod_kicks.fetch_add(1, Ordering::Relaxed);
        *pushed_notify = true;
        true
    }

    fn sync_notify_consumed(&mut self) {
        let notify_hdr = self.shm.ring_hdr_at(KOSM_FS_NOTIFY_RING_OFF);
        let cur_tail = notify_hdr.tail.load(Ordering::Acquire);
        let unacked = self.notify_head.wrapping_sub(self.notify_acked_tail);
        let delta = cur_tail.wrapping_sub(self.notify_acked_tail);
        if delta == 0 || delta > unacked {
            return;
        }

        // Only entries pushed since the current fsd instance started (`>= notify_epoch_floor`)
        // correspond to slots inside the live fsd's `notify_bufs[]`.
        let prev = self.notify_acked_tail;
        let next = cur_tail;
        self.notify_acked_tail = next;

        let effective_start = if prev.wrapping_sub(self.notify_epoch_floor) < u64::MAX / 2 {
            prev
        } else {
            self.notify_epoch_floor
        };
        if next.wrapping_sub(effective_start) < u64::MAX / 2 {
            let credit = next.wrapping_sub(effective_start);
            if credit > 0 && self.child.is_some() {
                self.ctrl_shm.hdr().notify_consumed.fetch_add(credit, Ordering::Release);
            }
        }
    }

    fn push_rep_desc(&mut self, desc: KosmFsRepDesc) {
        let rep_hdr = self.shm.ring_hdr_at(KOSM_FS_REP_RING_OFF);
        let head = self.rep_head;
        let tail = rep_hdr.tail.load(Ordering::Acquire);
        if head.wrapping_sub(tail) >= u64::from(KOSM_FS_RING_CAPACITY) {
            rep_hdr.prod_full.fetch_add(1, Ordering::Relaxed);
            return;
        }
        // SAFETY: `head` points to an unoccupied producer-owned slot inside `rep_ring`.
        unsafe { std::ptr::write_volatile(self.shm.rep_desc_at(head), desc) };
        let new_head = head.wrapping_add(1);
        self.rep_head = new_head;
        rep_hdr.head.store(new_head, Ordering::Release);
        rep_hdr.prod_kicks.fetch_add(1, Ordering::Relaxed);
    }

    fn push_error_reply(&mut self, token: u64, slot: u16, err: i32) {
        if let Some(slot_ptr) = self.shm.slot_ptr(slot) {
            let hdr = FuseOutHeader { len: FUSE_OUT_HEADER_LEN, error: err, unique: token };
            // SAFETY: `slot_ptr` has `KOSM_FS_SLOT_BYTES >= 16` writable bytes.
            unsafe {
                std::ptr::write_unaligned(slot_ptr.cast::<FuseOutHeader>(), hdr);
            }
            fence(Ordering::Release);
        }
        self.push_rep_desc(KosmFsRepDesc {
            token,
            len: FUSE_OUT_HEADER_LEN,
            error: err,
            slot,
            flags: 0,
            _pad: 0,
            _reserved: 0,
        });
    }

    fn signal_rep_irq(&self, force: bool) {
        let rep_hdr = self.shm.ring_hdr_at(KOSM_FS_REP_RING_OFF);
        if force || irq_try_fire(&rep_hdr.irq_state) {
            rep_hdr.cons_irqs.fetch_add(1, Ordering::Relaxed);
            self.callbacks.raise_msix(u32::from(KOSM_BUS_MSIX_FS_REP));
        }
    }

    fn signal_notify_irq(&self) {
        let notify_hdr = self.shm.ring_hdr_at(KOSM_FS_NOTIFY_RING_OFF);
        if irq_try_fire(&notify_hdr.irq_state) {
            notify_hdr.cons_irqs.fetch_add(1, Ordering::Relaxed);
            self.callbacks.raise_msix(u32::from(KOSM_BUS_MSIX_FS_NOTIFY));
        }
    }

    fn fail_all_in_flight(&mut self, err: i32) -> bool {
        let mut any = false;
        for slot_idx in 0..self.in_flight.len() {
            if let Some(st) = self.in_flight[slot_idx].take() {
                self.push_error_reply(st.token, slot_idx as u16, err);
                any = true;
            }
        }
        self.jumbo_busy = false;
        any
    }

    fn restore_guest_headers(&self) {
        let epoch = self.telemetry.fsd_epoch.load(Ordering::Acquire);
        self.shm.write_informational_ghfs_geom();
        self.ctrl_auth.publish(&self.shm, epoch, self.host_restarts);
        restore_fs_ring_headers(&self.shm, self.req_tail, self.rep_head, self.notify_head);
    }

    fn teardown_child(&mut self) -> Option<Duration> {
        let child = self.child.take()?;
        self.telemetry.current_fsd_pid.store(0, Ordering::Release);
        let uptime = child.started_at.elapsed();
        self.kq.delete_read(child.rep_rx.as_raw_fd());
        if self.tx_write_armed {
            self.kq.delete_write(child.req_tx.as_raw_fd());
            self.tx_write_armed = false;
        }
        self.tx_queue.clear();
        self.tx_partial_off = 0;
        self.rx_used = 0;
        child.terminate_and_reap();
        Some(uptime)
    }

    fn schedule_respawn(&mut self, immediate_if_clear: bool) {
        if self.spawn_spec.is_none() || self.respawn_at.is_some() {
            return;
        }
        let now = Instant::now();
        match self.limiter.schedule_restart(now, immediate_if_clear) {
            RestartDecision::Now => {
                self.restart_throttled = false;
                self.try_respawn_child();
            }
            RestartDecision::Backoff(delay) => {
                self.restart_throttled = false;
                self.respawn_at = Some(now + delay);
            }
            RestartDecision::Throttled(wait) => {
                self.restart_throttled = true;
                self.respawn_at = Some(now + wait);
            }
        }
    }

    fn handle_host_reset(&mut self) {
        if let Some(uptime) = self.teardown_child() {
            self.limiter.note_uptime(uptime);
        }
        let _ = self.fail_all_in_flight(LINUX_ECONNRESET);

        self.ctrl_shm.reset_for_restart();
        self.inval_prod = 0;
        self.notify_epoch_floor = self.notify_head;
        self.restore_guest_headers();

        if self.child.is_none() {
            self.schedule_respawn(true);
        }
        self.signal_rep_irq(true);
        self.callbacks.raise_msix(u32::from(KOSM_BUS_MSIX_ADMIN));
    }

    fn handle_fsd_crash(&mut self) {
        let uptime = self.teardown_child().unwrap_or_default();
        self.limiter.note_uptime(uptime);
        let _ = self.fail_all_in_flight(LINUX_ECONNRESET);

        self.ctrl_shm.reset_for_restart();
        self.inval_prod = 0;
        self.notify_epoch_floor = self.notify_head;

        self.host_restarts = self.host_restarts.wrapping_add(1);
        self.telemetry.fsd_epoch.fetch_add(1, Ordering::AcqRel);
        self.restore_guest_headers();

        if let Some(ref hook) = self.on_epoch_bump {
            hook();
        }

        // Notify guest on both Admin (epoch cb) and FS REP (unblock waiters).
        self.signal_rep_irq(true);
        self.callbacks.raise_msix(u32::from(KOSM_BUS_MSIX_ADMIN));

        self.schedule_respawn(false);
    }

    fn try_respawn_child(&mut self) {
        self.respawn_at = None;
        let Some(ref spec) = self.spawn_spec else {
            return;
        };
        let now = Instant::now();
        if let Some(wait) = self.limiter.throttle_remaining(now) {
            self.restart_throttled = true;
            self.respawn_at = Some(now + wait);
            return;
        }

        self.ctrl_shm.reset_for_restart();
        self.restore_guest_headers();
        self.limiter.record_spawn(now);

        match FsdChild::spawn(spec, self.shm.as_raw_fd(), self.ctrl_shm.as_raw_fd()) {
            Ok(child) => {
                if self.kq.add_read(child.rep_rx.as_raw_fd(), TAG_FSD_REP).is_ok() {
                    self.telemetry.current_fsd_pid.store(child.pid(), Ordering::Release);
                    self.telemetry.spawn_count.fetch_add(1, Ordering::AcqRel);
                    self.restart_throttled = false;
                    self.child = Some(child);
                    // Immediately serve any queued requests (such as fresh FUSE_INIT)
                    // and any accumulated host FSEvents invalidations.
                    self.drain_req_ring();
                    self.drain_inval_queue();
                } else {
                    child.terminate_and_reap();
                    self.schedule_respawn(false);
                }
            }
            Err(_) => {
                self.schedule_respawn(false);
            }
        }
    }
}

#[cfg(test)]
mod batch_tests {
    use super::*;

    #[test]
    fn flush_doorbell_queue_batches_32_entries_into_single_write_and_handles_partial() {
        let pipe = PipePair::new().unwrap();
        let mut q: VecDeque<GhfsDoorbell> = (0..32u64)
            .map(|i| GhfsDoorbell {
                token: 100 + i,
                len: 64 + i as u32,
                error: 0,
                slot: i as u16,
                kind: GHFS_DB_REQ,
                flags: 0,
                aux: i as u32,
            })
            .collect();
        let mut partial = 0usize;
        let (outcome, syscalls) = flush_doorbell_queue(pipe.write_fd(), &mut q, &mut partial);
        assert_eq!(outcome, TxFlushOutcome::Done);
        assert_eq!(syscalls, 1, "32 doorbells (768 B) must flush in 1 contiguous write()");
        assert!(q.is_empty());
        assert_eq!(partial, 0);

        let mut got = [0u8; 32 * DOORBELL_BYTES];
        // SAFETY: reading 768 bytes from pipe read end.
        let n = unsafe { libc::read(pipe.read_fd(), got.as_mut_ptr().cast(), got.len()) };
        assert_eq!(n as usize, got.len());
        for i in 0..32usize {
            let mut db = GhfsDoorbell::default();
            unsafe {
                std::ptr::copy_nonoverlapping(
                    got.as_ptr().add(i * DOORBELL_BYTES),
                    (&mut db as *mut GhfsDoorbell).cast::<u8>(),
                    DOORBELL_BYTES,
                );
            }
            assert_eq!(db.token, 100 + i as u64);
            assert_eq!(db.slot, i as u16);
        }

        // Partial offset resume across 3 entries writes exact remaining 62 bytes in 1 syscall.
        for i in 0..3u64 {
            q.push_back(GhfsDoorbell { token: 500 + i, len: 40, slot: i as u16, ..Default::default() });
        }
        partial = 10;
        let (outcome2, syscalls2) = flush_doorbell_queue(pipe.write_fd(), &mut q, &mut partial);
        assert_eq!(outcome2, TxFlushOutcome::Done);
        assert_eq!(syscalls2, 1);
        assert!(q.is_empty());
        assert_eq!(partial, 0);
        let mut rem = [0u8; 3 * DOORBELL_BYTES];
        let n2 = unsafe { libc::read(pipe.read_fd(), rem.as_mut_ptr().cast(), rem.len()) };
        assert_eq!(n2 as usize, 3 * DOORBELL_BYTES - 10);
    }
}
