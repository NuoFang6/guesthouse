// SPDX-License-Identifier: GPL-2.0-or-later
//! Service 6 (`KOSM_BUS_SVC_AUDIO`): On-demand macOS CoreAudio PCM engine.
//!
//! - Uses macOS CoreAudio `AudioUnit` (`kAudioUnitType_Output` /
//!   `kAudioUnitSubType_DefaultOutput`) reading interleaved `S16_LE` or `F32_LE`
//!   PCM directly from the BAR 4 Write-Back shared-memory playback ring.
//! - Real-time render callback performs zero locks, zero heap allocations, and
//!   zero blocking syscalls while applying lock-free atomic mixer gain/mute.
//! - Zero idle wakeups/s: the `AudioUnit` is stopped at boot and automatically
//!   stops after 500 ms of silence/emptiness, parking `kosm-audio-mgr` in a
//!   blocking `kevent(timeout = NULL)`.
//! - Falls back cleanly to a sample-rate-paced software sink when no CoreAudio
//!   output device is available (e.g. headless CI) so guest PCM playback never
//!   stalls.

mod coreaudio;
mod manager;
mod render;
#[cfg(test)]
mod tests;

use self::manager::{
    AudioKqueue, BackendPreference, ControlSync, ManagerRuntime, SILENCE_TIMEOUT_NS, TAG_CTRL,
    TAG_DB_CAPTURE, TAG_DB_PLAYBACK, TAG_PB_IRQ, TAG_STOP, audio_manager_loop,
};
use self::render::{MonotonicClock, PlaybackRenderState, clamp_audio_rate, init_audio_ring};
use crate::shm::{PipePair, ShmRegion};
use crate::{AudioConfig, HostCallbacks};
use guesthouse_kosm_bus_proto::{
    KOSM_AUDIO_CAP_CAPTURE, KOSM_AUDIO_CAP_FMT_F32_LE, KOSM_AUDIO_CAP_FMT_S16_LE, KOSM_AUDIO_CAP_PLAYBACK,
    KOSM_AUDIO_CAPTURE_REGION_SIZE, KOSM_AUDIO_CAPTURE_RING_CAP, KOSM_AUDIO_CAPTURE_RING_OFF,
    KOSM_AUDIO_DEFAULT_CHANNELS, KOSM_AUDIO_DEFAULT_PERIOD_FRAMES, KOSM_AUDIO_DEFAULT_RATE,
    KOSM_AUDIO_FMT_S16_LE, KOSM_AUDIO_MAGIC, KOSM_AUDIO_MAX_VOLUME, KOSM_AUDIO_NUM_QUEUES,
    KOSM_AUDIO_PLAYBACK_REGION_SIZE, KOSM_AUDIO_PLAYBACK_RING_CAP, KOSM_AUDIO_PLAYBACK_RING_OFF,
    KOSM_AUDIO_QUEUE_CAPTURE, KOSM_AUDIO_QUEUE_PLAYBACK, KOSM_AUDIO_VERSION, KOSM_BUS_BAR4_AUDIO_SIZE,
    KOSM_BUS_MSIX_AUDIO_CAPTURE, KOSM_BUS_MSIX_AUDIO_PLAYBACK, KOSM_BUS_PAGE_SIZE,
    KOSM_BUS_RING_F_GUEST_TO_HOST, KOSM_BUS_RING_F_HOST_TO_GUEST,
};
use std::io;
use std::os::fd::RawFd;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread::{self, JoinHandle};

pub struct AudioService {
    shm: Arc<ShmRegion>,
    doorbells: Arc<[PipePair; KOSM_AUDIO_NUM_QUEUES as usize]>,
    stop_pipe: Arc<PipePair>,
    ctrl_pipe: Arc<PipePair>,
    ctrl_sync: Arc<ControlSync>,
    render_state: Arc<PlaybackRenderState>,
    worker: Option<JoinHandle<()>>,
}

impl AudioService {
    pub fn start(run_dir: &Path, cfg: &AudioConfig, callbacks: Arc<HostCallbacks>) -> io::Result<Self> {
        Self::start_internal(
            run_dir,
            cfg,
            callbacks,
            BackendPreference::CoreAudioWithFallback,
            SILENCE_TIMEOUT_NS,
        )
    }

    fn start_internal(
        run_dir: &Path,
        cfg: &AudioConfig,
        callbacks: Arc<HostCallbacks>,
        backend_pref: BackendPreference,
        silence_timeout_ns: u64,
    ) -> io::Result<Self> {
        let rate = clamp_audio_rate(cfg.sample_rate, KOSM_AUDIO_DEFAULT_RATE);
        let channels = match cfg.channels {
            0 => KOSM_AUDIO_DEFAULT_CHANNELS,
            1 | 2 => cfg.channels,
            _ => KOSM_AUDIO_DEFAULT_CHANNELS,
        };

        let shm = Arc::new(ShmRegion::create_anonymous_unlinked(
            run_dir,
            "kosm-audio",
            KOSM_BUS_BAR4_AUDIO_SIZE as usize,
        )?);

        // Zero Page 0 header and the two ring header pages (keep PCM buffers sparse).
        shm.zero_range(0, KOSM_BUS_PAGE_SIZE as usize);
        shm.zero_range(KOSM_AUDIO_PLAYBACK_RING_OFF as usize, KOSM_BUS_PAGE_SIZE as usize);
        shm.zero_range(KOSM_AUDIO_CAPTURE_RING_OFF as usize, KOSM_BUS_PAGE_SIZE as usize);

        init_audio_ring(
            shm.ring_hdr_at(KOSM_AUDIO_PLAYBACK_RING_OFF as usize),
            KOSM_AUDIO_QUEUE_PLAYBACK,
            KOSM_AUDIO_PLAYBACK_RING_CAP,
            KOSM_AUDIO_PLAYBACK_REGION_SIZE,
            KOSM_BUS_RING_F_GUEST_TO_HOST,
            KOSM_BUS_MSIX_AUDIO_PLAYBACK,
        );
        init_audio_ring(
            shm.ring_hdr_at(KOSM_AUDIO_CAPTURE_RING_OFF as usize),
            KOSM_AUDIO_QUEUE_CAPTURE,
            KOSM_AUDIO_CAPTURE_RING_CAP,
            KOSM_AUDIO_CAPTURE_REGION_SIZE,
            KOSM_BUS_RING_F_HOST_TO_GUEST,
            KOSM_BUS_MSIX_AUDIO_CAPTURE,
        );

        let mut caps = KOSM_AUDIO_CAP_PLAYBACK | KOSM_AUDIO_CAP_FMT_S16_LE | KOSM_AUDIO_CAP_FMT_F32_LE;
        if cfg.enable_capture {
            caps |= KOSM_AUDIO_CAP_CAPTURE;
        }

        let hdr = shm.audio_header();
        hdr.version.store(KOSM_AUDIO_VERSION, Ordering::Relaxed);
        hdr.capabilities.store(caps, Ordering::Relaxed);
        hdr.playback_rate.store(rate, Ordering::Relaxed);
        hdr.playback_channels.store(channels, Ordering::Relaxed);
        hdr.playback_format.store(KOSM_AUDIO_FMT_S16_LE, Ordering::Relaxed);
        hdr.playback_period_frames.store(KOSM_AUDIO_DEFAULT_PERIOD_FRAMES, Ordering::Relaxed);
        hdr.capture_rate.store(rate, Ordering::Relaxed);
        hdr.capture_channels.store(channels, Ordering::Relaxed);
        hdr.capture_format.store(KOSM_AUDIO_FMT_S16_LE, Ordering::Relaxed);
        hdr.capture_period_frames.store(KOSM_AUDIO_DEFAULT_PERIOD_FRAMES, Ordering::Relaxed);
        hdr.mixer_volume.store(u32::from(cfg.initial_volume), Ordering::Relaxed);
        hdr.mixer_muted.store(u32::from(cfg.initial_muted), Ordering::Relaxed);
        hdr.playback_active.store(0, Ordering::Relaxed);
        hdr.capture_active.store(0, Ordering::Relaxed);
        hdr.host_playback_running.store(0, Ordering::Relaxed);
        hdr.host_capture_running.store(0, Ordering::Relaxed);
        hdr.playback_ring_off.store(KOSM_AUDIO_PLAYBACK_RING_OFF, Ordering::Relaxed);
        hdr.playback_ring_cap.store(KOSM_AUDIO_PLAYBACK_RING_CAP, Ordering::Relaxed);
        hdr.capture_ring_off.store(KOSM_AUDIO_CAPTURE_RING_OFF, Ordering::Relaxed);
        hdr.capture_ring_cap.store(KOSM_AUDIO_CAPTURE_RING_CAP, Ordering::Relaxed);
        hdr.playback_frames_consumed.store(0, Ordering::Relaxed);
        hdr.playback_underruns.store(0, Ordering::Relaxed);
        hdr.capture_frames_produced.store(0, Ordering::Relaxed);
        hdr.capture_overruns.store(0, Ordering::Relaxed);
        hdr.magic.store(KOSM_AUDIO_MAGIC, Ordering::Release);

        let doorbells = Arc::new([PipePair::new()?, PipePair::new()?]);
        let stop_pipe = Arc::new(PipePair::new()?);
        let ctrl_pipe = Arc::new(PipePair::new()?);
        let pb_irq_pipe = Arc::new(PipePair::new()?);
        let ctrl_sync = Arc::new(ControlSync::new());

        let kq = AudioKqueue::new()?;
        kq.add_read(stop_pipe.read_fd(), TAG_STOP)?;
        kq.add_read(ctrl_pipe.read_fd(), TAG_CTRL)?;
        kq.add_read(doorbells[KOSM_AUDIO_QUEUE_PLAYBACK as usize].read_fd(), TAG_DB_PLAYBACK)?;
        kq.add_read(doorbells[KOSM_AUDIO_QUEUE_CAPTURE as usize].read_fd(), TAG_DB_CAPTURE)?;
        kq.add_read(pb_irq_pipe.read_fd(), TAG_PB_IRQ)?;

        let clock = MonotonicClock::new();
        let now_ns = clock.now_ns();
        let render_state = Arc::new(PlaybackRenderState::new(
            Arc::clone(&shm),
            Arc::clone(&callbacks),
            pb_irq_pipe,
            clock,
            rate,
            u32::from(channels),
            cfg.initial_volume,
            cfg.initial_muted,
        ));

        let w_shm = Arc::clone(&shm);
        let w_render = Arc::clone(&render_state);
        let w_dbs = Arc::clone(&doorbells);
        let w_stop = Arc::clone(&stop_pipe);
        let w_ctrl = Arc::clone(&ctrl_pipe);
        let w_sync = Arc::clone(&ctrl_sync);
        let enable_capture = cfg.enable_capture;

        let worker = thread::Builder::new().name("kosm-audio-mgr".to_owned()).spawn(move || {
            let rt = ManagerRuntime::new(
                w_shm,
                callbacks,
                w_render,
                enable_capture,
                backend_pref,
                silence_timeout_ns,
                now_ns,
            );
            audio_manager_loop(kq, w_dbs, w_stop, w_ctrl, w_sync, rt);
        })?;

        Ok(Self { shm, doorbells, stop_pipe, ctrl_pipe, ctrl_sync, render_state, worker: Some(worker) })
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

    /// Reads and/or atomically updates the host-private mixer volume (`0..=255`) and mute flag.
    /// Changes are mirrored one-way to BAR 4 `KosmAudioHeader` purely as informational state;
    /// reads never consult guest-writable BAR 4 memory.
    pub fn mixer(&self, set: bool, level: u8, muted: bool) -> (u8, bool) {
        if set {
            self.render_state.mixer_volume.store(u32::from(level), Ordering::Release);
            self.render_state.mixer_muted.store(muted, Ordering::Release);
            let hdr = self.shm.audio_header();
            hdr.mixer_volume.store(u32::from(level), Ordering::Release);
            hdr.mixer_muted.store(u32::from(muted), Ordering::Release);
            (level, muted)
        } else {
            let vol = self.render_state.mixer_volume.load(Ordering::Acquire).min(KOSM_AUDIO_MAX_VOLUME) as u8;
            let is_muted = self.render_state.mixer_muted.load(Ordering::Acquire);
            (vol, is_muted)
        }
    }

    /// Stops audio output immediately when the VM pauses and resumes seamlessly if active.
    pub fn vm_state_change(&self, running: bool) {
        self.render_state.vm_paused.store(!running, Ordering::Release);
        let seq = self.ctrl_sync.bump_request();
        self.ctrl_pipe.kick();
        self.ctrl_sync.wait_for(seq);
    }

    /// Stops playback/capture, clears active flags, and resets ring pointers.
    pub fn reset(&self) {
        let hdr = self.shm.audio_header();
        hdr.playback_active.store(0, Ordering::Release);
        hdr.capture_active.store(0, Ordering::Release);
        self.render_state.reset_requested.store(true, Ordering::Release);
        let seq = self.ctrl_sync.bump_request();
        self.ctrl_pipe.kick();
        self.ctrl_sync.wait_for(seq);
    }
}

impl Drop for AudioService {
    fn drop(&mut self) {
        self.stop_pipe.kick();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}
