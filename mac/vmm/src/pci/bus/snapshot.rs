// SPDX-License-Identifier: GPL-2.0-or-later
//! Wait-free / lock-free read-side snapshot cell with deterministic reclamation.
//!
//! Readers borrow the current snapshot without taking locks, allocating memory, or bouncing a
//! shared `Arc` reference count on the hot path. Writers swap in a new `Arc`-backed snapshot
//! and immediately reclaim the previous snapshot once no active reader holds a slot pointing to
//! it (or hand an owned `Arc` reference to each active reader so the last reader drops it as
//! soon as its guard exits).

use std::marker::PhantomData;
use std::ops::Deref;
use std::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// Number of cache-line-isolated reader debt slots per [`SnapshotCell`].
/// Readers exceeding this concurrency transparently fall back to the slow path.
const NUM_READER_SLOTS: usize = 64;
/// Maximum fast-path publish-and-verify retries before falling back to `load_slow`.
const MAX_FAST_RETRIES: usize = 4;

static NEXT_THREAD_SLOT_HINT: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static THREAD_SLOT_HINT: usize = NEXT_THREAD_SLOT_HINT.fetch_add(1, Ordering::Relaxed);
}

/// 8-byte aligned wrapper guaranteeing every `Arc<Node<T>>` address has zeroed low 3 bits,
/// keeping raw addresses strictly disjoint from the `FREE` (0), `RESERVED` (1), and `PAID` (2)
/// slot sentinels.
#[repr(align(8))]
struct Node<T>(T);

#[inline]
fn slot_free<T>() -> *mut Node<T> {
    core::ptr::null_mut()
}

#[inline]
fn slot_reserved<T>() -> *mut Node<T> {
    core::ptr::without_provenance_mut(1)
}

#[inline]
fn slot_paid<T>() -> *mut Node<T> {
    core::ptr::without_provenance_mut(2)
}

/// Apple Silicon 128-byte cache-line-padded reader debt slot to avoid false sharing across vCPUs.
#[repr(align(128))]
struct ReaderSlot<T> {
    state: AtomicPtr<Node<T>>,
    paid_ptr: AtomicPtr<Node<T>>,
}

/// Lock-free-read, writer-serialized snapshot container with deterministic memory reclamation.
pub(crate) struct SnapshotCell<T> {
    current: AtomicPtr<Node<T>>,
    slots: Box<[ReaderSlot<T>]>,
    write_lock: Mutex<()>,
}

// SAFETY: `SnapshotCell<T>` shares immutable `&T` references across threads via `Arc<Node<T>>`
// and synchronizes replacement/reclamation using atomic debt slots and `write_lock`.
unsafe impl<T: Send + Sync> Send for SnapshotCell<T> {}
unsafe impl<T: Send + Sync> Sync for SnapshotCell<T> {}

enum GuardInner<'a, T> {
    Slot { cell: &'a SnapshotCell<T>, slot_idx: usize, ptr: *const Node<T> },
    Owned(Arc<Node<T>>, PhantomData<&'a SnapshotCell<T>>),
}

/// Borrowed reference guard to a snapshot loaded from [`SnapshotCell`].
pub(crate) struct SnapshotGuard<'a, T> {
    inner: GuardInner<'a, T>,
}

impl<T> Deref for SnapshotGuard<'_, T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        match &self.inner {
            GuardInner::Slot { ptr, .. } => {
                // SAFETY: While this guard is alive, either `slots[slot_idx].state == ptr` (so
                // any concurrent `store()` will increment `Arc`'s strong count before releasing
                // its own reference), or `store()` already transitioned the slot to `PAID` and
                // transferred an owned strong reference that stays alive until `Drop`.
                unsafe { &(**ptr).0 }
            }
            GuardInner::Owned(arc, _) => &arc.0,
        }
    }
}

impl<T> Drop for SnapshotGuard<'_, T> {
    #[inline]
    fn drop(&mut self) {
        if let GuardInner::Slot { cell, slot_idx, ptr } = self.inner {
            let slot = &cell.slots[slot_idx];
            if slot
                .state
                .compare_exchange(ptr.cast_mut(), slot_free(), Ordering::AcqRel, Ordering::Acquire)
                .is_err()
            {
                let paid = slot.paid_ptr.load(Ordering::Relaxed);
                slot.state.store(slot_free(), Ordering::Release);
                debug_assert!(!paid.is_null());
                // SAFETY: Only a writer paying our debt can change `slot.state` from `ptr` to
                // `PAID`, and it increments the `Arc` strong count and stores `paid_ptr` before
                // doing so.
                unsafe { drop(Arc::from_raw(paid.cast_const())) };
            }
        }
    }
}

impl<T> SnapshotCell<T> {
    /// Create a new [`SnapshotCell`] holding `initial`.
    pub(crate) fn new(initial: T) -> Self {
        let ptr = Arc::into_raw(Arc::new(Node(initial))).cast_mut();
        let slots = (0..NUM_READER_SLOTS)
            .map(|_| ReaderSlot {
                state: AtomicPtr::new(slot_free()),
                paid_ptr: AtomicPtr::new(core::ptr::null_mut()),
            })
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self { current: AtomicPtr::new(ptr), slots, write_lock: Mutex::new(()) }
    }

    /// Load the current snapshot lock-free without allocating on the fast path.
    #[inline]
    pub(crate) fn load(&self) -> SnapshotGuard<'_, T> {
        let hint = THREAD_SLOT_HINT.try_with(|&h| h).unwrap_or(0);
        let len = self.slots.len();
        for offset in 0..len {
            let idx = (hint.wrapping_add(offset)) % len;
            let slot = &self.slots[idx];
            if slot
                .state
                .compare_exchange(slot_free(), slot_reserved(), Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
            {
                for _ in 0..MAX_FAST_RETRIES {
                    let p = self.current.load(Ordering::Acquire);
                    slot.state.store(p, Ordering::SeqCst);
                    let p2 = self.current.load(Ordering::SeqCst);
                    if p2 == p {
                        return SnapshotGuard {
                            inner: GuardInner::Slot { cell: self, slot_idx: idx, ptr: p2.cast_const() },
                        };
                    }
                    if slot
                        .state
                        .compare_exchange(p, slot_reserved(), Ordering::AcqRel, Ordering::Acquire)
                        .is_err()
                    {
                        let paid = slot.paid_ptr.load(Ordering::Relaxed);
                        slot.state.store(slot_free(), Ordering::Release);
                        debug_assert!(!paid.is_null());
                        // SAFETY: The writer observed `slot.state == p`, incremented the `Arc`
                        // strong count, wrote `paid_ptr`, and transitioned `slot.state` to `PAID`.
                        let arc = unsafe { Arc::from_raw(paid.cast_const()) };
                        return SnapshotGuard { inner: GuardInner::Owned(arc, PhantomData) };
                    }
                }
                slot.state.store(slot_free(), Ordering::Release);
                return self.load_slow();
            }
        }
        self.load_slow()
    }

    #[cold]
    fn load_slow(&self) -> SnapshotGuard<'_, T> {
        let _w = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let ptr = self.current.load(Ordering::Acquire);
        // SAFETY: Holding `write_lock` prevents `current` from being replaced or dropped while we
        // clone an owned `Arc` reference from it.
        unsafe {
            Arc::increment_strong_count(ptr.cast_const());
            SnapshotGuard { inner: GuardInner::Owned(Arc::from_raw(ptr.cast_const()), PhantomData) }
        }
    }

    /// Replace the published snapshot with `value` and deterministically reclaim the previous
    /// snapshot (immediately if unreferenced, or as soon as the last active reader guard exits).
    pub(crate) fn store(&self, value: T) {
        let _w = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let new_ptr = Arc::into_raw(Arc::new(Node(value))).cast_mut();
        let old_ptr = self.current.swap(new_ptr, Ordering::SeqCst);
        if old_ptr.is_null() {
            return;
        }
        for slot in &self.slots {
            if slot.state.load(Ordering::SeqCst) == old_ptr {
                // Speculatively add a strong reference for the reader occupying this slot.
                // SAFETY: `old_ptr` is owned by this `store` call (strong_count >= 1).
                unsafe { Arc::increment_strong_count(old_ptr.cast_const()) };
                slot.paid_ptr.store(old_ptr, Ordering::Relaxed);
                if slot
                    .state
                    .compare_exchange(old_ptr, slot_paid(), Ordering::SeqCst, Ordering::SeqCst)
                    .is_err()
                {
                    // Reader released the slot before we paid it; undo the speculative ref.
                    // SAFETY: Balances the increment above; our own reference keeps count >= 1.
                    unsafe { Arc::decrement_strong_count(old_ptr.cast_const()) };
                }
            }
        }
        // SAFETY: `old_ptr` came from `Arc::into_raw` and is no longer stored in `self.current`.
        unsafe { drop(Arc::from_raw(old_ptr.cast_const())) };
    }
}

impl<T> Drop for SnapshotCell<T> {
    fn drop(&mut self) {
        let cur = self.current.swap(core::ptr::null_mut(), Ordering::AcqRel);
        if !cur.is_null() {
            // SAFETY: `&mut self` guarantees no live `SnapshotGuard`s or concurrent calls exist.
            unsafe { drop(Arc::from_raw(cur.cast_const())) };
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use super::*;

    struct Tracked {
        val: u64,
        live: Arc<AtomicUsize>,
    }

    impl Tracked {
        fn new(val: u64, live: &Arc<AtomicUsize>) -> Self {
            live.fetch_add(1, Ordering::Relaxed);
            Self { val, live: Arc::clone(live) }
        }
    }

    impl Drop for Tracked {
        fn drop(&mut self) {
            self.live.fetch_sub(1, Ordering::Relaxed);
        }
    }

    #[test]
    fn immediate_and_deferred_reclamation_leaves_exactly_one_live_snapshot() {
        let live = Arc::new(AtomicUsize::new(0));
        let cell = SnapshotCell::new(Tracked::new(0, &live));
        assert_eq!(live.load(Ordering::Relaxed), 1);

        // Hold a guard across several replacements; only the guarded + latest snapshot remain live.
        let held = cell.load();
        assert_eq!(held.val, 0);
        for i in 1..=100u64 {
            cell.store(Tracked::new(i, &live));
            assert_eq!(live.load(Ordering::Relaxed), 2);
        }
        assert_eq!(held.val, 0);
        drop(held);
        assert_eq!(live.load(Ordering::Relaxed), 1);
        assert_eq!(cell.load().val, 100);

        drop(cell);
        assert_eq!(live.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn slot_overflow_falls_back_cleanly_and_reclaims_all() {
        let live = Arc::new(AtomicUsize::new(0));
        let cell = SnapshotCell::new(Tracked::new(42, &live));

        // Hold more guards simultaneously than `NUM_READER_SLOTS` to exercise `load_slow`.
        let mut guards = Vec::with_capacity(NUM_READER_SLOTS + 16);
        for _ in 0..(NUM_READER_SLOTS + 16) {
            guards.push(cell.load());
        }
        cell.store(Tracked::new(99, &live));
        assert_eq!(live.load(Ordering::Relaxed), 2);
        for g in &guards {
            assert_eq!(g.val, 42);
        }
        drop(guards);
        assert_eq!(live.load(Ordering::Relaxed), 1);
        assert_eq!(cell.load().val, 99);
    }

    #[test]
    fn concurrent_readers_and_writers_never_leak_or_observe_corrupt_state() {
        let live = Arc::new(AtomicUsize::new(0));
        let cell = Arc::new(SnapshotCell::new(Tracked::new(0, &live)));
        let done = Arc::new(AtomicBool::new(false));
        let start = Arc::new(std::sync::Barrier::new(7));

        let mut readers = Vec::new();
        for _ in 0..4 {
            let c = Arc::clone(&cell);
            let d = Arc::clone(&done);
            let s = Arc::clone(&start);
            readers.push(std::thread::spawn(move || {
                s.wait();
                let mut prev = 0u64;
                let mut reads = 0u64;
                while !d.load(Ordering::Relaxed) || reads < 1000 {
                    let g = c.load();
                    assert!(g.val >= prev || g.val <= 40_000);
                    prev = g.val;
                    reads += 1;
                }
            }));
        }

        let mut writers = Vec::new();
        for w in 0..2u64 {
            let c = Arc::clone(&cell);
            let l = Arc::clone(&live);
            let s = Arc::clone(&start);
            writers.push(std::thread::spawn(move || {
                s.wait();
                for i in 1..=10_000u64 {
                    c.store(Tracked::new(w * 20_000 + i, &l));
                }
            }));
        }

        start.wait();
        for h in writers {
            h.join().unwrap();
        }
        done.store(true, Ordering::Relaxed);
        for h in readers {
            h.join().unwrap();
        }

        assert_eq!(live.load(Ordering::Relaxed), 1);
        drop(cell);
        assert_eq!(live.load(Ordering::Relaxed), 0);
    }
}
