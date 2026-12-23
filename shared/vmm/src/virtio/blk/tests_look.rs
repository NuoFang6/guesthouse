// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A driver with `VIRTIO_RING_F_EVENT_IDX`, which notifies the device only when that has asked for it, and a queue's
//! thread that looks for requests before it asks.

use std::hint::spin_loop;
use std::sync::Arc;
use std::sync::atomic::{Ordering, fence};
use std::time::{Duration, Instant};

use super::tests_perf::{BlkTestHarness, DATA_BASE, Q0_AVAIL, Q0_USED};
use super::*;
use crate::storage::held_disk::{HeldDisk, SOON};
use crate::virtio::VIRTIO_RING_F_EVENT_IDX;

/// As many as the harness gives the ring.
const QUEUE: u64 = 64;
const A_WRITE: Option<(u64, u32, bool)> = Some((DATA_BASE, 4096, false));

struct Driver {
    h: BlkTestHarness,
    disk: Arc<HeldDisk>,
    given: u16,
    notified: u32,
}

impl Driver {
    fn new() -> Self {
        let disk = Arc::new(HeldDisk::default());
        let h = BlkTestHarness::new(Arc::clone(&disk) as _);
        let mut driver = Self { h, disk, given: 0, notified: 0 };
        driver.set_up();
        driver
    }

    fn set_up(&mut self) {
        // A driver begins with empty rings, and this one goes on in its own.
        self.h.reset();
        self.h.mem.write_bytes(Q0_USED, &[0; 4 + 8 * QUEUE as usize + 2]).unwrap();
        self.h.restart_rings();
        self.given = 0;
        self.h.activate_with(Q0_AVAIL, VIRTIO_RING_F_EVENT_IDX as u32);
    }

    fn index(&self, at: u64) -> u16 {
        let mut index = [0; 2];
        self.h.mem.read_bytes(at, &mut index).unwrap();
        u16::from_le_bytes(index)
    }

    fn give(&mut self, count: u16) {
        let old = self.given;
        for _ in 0..count {
            self.h.queue_req(VIRTIO_BLK_T_OUT, 0, A_WRITE);
        }
        self.given = self.given.wrapping_add(count);
        fence(Ordering::Release);
        self.h.offer();
        fence(Ordering::SeqCst);
        let event = self.index(Q0_USED + 4 + 8 * QUEUE);
        if self.given.wrapping_sub(event).wrapping_sub(1) < self.given.wrapping_sub(old) {
            self.notified += 1;
            self.h.bus.mmio64_device().write(self.h.bar4_rel + 0x1000, 2, 0);
        }
    }

    /// Until everything it gave has been done.
    fn wait(&self) {
        let end = Instant::now() + SOON;
        while self.index(Q0_USED + 2) != self.given {
            assert!(Instant::now() < end, "a request was lost, after {} notifications", self.notified);
            spin_loop();
        }
        fence(Ordering::Acquire);
    }
}

/// Doesn't sleep, which would take far longer than the thread looks.
fn pause(time: Duration) {
    let end = Instant::now() + time;
    while Instant::now() < end {
        spin_loop();
    }
}

#[test]
fn no_request_is_lost_whenever_it_comes() {
    const ROUNDS: u32 = 30_000;
    let mut driver = Driver::new();
    let mut given = 0;
    for round in 0..ROUNDS {
        // From right after the last one until long after the thread has gone to sleep.
        pause(Duration::from_nanos(u64::from(round.wrapping_mul(7919) % 80_000)));
        let count = 1 + round % 3;
        driver.give(count as u16);
        driver.wait();
        given += count;
    }
    assert_eq!(driver.disk.written.load(Ordering::Acquire), given);
    assert!(driver.notified > 0 && driver.notified < ROUNDS, "{}", driver.notified);
}

#[test]
fn a_pause_a_reset_and_the_end_come_while_the_thread_looks() {
    let mut driver = Driver::new();
    for round in 1..=300 {
        driver.give(1);
        driver.wait();
        match round % 3 {
            0 => driver.h.blk.flush_sync(SOON).unwrap(),
            1 => {
                let asked = Instant::now();
                driver.set_up();
                assert!(asked.elapsed() < SOON);
            }
            _ => {}
        }
    }
    driver.give(1);
    driver.wait();
    assert!(driver.h.blk.shutdown());
}

#[test]
fn a_ring_that_makes_no_sense_ends_the_look() {
    let mut driver = Driver::new();
    for nonsense in [QUEUE as u16 + 1, u16::MAX, 0x8000] {
        driver.give(1);
        driver.wait();
        // Further ahead than the ring is long. The driver says so again and again.
        let index = driver.given.wrapping_add(nonsense);
        for _ in 0..100 {
            driver.h.mem.write_bytes(Q0_AVAIL + 2, &index.to_le_bytes()).unwrap();
            driver.h.bus.mmio64_device().write(driver.h.bar4_rel + 0x1000, 2, 0);
        }
        driver.h.blk.flush_sync(SOON).unwrap();
        driver.set_up();
    }
    driver.give(3);
    driver.wait();
    assert_eq!(driver.disk.written.load(Ordering::Acquire), 6);
}
