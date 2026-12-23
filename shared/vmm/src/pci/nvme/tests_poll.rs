// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Opt-in NVMe `SqWake` tail polling and `NvmeStats` gating/histogram tests.

use std::sync::Barrier;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::Duration;

use super::regs::*;
use super::tests::*;
use super::tests_perf::create_io_q1;
use super::wake::{SqWake, parse_poll_us};
use crate::layout::MSI_INTID_BASE;
use crate::storage::look::Look;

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
            tx.send(wake.wait_for_work(0, &mut Look::default())).unwrap();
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
