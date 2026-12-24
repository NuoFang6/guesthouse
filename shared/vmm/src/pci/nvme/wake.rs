// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! How the worker of an NVMe submission queue hears of new commands: from a write to the queue's doorbell, or by
//! looking at the shadow of that doorbell in the guest's memory.

use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, Ordering, fence};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::Instant;

use super::direct_write::DirectWrites;
use super::shadow::Shadow;
use crate::storage::look::Look;

/// `GUESTHOUSE_NVME_POLL_US` as nanoseconds: 0 (no polling) when unset or not a number, at most 200 µs.
pub(super) fn parse_poll_us(val: Option<&str>) -> u64 {
    val.and_then(|value| value.parse::<u64>().ok()).unwrap_or(0).min(200) * 1_000
}

/// Quiescent per-I/O-SQ wakeup controller (zero idle wakeups/s).
pub(super) struct SqWake {
    pub(super) tail: AtomicU16,
    pub(super) direct_writes: DirectWrites,
    sleeping: AtomicBool,
    poll_ns: u64,
    /// Only the SQ worker updates this countdown, once per attempt to sleep.
    pub(super) poll_skip: AtomicU32,
    /// Up to where the worker had taken commands when it fell asleep.
    slept_at: AtomicU16,
    /// The worker waits for room in the completion queue. Changed with that queue's lock held.
    pub(super) starved: AtomicBool,
    pub(super) stop: AtomicBool,
    mu: Mutex<()>,
    cv: Condvar,
    /// Where the guest puts the tail instead, once the driver has its doorbells in memory.
    shadow: OnceLock<Shadow>,
}

impl SqWake {
    pub(super) fn new() -> Self {
        static POLL_NS: OnceLock<u64> = OnceLock::new();
        Self::with_poll_ns(
            *POLL_NS.get_or_init(|| parse_poll_us(std::env::var("GUESTHOUSE_NVME_POLL_US").ok().as_deref())),
        )
    }

    pub(super) fn with_poll_ns(poll_ns: u64) -> Self {
        Self {
            tail: AtomicU16::new(0),
            direct_writes: DirectWrites::default(),
            poll_ns,
            poll_skip: AtomicU32::new(0),
            sleeping: AtomicBool::new(false),
            slept_at: AtomicU16::new(0),
            starved: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            mu: Mutex::new(()),
            cv: Condvar::new(),
            shadow: OnceLock::new(),
        }
    }

    #[inline]
    pub(super) fn kick(&self, new_tail: u16) {
        // With a shadow the register only says that there is news in memory.
        if self.shadow.get().is_none() {
            self.tail.store(new_tail, Ordering::Release);
        }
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

    /// `shadow` gets the tail the guest is at, and has the guest write to the register when it goes on from there.
    pub(super) fn use_shadow(&self, shadow: impl FnOnce(u16) -> Shadow) {
        self.shadow.get_or_init(|| shadow(self.tail.load(Ordering::Acquire)));
    }

    /// Up to where the guest has put commands. For the worker, which never goes back.
    #[inline]
    pub(super) fn tail(&self) -> u16 {
        if let Some(tail) = self.shadow.get().and_then(Shadow::read) {
            self.tail.store(tail, Ordering::Release);
        }
        self.tail.load(Ordering::Acquire)
    }

    #[inline]
    pub(super) fn is_stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    /// Whether the worker sleeps and has nothing to wake up for.
    pub(super) fn is_idle(&self) -> bool {
        let _g = self.mu.lock().unwrap_or_else(|e| e.into_inner());
        let slept_at = self.slept_at.load(Ordering::Relaxed);
        let idle = self.sleeping.load(Ordering::Acquire);
        let Some(shadow) = self.shadow.get() else {
            return idle && slept_at == self.tail.load(Ordering::Acquire);
        };
        if shadow.read().is_none_or(|tail| tail == slept_at) {
            return idle;
        }
        // The guest was stopped after it had written the one and before it wrote the other.
        self.cv.notify_one();
        false
    }

    #[inline]
    pub(super) fn poll_tail(&self, head: u16) -> Option<u16> {
        if self.poll_ns == 0 {
            return None;
        }
        let skip = self.poll_skip.load(Ordering::Relaxed);
        if skip != 0 {
            self.poll_skip.store(skip - 1, Ordering::Relaxed);
            return None;
        }

        let start = Instant::now();
        loop {
            for _ in 0..64 {
                if self.is_stopped() {
                    return None;
                }
                let tail = self.tail();
                if tail != head {
                    return Some(tail);
                }
                std::hint::spin_loop();
            }
            if start.elapsed().as_nanos() >= u128::from(self.poll_ns) {
                self.poll_skip.store(16, Ordering::Relaxed);
                return None;
            }
        }
    }

    pub(super) fn wait_for_work(&self, head: u16, look: &mut Look) -> Option<u16> {
        if self.is_stopped() {
            return None;
        }
        let t = self.tail();
        if t != head {
            return Some(t);
        }
        // Until `wake_past` the guest doesn't tell us of what it adds.
        let there = |tail| self.is_stopped() || tail != head && self.tail() != head;
        if self.shadow.get().is_some_and(|shadow| shadow.look(look, head, there)) {
            return (!self.is_stopped()).then(|| self.tail());
        }
        // Poll before advertising sleep. On a miss the existing fenced recheck
        // still catches any doorbell arriving between the poll and the wait.
        if let Some(tail) = self.poll_tail(head) {
            return Some(tail);
        }
        let mut g = self.mu.lock().unwrap();
        loop {
            if self.is_stopped() {
                return None;
            }
            self.slept_at.store(head, Ordering::Relaxed);
            self.sleeping.store(true, Ordering::Release);
            fence(Ordering::SeqCst);
            if let Some(shadow) = self.shadow.get() {
                shadow.wake_past(head);
            }
            let t = self.tail();
            if t != head {
                self.sleeping.store(false, Ordering::Relaxed);
                return Some(t);
            }
            g = self.cv.wait(g).unwrap();
            self.sleeping.store(false, Ordering::Relaxed);
        }
    }
}
