// SPDX-License-Identifier: GPL-2.0-or-later
//! NVMe interrupt coordinator (MSI-X + legacy INTx), completion/submission queues, and
//! lock-free doorbell routing snapshots.

use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicUsize, Ordering, fence};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;

use super::regs::NVME_MAX_QUEUES_SLOTS;
use crate::mem::GuestMemory;
use crate::pci::bus::SnapshotCell;
use crate::pci::msix::MsixState;
use crate::traits::IrqSink;

// ---------------------------------------------------------------------------
// Interrupt Coordinator (Lock-Free MSI-X + Level-Triggered Legacy INTx)
// ---------------------------------------------------------------------------

struct IntxState {
    cq_pending_mask: u32,
    asserted: bool,
}

pub(super) struct IrqCoordinator {
    msix: Arc<MsixState>,
    pub(super) irq_sink: Arc<dyn IrqSink>,
    intx_intid: u32,
    intx_disabled: AtomicBool,
    intms: AtomicU32,
    pending_hint: AtomicU32,
    intx_lock: Mutex<IntxState>,
}

impl IrqCoordinator {
    pub(super) fn new(msix: Arc<MsixState>, irq_sink: Arc<dyn IrqSink>, intx_intid: u32) -> Self {
        Self {
            msix,
            irq_sink,
            intx_intid,
            intx_disabled: AtomicBool::new(false),
            intms: AtomicU32::new(0),
            pending_hint: AtomicU32::new(0),
            intx_lock: Mutex::new(IntxState { cq_pending_mask: 0, asserted: false }),
        }
    }

    #[inline]
    pub(super) fn intms(&self) -> u32 {
        self.intms.load(Ordering::Acquire)
    }

    pub(super) fn set_intms(&self, bits: u32) {
        self.intms.fetch_or(bits, Ordering::AcqRel);
        self.reconcile_intx();
    }

    pub(super) fn clear_intms(&self, bits: u32) {
        self.intms.fetch_and(!bits, Ordering::AcqRel);
        self.reconcile_intx();
    }

    pub(super) fn set_intx_disabled(&self, disabled: bool) {
        self.intx_disabled.store(disabled, Ordering::Release);
        self.reconcile_intx();
    }

    #[inline]
    fn has_pending_intx(&self) -> bool {
        self.pending_hint.load(Ordering::Acquire) != 0
    }

    #[inline]
    pub(super) fn is_pci_interrupt_status_set(&self) -> bool {
        !self.msix.is_enabled() && self.pending_hint.load(Ordering::Acquire) != 0
    }

    /// Set or clear the legacy INTx pending bit for `cqid` and reconcile the SPI line.
    ///
    /// Callers in legacy INTx mode hold `CompletionQueue::inner` so `cq_pending_mask` stays
    /// strictly synchronized with `cq.tail != cq.head` without races.
    #[inline]
    fn set_cq_intx_pending(&self, cqid: u16, pending: bool) {
        let bit = 1u32 << (cqid & 31);
        let mut st = self.intx_lock.lock().unwrap();
        if pending {
            st.cq_pending_mask |= bit;
        } else {
            st.cq_pending_mask &= !bit;
        }
        self.pending_hint.store(st.cq_pending_mask, Ordering::Release);
        self.reconcile_locked(&mut st);
    }

    /// Notify completion on CQ `cqid` (`ien` must be checked by caller).
    /// Returns `true` if delivered via lock-free MSI-X, `false` if legacy INTx applies.
    #[inline]
    fn try_raise_msix(&self, vector: u16) -> bool {
        if self.msix.is_enabled() {
            self.msix.raise(vector, self.irq_sink.as_ref());
            true
        } else {
            false
        }
    }

    /// Clear pending legacy INTx bit for `cqid` once `cq.tail == cq.head` (or on CQ deletion).
    #[inline]
    pub(super) fn clear_cq_pending(&self, cqid: u16) {
        if !self.has_pending_intx() {
            return;
        }
        self.set_cq_intx_pending(cqid, false);
    }

    /// Re-evaluate legacy INTx line after MSI-X enable/disable, `INTMS`/`INTMC`, or `PCI_COMMAND`.
    pub(super) fn reconcile_intx(&self) {
        let mut st = self.intx_lock.lock().unwrap();
        self.reconcile_locked(&mut st);
    }

    /// Clear all pending INTx state, reset `INTMS` to 0, and deassert the SPI line.
    pub(super) fn reset_intx(&self) {
        self.intms.store(0, Ordering::Release);
        let mut st = self.intx_lock.lock().unwrap();
        st.cq_pending_mask = 0;
        self.pending_hint.store(0, Ordering::Release);
        if st.asserted {
            st.asserted = false;
            let _ = self.irq_sink.set_spi(self.intx_intid, false);
        }
    }

    fn reconcile_locked(&self, st: &mut IntxState) {
        let want = !self.msix.is_enabled()
            && !self.intx_disabled.load(Ordering::Acquire)
            && (self.intms.load(Ordering::Acquire) & 1) == 0
            && st.cq_pending_mask != 0;
        if want != st.asserted {
            st.asserted = want;
            let _ = self.irq_sink.set_spi(self.intx_intid, want);
        }
    }
}

// ---------------------------------------------------------------------------
// Completion Queue & Submission Queue Worker Primitives
// ---------------------------------------------------------------------------

#[derive(Copy, Clone, Debug)]
pub(super) struct CqePayload {
    pub(super) sq_head: u16,
    pub(super) sq_id: u16,
    pub(super) cid: u16,
    pub(super) dw0: u32,
    pub(super) status: u16,
}

pub(super) struct AdminExecOutcome {
    pub(super) primary: Option<(u32, u16)>,
    pub(super) extra_cqe: Option<(u16, u32, u16)>,
    pub(super) join_handle: Option<JoinHandle<()>>,
}

pub(super) struct AbortOutcome {
    pub(super) primary: (u32, u16),
    pub(super) aborted_aer: Option<(u16, u32, u16)>,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum PostCqeOutcome {
    Closed,
    Posted { nearly_full: bool },
}

struct CqInner {
    tail: u16,
    phase: u16,
}

pub(super) struct CompletionQueue {
    cqid: u16,
    base_gpa: u64,
    size: u16,
    vector: u16,
    ien: bool,
    pub(super) attached_sqs: AtomicUsize,
    closing: AtomicBool,
    /// Guest-updated CQ head pointer; stored with `SeqCst` for lock-free I/O head doorbells.
    head: AtomicU16,
    /// Number of I/O SQ workers currently blocked on `cv_space` (Dekker pair with `head`).
    blocked_waiters: AtomicU32,
    inner: Mutex<CqInner>,
    cv_space: Condvar,
}

impl CompletionQueue {
    pub(super) fn new(cqid: u16, base_gpa: u64, size: u16, vector: u16, ien: bool) -> Self {
        Self {
            cqid,
            base_gpa,
            size,
            vector,
            ien,
            attached_sqs: AtomicUsize::new(0),
            closing: AtomicBool::new(false),
            head: AtomicU16::new(0),
            blocked_waiters: AtomicU32::new(0),
            inner: Mutex::new(CqInner { tail: 0, phase: 1 }),
            cv_space: Condvar::new(),
        }
    }

    #[inline]
    pub(super) fn max_capacity(&self) -> u16 {
        self.size.saturating_sub(1)
    }

    pub(super) fn free_slots(&self) -> u16 {
        let st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let head = self.head.load(Ordering::Acquire);
        let used = if st.tail >= head { st.tail - head } else { self.size - head + st.tail };
        self.size.saturating_sub(1).saturating_sub(used)
    }

    pub(super) fn wake_waiters(&self) {
        let _g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        self.cv_space.notify_all();
    }

    pub(super) fn mark_closing(&self) {
        self.closing.store(true, Ordering::Release);
        self.wake_waiters();
    }

    fn write_cqe_to_mem(&self, mem: &GuestMemory, tail: u16, phase: u16, cqe: CqePayload) -> bool {
        let Some(entry_gpa) = self.base_gpa.checked_add(u64::from(tail) * 16) else {
            return false;
        };
        let mut head_bytes = [0u8; 12];
        head_bytes[0..4].copy_from_slice(&cqe.dw0.to_le_bytes());
        head_bytes[4..8].copy_from_slice(&0u32.to_le_bytes());
        head_bytes[8..10].copy_from_slice(&cqe.sq_head.to_le_bytes());
        head_bytes[10..12].copy_from_slice(&cqe.sq_id.to_le_bytes());
        if mem.write_bytes(entry_gpa, &head_bytes).is_none() {
            return false;
        }
        // Publish DW0..DW2 before flipping the phase tag in DW3 so a polling guest vCPU
        // never observes a partial CQE on weakly-ordered ARM64.
        fence(Ordering::Release);
        let status_phase = (cqe.status << 1) | (phase & 1);
        let dw3 = (u32::from(status_phase) << 16) | u32::from(cqe.cid);
        if mem.write_u32_le(entry_gpa + 12, dw3).is_none() {
            return false;
        }
        fence(Ordering::SeqCst);
        true
    }

    /// Non-blocking CQE post (used by Admin CQ on the vCPU thread).
    /// Returns `false` if CQ is full or memory write fails.
    pub(super) fn try_post_cqe(&self, mem: &GuestMemory, cqe: CqePayload, irq: &IrqCoordinator) -> bool {
        let mut raise_msix = false;
        {
            let mut st = self.inner.lock().unwrap();
            let head = self.head.load(Ordering::Acquire);
            if (st.tail + 1) % self.size == head {
                return false;
            }
            if !self.write_cqe_to_mem(mem, st.tail, st.phase, cqe) {
                return false;
            }
            st.tail += 1;
            if st.tail >= self.size {
                st.tail = 0;
                st.phase ^= 1;
            }
            if self.ien {
                if irq.msix.is_enabled() {
                    raise_msix = true;
                } else {
                    irq.set_cq_intx_pending(self.cqid, st.tail != self.head.load(Ordering::Acquire));
                }
            }
        }
        if raise_msix {
            let _ = irq.try_raise_msix(self.vector);
        }
        true
    }

    /// Post a CQE from an I/O SQ worker thread under a single `cq.inner` acquisition, blocking on
    /// `cv_space` if CQ is temporarily full (notifying the guest before waiting so it can reap
    /// pending CQEs). Returns whether the CQ is at least half full after posting.
    pub(super) fn post_cqe_io_no_irq(
        &self,
        mem: &GuestMemory,
        cqe: CqePayload,
        irq: &IrqCoordinator,
        stop: &AtomicBool,
    ) -> PostCqeOutcome {
        let mut st = self.inner.lock().unwrap();
        let next_tail = if st.tail + 1 >= self.size { 0 } else { st.tail + 1 };
        loop {
            let head = self.head.load(Ordering::Acquire);
            if next_tail != head {
                break;
            }
            if self.closing.load(Ordering::Acquire) || stop.load(Ordering::Acquire) {
                return PostCqeOutcome::Closed;
            }
            // Dekker step 1: publish blocked waiter BEFORE re-checking `head` so a concurrent
            // lock-free `update_head_io` cannot skip waking us.
            self.blocked_waiters.fetch_add(1, Ordering::SeqCst);
            if next_tail != self.head.load(Ordering::SeqCst) {
                self.blocked_waiters.fetch_sub(1, Ordering::Release);
                break;
            }
            if self.ien && !irq.try_raise_msix(self.vector) {
                // Lock order: `cq.inner` -> `irq.intx_lock`.
                irq.set_cq_intx_pending(self.cqid, true);
            }
            st = self.cv_space.wait(st).unwrap();
            self.blocked_waiters.fetch_sub(1, Ordering::Release);
        }
        if !self.write_cqe_to_mem(mem, st.tail, st.phase, cqe) {
            return PostCqeOutcome::Closed;
        }
        st.tail = next_tail;
        if st.tail == 0 {
            st.phase ^= 1;
        }
        let head = self.head.load(Ordering::Acquire);
        let used = if st.tail >= head { st.tail - head } else { self.size - head + st.tail };
        let nearly_full = usize::from(used) * 2 >= usize::from(self.size);
        PostCqeOutcome::Posted { nearly_full }
    }

    #[inline]
    pub(super) fn notify_irq(&self, irq: &IrqCoordinator) {
        if !self.ien {
            return;
        }
        if irq.try_raise_msix(self.vector) {
            return;
        }
        // Synchronize INTx assertion with `update_head` under `cq.inner` so a fast polling
        // guest that already caught up cannot leave INTx stuck high.
        let st = self.inner.lock().unwrap();
        irq.set_cq_intx_pending(self.cqid, st.tail != self.head.load(Ordering::Acquire));
    }

    /// Lock-free I/O CQ Head doorbell fast path (eliminates `cq.inner` mutex contention and
    /// priority inversion between high-priority vCPU threads and I/O SQ workers under MSI-X).
    #[inline]
    pub(super) fn update_head_io(&self, new_head: u16, irq: &IrqCoordinator) {
        if new_head >= self.size {
            return;
        }
        // Dekker step 2: publish `head` with `SeqCst`, then observe `blocked_waiters` with `SeqCst`.
        self.head.store(new_head, Ordering::SeqCst);
        if self.blocked_waiters.load(Ordering::SeqCst) == 0
            && irq.msix.is_enabled()
            && !irq.has_pending_intx()
        {
            return;
        }
        let st = self.inner.lock().unwrap();
        if self.blocked_waiters.load(Ordering::Acquire) != 0 {
            self.cv_space.notify_all();
        }
        if st.tail == self.head.load(Ordering::Acquire) && irq.has_pending_intx() {
            irq.set_cq_intx_pending(self.cqid, false);
        }
    }

    /// Handle an Admin CQ Head doorbell write. Returns `true` if `head` advanced and freed slots.
    pub(super) fn update_head(&self, new_head: u16, irq: &IrqCoordinator) -> bool {
        if new_head >= self.size {
            return false;
        }
        let st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let old_head = self.head.swap(new_head, Ordering::SeqCst);
        let advanced = new_head != old_head;
        if advanced || self.blocked_waiters.load(Ordering::Acquire) != 0 {
            self.cv_space.notify_all();
        }
        if st.tail == new_head && irq.has_pending_intx() {
            irq.set_cq_intx_pending(self.cqid, false);
        }
        advanced
    }
}

struct AdminWakeState {
    pending: bool,
    stop: bool,
}

/// Quiescent wakeup primitive for the lazy `nvme-admin` worker thread handling >32 command bursts.
pub(super) struct AdminWake {
    stop: AtomicBool,
    state: Mutex<AdminWakeState>,
    cv: Condvar,
}

impl AdminWake {
    pub(super) fn new() -> Self {
        Self {
            stop: AtomicBool::new(false),
            state: Mutex::new(AdminWakeState { pending: false, stop: false }),
            cv: Condvar::new(),
        }
    }

    pub(super) fn kick(&self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.pending = true;
        self.cv.notify_one();
    }

    pub(super) fn request_stop(&self) {
        self.stop.store(true, Ordering::Release);
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.stop = true;
        self.cv.notify_all();
    }

    pub(super) fn reset_for_start(&self) {
        self.stop.store(false, Ordering::Release);
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.stop = false;
        st.pending = false;
    }

    #[inline]
    pub(super) fn is_stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    pub(super) fn wait_for_work(&self) -> bool {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while !st.pending && !st.stop {
            st = self.cv.wait(st).unwrap_or_else(|e| e.into_inner());
        }
        if st.stop {
            return false;
        }
        st.pending = false;
        true
    }
}

pub(super) struct AdminWorkerSlot {
    pub(super) closing: bool,
    pub(super) handle: Option<JoinHandle<()>>,
}

/// Quiescent per-I/O-SQ wakeup controller (zero idle wakeups/s).
pub(super) struct SqWake {
    pub(super) tail: AtomicU16,
    sleeping: AtomicBool,
    pub(super) stop: AtomicBool,
    mu: Mutex<()>,
    cv: Condvar,
}

impl SqWake {
    pub(super) fn new() -> Self {
        Self {
            tail: AtomicU16::new(0),
            sleeping: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            mu: Mutex::new(()),
            cv: Condvar::new(),
        }
    }

    #[inline]
    pub(super) fn kick(&self, new_tail: u16) {
        self.tail.store(new_tail, Ordering::Release);
        fence(Ordering::SeqCst);
        if self.sleeping.load(Ordering::Acquire) {
            let _g = self.mu.lock().unwrap();
            self.cv.notify_one();
        }
    }

    pub(super) fn request_stop(&self) {
        self.stop.store(true, Ordering::Release);
        let _g = self.mu.lock().unwrap();
        self.cv.notify_all();
    }

    #[inline]
    pub(super) fn is_stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    pub(super) fn wait_for_work(&self, head: u16) -> Option<u16> {
        if self.stop.load(Ordering::Acquire) {
            return None;
        }
        let t = self.tail.load(Ordering::Acquire);
        if t != head {
            return Some(t);
        }
        let mut g = self.mu.lock().unwrap();
        loop {
            if self.stop.load(Ordering::Acquire) {
                return None;
            }
            self.sleeping.store(true, Ordering::Release);
            fence(Ordering::SeqCst);
            let t = self.tail.load(Ordering::Acquire);
            if t != head {
                self.sleeping.store(false, Ordering::Relaxed);
                return Some(t);
            }
            g = self.cv.wait(g).unwrap();
            self.sleeping.store(false, Ordering::Relaxed);
        }
    }
}

pub(super) struct IoSqEntry {
    pub(super) size: u16,
    pub(super) cq: Arc<CompletionQueue>,
    pub(super) wake: Arc<SqWake>,
    pub(super) worker: Option<JoinHandle<()>>,
}

pub(super) struct DoorbellSqSlot {
    pub(super) size: u16,
    pub(super) wake: Arc<SqWake>,
}

#[cfg(test)]
pub(super) struct LiveDoorbellToken(Arc<AtomicUsize>);

#[cfg(test)]
impl LiveDoorbellToken {
    pub(super) fn new(counter: &Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::Relaxed);
        Self(Arc::clone(counter))
    }
}

#[cfg(test)]
impl Drop for LiveDoorbellToken {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Immutable doorbell routing snapshot published on Admin queue create/delete/reset and read
/// lock-free on every I/O SQ/CQ doorbell MMIO write.
pub(super) struct DoorbellSnapshot {
    pub(super) cqs: [Option<Arc<CompletionQueue>>; NVME_MAX_QUEUES_SLOTS],
    pub(super) io_sqs: [Option<DoorbellSqSlot>; NVME_MAX_QUEUES_SLOTS],
    #[cfg(test)]
    _live: LiveDoorbellToken,
}

impl DoorbellSnapshot {
    pub(super) fn empty(#[cfg(test)] live: &Arc<AtomicUsize>) -> Self {
        Self {
            cqs: std::array::from_fn(|_| None),
            io_sqs: std::array::from_fn(|_| None),
            #[cfg(test)]
            _live: LiveDoorbellToken::new(live),
        }
    }
}

pub(super) struct DoorbellTable {
    pub(super) cqs: [Option<Arc<CompletionQueue>>; NVME_MAX_QUEUES_SLOTS],
    pub(super) io_sqs: [Option<IoSqEntry>; NVME_MAX_QUEUES_SLOTS],
    #[cfg(test)]
    pub(super) live_snapshots: Arc<AtomicUsize>,
}

impl DoorbellTable {
    pub(super) fn new(#[cfg(test)] live_snapshots: Arc<AtomicUsize>) -> Self {
        Self {
            cqs: std::array::from_fn(|_| None),
            io_sqs: std::array::from_fn(|_| None),
            #[cfg(test)]
            live_snapshots,
        }
    }

    pub(super) fn publish_snapshot(&self, slot: &SnapshotCell<DoorbellSnapshot>) {
        let cqs = std::array::from_fn(|i| self.cqs[i].as_ref().map(Arc::clone));
        let io_sqs = std::array::from_fn(|i| {
            self.io_sqs[i].as_ref().map(|sq| DoorbellSqSlot { size: sq.size, wake: Arc::clone(&sq.wake) })
        });
        slot.store(DoorbellSnapshot {
            cqs,
            io_sqs,
            #[cfg(test)]
            _live: LiveDoorbellToken::new(&self.live_snapshots),
        });
    }
}
