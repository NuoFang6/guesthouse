// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Bounded AHCI background worker offloading ATAPI sector reads (`READ(10)` / `READ(12)`) off
//! the vCPU MMIO thread so slow or stalled ISO reads never block vCPU `stop()`, MMIO, or VM
//! teardown.

use std::collections::VecDeque;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

use super::atapi::AsyncReadOutcome;
use super::media::{CdromMedia, OwnedPrdt, PrdtError};
use super::port::{AhciPort, complete_atapi_packet, drain_port_slots};
use super::regs::*;
use crate::mem::GuestMemory;
use crate::pci::msi::MsiState;
use crate::traits::IrqSink;

/// Maximum queued async ATAPI sector reads in the bounded worker queue.
const MAX_PENDING_JOBS: usize = 64;

/// Offloaded ATAPI sector read executed on the AHCI worker thread without holding `HbaState`.
pub(super) struct AsyncReadJob {
    pub(super) port_idx: usize,
    pub(super) slot: u32,
    pub(super) io_gen: u64,
    pub(super) hdr_gpa: u64,
    pub(super) is_dma: bool,
    pub(super) media: Arc<CdromMedia>,
    pub(super) byte_offset: u64,
    pub(super) target_bytes: usize,
    pub(super) prdt: OwnedPrdt,
}

/// Mutable HBA + per-port register state protected by [`AhciShared::state`].
pub(super) struct HbaState {
    pub(super) ghc: u32,
    pub(super) is: u32,
    pub(super) ports: Vec<AhciPort>,
    pub(super) intx_asserted: bool,
}

impl HbaState {
    pub(super) fn new(ports: Vec<AhciPort>) -> Self {
        Self { ghc: GHC_AE, is: 0, ports, intx_asserted: false }
    }

    pub(super) fn cap_value(&self) -> u32 {
        let np = ((self.ports.len().saturating_sub(1)) as u32) & 0x1f;
        CAP_S64A | CAP_ISS_GEN3 | CAP_SAM | CAP_NCS_32 | np
    }

    pub(super) fn pi_value(&self) -> u32 {
        (1u32 << self.ports.len()) - 1
    }

    pub(super) fn active_port_irq_mask(&self) -> u32 {
        let mut mask = 0u32;
        for (idx, port) in self.ports.iter().enumerate() {
            if (port.is & port.ie) != 0 {
                mask |= 1u32 << idx;
            }
        }
        mask
    }
}

/// Shared AHCI controller state accessed by both the vCPU MMIO path and the AHCI worker thread.
pub(super) struct AhciShared {
    pub(super) intx_intid: u32,
    pub(super) mem: Arc<GuestMemory>,
    pub(super) irq_sink: Arc<dyn IrqSink>,
    pub(super) msi: MsiState,
    pub(super) intx_disabled: AtomicBool,
    pub(super) pci_intx_pending: AtomicBool,
    pub(super) port_rd_bytes: Vec<AtomicU64>,
    pub(super) port_io_gen: Vec<AtomicU64>,
    pub(super) state: Mutex<HbaState>,
    pub(super) io_idle_cv: Condvar,
    #[cfg(test)]
    pub(super) read_hook: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl AhciShared {
    /// Reconcile `IS`, PCI Interrupt Status, Single-MSI delivery, and legacy INTx SPI level.
    pub(super) fn reconcile_irq_locked(&self, st: &mut HbaState, retrigger_msi_if_nonzero: bool) {
        let prev_is = st.is;
        st.is |= st.active_port_irq_mask();
        let ghc_ie = (st.ghc & GHC_IE) != 0;
        let msi_enabled = self.msi.is_enabled();

        let raw_intx_pending = !msi_enabled && ghc_ie && st.is != 0;
        self.pci_intx_pending.store(raw_intx_pending, Ordering::Release);

        if msi_enabled {
            if st.intx_asserted {
                st.intx_asserted = false;
                let _ = self.irq_sink.set_spi(self.intx_intid, false);
            }
            if ghc_ie && st.is != 0 && (prev_is == 0 || retrigger_msi_if_nonzero) {
                self.msi.raise(0, self.irq_sink.as_ref());
            }
        } else {
            let want_intx = raw_intx_pending && !self.intx_disabled.load(Ordering::Acquire);
            if want_intx != st.intx_asserted {
                st.intx_asserted = want_intx;
                let _ = self.irq_sink.set_spi(self.intx_intid, want_intx);
            }
        }
    }

    pub(super) fn publish_port_gen(&self, port_idx: usize, io_gen: u64) {
        self.port_io_gen[port_idx].store(io_gen, Ordering::Release);
    }

    pub(super) fn reset_hba_locked(&self, st: &mut HbaState) {
        st.ghc = GHC_AE;
        st.is = 0;
        for (idx, port) in st.ports.iter_mut().enumerate() {
            port.reset_hba();
            self.publish_port_gen(idx, port.io_gen);
        }
        self.reconcile_irq_locked(st, false);
        self.io_idle_cv.notify_all();
    }
}

struct WorkerQueue {
    jobs: VecDeque<AsyncReadJob>,
    shutdown: bool,
}

/// Lazily spawned bounded worker thread handling offloaded ATAPI sector reads.
pub(super) struct AhciWorker {
    queue: Arc<(Mutex<WorkerQueue>, Condvar)>,
    shutdown_flag: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl AhciWorker {
    pub(super) fn spawn(shared: Arc<AhciShared>) -> io::Result<Self> {
        let queue = Arc::new((
            Mutex::new(WorkerQueue { jobs: VecDeque::with_capacity(8), shutdown: false }),
            Condvar::new(),
        ));
        let shutdown_flag = Arc::new(AtomicBool::new(false));
        let q_t = Arc::clone(&queue);
        let flag_t = Arc::clone(&shutdown_flag);
        let handle = thread::Builder::new().name("ahci-atapi-io".into()).spawn(move || {
            worker_loop(shared, q_t, flag_t);
        })?;
        Ok(Self { queue, shutdown_flag, handle: Some(handle) })
    }

    pub(super) fn enqueue(&self, shared: &AhciShared, job: AsyncReadJob) -> Result<(), AsyncReadJob> {
        let (lock, cv) = &*self.queue;
        let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
        if q.shutdown {
            return Err(job);
        }
        if q.jobs.len() >= MAX_PENDING_JOBS {
            retain_live_jobs(&mut q.jobs, shared);
        }
        if q.jobs.len() >= MAX_PENDING_JOBS {
            return Err(job);
        }
        q.jobs.push_back(job);
        cv.notify_one();
        Ok(())
    }

    /// Purge only queued jobs whose generation no longer matches their port's current `io_gen`.
    ///
    /// Never discards jobs belonging to the current generation and never stops the worker thread.
    pub(super) fn purge_stale_jobs(&self, shared: &AhciShared) {
        let (lock, _) = &*self.queue;
        let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
        retain_live_jobs(&mut q.jobs, shared);
    }

    /// Signal the worker thread to abort remaining chunks and join it cleanly.
    ///
    /// Caller MUST NOT hold `AhciShared::state` while calling `stop()`.
    pub(super) fn stop(&mut self) {
        self.shutdown_flag.store(true, Ordering::Release);
        let (lock, cv) = &*self.queue;
        {
            let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
            q.shutdown = true;
            q.jobs.clear();
            cv.notify_all();
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn worker_loop(
    shared: Arc<AhciShared>,
    queue: Arc<(Mutex<WorkerQueue>, Condvar)>,
    shutdown_flag: Arc<AtomicBool>,
) {
    let mut io_buf = Box::new([0u8; STREAM_CHUNK_BYTES]);
    let (lock, cv) = &*queue;

    loop {
        let job = {
            let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if q.shutdown {
                    return;
                }
                if let Some(job) = q.jobs.pop_front() {
                    break job;
                }
                q = cv.wait(q).unwrap_or_else(|e| e.into_inner());
            }
        };

        let mut pending = Some(job);
        while let Some(cur) = pending {
            if let Some(follow_up) = execute_async_job(&shared, cur, &mut io_buf, &shutdown_flag) {
                let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
                if q.shutdown {
                    break;
                }
                if q.jobs.len() >= MAX_PENDING_JOBS {
                    retain_live_jobs(&mut q.jobs, &shared);
                }
                if q.jobs.len() < MAX_PENDING_JOBS {
                    q.jobs.push_back(follow_up);
                    cv.notify_one();
                    pending = None;
                } else {
                    // Defensive fallback: never silently drop a live-generation follow-up job
                    // while its `in_flight_mask` bit is set.
                    drop(q);
                    pending = Some(follow_up);
                }
            } else {
                pending = None;
            }
        }
    }
}

fn retain_live_jobs(jobs: &mut VecDeque<AsyncReadJob>, shared: &AhciShared) {
    jobs.retain(|job| shared.port_io_gen[job.port_idx].load(Ordering::Acquire) == job.io_gen);
}

/// Execute one [`AsyncReadJob`] without holding `HbaState` during ISO file I/O, then commit the
/// completion (`PxCI`, `PRDBC`, D2H/PIO FIS, `PxIS`, MSI/INTx) under `HbaState`.
pub(super) fn execute_async_job(
    shared: &AhciShared,
    mut job: AsyncReadJob,
    io_buf: &mut [u8; STREAM_CHUNK_BYTES],
    shutdown_flag: &AtomicBool,
) -> Option<AsyncReadJob> {
    let port_idx = job.port_idx;
    let is_cancelled = || {
        shutdown_flag.load(Ordering::Acquire)
            || shared.port_io_gen[port_idx].load(Ordering::Acquire) != job.io_gen
    };

    if is_cancelled() {
        return None;
    }

    #[cfg(test)]
    {
        let hook = shared.read_hook.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(h) = hook {
            h();
        }
        if is_cancelled() {
            return None;
        }
    }

    let mut remaining = job.target_bytes;
    let mut byte_offset = job.byte_offset;
    let mut transferred: u64 = 0;
    let mut outcome = AsyncReadOutcome::Good;

    while remaining > 0 {
        if is_cancelled() {
            return None;
        }
        let chunk_len = remaining.min(io_buf.len());
        if job.media.read_at(byte_offset, &mut io_buf[..chunk_len]).is_err() {
            outcome = AsyncReadOutcome::MediumReadError;
            break;
        }
        if is_cancelled() {
            return None;
        }
        match job.prdt.write(&shared.mem, &io_buf[..chunk_len]) {
            Ok(0) => break,
            Ok(written) => {
                transferred = transferred.saturating_add(written as u64);
                byte_offset = byte_offset.saturating_add(written as u64);
                remaining = remaining.saturating_sub(written);
            }
            Err(PrdtError::HostBusDataError) => {
                outcome = AsyncReadOutcome::HostBusDataError;
                break;
            }
        }
    }

    if transferred > 0 {
        shared.port_rd_bytes[port_idx].fetch_add(transferred, Ordering::Relaxed);
    }

    let bit = 1u32 << job.slot;
    let mut st = shared.state.lock().unwrap_or_else(|e| e.into_inner());
    let follow_up = if st.ports[port_idx].io_gen == job.io_gen
        && (st.ports[port_idx].in_flight_mask & bit) != 0
        && (st.ports[port_idx].ci & bit) != 0
    {
        let port = &mut st.ports[port_idx];
        port.in_flight_mask &= !bit;
        port.ci &= !bit;
        let atapi_outcome = port.atapi.finish_async_read(outcome);
        complete_atapi_packet(
            port,
            &shared.mem,
            job.hdr_gpa,
            job.is_dma,
            job.prdt.bytes_written(),
            job.prdt.saw_interrupt(),
            atapi_outcome,
        );
        let next = drain_port_slots(port_idx, port, &shared.mem);
        shared.reconcile_irq_locked(&mut st, false);
        next
    } else {
        None
    };
    shared.io_idle_cv.notify_all();
    follow_up
}
