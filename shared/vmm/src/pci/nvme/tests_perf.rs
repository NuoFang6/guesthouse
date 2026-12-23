// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Wave 4 storage performance & concurrency verification tests for NVMe (`PERF-01`, `PERF-05`,
//! `PERF-12`, `PERF-15`): parallel single-SQ execution, flush linearizability without read
//! head-of-line blocking, MSI-X interrupt coalescing (`THR`/`CD`), DSM range coalescing,
//! 4 KiB namespace geometry, VWC write-through, SQHD monotonicity, and clean reset/delete drain.

use std::io;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering, fence};
use std::sync::{Arc, Barrier, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use super::io::coalesce_lba_ranges;
use super::queues::{SqWake, parse_poll_us};
use super::regs::*;
use super::tests::*;
use crate::gic::IrqEvent;
use crate::layout::MSI_INTID_BASE;
use crate::virtio::blk::BlockBackend;
use crate::virtio::blk::pool::IO_POOL_THREADS;

pub(super) fn create_io_q1(h: &mut NvmeTestHarness, entries: u16) {
    let qsize = entries - 1;
    let (_, st) = h.submit_admin(
        ADM_CREATE_IO_CQ,
        0,
        IO_CQ1_GPA,
        0,
        1 | (u32::from(qsize) << 16),
        0x3 | (1 << 16),
        0,
        0,
    );
    assert_eq!(st, NVME_SUCCESS);
    let (_, st) = h.submit_admin(
        ADM_CREATE_IO_SQ,
        0,
        IO_SQ1_GPA,
        0,
        1 | (u32::from(qsize) << 16),
        0x1 | (1 << 16),
        0,
        0,
    );
    assert_eq!(st, NVME_SUCCESS);
}

#[test]
fn poll_us_is_off_by_default_and_capped() {
    for (value, ns) in [
        (None, 0),
        (Some("0"), 0),
        (Some("50"), 50_000),
        (Some("200"), 200_000),
        (Some("999"), 200_000),
        (Some("abc"), 0),
    ] {
        assert_eq!(parse_poll_us(value), ns, "{value:?}");
    }
}

#[test]
fn sq_wake_polls_tail_without_a_condvar_notification() {
    // Allow scheduler slack beyond the production cap. A missed poll would
    // block until request_stop because the tail store deliberately skips kick.
    let wake = SqWake::with_poll_ns(1_000_000_000);
    let ready = Barrier::new(2);
    let (tx, rx) = std::sync::mpsc::channel();
    thread::scope(|scope| {
        scope.spawn(|| {
            ready.wait();
            tx.send(wake.wait_for_work(0)).unwrap();
        });
        ready.wait();
        thread::sleep(Duration::from_millis(1));
        wake.tail.store(3, Ordering::Release);
        let result = rx.recv_timeout(Duration::from_millis(500));
        wake.request_stop();
        assert_eq!(result.unwrap(), Some(3));
        assert_eq!(wake.poll_skip.load(Ordering::Relaxed), 0);
    });
}

#[test]
fn sq_wake_poll_miss_skips_sixteen_waits_then_retries() {
    let off = SqWake::with_poll_ns(0);
    off.kick(1);
    assert_eq!(off.poll_tail(0), None);
    assert_eq!(off.poll_skip.load(Ordering::Relaxed), 0);

    let wake = SqWake::with_poll_ns(1);
    assert_eq!(wake.poll_tail(0), None);
    assert_eq!(wake.poll_skip.load(Ordering::Relaxed), 16);
    wake.kick(1);
    for remaining in (0..16).rev() {
        assert_eq!(wake.poll_tail(0), None);
        assert_eq!(wake.poll_skip.load(Ordering::Relaxed), remaining);
    }
    assert_eq!(wake.poll_tail(0), Some(1));
    assert_eq!(wake.poll_skip.load(Ordering::Relaxed), 0);
}

#[test]
fn sq_wake_stop_interrupts_poll_without_backoff() {
    let wake = SqWake::with_poll_ns(1_000_000_000);
    thread::scope(|scope| {
        scope.spawn(|| {
            thread::sleep(Duration::from_millis(1));
            wake.request_stop();
        });
        assert_eq!(wake.poll_tail(0), None);
        assert!(wake.is_stopped());
        assert_eq!(wake.poll_skip.load(Ordering::Relaxed), 0);
    });
}

#[test]
fn nvme_depth_buckets_are_opt_in_and_include_both_endpoints() {
    for (stats, enabled) in [(NvmeStats::disabled(), false), (NvmeStats::new(), true)] {
        for depth in 1..=10 {
            stats.record_unreaped(depth);
        }
        for depth in [1, 1, 2, 3, 4, 7, 8, u16::MAX] {
            stats.record_sq_avail(depth);
        }
        let unreaped = stats.unreaped_cq.each_ref().map(|n| n.load(Ordering::Relaxed));
        let avail = stats.sq_avail.each_ref().map(|n| n.load(Ordering::Relaxed));
        assert_eq!(unreaped, if enabled { [1, 2, 4, 3] } else { [0; 4] });
        assert_eq!(avail, if enabled { [2, 2, 2, 2] } else { [0; 4] });
        let expected = if enabled {
            "inline_unreaped[1/2-3/4-7/8+]=1/2/4/3 sq_avail[1/2-3/4-7/8+]=2/2/2/2"
        } else {
            "inline_unreaped[1/2-3/4-7/8+]=0/0/0/0 sq_avail[1/2-3/4-7/8+]=0/0/0/0"
        };
        assert!(stats.summary("test").contains(expected));
    }
}

#[test]
fn disabling_nvme_stats_preserves_io_and_leaves_counters_zero() {
    for (stats, enabled) in [(NvmeStats::disabled(), false), (NvmeStats::new(), true)] {
        let mut h = NvmeTestHarness::with_stats(1, stats);
        h.enable_controller(0);
        // Negotiate one queue pair on INTx, then use MSI-X for queue creation and I/O.
        assert_eq!(
            h.submit_admin(ADM_SET_FEATURES, 0, 0, 0, u32::from(FID_NUMBER_OF_QUEUES), 0, 0, 0),
            (0, NVME_SUCCESS)
        );
        h.enable_msix(&[(0, MSI_INTID_BASE), (1, MSI_INTID_BASE + 1)]);
        create_io_q1(&mut h, 16);

        let (mut tail, mut head, mut phase) = (0, 0, 1);
        let mut submit = |opcode, prp1, prp2, dw12| {
            let cid = tail + 1;
            h.write_sqe(IO_SQ1_GPA, tail, opcode, cid, 1, prp1, prp2, 0, 0, dw12, 0);
            tail += 1;
            h.reg_write(REG_DOORBELL_BASE + 8, 4, u64::from(tail));
            assert_eq!(h.reap_cqe(IO_CQ1_GPA, 1, &mut head, &mut phase, 16), (cid, 0, NVME_SUCCESS));
        };

        // The first write runs inline. FUA and FLUSH always go through the pool.
        let mut total = 0;
        for pages in [1u64, 2, 32] {
            let len = pages * 4096;
            total += len;
            let data = vec![pages as u8; len as usize];
            h.mem.write_bytes(WR_DATA_BASE, &data).unwrap();
            let nlb = (len / 512 - 1) as u32;
            for (opcode, base) in [(IO_WRITE, WR_DATA_BASE), (IO_READ, RD_DATA_BASE)] {
                let prp2 = match pages {
                    1 => 0,
                    2 => base + 4096,
                    _ => {
                        for i in 1..pages {
                            h.mem.write_u64_le(PRP_LIST1_GPA + (i - 1) * 8, base + i * 4096).unwrap();
                        }
                        PRP_LIST1_GPA
                    }
                };
                let fua = if opcode == IO_WRITE && pages == 32 { 1 << 30 } else { 0 };
                submit(opcode, base, prp2, nlb | fua);
            }
            let mut got = vec![0; data.len()];
            h.mem.read_bytes(RD_DATA_BASE, &mut got).unwrap();
            assert_eq!(got, data);
        }
        submit(IO_FLUSH, 0, 0, 0);
        assert!(h.nvme.shutdown()); // Join workers before inspecting dispatch and IRQ counts.
        assert_eq!((h.nvme.rd_bytes(), h.nvme.wr_bytes()), (total, total));

        let s = &h.nvme.core.stats;
        assert_eq!(s.is_enabled(), enabled);
        assert_eq!(s.has_activity(), enabled);
        assert_eq!(s.inflight_ops.load(Ordering::Relaxed), 0);
        // Each command was submitted alone and reaped before the next doorbell.
        let inline = s.inline_dispatches.load(Ordering::Relaxed);
        assert_eq!(s.unreaped_cq.each_ref().map(|n| n.load(Ordering::Relaxed)), [inline, 0, 0, 0]);
        // Never more than one command waits, but a stalled worker's pool batch can take the next
        // one too, so there may be fewer dispatch rounds than the seven commands.
        let samples: u64 = s.sq_avail.iter().map(|n| n.load(Ordering::Relaxed)).sum();
        let rounds = if enabled { 1..=7 } else { 0..=0 };
        assert!(rounds.contains(&samples), "sq_avail samples: {samples}");
        assert_eq!(s.sq_avail[0].load(Ordering::Relaxed), samples);
        for counter in [
            &s.created_sq,
            &s.created_cq,
            &s.fid07_req_nsq,
            &s.fid07_req_ncq,
            &s.fid07_granted_nsq,
            &s.fid07_granted_ncq,
        ] {
            assert_eq!(counter.load(Ordering::Relaxed), u32::from(enabled));
        }
        for counter in [
            &s.fua_writes,
            &s.flush_cmds,
            &s.rd_le4k,
            &s.rd_5k_64k,
            &s.rd_gt64k,
            &s.wr_le4k,
            &s.wr_5k_64k,
            &s.wr_gt64k,
        ] {
            assert_eq!(counter.load(Ordering::Relaxed), u64::from(enabled));
        }
        for counter in
            [&s.intx_irqs, &s.msix_irqs, &s.inline_dispatches, &s.pool_dispatches, &s.peak_inflight_ops]
        {
            assert_eq!(counter.load(Ordering::Relaxed) > 0, enabled);
        }
    }
}

// ---------------------------------------------------------------------------
// 1. PERF-01: True Parallel Single-SQ Execution + QD=1 Zero-Hop Fast Path
// ---------------------------------------------------------------------------

struct BarrierReadBackend {
    barrier: Barrier,
    parallel_reads: AtomicUsize,
    enable_barrier: AtomicBool,
}

impl BarrierReadBackend {
    fn new(parties: usize) -> Self {
        Self {
            barrier: Barrier::new(parties),
            parallel_reads: AtomicUsize::new(0),
            enable_barrier: AtomicBool::new(false),
        }
    }
}

impl BlockBackend for BarrierReadBackend {
    fn capacity_bytes(&self) -> u64 {
        DISK_SIZE
    }
    fn logical_block_size(&self) -> u32 {
        512
    }
    fn physical_block_size(&self) -> u32 {
        4096
    }
    fn discard_granularity(&self) -> u32 {
        4096
    }
    fn writeback(&self) -> bool {
        true
    }
    fn read_only(&self) -> bool {
        false
    }
    fn serial(&self) -> &str {
        "nvme-par0"
    }
    unsafe fn readv(&self, offset: u64, slices: &mut [(*mut u8, usize)]) -> io::Result<()> {
        if self.enable_barrier.load(Ordering::Acquire) {
            self.parallel_reads.fetch_add(1, Ordering::AcqRel);
            // All 4 concurrent reads MUST arrive simultaneously; QD=1 serialization deadlocks here.
            self.barrier.wait();
        }
        let tag = ((offset / 4096) & 0xff) as u8;
        for &(ptr, len) in slices.iter() {
            // SAFETY: caller validated `[ptr, ptr + len)` inside GuestMemory.
            unsafe { core::ptr::write_bytes(ptr, tag, len) };
        }
        Ok(())
    }
    unsafe fn writev(&self, _offset: u64, _slices: &[(*const u8, usize)]) -> io::Result<()> {
        Ok(())
    }
    fn flush(&self) -> io::Result<()> {
        Ok(())
    }
    fn discard(&self, _offset: u64, _len: u64) -> io::Result<()> {
        Ok(())
    }
    fn write_zeroes(&self, _offset: u64, _len: u64, _unmap: bool) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn perf_01_nvme_single_sq_executes_4_reads_in_parallel_and_keeps_qd1_zero_hop() {
    let backend = Arc::new(BarrierReadBackend::new(4));
    let mut h = NvmeTestHarness::with_backend(4, Arc::clone(&backend) as Arc<dyn BlockBackend>);
    h.enable_controller(0);
    h.enable_msix(&[(0, MSI_INTID_BASE), (1, MSI_INTID_BASE + 1)]);
    create_io_q1(&mut h, 64);

    let mut sq_tail = 0u16;
    let mut cq_head = 0u16;
    let mut cq_phase = 1u16;

    // 1. QD=1 single read + write MUST take the zero-hop synchronous fast path (0 pool threads spawned).
    h.write_sqe(IO_SQ1_GPA, sq_tail, IO_READ, 1, 1, RD_DATA_BASE, 0, 8, 0, 7, 0);
    sq_tail = (sq_tail + 1) % 64;
    h.reg_write(REG_DOORBELL_BASE + 8, 4, u64::from(sq_tail));
    assert_eq!(h.reap_cqe(IO_CQ1_GPA, 1, &mut cq_head, &mut cq_phase, 64), (1, 0, NVME_SUCCESS));
    assert_eq!(h.nvme.active_pool_threads(), 0, "QD=1 read must not spawn worker pool");

    h.write_sqe(IO_SQ1_GPA, sq_tail, IO_WRITE, 2, 1, WR_DATA_BASE, 0, 8, 0, 7, 0);
    sq_tail = (sq_tail + 1) % 64;
    h.reg_write(REG_DOORBELL_BASE + 8, 4, u64::from(sq_tail));
    assert_eq!(h.reap_cqe(IO_CQ1_GPA, 1, &mut cq_head, &mut cq_phase, 64), (2, 0, NVME_SUCCESS));
    assert_eq!(h.nvme.active_pool_threads(), 0, "QD=1 write must not spawn worker pool");

    // 2. Submit 4 concurrent reads on a SINGLE SQ behind a 4-party barrier -> proves true parallelism!
    backend.enable_barrier.store(true, Ordering::Release);
    for i in 0..4u32 {
        let lba = (i + 1) * 8;
        let dst = RD_DATA_BASE + u64::from(i) * 4096;
        h.write_sqe(IO_SQ1_GPA, sq_tail, IO_READ, 10 + i as u16, 1, dst, 0, lba, 0, 7, 0);
        sq_tail = (sq_tail + 1) % 64;
    }
    h.reg_write(REG_DOORBELL_BASE + 8, 4, u64::from(sq_tail));

    let mut seen = [false; 4];
    for _ in 0..4 {
        let (cid, _, status) = h.reap_cqe(IO_CQ1_GPA, 1, &mut cq_head, &mut cq_phase, 64);
        assert_eq!(status, NVME_SUCCESS);
        let idx = usize::from(cid - 10);
        assert!(!seen[idx]);
        seen[idx] = true;
    }
    assert!(seen.iter().all(|&s| s));
    assert_eq!(backend.parallel_reads.load(Ordering::Acquire), 4);
    assert_eq!(h.nvme.active_pool_threads(), IO_POOL_THREADS);

    for i in 0..4u32 {
        let mut buf = [0u8; 4096];
        h.mem.read_bytes(RD_DATA_BASE + u64::from(i) * 4096, &mut buf).unwrap();
        assert!(buf.iter().all(|&b| b == (i + 1) as u8));
    }

    // 3. Clean queue delete + reset drains pool and leaves zero leaked Arc references or threads!
    let (cq_ref, wake_ref) = h.nvme.test_queue_refs(1);
    let cq_ref = cq_ref.unwrap();
    let wake_ref = wake_ref.unwrap();
    let (_, st) = h.submit_admin(ADM_DELETE_IO_SQ, 0, 0, 0, 1, 0, 0, 0);
    assert_eq!(st, NVME_SUCCESS);
    assert_eq!(Arc::strong_count(&wake_ref), 1, "SqWake leaked after parallel I/O SQ deletion");
    drop(wake_ref);
    let (_, st) = h.submit_admin(ADM_DELETE_IO_CQ, 0, 0, 0, 1, 0, 0, 0);
    assert_eq!(st, NVME_SUCCESS);
    assert_eq!(Arc::strong_count(&cq_ref), 1, "CompletionQueue leaked after parallel I/O CQ deletion");
    drop(cq_ref);

    // Controller reset joins all pool workers and allows clean re-enable + subsequent parallel I/O.
    h.reg_write(REG_CC, 4, 0);
    assert_eq!(h.nvme.active_pool_threads(), 0, "pool worker threads leaked after controller reset");
    h.nvme.shutdown();
}

// ---------------------------------------------------------------------------
// 2. PERF-01: Flush Linearizability & Zero Read Head-of-Line Blocking + SQHD Monotonicity
// ---------------------------------------------------------------------------

struct FlushLinearizabilityBackend {
    writes_completed: AtomicU32,
    writes_seen_at_flush: AtomicU32,
    flush_entered: AtomicBool,
    release_flush: Mutex<bool>,
    release_cv: Condvar,
    reads_during_flush: AtomicU32,
}

impl FlushLinearizabilityBackend {
    fn new() -> Self {
        Self {
            writes_completed: AtomicU32::new(0),
            writes_seen_at_flush: AtomicU32::new(0),
            flush_entered: AtomicBool::new(false),
            release_flush: Mutex::new(false),
            release_cv: Condvar::new(),
            reads_during_flush: AtomicU32::new(0),
        }
    }

    fn unblock_flush(&self) {
        let mut g = self.release_flush.lock().unwrap();
        *g = true;
        self.release_cv.notify_all();
    }
}

impl BlockBackend for FlushLinearizabilityBackend {
    fn capacity_bytes(&self) -> u64 {
        DISK_SIZE
    }
    fn logical_block_size(&self) -> u32 {
        512
    }
    fn physical_block_size(&self) -> u32 {
        4096
    }
    fn discard_granularity(&self) -> u32 {
        4096
    }
    fn writeback(&self) -> bool {
        true
    }
    fn read_only(&self) -> bool {
        false
    }
    fn serial(&self) -> &str {
        "nvme-flin0"
    }
    unsafe fn readv(&self, _offset: u64, slices: &mut [(*mut u8, usize)]) -> io::Result<()> {
        if self.flush_entered.load(Ordering::Acquire) {
            self.reads_during_flush.fetch_add(1, Ordering::AcqRel);
        }
        for &(ptr, len) in slices.iter() {
            // SAFETY: caller validated `[ptr, ptr + len)` inside GuestMemory.
            unsafe { core::ptr::write_bytes(ptr, 0x77, len) };
        }
        Ok(())
    }
    unsafe fn writev(&self, _offset: u64, _slices: &[(*const u8, usize)]) -> io::Result<()> {
        // Delay writes slightly so FLUSH is guaranteed to race against in-flight writes.
        thread::sleep(Duration::from_millis(15));
        self.writes_completed.fetch_add(1, Ordering::Release);
        Ok(())
    }
    fn flush(&self) -> io::Result<()> {
        // Record how many prior writes finished `writev` BEFORE flush started.
        let done = self.writes_completed.load(Ordering::Acquire);
        self.writes_seen_at_flush.store(done, Ordering::Release);
        self.flush_entered.store(true, Ordering::Release);

        // Hold flush open until test confirms concurrent reads completed past it!
        let mut g = self.release_flush.lock().unwrap();
        while !*g {
            g = self.release_cv.wait(g).unwrap();
        }
        Ok(())
    }
    fn discard(&self, _offset: u64, _len: u64) -> io::Result<()> {
        Ok(())
    }
    fn write_zeroes(&self, _offset: u64, _len: u64, _unmap: bool) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn perf_01_nvme_flush_waits_for_prior_writes_without_blocking_concurrent_reads() {
    let backend = Arc::new(FlushLinearizabilityBackend::new());
    let mut h = NvmeTestHarness::with_backend(4, Arc::clone(&backend) as Arc<dyn BlockBackend>);
    h.enable_controller(0);
    h.enable_msix(&[(0, MSI_INTID_BASE), (1, MSI_INTID_BASE + 1)]);
    create_io_q1(&mut h, 64);

    let mut sq_tail = 0u16;
    let mut cq_head = 0u16;
    let mut cq_phase = 1u16;

    // Enqueue 3 writes followed by 1 FLUSH in a single doorbell on SQ 1!
    for i in 0..3u32 {
        let buf = WR_DATA_BASE + u64::from(i) * 4096;
        h.write_sqe(IO_SQ1_GPA, sq_tail, IO_WRITE, 100 + i as u16, 1, buf, 0, i * 8, 0, 7, 0);
        sq_tail = (sq_tail + 1) % 64;
    }
    h.write_sqe(IO_SQ1_GPA, sq_tail, IO_FLUSH, 200, 1, 0, 0, 0, 0, 0, 0);
    sq_tail = (sq_tail + 1) % 64;
    h.reg_write(REG_DOORBELL_BASE + 8, 4, u64::from(sq_tail));

    // Wait until FLUSH enters `backend.flush()` (which can only happen AFTER all 3 prior writes!).
    let deadline = Instant::now() + Duration::from_secs(3);
    while !backend.flush_entered.load(Ordering::Acquire) {
        assert!(Instant::now() < deadline, "timed out waiting for FLUSH to start");
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(
        backend.writes_seen_at_flush.load(Ordering::Acquire),
        3,
        "FLUSH must wait for all 3 prior writes to finish `writev` before invoking `backend.flush()`"
    );

    // While FLUSH is STILL BLOCKED inside `backend.flush()`, submit 4 reads on the SAME SQ 1!
    for i in 0..4u32 {
        let dst = RD_DATA_BASE + u64::from(i) * 4096;
        h.write_sqe(IO_SQ1_GPA, sq_tail, IO_READ, 300 + i as u16, 1, dst, 0, i * 8, 0, 7, 0);
        sq_tail = (sq_tail + 1) % 64;
    }
    h.reg_write(REG_DOORBELL_BASE + 8, 4, u64::from(sq_tail));

    // Reap all 3 writes + all 4 reads BEFORE unblocking FLUSH, checking SQHD monotonicity too!
    let mut reaped_writes = 0u32;
    let mut reaped_reads = 0u32;
    let mut prev_sqhd = 0u16;
    for _ in 0..7 {
        let entry_gpa = IO_CQ1_GPA + u64::from(cq_head) * 16;
        let (cid, _, status) = h.reap_cqe(IO_CQ1_GPA, 1, &mut cq_head, &mut cq_phase, 64);
        assert_eq!(status, NVME_SUCCESS);
        let dw2 = h.mem.read_u32_le(entry_gpa + 8).unwrap();
        let sqhd = (dw2 & 0xffff) as u16;
        assert!(sqhd >= prev_sqhd, "SQHD went backwards: {prev_sqhd} -> {sqhd}");
        prev_sqhd = sqhd;
        if (100..103).contains(&cid) {
            reaped_writes += 1;
        } else if (300..304).contains(&cid) {
            reaped_reads += 1;
        } else {
            panic!("unexpected CID {cid} completed while FLUSH is blocked");
        }
    }
    assert_eq!(reaped_writes, 3);
    assert_eq!(reaped_reads, 4);
    assert_eq!(backend.reads_during_flush.load(Ordering::Acquire), 4);

    // Now release the blocked FLUSH and verify its CQE arrives with NVME_SUCCESS!
    backend.unblock_flush();
    let (cid, _, status) = h.reap_cqe(IO_CQ1_GPA, 1, &mut cq_head, &mut cq_phase, 64);
    assert_eq!((cid, status), (200, NVME_SUCCESS));

    h.nvme.shutdown();
}

#[test]
#[cfg(target_os = "linux")]
fn the_end_of_the_machine_waits_for_a_slow_disk_and_not_for_a_dead_one() {
    let backend = Arc::new(FlushLinearizabilityBackend::new());
    let mut h = NvmeTestHarness::with_backend(4, Arc::clone(&backend) as Arc<dyn BlockBackend>);
    h.enable_controller(0);
    create_io_q1(&mut h, 64);
    h.write_sqe(IO_SQ1_GPA, 0, IO_FLUSH, 200, 1, 0, 0, 0, 0, 0, 0);
    h.reg_write(REG_DOORBELL_BASE + 8, 4, 1);
    let deadline = Instant::now() + Duration::from_secs(3);
    while !backend.flush_entered.load(Ordering::Acquire) {
        assert!(Instant::now() < deadline, "the disk was not asked");
        thread::sleep(Duration::from_millis(1));
    }
    let nvme = Arc::clone(&h.nvme);
    crate::storage::last_saves::tests::a_dead_disk_is_given_up_and_a_slow_one_is_saved(
        move || nvme.shutdown(),
        || backend.unblock_flush(),
    );
}

// ---------------------------------------------------------------------------
// 3. PERF-05: NVMe Interrupt Coalescing (`THR`, `CD`, QD1 Immediate)
// ---------------------------------------------------------------------------

struct SlowPacedBackend;

impl BlockBackend for SlowPacedBackend {
    fn capacity_bytes(&self) -> u64 {
        DISK_SIZE
    }
    fn logical_block_size(&self) -> u32 {
        512
    }
    fn physical_block_size(&self) -> u32 {
        4096
    }
    fn discard_granularity(&self) -> u32 {
        4096
    }
    fn writeback(&self) -> bool {
        true
    }
    fn read_only(&self) -> bool {
        false
    }
    fn serial(&self) -> &str {
        "nvme-coal0"
    }
    unsafe fn readv(&self, _offset: u64, _slices: &mut [(*mut u8, usize)]) -> io::Result<()> {
        thread::sleep(Duration::from_millis(2));
        Ok(())
    }
    unsafe fn writev(&self, _offset: u64, _slices: &[(*const u8, usize)]) -> io::Result<()> {
        Ok(())
    }
    fn flush(&self) -> io::Result<()> {
        Ok(())
    }
    fn discard(&self, _offset: u64, _len: u64) -> io::Result<()> {
        Ok(())
    }
    fn write_zeroes(&self, _offset: u64, _len: u64, _unmap: bool) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn perf_05_nvme_int_coalescing_thr_and_cd_control_msix_while_qd1_is_immediate() {
    let backend = Arc::new(SlowPacedBackend);
    let mut h = NvmeTestHarness::with_backend(4, backend);
    h.enable_controller(0);
    h.enable_msix(&[(0, MSI_INTID_BASE), (1, MSI_INTID_BASE + 1)]);
    create_io_q1(&mut h, 64);

    let mut sq_tail = 0u16;
    let mut cq_head = 0u16;
    let mut cq_phase = 1u16;
    let count_vec1_msis = |events: Vec<IrqEvent>| -> usize {
        events
            .into_iter()
            .filter(|e| matches!(e, IrqEvent::Msi { intid, .. } if *intid == MSI_INTID_BASE + 1))
            .count()
    };

    // The device posts a CQE before it raises its MSI-X, so the last interrupt can trail the reap.
    let wait_vec1_msis = |irq: &crate::gic::FakeIrqSink, expected: usize| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut seen = count_vec1_msis(irq.take_events());
        while seen < expected && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(1));
            seen += count_vec1_msis(irq.take_events());
        }
        seen
    };

    // 1. Configure FID 0x08 with THR=7 (8 CQEs per MSI-X), TIME=0, vector 1 CD=0.
    let (_, st) = h.submit_admin(ADM_SET_FEATURES, 0, 0, 0, u32::from(FID_INTERRUPT_COALESCING), 7, 0, 0);
    assert_eq!(st, NVME_SUCCESS);
    let (_, st) = h.submit_admin(ADM_SET_FEATURES, 0, 0, 0, u32::from(FID_INTERRUPT_VECTOR_CONF), 1, 0, 0);
    assert_eq!(st, NVME_SUCCESS);
    let _ = h.irq.take_events();

    // Submit 16 concurrent reads on SQ 1 -> coalesced to <= 3 MSI-X events instead of 16!
    for i in 0..16u16 {
        h.write_sqe(IO_SQ1_GPA, sq_tail, IO_READ, 1 + i, 1, RD_DATA_BASE, 0, 0, 0, 0, 0);
        sq_tail = (sq_tail + 1) % 64;
    }
    h.reg_write(REG_DOORBELL_BASE + 8, 4, u64::from(sq_tail));
    for _ in 0..16 {
        let (_, _, status) = h.reap_cqe(IO_CQ1_GPA, 1, &mut cq_head, &mut cq_phase, 64);
        assert_eq!(status, NVME_SUCCESS);
    }
    let coalesced_irqs = count_vec1_msis(h.irq.take_events());
    assert!(
        (1..=4).contains(&coalesced_irqs),
        "expected strong MSI-X coalescing with THR=7 (got {coalesced_irqs} IRQs for 16 reads)"
    );

    // 2. Even with THR=15 and CD=0, a QD=1 single read (`in_flight == 0`) MUST fire immediately!
    let (_, st) = h.submit_admin(ADM_SET_FEATURES, 0, 0, 0, u32::from(FID_INTERRUPT_COALESCING), 15, 0, 0);
    assert_eq!(st, NVME_SUCCESS);
    let _ = h.irq.take_events();

    h.write_sqe(IO_SQ1_GPA, sq_tail, IO_READ, 100, 1, RD_DATA_BASE, 0, 0, 0, 0, 0);
    sq_tail = (sq_tail + 1) % 64;
    h.reg_write(REG_DOORBELL_BASE + 8, 4, u64::from(sq_tail));
    assert_eq!(h.reap_cqe(IO_CQ1_GPA, 1, &mut cq_head, &mut cq_phase, 64), (100, 0, NVME_SUCCESS));
    assert_eq!(wait_vec1_msis(&h.irq, 1), 1, "QD=1 read must fire MSI-X immediately");

    // 3. Set CD=1 on vector 1 -> disables coalescing -> 16 reads produce all 16 MSI-X interrupts!
    let (_, st) =
        h.submit_admin(ADM_SET_FEATURES, 0, 0, 0, u32::from(FID_INTERRUPT_VECTOR_CONF), (1 << 16) | 1, 0, 0);
    assert_eq!(st, NVME_SUCCESS);
    let _ = h.irq.take_events();

    for i in 0..16u16 {
        h.write_sqe(IO_SQ1_GPA, sq_tail, IO_READ, 200 + i, 1, RD_DATA_BASE, 0, 0, 0, 0, 0);
        sq_tail = (sq_tail + 1) % 64;
    }
    h.reg_write(REG_DOORBELL_BASE + 8, 4, u64::from(sq_tail));
    for _ in 0..16 {
        let (_, _, status) = h.reap_cqe(IO_CQ1_GPA, 1, &mut cq_head, &mut cq_phase, 64);
        assert_eq!(status, NVME_SUCCESS);
    }
    let uncoalesced_irqs = wait_vec1_msis(&h.irq, 16);
    assert_eq!(uncoalesced_irqs, 16, "CD=1 must disable coalescing and deliver one MSI-X per completion");

    h.nvme.shutdown();
}

// ---------------------------------------------------------------------------
// 4. PERF-15: DSM Range Coalescing, 4 KiB Geometry, and VWC Enforcement
// ---------------------------------------------------------------------------

struct RecordingBackend {
    writeback: bool,
    discards: Mutex<Vec<(u64, u64)>>,
    flushes: AtomicU32,
}

impl RecordingBackend {
    fn new(writeback: bool) -> Self {
        Self { writeback, discards: Mutex::new(Vec::new()), flushes: AtomicU32::new(0) }
    }
}

impl BlockBackend for RecordingBackend {
    fn capacity_bytes(&self) -> u64 {
        DISK_SIZE
    }
    fn logical_block_size(&self) -> u32 {
        512
    }
    fn physical_block_size(&self) -> u32 {
        4096
    }
    fn discard_granularity(&self) -> u32 {
        4096
    }
    fn writeback(&self) -> bool {
        self.writeback
    }
    fn read_only(&self) -> bool {
        false
    }
    fn serial(&self) -> &str {
        "nvme-dsm0"
    }
    unsafe fn readv(&self, _offset: u64, _slices: &mut [(*mut u8, usize)]) -> io::Result<()> {
        Ok(())
    }
    unsafe fn writev(&self, _offset: u64, _slices: &[(*const u8, usize)]) -> io::Result<()> {
        Ok(())
    }
    fn flush(&self) -> io::Result<()> {
        self.flushes.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }
    fn discard(&self, offset: u64, len: u64) -> io::Result<()> {
        self.discards.lock().unwrap().push((offset, len));
        Ok(())
    }
    fn write_zeroes(&self, _offset: u64, _len: u64, _unmap: bool) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn perf_15_nvme_dsm_coalescing_4k_geometry_and_vwc_feature() {
    // Pure unit check of `coalesce_lba_ranges`.
    let mut intervals = [(24, 32), (8, 16), (16, 24), (100, 108), (104, 120), (8, 12)];
    let n = coalesce_lba_ranges(&mut intervals);
    assert_eq!(&intervals[..n], &[(8, 32), (100, 120)]);

    // Full NVMe controller test with recording writeback backend.
    let backend = Arc::new(RecordingBackend::new(true));
    let mut h = NvmeTestHarness::with_backend(4, Arc::clone(&backend) as Arc<dyn BlockBackend>);
    h.enable_controller(0);
    h.enable_msix(&[(0, MSI_INTID_BASE), (1, MSI_INTID_BASE + 1)]);

    // 1. Verify Identify Namespace 4 KiB geometry (NSFEAT OPTPERF, DLFEAT=0x08, NPWG/NPWA/NPDG/NPDA/NOWS=7).
    let (_, st) = h.submit_admin(ADM_IDENTIFY, 1, IDENT_BUF_GPA, 0, u32::from(CNS_IDENTIFY_NS), 0, 0, 0);
    assert_eq!(st, NVME_SUCCESS);
    let mut id_ns = [0u8; 4096];
    h.mem.read_bytes(IDENT_BUF_GPA, &mut id_ns).unwrap();
    assert_eq!(id_ns[24] & (1 << 4), 1 << 4, "NSFEAT OPTPERF bit must be set");
    assert_eq!(
        id_ns[33], 0x08,
        "DLFEAT must advertise Write Zeroes DEAC (bit 3) without deterministic-zero DSM"
    );
    for off in [64usize, 66, 68, 70, 72] {
        assert_eq!(
            u16::from_le_bytes(id_ns[off..off + 2].try_into().unwrap()),
            7,
            "4 KiB geometry field at offset {off} must be 7 (8 x 512B, 0-based)"
        );
    }

    // 2. Submit a single DSM Deallocate command with 6 unsorted/adjacent/overlapping ranges ->
    //    must coalesce into exactly 2 `backend.discard` calls!
    create_io_q1(&mut h, 64);
    let dsm_ranges: &[(u64, u32)] = &[
        (24, 8),   // [24, 32)
        (8, 8),    // [8, 16)
        (16, 8),   // [16, 24) -> merges with [8,16) and [24,32) => [8, 32)
        (100, 8),  // [100, 108)
        (104, 16), // [104, 120) -> overlaps [100, 108) => [100, 120)
        (200, 0),  // empty -> ignored
    ];
    let mut raw = [0u8; 6 * 16];
    for (i, &(slba, nlb)) in dsm_ranges.iter().enumerate() {
        raw[i * 16 + 4..i * 16 + 8].copy_from_slice(&nlb.to_le_bytes());
        raw[i * 16 + 8..i * 16 + 16].copy_from_slice(&slba.to_le_bytes());
    }
    h.mem.write_bytes(DSM_BUF_GPA, &raw).unwrap();

    let mut sq_tail = 0u16;
    let mut cq_head = 0u16;
    let mut cq_phase = 1u16;
    h.write_sqe(
        IO_SQ1_GPA,
        sq_tail,
        IO_DATASET_MANAGEMENT,
        1,
        1,
        DSM_BUF_GPA,
        0,
        (dsm_ranges.len() as u32) - 1,
        1 << 2,
        0,
        0,
    );
    sq_tail = (sq_tail + 1) % 64;
    h.reg_write(REG_DOORBELL_BASE + 8, 4, u64::from(sq_tail));
    assert_eq!(h.reap_cqe(IO_CQ1_GPA, 1, &mut cq_head, &mut cq_phase, 64), (1, 0, NVME_SUCCESS));
    assert_eq!(*backend.discards.lock().unwrap(), vec![(8 * 512, 24 * 512), (100 * 512, 20 * 512)]);

    // 3. Honor VWC: with VWC=1 (default), normal IO_WRITE does NOT flush.
    //    After SET_FEATURES(VWC=0), disabling VWC flushes once AND every subsequent IO_WRITE flushes!
    let flushes_before = backend.flushes.load(Ordering::Acquire);
    h.write_sqe(IO_SQ1_GPA, sq_tail, IO_WRITE, 2, 1, WR_DATA_BASE, 0, 0, 0, 7, 0);
    sq_tail = (sq_tail + 1) % 64;
    h.reg_write(REG_DOORBELL_BASE + 8, 4, u64::from(sq_tail));
    assert_eq!(h.reap_cqe(IO_CQ1_GPA, 1, &mut cq_head, &mut cq_phase, 64), (2, 0, NVME_SUCCESS));
    assert_eq!(backend.flushes.load(Ordering::Acquire), flushes_before);

    let (_, st) = h.submit_admin(ADM_SET_FEATURES, 0, 0, 0, u32::from(FID_VOLATILE_WRITE_CACHE), 0, 0, 0);
    assert_eq!(st, NVME_SUCCESS);
    assert_eq!(backend.flushes.load(Ordering::Acquire), flushes_before + 1);

    h.write_sqe(IO_SQ1_GPA, sq_tail, IO_WRITE, 3, 1, WR_DATA_BASE, 0, 8, 0, 7, 0);
    sq_tail = (sq_tail + 1) % 64;
    h.reg_write(REG_DOORBELL_BASE + 8, 4, u64::from(sq_tail));
    assert_eq!(h.reap_cqe(IO_CQ1_GPA, 1, &mut cq_head, &mut cq_phase, 64), (3, 0, NVME_SUCCESS));
    assert_eq!(
        backend.flushes.load(Ordering::Acquire),
        flushes_before + 2,
        "IO_WRITE with VWC disabled must write-through via backend.flush()"
    );
    h.nvme.shutdown();

    // 4. Non-writeback backend (`BlockFlushMode::None`) must advertise VWC=0 in Identify Controller.
    let no_vwc_backend = Arc::new(RecordingBackend::new(false));
    let mut h2 = NvmeTestHarness::with_backend(2, no_vwc_backend);
    h2.enable_controller(0);
    let (_, st) = h2.submit_admin(ADM_IDENTIFY, 0, IDENT_BUF_GPA, 0, u32::from(CNS_IDENTIFY_CTRL), 0, 0, 0);
    assert_eq!(st, NVME_SUCCESS);
    let mut id_ctrl = [0u8; 4096];
    h2.mem.read_bytes(IDENT_BUF_GPA, &mut id_ctrl).unwrap();
    assert_eq!(id_ctrl[525], 0, "VWC bit must be 0 when backend.writeback() == false");
    let (dw0, st) = h2.submit_admin(ADM_GET_FEATURES, 0, 0, 0, u32::from(FID_VOLATILE_WRITE_CACHE), 0, 0, 0);
    assert_eq!((dw0, st), (0, NVME_SUCCESS));
    fence(Ordering::SeqCst);
    h2.nvme.shutdown();
}

struct StaggeredReadBackend {
    state: Mutex<StaggeredState>,
    cv: Condvar,
}

#[derive(Default)]
struct StaggeredState {
    read1_entered: bool,
    read1_release: bool,
    read2_entered: bool,
    overlap_arrived: usize,
    overlap_ok: bool,
}

impl StaggeredReadBackend {
    fn new() -> Self {
        Self { state: Mutex::new(StaggeredState::default()), cv: Condvar::new() }
    }
}

impl BlockBackend for StaggeredReadBackend {
    fn capacity_bytes(&self) -> u64 {
        DISK_SIZE
    }
    fn logical_block_size(&self) -> u32 {
        512
    }
    fn physical_block_size(&self) -> u32 {
        4096
    }
    fn discard_granularity(&self) -> u32 {
        4096
    }
    fn writeback(&self) -> bool {
        true
    }
    fn read_only(&self) -> bool {
        false
    }
    fn serial(&self) -> &str {
        "nvme-stag0"
    }
    unsafe fn readv(&self, offset: u64, slices: &mut [(*mut u8, usize)]) -> io::Result<()> {
        let idx = offset / 4096;
        let deadline = Instant::now() + Duration::from_secs(5);
        if idx == 1 {
            let mut st = self.state.lock().unwrap();
            st.read1_entered = true;
            self.cv.notify_all();
            while !st.read1_release {
                let rem = deadline.saturating_duration_since(Instant::now());
                assert!(!rem.is_zero(), "timed out waiting to release read 1");
                st = self.cv.wait_timeout(st, rem).unwrap().0;
            }
        } else if idx == 2 || idx == 3 {
            let mut st = self.state.lock().unwrap();
            if idx == 2 {
                st.read2_entered = true;
            }
            st.overlap_arrived += 1;
            if st.overlap_arrived == 2 {
                st.overlap_ok = true;
            }
            self.cv.notify_all();
            while st.overlap_arrived < 2 {
                let rem = deadline.saturating_duration_since(Instant::now());
                assert!(!rem.is_zero(), "staggered reads serialized instead of overlapping on pool");
                st = self.cv.wait_timeout(st, rem).unwrap().0;
            }
        }
        for &(ptr, len) in slices.iter() {
            // SAFETY: caller validated `[ptr, ptr + len)` inside GuestMemory.
            unsafe { core::ptr::write_bytes(ptr, idx as u8, len) };
        }
        Ok(())
    }
    unsafe fn writev(&self, _offset: u64, _slices: &[(*const u8, usize)]) -> io::Result<()> {
        Ok(())
    }
    fn flush(&self) -> io::Result<()> {
        Ok(())
    }
    fn discard(&self, _offset: u64, _len: u64) -> io::Result<()> {
        Ok(())
    }
    fn write_zeroes(&self, _offset: u64, _len: u64, _unmap: bool) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn staggered_doorbell_reads_overlap_on_worker_pool() {
    let backend = Arc::new(StaggeredReadBackend::new());
    let mut h = NvmeTestHarness::with_backend(4, Arc::clone(&backend) as Arc<dyn BlockBackend>);
    h.enable_controller(0);
    h.enable_msix(&[(0, MSI_INTID_BASE), (1, MSI_INTID_BASE + 1)]);
    create_io_q1(&mut h, 64);

    let mut sq_tail = 0u16;
    let mut cq_head = 0u16;
    let mut cq_phase = 1u16;

    // Kick read 1 (enters inline fast path and pauses in backend).
    h.write_sqe(IO_SQ1_GPA, sq_tail, IO_READ, 1, 1, RD_DATA_BASE, 0, 8, 0, 7, 0);
    sq_tail += 1;
    h.reg_write(REG_DOORBELL_BASE + 8, 4, u64::from(sq_tail));

    let deadline = Instant::now() + Duration::from_secs(5);
    {
        let mut st = backend.state.lock().unwrap();
        while !st.read1_entered {
            let rem = deadline.saturating_duration_since(Instant::now());
            assert!(!rem.is_zero(), "read 1 never entered backend");
            st = backend.cv.wait_timeout(st, rem).unwrap().0;
        }
        // Kick read 2 while read 1 is still in flight, then release read 1.
        h.write_sqe(IO_SQ1_GPA, sq_tail, IO_READ, 2, 1, RD_DATA_BASE + 4096, 0, 16, 0, 7, 0);
        sq_tail += 1;
        h.reg_write(REG_DOORBELL_BASE + 8, 4, u64::from(sq_tail));
        st.read1_release = true;
        backend.cv.notify_all();

        // Wait until read 2 enters pool worker 1, then kick read 3 so both overlap.
        while !st.read2_entered {
            let rem = deadline.saturating_duration_since(Instant::now());
            assert!(!rem.is_zero(), "read 2 never entered backend");
            st = backend.cv.wait_timeout(st, rem).unwrap().0;
        }
        h.write_sqe(IO_SQ1_GPA, sq_tail, IO_READ, 3, 1, RD_DATA_BASE + 8192, 0, 24, 0, 7, 0);
        sq_tail += 1;
        h.reg_write(REG_DOORBELL_BASE + 8, 4, u64::from(sq_tail));
    }

    let mut seen = [false; 3];
    for _ in 0..3 {
        let (cid, _, status) = h.reap_cqe(IO_CQ1_GPA, 1, &mut cq_head, &mut cq_phase, 64);
        assert_eq!(status, NVME_SUCCESS);
        seen[usize::from(cid - 1)] = true;
    }
    assert!(seen.iter().all(|&s| s));
    assert!(backend.state.lock().unwrap().overlap_ok);
    assert!(h.nvme.core.stats.pool_dispatches.load(Ordering::Relaxed) >= 2);
    assert!(h.nvme.core.stats.peak_inflight_ops.load(Ordering::Relaxed) >= 2);
    h.nvme.shutdown();
}
