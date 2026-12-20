// SPDX-License-Identifier: GPL-2.0-or-later
//! Service 3 (`KOSM_BUS_SVC_FS`): Kosm-FS host backend.
//!
//! Architecture:
//! - Allocates a 26 MiB anonymous unlinked POSIX shared memory data slab (`shm_open` +
//!   `shm_unlink` + `ftruncate` -> `PROX_FDTYPE_PSHM`) shared with the guest via BAR 4
//!   at `+0x0001_0000` and passed to `guesthouse-fsd --shm` on FD 3 (`GHFS_SHM_FD`).
//!   `guesthouse-fsd` maps ONLY `[0x0001_4000 .. 0x018a_0000)` (notify_bufs, slots, jumbo)
//!   and snapshots every incoming request once into private memory before validation.
//! - Allocates a separate 80 KiB host-private anonymous POSIX SHM (`CtrlShmRegion`, FD 4 /
//!   `GHFS_CTRL_FD`) NEVER mapped into guest memory or BAR 4. All geometry, `host_epoch`,
//!   `notify_consumed`, and FSEvents `inval_paths[]` traverse this host-private slab.
//! - Trailing `[0x0190_0000 .. 0x0191_0000)` holds `KosmFsCtrlHeader` and three
//!   512 B + 64 x 32 B SPSC descriptor rings (`REQ`, `REP`, `NOTIFY`); host-owned
//!   ring cursors and restart state are kept host-private and restored on restart.
//! - Runs a dedicated `kqueue`-driven worker thread (`kosm-fs-io`) with a single
//!   unified restart rate-limiter covering all guest-triggerable restart paths.

mod child;
mod limiter;
#[cfg(test)]
mod security_tests;
mod shm;
#[cfg(test)]
mod test_fuse_hdr;
#[cfg(test)]
mod tests;
mod watcher;
mod worker;

use self::child::{FsdChild, resolve_spawn_spec};
use self::limiter::FsKqueue;
use self::shm::{
    CtrlShmRegion, FsCtrlAuthority, GHFS_CTRL_SHM_SIZE, GHFS_MAX_CACHE_MS, PshmRegion,
    canonicalize_share_path, init_fs_rings,
};
use self::watcher::{FsEventWatcher, InvalQueue};
use self::worker::{
    FsWorker, FsWorkerTelemetry, TAG_DB_NOTIFY, TAG_DB_REQ, TAG_FSD_REP, TAG_INVAL, TAG_STOP,
};
use crate::shm::PipePair;
use crate::{FsConfig, HostCallbacks};
use guesthouse_kosm_bus_proto::{
    KOSM_BUS_BAR4_FS_SIZE, KOSM_BUS_PAGE_SIZE, KOSM_FS_CTRL_OFF, KOSM_FS_F_NOFLUSH, KOSM_FS_F_PROJECT,
    KOSM_FS_F_QUARANTINE, KOSM_FS_F_WRITABLE, KOSM_FS_GHFS_HDR_OFF, KOSM_FS_NUM_QUEUES, KOSM_FS_QUEUE_NOTIFY,
    KOSM_FS_QUEUE_REQ,
};
use std::io;
use std::os::fd::{AsRawFd, RawFd};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

pub struct FsService {
    shm: Arc<PshmRegion>,
    #[cfg_attr(not(test), allow(dead_code))]
    ctrl_shm: Arc<CtrlShmRegion>,
    doorbells: Arc<[PipePair; KOSM_FS_NUM_QUEUES as usize]>,
    stop_pipe: Arc<PipePair>,
    inval_pipe: Arc<PipePair>,
    reset_pending: Arc<AtomicBool>,
    fsd_epoch: Arc<AtomicU64>,
    #[cfg_attr(not(test), allow(dead_code))]
    current_fsd_pid: Arc<AtomicI32>,
    #[cfg_attr(not(test), allow(dead_code))]
    spawn_count: Arc<AtomicU64>,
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
        let ctrl_shm = Arc::new(CtrlShmRegion::create()?);

        // Zero reserved prefix [0..80 KiB) (no host paths ever live here) and trailing
        // ctrl + 3 ring pages while keeping slots/jumbo sparse.
        shm.zero_range(KOSM_FS_GHFS_HDR_OFF as usize, GHFS_CTRL_SHM_SIZE);
        shm.zero_range(KOSM_FS_CTRL_OFF as usize, (4 * KOSM_BUS_PAGE_SIZE) as usize);

        shm.write_informational_ghfs_geom();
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

        let tag = if cfg.tag.is_empty() { "guesthouse" } else { cfg.tag.as_str() };
        let ctrl_auth = FsCtrlAuthority { flags, cache_ms, tag: tag.as_bytes().to_vec() };
        let fsd_epoch = Arc::new(AtomicU64::new(1));
        ctrl_auth.publish(&shm, 1, 0);

        let doorbells = Arc::new([PipePair::new()?, PipePair::new()?]);
        let stop_pipe = Arc::new(PipePair::new()?);
        let inval_pipe = Arc::new(PipePair::new()?);
        let inval_queue = Arc::new(Mutex::new(InvalQueue::default()));
        let reset_pending = Arc::new(AtomicBool::new(false));

        // Canonicalize share_path once so FsdChild (O_NOFOLLOW_ANY) and FsEventWatcher
        // operate on the exact same resolved directory.
        let canonical_share = if cfg.share_path.as_os_str().is_empty() {
            None
        } else {
            canonicalize_share_path(&cfg.share_path).ok()
        };

        let spawn_spec = resolve_spawn_spec(cfg, canonical_share.as_deref(), cache_ms)?;
        let initial_child = match &spawn_spec {
            Some(spec) => Some(FsdChild::spawn(spec, shm.as_raw_fd(), ctrl_shm.as_raw_fd())?),
            None => None,
        };
        let initial_pid = initial_child.as_ref().map_or(0, FsdChild::pid);
        let initial_spawns = u64::from(initial_child.is_some());
        let current_fsd_pid = Arc::new(AtomicI32::new(initial_pid));
        let spawn_count = Arc::new(AtomicU64::new(initial_spawns));

        let watcher = canonical_share.as_deref().and_then(|root| {
            FsEventWatcher::start(
                root,
                cfg.project,
                Arc::clone(&ctrl_shm),
                Arc::clone(&inval_queue),
                Arc::clone(&inval_pipe),
            )
        });

        let kq = FsKqueue::new()?;
        kq.add_read(stop_pipe.read_fd(), TAG_STOP)?;
        kq.add_read(doorbells[KOSM_FS_QUEUE_REQ as usize].read_fd(), TAG_DB_REQ)?;
        kq.add_read(doorbells[KOSM_FS_QUEUE_NOTIFY as usize].read_fd(), TAG_DB_NOTIFY)?;
        kq.add_read(inval_pipe.read_fd(), TAG_INVAL)?;
        if let Some(ref child) = initial_child {
            kq.add_read(child.rep_rx.as_raw_fd(), TAG_FSD_REP)?;
        }

        let telemetry = FsWorkerTelemetry {
            fsd_epoch: Arc::clone(&fsd_epoch),
            current_fsd_pid: Arc::clone(&current_fsd_pid),
            spawn_count: Arc::clone(&spawn_count),
        };

        let worker_state = FsWorker::new(
            kq,
            Arc::clone(&shm),
            Arc::clone(&ctrl_shm),
            ctrl_auth,
            Arc::clone(&doorbells),
            Arc::clone(&stop_pipe),
            Arc::clone(&inval_pipe),
            inval_queue,
            Arc::clone(&reset_pending),
            telemetry,
            callbacks,
            on_epoch_bump,
            spawn_spec,
            initial_child,
        );

        let worker =
            thread::Builder::new().name("kosm-fs-io".to_owned()).spawn(move || worker_state.run())?;

        Ok(Self {
            shm,
            ctrl_shm,
            doorbells,
            stop_pipe,
            inval_pipe,
            reset_pending,
            fsd_epoch,
            current_fsd_pid,
            spawn_count,
            watcher,
            worker: Some(worker),
        })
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
        let next = self.fsd_epoch.fetch_add(1, Ordering::AcqRel) + 1;
        self.shm.ctrl_hdr().fsd_epoch.store(next, Ordering::Release);
        self.reset_pending.store(true, Ordering::Release);
        self.inval_pipe.kick();
    }

    #[cfg(test)]
    pub(super) fn fsd_pid(&self) -> libc::pid_t {
        self.current_fsd_pid.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(super) fn spawn_count(&self) -> u64 {
        self.spawn_count.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(super) fn ctrl_shm_notify_consumed(&self) -> u64 {
        self.ctrl_shm.hdr().notify_consumed.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(super) fn ctrl_shm_host_epoch(&self) -> u64 {
        self.ctrl_shm.hdr().host_epoch.load(Ordering::Acquire)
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
