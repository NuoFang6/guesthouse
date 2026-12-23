// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A driver that has its doorbells in memory and writes to a register only when the controller asked for it, and a
//! queue's thread that looks for commands before it asks.

use std::hint::spin_loop;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering, fence};
use std::thread;
use std::time::{Duration, Instant};

use super::regs::*;
use super::tests::{IDENT_BUF_GPA, IO_CQ1_GPA, IO_SQ1_GPA, NvmeTestHarness, WR_DATA_BASE};
use super::tests_perf::create_io_q1;
use crate::gic::IrqEvent;
use crate::layout::{MSI_INTID_BASE, RAM_BASE};
use crate::storage::held_disk::{HeldDisk, SOON, until};

/// Small, so that it is often full and begins anew often.
const QUEUE: u16 = 8;
const DOORBELLS: u64 = RAM_BASE + 0x000c_0000;
const EVENTS: u64 = RAM_BASE + 0x000d_0000;
/// Of queue 1, in the registers and in both pages.
const SQ_TAIL: u64 = 8;
const CQ_HEAD: u64 = 12;

struct Driver {
    h: NvmeTestHarness,
    disk: Arc<HeldDisk>,
    tail: u16,
    head: u16,
    phase: u16,
    tail_writes: u32,
    head_writes: u32,
}

fn configure(h: &mut NvmeTestHarness, doorbells: u64, events: u64) -> u16 {
    h.submit_admin(ADM_DOORBELL_BUFFER_CONFIG, 0, doorbells, events, 0, 0, 0, 0).1
}

/// Doesn't sleep, which would take far longer than the thread looks.
fn soon(what: &str, done: impl Fn() -> bool) {
    let end = Instant::now() + SOON;
    while !done() {
        assert!(Instant::now() < end, "{what}");
        spin_loop();
    }
}

impl Driver {
    fn new(messages: bool) -> Self {
        let disk = Arc::new(HeldDisk::default());
        let h = NvmeTestHarness::with_backend(4, Arc::clone(&disk) as _);
        if messages {
            h.enable_msix(&[(0, MSI_INTID_BASE), (1, MSI_INTID_BASE + 1)]);
        }
        let mut driver = Self { h, disk, tail: 0, head: 0, phase: 1, tail_writes: 0, head_writes: 0 };
        driver.set_up();
        driver
    }

    fn set_up(&mut self) {
        self.h.enable_controller(0);
        self.new_queues();
        assert_eq!(configure(&mut self.h, DOORBELLS, EVENTS), NVME_SUCCESS);
        self.h.irq.take_events();
    }

    fn new_queues(&mut self) {
        self.h.mem.write_bytes(IO_CQ1_GPA, &[0; 16 * QUEUE as usize]).unwrap();
        (self.tail, self.head, self.phase) = (0, 0, 1);
        create_io_q1(&mut self.h, QUEUE);
    }

    /// Whether the controller wants to hear at the register that a doorbell goes on from `old` to `new`.
    fn put(&self, doorbell: u64, old: u16, new: u16) -> bool {
        self.h.mem.write_u32_le(DOORBELLS + doorbell, new.into()).unwrap();
        fence(Ordering::SeqCst);
        let event = self.h.mem.read_u32_le(EVENTS + doorbell).unwrap() as u16;
        new.wrapping_sub(event).wrapping_sub(1) < new.wrapping_sub(old)
    }

    /// Puts `count` writes into the queue, and returns whether the controller has to be told.
    fn offer(&mut self, count: u16) -> bool {
        let old = self.tail;
        for _ in 0..count {
            self.h.write_sqe(IO_SQ1_GPA, self.tail, IO_WRITE, self.tail, 1, WR_DATA_BASE, 0, 0, 0, 7, 0);
            self.tail = (self.tail + 1) % QUEUE;
        }
        fence(Ordering::Release);
        self.put(SQ_TAIL, old, self.tail)
    }

    fn tell(&mut self) {
        self.tail_writes += 1;
        // Only the memory counts.
        self.h.reg_write(REG_DOORBELL_BASE + SQ_TAIL, 4, 0);
    }

    fn give(&mut self, count: u16) {
        if self.offer(count) {
            self.tell();
        }
    }

    /// Waits for `count` completions and takes them.
    fn take(&mut self, count: u16) {
        let old = self.head;
        for _ in 0..count {
            let entry = IO_CQ1_GPA + 16 * u64::from(self.head) + 12;
            let there = || self.h.mem.read_u32_le(entry).unwrap() >> 16;
            soon("a command was lost", || there() & 1 == u32::from(self.phase));
            assert_eq!(there() >> 1, u32::from(NVME_SUCCESS));
            self.head = (self.head + 1) % QUEUE;
            if self.head == 0 {
                self.phase ^= 1;
            }
        }
        if self.put(CQ_HEAD, old, self.head) {
            self.head_writes += 1;
            self.h.reg_write(REG_DOORBELL_BASE + CQ_HEAD, 4, 0);
        }
    }

    fn written(&self) -> u32 {
        self.disk.written.load(Ordering::Acquire)
    }
}

#[test]
fn the_driver_can_turn_them_on_once_until_a_reset() {
    let mut h = NvmeTestHarness::new(4);
    h.enable_controller(0);
    assert_eq!(h.submit_admin(ADM_IDENTIFY, 0, IDENT_BUF_GPA, 0, 1, 0, 0, 0).1, NVME_SUCCESS);
    let offered = h.mem.read_u32_le(IDENT_BUF_GPA + 256).unwrap() & 0xffff;
    assert_eq!(offered, u32::from(OACS_DOORBELL_BUFFER_CONFIG));

    let outside = h.mem.base_ipa() + h.mem.size() as u64;
    for (doorbells, events) in [
        (DOORBELLS + 4, EVENTS),
        (DOORBELLS, EVENTS + 4),
        (outside, EVENTS),
        (DOORBELLS, outside),
        (DOORBELLS, u64::MAX - 0xfff),
        (DOORBELLS, DOORBELLS),
    ] {
        assert_eq!(configure(&mut h, doorbells, events), NVME_INVALID_FIELD | NVME_DNR);
    }
    assert_eq!(configure(&mut h, DOORBELLS, EVENTS), NVME_SUCCESS);
    assert_eq!(configure(&mut h, EVENTS, DOORBELLS), NVME_CMD_SEQ_ERROR | NVME_DNR);
    h.reg_write(REG_CC, 4, 0);
    h.enable_controller(0);
    // Without the command the registers count again.
    create_io_q1(&mut h, QUEUE);
    h.mem.write_u32_le(DOORBELLS + SQ_TAIL, 5).unwrap();
    h.write_sqe(IO_SQ1_GPA, 0, IO_FLUSH, 9, 1, 0, 0, 0, 0, 0, 0);
    h.reg_write(REG_DOORBELL_BASE + SQ_TAIL, 4, 1);
    let (mut head, mut phase) = (0, 1);
    assert_eq!(h.reap_cqe(IO_CQ1_GPA, 1, &mut head, &mut phase, QUEUE), (9, 0, NVME_SUCCESS));
    assert_eq!(configure(&mut h, EVENTS, DOORBELLS), NVME_SUCCESS);
}

#[test]
fn no_command_is_lost_whenever_it_comes() {
    const ROUNDS: u32 = 30_000;
    let mut driver = Driver::new(true);
    let mut given = 0;
    for round in 0..ROUNDS {
        // From right after the last one until long after the thread has gone to sleep.
        let end = Instant::now() + Duration::from_nanos(u64::from(round.wrapping_mul(7919) % 80_000));
        while Instant::now() < end {
            spin_loop();
        }
        // All sizes the queue has room for, in one go or in two.
        let count = (round % u32::from(QUEUE - 1)) as u16 + 1;
        let first = if round % 2 == 0 { count } else { count.div_ceil(2) };
        driver.give(first);
        if count > first {
            driver.give(count - first);
        }
        driver.take(count);
        given += u32::from(count);
    }
    assert_eq!(driver.written(), given);
    assert!(driver.tail_writes > 0 && driver.tail_writes < ROUNDS, "{}", driver.tail_writes);
    assert_eq!(driver.head_writes, 0, "it was asked to say what it took, and nobody waited for that");
}

#[test]
fn a_controller_without_room_for_completions_hears_when_the_driver_takes_some() {
    let mut driver = Driver::new(true);
    for round in 1..=300 {
        let room = QUEUE - 1;
        driver.give(room);
        soon("the writes did not end", || driver.written() == round * u32::from(QUEUE + 1) - 2);
        // These go beyond what the driver has room for, as it has not taken anything yet.
        driver.give(2);
        driver.take(room);
        driver.take(2);
    }
}

#[test]
fn a_line_interrupt_goes_when_the_driver_has_taken_everything() {
    let mut driver = Driver::new(false);
    for round in 1..=200 {
        driver.give(4);
        soon("the writes did not end", || driver.written() == 4 * round);
        // In two steps, with nothing new in between.
        driver.take(1);
        driver.take(3);
        // The controller may raise it a last time after the driver looked, and takes that back by itself.
        thread::sleep(Duration::from_micros(200));
        let last = driver.h.irq.take_events().pop();
        assert!(!matches!(last, Some(IrqEvent::Spi { level: true, .. })), "the line stays up");
    }
    assert!(driver.head_writes > 0);
}

#[test]
fn a_pause_does_not_miss_a_write_that_the_guest_was_stopped_at() {
    let mut driver = Driver::new(true);
    for nth in 1..=60 {
        let has_to_tell = driver.offer(1);
        driver.h.nvme.sync(SOON).unwrap();
        assert_eq!(driver.disk.flushes.lock().unwrap().last(), Some(&nth));
        // It runs again, and does what it was about to.
        if has_to_tell {
            driver.tell();
        }
        driver.take(1);
        driver.h.nvme.sync(SOON).unwrap();
    }
}

#[test]
fn a_pause_a_reset_and_the_end_of_a_queue_come_while_the_thread_looks() {
    let mut driver = Driver::new(true);
    for round in 1..=400 {
        driver.give(1);
        driver.take(1);
        let asked = Instant::now();
        match round % 4 {
            0 => driver.h.nvme.sync(SOON).unwrap(),
            1 => {
                for opcode in [ADM_DELETE_IO_SQ, ADM_DELETE_IO_CQ] {
                    assert_eq!(driver.h.submit_admin(opcode, 0, 0, 0, 1, 0, 0, 0).1, NVME_SUCCESS);
                }
                driver.new_queues();
            }
            2 => {
                driver.h.reg_write(REG_CC, 4, 0);
                driver.set_up();
            }
            _ => {}
        }
        assert!(asked.elapsed() < SOON);
    }
    driver.give(1);
    driver.take(1);
    assert!(driver.h.nvme.shutdown());
}

#[test]
fn a_place_that_a_queue_does_not_have_is_none() {
    let mut driver = Driver::new(true);
    for nonsense in [QUEUE.into(), 0xffff, 0x1_0003, u32::MAX] {
        driver.give(1);
        driver.take(1);
        let written = driver.written();
        for doorbell in [SQ_TAIL, CQ_HEAD] {
            driver.h.mem.write_u32_le(DOORBELLS + doorbell, nonsense).unwrap();
            driver.h.reg_write(REG_DOORBELL_BASE + doorbell, 4, 3);
        }
        driver.h.nvme.sync(SOON).unwrap();
        assert_eq!(driver.written(), written);
        // And it takes the next one that is right.
        driver.h.mem.write_u32_le(DOORBELLS + CQ_HEAD, driver.head.into()).unwrap();
    }
    driver.give(3);
    driver.take(3);
}

/// Set when it goes, also with a check that fails, or whoever goes by it would go on for good.
struct Ends<'a>(&'a AtomicBool);

impl Drop for Ends<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

#[test]
fn a_guest_that_never_stops_changing_them_does_not_keep_a_queue_from_ending() {
    let mut driver = Driver::new(true);
    for slot in 0..QUEUE {
        driver.h.write_sqe(IO_SQ1_GPA, slot, IO_WRITE, slot, 1, WR_DATA_BASE, 0, 0, 0, 7, 0);
    }
    for round in 0..20 {
        let done = AtomicBool::new(false);
        thread::scope(|scope| {
            let _ends = Ends(&done);
            let (mem, bus, done) = (Arc::clone(&driver.h.mem), Arc::clone(&driver.h.bus), &done);
            let registers = bus.mapped_bar_ipa(driver.h.bdf, 0).unwrap() + REG_DOORBELL_BASE;
            scope.spawn(move || {
                let mut value = 1u32;
                while !done.load(Ordering::Acquire) {
                    value = value.wrapping_mul(0x9e37_79b9).wrapping_add(0x7f4a_7c15);
                    // Mostly places the queue has.
                    let limit = if value >> 28 == 0 { u32::MAX } else { QUEUE.into() };
                    mem.write_u32_le(DOORBELLS + SQ_TAIL, (value >> 8) % limit).unwrap();
                    mem.write_u32_le(DOORBELLS + CQ_HEAD, (value >> 16) % limit).unwrap();
                    // And now and then it tells the controller, whether that wants to hear of it or not.
                    match value >> 20 & 0xff {
                        0 => bus.mmio_write(registers + SQ_TAIL, 4, 0),
                        1 => bus.mmio_write(registers + CQ_HEAD, 4, 0),
                        _ => {}
                    }
                }
            });
            let before = driver.written();
            until("the queue does nothing", || driver.written() > before + 100);
            let asked = Instant::now();
            if round % 2 == 0 {
                driver.h.reg_write(REG_CC, 4, 0);
                assert!(driver.h.bus.wait_quiet(SOON).is_ok());
            } else {
                assert_eq!(driver.h.submit_admin(ADM_DELETE_IO_SQ, 0, 0, 0, 1, 0, 0, 0).1, NVME_SUCCESS);
            }
            assert!(asked.elapsed() < SOON);
        });
        driver.h.reg_write(REG_CC, 4, 0);
        driver.set_up();
        driver.give(2);
        driver.take(2);
    }
}
