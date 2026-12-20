// SPDX-License-Identifier: GPL-2.0-or-later
//! Service 2 (`KOSM_BUS_SVC_INPUT`): initializes `<run_dir>/kosm-input.shm` (64 KiB)
//! and runs the dedicated `kosm-input-irq` thread polling `<run_dir>/kosm-input.wake`
//! to raise MSI-X vector 4 without involving QEMU's main event loop.

use crate::HostCallbacks;
use crate::shm::{Kqueue, PipePair, ShmRegion, WakeFifo, bump_private_epoch};
use guesthouse_kosm_bus_proto::{
    KOSM_BUS_BAR4_INPUT_SIZE, KOSM_BUS_MSIX_INPUT_BASE, KOSM_BUS_RING_F_HOST_TO_GUEST,
    KOSM_BUS_RING_F_IRQ_COALESCE, KOSM_BUS_RING_MAGIC, KOSM_BUS_RING_VERSION, KOSM_BUS_SVC_INPUT,
    KOSM_INPUT_CAP_KBD, KOSM_INPUT_CAP_MOUSE, KOSM_INPUT_CAP_TABLET, KOSM_INPUT_SHM_FILE,
    KOSM_INPUT_SLICE_CAPACITY, KOSM_INPUT_SLICE_DESC_OFFSET, KOSM_INPUT_SLICE_ENTRY_SIZE,
    KOSM_INPUT_SLICE_HDR_OFFSET, KOSM_INPUT_SVC_STATE_ACTIVE_PTR_OFF, KOSM_INPUT_SVC_STATE_CAPS_OFF,
    KOSM_INPUT_WAKE_FILE, KOSM_IRQ_ALWAYS, KOSM_IRQ_ARMED, KOSM_IRQ_FIRED, RingGeometry, doorbell_offset,
};
use std::io;
use std::os::fd::RawFd;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread::{self, JoinHandle};

const TAG_STOP: usize = 1;
const TAG_WAKE: usize = 2;

pub struct InputService {
    shm: Arc<ShmRegion>,
    epoch: AtomicU32,
    stop_pipe: Arc<PipePair>,
    worker: Option<JoinHandle<()>>,
}

impl InputService {
    pub fn start(run_dir: &Path, callbacks: Arc<HostCallbacks>) -> io::Result<Self> {
        let shm_path = run_dir.join(KOSM_INPUT_SHM_FILE);
        let wake_path = run_dir.join(KOSM_INPUT_WAKE_FILE);

        let shm = Arc::new(ShmRegion::create_file_backed(shm_path, KOSM_BUS_BAR4_INPUT_SIZE as usize)?);
        let wake_fifo = WakeFifo::create(wake_path)?;
        let stop_pipe = Arc::new(PipePair::new()?);

        // Zero header page (keeping descriptor pages sparse until touched).
        shm.zero_range(0, KOSM_INPUT_SLICE_DESC_OFFSET as usize);
        init_input_ring(&shm);

        let kq = Kqueue::new()?;
        kq.add_read(stop_pipe.read_fd(), TAG_STOP)?;
        kq.add_read(wake_fifo.as_raw_fd(), TAG_WAKE)?;

        let worker_shm = Arc::clone(&shm);
        let worker_stop = Arc::clone(&stop_pipe);
        let worker = thread::Builder::new().name("kosm-input-irq".to_owned()).spawn(move || {
            input_irq_loop(kq, wake_fifo, worker_stop, worker_shm, callbacks);
        })?;

        Ok(Self { shm, epoch: AtomicU32::new(1), stop_pipe, worker: Some(worker) })
    }

    #[inline]
    pub fn shm_fd(&self) -> RawFd {
        self.shm.as_raw_fd()
    }

    pub fn reset(&self) {
        let hdr = self.shm.ring_hdr_at(KOSM_INPUT_SLICE_HDR_OFFSET as usize);
        hdr.irq_state.store(KOSM_IRQ_ALWAYS, Ordering::Release);
        let next_epoch = bump_private_epoch(&self.epoch);
        hdr.epoch.store(next_epoch, Ordering::Release);
    }
}

impl Drop for InputService {
    fn drop(&mut self) {
        let hdr = self.shm.ring_hdr_at(KOSM_INPUT_SLICE_HDR_OFFSET as usize);
        hdr.magic.store(0, Ordering::Release);
        self.stop_pipe.kick();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

fn init_input_ring(shm: &ShmRegion) {
    let hdr = shm.ring_hdr_at(KOSM_INPUT_SLICE_HDR_OFFSET as usize);
    let geom = RingGeometry {
        magic: KOSM_BUS_RING_MAGIC,
        version: KOSM_BUS_RING_VERSION,
        service_id: KOSM_BUS_SVC_INPUT,
        queue_id: 0,
        capacity: KOSM_INPUT_SLICE_CAPACITY,
        entry_size: KOSM_INPUT_SLICE_ENTRY_SIZE,
        desc_offset: KOSM_INPUT_SLICE_DESC_OFFSET,
        data_offset: 0,
        data_size: 0,
        flags: KOSM_BUS_RING_F_IRQ_COALESCE | KOSM_BUS_RING_F_HOST_TO_GUEST,
        msix_vector: u32::from(KOSM_BUS_MSIX_INPUT_BASE),
        doorbell_offset: doorbell_offset(KOSM_BUS_SVC_INPUT, 0).expect("input doorbell offset valid"),
        region_size: KOSM_BUS_BAR4_INPUT_SIZE,
    };
    debug_assert_eq!(geom.validate_in_slice(KOSM_BUS_BAR4_INPUT_SIZE), Ok(()));

    hdr.head.store(0, Ordering::Relaxed);
    hdr.prod_sleeping.store(0, Ordering::Relaxed);
    hdr.prod_epoch.store(0, Ordering::Relaxed);
    hdr.prod_kicks.store(0, Ordering::Relaxed);
    hdr.prod_full.store(0, Ordering::Relaxed);

    hdr.tail.store(0, Ordering::Relaxed);
    hdr.cons_sleeping.store(1, Ordering::Relaxed);
    hdr.irq_state.store(KOSM_IRQ_ALWAYS, Ordering::Relaxed);
    hdr.epoch.store(1, Ordering::Relaxed);
    hdr.cons_flags.store(0, Ordering::Relaxed);
    hdr.cons_irqs.store(0, Ordering::Relaxed);
    hdr.cons_batches.store(0, Ordering::Relaxed);

    hdr.svc_state_store_u32(KOSM_INPUT_SVC_STATE_ACTIVE_PTR_OFF, 0, Ordering::Relaxed);
    hdr.svc_state_store_u32(
        KOSM_INPUT_SVC_STATE_CAPS_OFF,
        KOSM_INPUT_CAP_MOUSE | KOSM_INPUT_CAP_TABLET | KOSM_INPUT_CAP_KBD,
        Ordering::Relaxed,
    );

    // Publish geometry with `magic` stored last (Release).
    hdr.publish_geometry(&geom);
}

fn input_irq_loop(
    kq: Kqueue,
    wake_fifo: WakeFifo,
    stop_pipe: Arc<PipePair>,
    shm: Arc<ShmRegion>,
    callbacks: Arc<HostCallbacks>,
) {
    let mut events = [unsafe { std::mem::zeroed::<libc::kevent>() }; 4];
    let hdr = shm.ring_hdr_at(KOSM_INPUT_SLICE_HDR_OFFSET as usize);
    let mut cons_irqs = 0u64;

    while let Ok(n) = kq.wait(&mut events) {
        let mut should_stop = false;
        let mut wake_ready = false;

        for ev in &events[..n] {
            match ev.udata as usize {
                TAG_STOP => {
                    stop_pipe.drain();
                    should_stop = true;
                }
                TAG_WAKE if wake_fifo.drain() > 0 => {
                    wake_ready = true;
                }
                _ => {}
            }
        }

        if should_stop {
            break;
        }
        if wake_ready {
            // Complete ARMED -> FIRED if the producer did not already perform the CAS.
            // When `InputRingWriter` already won the ARMED -> FIRED CAS before writing
            // to `kosm-input.wake`, `irq_state` is already FIRED and we still raise MSI-X 4.
            let _ = hdr.irq_state.compare_exchange(
                KOSM_IRQ_ARMED,
                KOSM_IRQ_FIRED,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
            cons_irqs = cons_irqs.wrapping_add(1);
            hdr.cons_irqs.store(cons_irqs, Ordering::Relaxed);
            callbacks.raise_msix(u32::from(KOSM_BUS_MSIX_INPUT_BASE));
        }
    }
}
