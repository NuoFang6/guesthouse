// SPDX-License-Identifier: GPL-2.0-or-later
//! Service 3 (`KOSM_BUS_SVC_FS`): Kosm-FS host backend.
//!
//! Architecture:
//! - Allocates a 26 MiB anonymous unlinked POSIX shared memory region (`shm_open` +
//!   `shm_unlink` + `ftruncate` -> `PROX_FDTYPE_PSHM`) shared with both the guest
//!   (via BAR 4 at `+0x0001_0000`) and the Seatbelt-sandboxed `guesthouse-fsd --shm`
//!   child (which maps only `[0 .. 0x018a_0000)` on FD 3 and never sees guest RAM).
//! - Trailing `[0x0190_0000 .. 0x0191_0000)` holds `KosmFsCtrlHeader` and three
//!   512 B + 64 x 32 B SPSC descriptor rings (`REQ`, `REP`, `NOTIFY`).
//! - Runs a dedicated `kqueue`-driven worker thread (`kosm-fs-io`) bridging guest
//!   `KosmFsReqDesc` -> 24-byte `ghfs_doorbell` pipe -> `guesthouse-fsd --shm` ->
//!   `KosmFsRepDesc` (MSI-X 6) and `GHFS_DB_NOTIFY` -> `KosmFsNotifyDesc` (MSI-X 8).
//! - Runs a native macOS `CoreServices` `FSEvents` watcher outside `fsd`'s Seatbelt
//!   sandbox, pushing relative path invalidations into `ghfs_shm.inval_paths[]` and
//!   forwarding `GHFS_DB_INVAL` doorbells to `guesthouse-fsd`.
//! - Automatically recovers from `guesthouse-fsd` crashes by failing in-flight slots
//!   with `-ECONNRESET`, bumping `ctrl.fsd_epoch` & `ctrl.host_restarts`, asserting
//!   MSI-X 0 and MSI-X 6, and respawning `guesthouse-fsd --shm` on the same SHM FD.

mod child;
mod shm;
#[cfg(test)]
mod tests;
mod watcher;
mod worker;

use self::child::{FsdChild, resolve_spawn_spec};
use self::shm::{GHFS_MAX_CACHE_MS, PshmRegion, init_fs_rings, init_ghfs_shm_header};
use self::watcher::{FsEventWatcher, InvalQueue};
use self::worker::{FsWorker, TAG_DB_NOTIFY, TAG_DB_REQ, TAG_FSD_REP, TAG_INVAL, TAG_STOP};
use crate::shm::{Kqueue, PipePair};
use crate::{FsConfig, HostCallbacks};
use guesthouse_kosm_bus_proto::{
    KOSM_BUS_BAR4_FS_SIZE, KOSM_BUS_PAGE_SIZE, KOSM_FS_CTRL_MAGIC, KOSM_FS_CTRL_OFF, KOSM_FS_CTRL_VERSION,
    KOSM_FS_DEPTH, KOSM_FS_F_NOFLUSH, KOSM_FS_F_PROJECT, KOSM_FS_F_QUARANTINE, KOSM_FS_F_WRITABLE,
    KOSM_FS_GHFS_HDR_OFF, KOSM_FS_GHFS_JUMBO_OFF, KOSM_FS_GHFS_NOTIFY_BUFS_OFF, KOSM_FS_GHFS_SLOTS_OFF,
    KOSM_FS_MAX_READ, KOSM_FS_MAX_WRITE, KOSM_FS_NOTIFY_RING_OFF, KOSM_FS_NUM_QUEUES, KOSM_FS_QUEUE_NOTIFY,
    KOSM_FS_QUEUE_REQ, KOSM_FS_REP_RING_OFF, KOSM_FS_REQ_RING_OFF,
};
use std::io;
use std::os::fd::{AsRawFd, RawFd};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

pub struct FsService {
    shm: Arc<PshmRegion>,
    doorbells: Arc<[PipePair; KOSM_FS_NUM_QUEUES as usize]>,
    stop_pipe: Arc<PipePair>,
    inval_pipe: Arc<PipePair>,
    reset_pending: Arc<AtomicBool>,
    watcher: Option<FsEventWatcher>,
    worker: Option<JoinHandle<()>>,
}

impl FsService {
    pub fn start(run_dir: &Path, cfg: &FsConfig, callbacks: Arc<HostCallbacks>) -> io::Result<Self> {
        Self::start_with_epoch_hook(run_dir, cfg, callbacks, None)
    }

    pub fn start_with_epoch_hook(
        _run_dir: &Path,
        cfg: &FsConfig,
        callbacks: Arc<HostCallbacks>,
        on_epoch_bump: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> io::Result<Self> {
        let shm = Arc::new(PshmRegion::create_unlinked(KOSM_BUS_BAR4_FS_SIZE as usize)?);

        // Zero ghfs_shm header page and trailing ctrl + 3 ring pages (keep slots/jumbo sparse).
        shm.zero_range(KOSM_FS_GHFS_HDR_OFF as usize, KOSM_BUS_PAGE_SIZE as usize);
        shm.zero_range(KOSM_FS_CTRL_OFF as usize, (4 * KOSM_BUS_PAGE_SIZE) as usize);

        init_ghfs_shm_header(&shm);
        init_fs_rings(&shm);

        let cache_ms = cfg.cache_ms.min(GHFS_MAX_CACHE_MS);
        let mut flags = 0u32;
        if cfg.writable {
            flags |= KOSM_FS_F_WRITABLE;
        }
        if cfg.project {
            flags |= KOSM_FS_F_PROJECT;
        }
        if cfg.noflush {
            flags |= KOSM_FS_F_NOFLUSH;
        }
        if cfg.quarantine {
            flags |= KOSM_FS_F_QUARANTINE;
        }

        let ctrl = shm.ctrl_hdr();
        ctrl.version.store(KOSM_FS_CTRL_VERSION, Ordering::Relaxed);
        ctrl.flags.store(flags, Ordering::Relaxed);
        ctrl.cache_ms.store(cache_ms, Ordering::Relaxed);
        ctrl.max_read.store(KOSM_FS_MAX_READ, Ordering::Relaxed);
        ctrl.max_write.store(KOSM_FS_MAX_WRITE, Ordering::Relaxed);
        ctrl.depth.store(KOSM_FS_DEPTH, Ordering::Relaxed);
        ctrl.fsd_epoch.store(1, Ordering::Relaxed);
        ctrl.host_restarts.store(0, Ordering::Relaxed);
        ctrl.req_ring_off.store(KOSM_FS_REQ_RING_OFF, Ordering::Relaxed);
        ctrl.rep_ring_off.store(KOSM_FS_REP_RING_OFF, Ordering::Relaxed);
        ctrl.notify_ring_off.store(KOSM_FS_NOTIFY_RING_OFF, Ordering::Relaxed);
        ctrl.slots_off.store(KOSM_FS_GHFS_SLOTS_OFF, Ordering::Relaxed);
        ctrl.jumbo_off.store(KOSM_FS_GHFS_JUMBO_OFF, Ordering::Relaxed);
        ctrl.notify_bufs_off.store(KOSM_FS_GHFS_NOTIFY_BUFS_OFF, Ordering::Relaxed);
        let tag = if cfg.tag.is_empty() { "guesthouse" } else { cfg.tag.as_str() };
        ctrl.set_tag(tag.as_bytes());
        ctrl.magic.store(KOSM_FS_CTRL_MAGIC, Ordering::Release);

        let doorbells = Arc::new([PipePair::new()?, PipePair::new()?]);
        let stop_pipe = Arc::new(PipePair::new()?);
        let inval_pipe = Arc::new(PipePair::new()?);
        let inval_queue = Arc::new(Mutex::new(InvalQueue::default()));
        let reset_pending = Arc::new(AtomicBool::new(false));

        let spawn_spec = resolve_spawn_spec(cfg, cache_ms)?;
        let initial_child = match &spawn_spec {
            Some(spec) => Some(FsdChild::spawn(spec, shm.as_raw_fd())?),
            None => None,
        };

        let watcher = if !cfg.share_path.as_os_str().is_empty() && cfg.share_path.is_dir() {
            FsEventWatcher::start(
                &cfg.share_path,
                Arc::clone(&shm),
                Arc::clone(&inval_queue),
                Arc::clone(&inval_pipe),
            )
        } else {
            None
        };

        let kq = Kqueue::new()?;
        kq.add_read(stop_pipe.read_fd(), TAG_STOP)?;
        kq.add_read(doorbells[KOSM_FS_QUEUE_REQ as usize].read_fd(), TAG_DB_REQ)?;
        kq.add_read(doorbells[KOSM_FS_QUEUE_NOTIFY as usize].read_fd(), TAG_DB_NOTIFY)?;
        kq.add_read(inval_pipe.read_fd(), TAG_INVAL)?;
        if let Some(ref child) = initial_child {
            kq.add_read(child.rep_rx.as_raw_fd(), TAG_FSD_REP)?;
        }

        let worker_state = FsWorker::new(
            kq,
            Arc::clone(&shm),
            Arc::clone(&doorbells),
            Arc::clone(&stop_pipe),
            Arc::clone(&inval_pipe),
            inval_queue,
            Arc::clone(&reset_pending),
            callbacks,
            on_epoch_bump,
            spawn_spec,
            initial_child,
        );

        let worker =
            thread::Builder::new().name("kosm-fs-io".to_owned()).spawn(move || worker_state.run())?;

        Ok(Self { shm, doorbells, stop_pipe, inval_pipe, reset_pending, watcher, worker: Some(worker) })
    }

    #[inline]
    pub fn shm_fd(&self) -> RawFd {
        self.shm.as_raw_fd()
    }

    #[inline]
    pub fn doorbell_write_fd(&self, queue_id: u32) -> Option<RawFd> {
        self.doorbells.get(queue_id as usize).map(PipePair::write_fd)
    }

    #[inline]
    pub fn kick_doorbell(&self, queue_id: u32) {
        if let Some(p) = self.doorbells.get(queue_id as usize) {
            p.kick();
        }
    }

    pub fn reset(&self) {
        self.shm.ctrl_hdr().fsd_epoch.fetch_add(1, Ordering::AcqRel);
        self.reset_pending.store(true, Ordering::Release);
        self.inval_pipe.kick();
    }
}

impl Drop for FsService {
    fn drop(&mut self) {
        // Stop FSEvents first so no GCD callback touches SHM or pipes during teardown.
        self.watcher.take();
        self.shm.ctrl_hdr().magic.store(0, Ordering::Release);
        self.stop_pipe.kick();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}
