// SPDX-License-Identifier: GPL-2.0-or-later
//! Shared macOS Kosm-Bus v1.0 host core (`staticlib` + `rlib`).
//!
//! Usable identically from QEMU (`hw/misc/kosm-bus.c`) via the C FFI in
//! `include/kosm_bus_host.h` and natively from `guesthouse-vmm` in Rust.

#![deny(unsafe_op_in_unsafe_fn)]

pub mod ffi;

#[cfg(target_os = "macos")]
pub mod audio;
#[cfg(target_os = "macos")]
pub mod fs;
#[cfg(target_os = "macos")]
mod input;
#[cfg(target_os = "macos")]
mod mmio;
#[cfg(target_os = "macos")]
pub mod net;
#[cfg(target_os = "macos")]
mod shm;
#[cfg(target_os = "macos")]
mod stream;
#[cfg(target_os = "macos")]
mod vdec_bridge;

use std::ffi::{c_int, c_void};
use std::io;
use std::path::PathBuf;
use std::sync::Arc;

#[cfg(target_os = "macos")]
use std::sync::Mutex;

use guesthouse_kosm_bus_proto::{
    KOSM_AUDIO_DEFAULT_CHANNELS, KOSM_AUDIO_DEFAULT_RATE, KOSM_AUDIO_DEFAULT_VOLUME,
    KOSM_NET_DEFAULT_MTU, KOSM_NET_DEFAULT_QUEUES,
};

#[cfg(target_os = "macos")]
use guesthouse_kosm_bus_proto::{
    KOSM_AUDIO_NUM_QUEUES, KOSM_BUS_BAR4_ADMIN_OFFSET, KOSM_BUS_BAR4_ADMIN_SIZE,
    KOSM_BUS_BAR4_AUDIO_OFFSET, KOSM_BUS_BAR4_AUDIO_SIZE, KOSM_BUS_BAR4_FS_OFFSET,
    KOSM_BUS_BAR4_FS_SIZE, KOSM_BUS_BAR4_INPUT_OFFSET, KOSM_BUS_BAR4_INPUT_SIZE,
    KOSM_BUS_BAR4_NET_OFFSET, KOSM_BUS_BAR4_NET_SIZE, KOSM_BUS_BAR4_STREAM_OFFSET,
    KOSM_BUS_BAR4_STREAM_SIZE, KOSM_BUS_BAR4_VDEC_OFFSET, KOSM_BUS_BAR4_VDEC_SIZE,
    KOSM_BUS_DOORBELL_BASE, KOSM_BUS_DOORBELL_END, KOSM_BUS_DOORBELL_STRIDE, KOSM_BUS_MSIX_ADMIN,
    KOSM_BUS_PAGE_SIZE, KOSM_BUS_SVC_ADMIN, KOSM_BUS_SVC_AUDIO, KOSM_BUS_SVC_FS,
    KOSM_BUS_SVC_INPUT, KOSM_BUS_SVC_NET, KOSM_BUS_SVC_STREAM, KOSM_FS_NUM_QUEUES,
    KOSM_NET_MAX_DOORBELL_QUEUES, KOSM_STREAM_NUM_QUEUES, doorbell_offset,
};

#[cfg(target_os = "macos")]
use crate::audio::AudioService;
#[cfg(target_os = "macos")]
use crate::fs::FsService;
#[cfg(target_os = "macos")]
use crate::input::InputService;
#[cfg(target_os = "macos")]
use crate::mmio::{MmioServices, MmioState, MmioWriteAction};
#[cfg(target_os = "macos")]
use crate::net::NetService;
#[cfg(target_os = "macos")]
use crate::shm::ShmRegion;
#[cfg(target_os = "macos")]
use crate::stream::StreamService;

/// Service enablement bitmask constants (matching `KOSM_BUS_HOST_SVC_*` in `kosm_bus_host.h`).
pub const KOSM_BUS_HOST_SVC_INPUT: u32 = 1 << 2;
pub const KOSM_BUS_HOST_SVC_FS: u32 = 1 << 3;
pub const KOSM_BUS_HOST_SVC_STREAM: u32 = 1 << 4;
pub const KOSM_BUS_HOST_SVC_NET: u32 = 1 << 5;
pub const KOSM_BUS_HOST_SVC_AUDIO: u32 = 1 << 6;
pub const KOSM_BUS_HOST_SVC_MEMCTRL: u32 = 1 << 7;

/// MSI-X delivery callback invoked from worker threads or `vm_state_change`.
pub enum RaiseMsixHandler {
    None,
    Rust(Arc<dyn Fn(u32) + Send + Sync>),
    C { func: unsafe extern "C" fn(*mut c_void, u32), opaque: usize },
}

/// Optional host vTimer offset callback (`host_counter - guest_cntvct`).
pub enum ClockOffsetHandler {
    None,
    Rust(Arc<dyn Fn() -> u64 + Send + Sync>),
    C { func: unsafe extern "C" fn(*mut c_void) -> u64, opaque: usize },
}

/// Callback bundle shared across `MmioState` and background service threads.
pub struct HostCallbacks {
    pub raise_msix: RaiseMsixHandler,
    pub clock_offset: ClockOffsetHandler,
}

impl Default for HostCallbacks {
    fn default() -> Self {
        Self { raise_msix: RaiseMsixHandler::None, clock_offset: ClockOffsetHandler::None }
    }
}

impl HostCallbacks {
    #[inline]
    pub fn raise_msix(&self, vector: u32) {
        match &self.raise_msix {
            RaiseMsixHandler::None => {}
            RaiseMsixHandler::Rust(f) => f(vector),
            RaiseMsixHandler::C { func, opaque } => {
                // SAFETY: caller guarantees the C callback and opaque pointer remain valid
                // and thread-safe until `kosm_bus_host_destroy` finishes.
                unsafe { func((*opaque) as *mut c_void, vector) };
            }
        }
    }

    #[inline]
    pub fn clock_offset(&self) -> u64 {
        match &self.clock_offset {
            ClockOffsetHandler::None => 0,
            ClockOffsetHandler::Rust(f) => f(),
            ClockOffsetHandler::C { func, opaque } => {
                // SAFETY: caller guarantees the C callback and opaque pointer remain valid
                // and thread-safe until `kosm_bus_host_destroy` finishes.
                unsafe { func((*opaque) as *mut c_void) }
            }
        }
    }
}

/// Configuration for Service 3 (`KOSM_BUS_SVC_FS`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FsConfig {
    pub share_path: PathBuf,
    pub fsd_bin: Option<PathBuf>,
    pub tag: String,
    pub cache_ms: u32,
    pub writable: bool,
    pub project: bool,
    pub noflush: bool,
    pub quarantine: bool,
}

/// Host-to-guest port forward rule for Service 5 (`KOSM_BUS_SVC_NET`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NetHostFwd {
    pub host_port: u16,
    pub guest_port: u16,
    pub udp: bool,
}

/// Guest-to-host Unix socket forward rule for Service 5 (`KOSM_BUS_SVC_NET`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NetGuestFwd {
    pub guest_ipv4: u32,
    pub guest_port: u16,
    pub unix_path: PathBuf,
}

/// Configuration for Service 5 (`KOSM_BUS_SVC_NET`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetConfig {
    pub mac: [u8; 6],
    pub num_queues: u16,
    pub mtu: u32,
    pub host_loopback: bool,
    pub host_fwds: Vec<NetHostFwd>,
    pub guest_fwds: Vec<NetGuestFwd>,
}

impl Default for NetConfig {
    fn default() -> Self {
        Self {
            mac: [0x52, 0x54, 0x00, 0x12, 0x34, 0x56],
            num_queues: KOSM_NET_DEFAULT_QUEUES as u16,
            mtu: KOSM_NET_DEFAULT_MTU,
            host_loopback: false,
            host_fwds: Vec::new(),
            guest_fwds: Vec::new(),
        }
    }
}

/// Configuration for Service 6 (`KOSM_BUS_SVC_AUDIO`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioConfig {
    pub sample_rate: u32,
    pub channels: u16,
    pub initial_volume: u8,
    pub initial_muted: bool,
    pub enable_capture: bool,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            sample_rate: KOSM_AUDIO_DEFAULT_RATE,
            channels: KOSM_AUDIO_DEFAULT_CHANNELS,
            initial_volume: KOSM_AUDIO_DEFAULT_VOLUME as u8,
            initial_muted: false,
            enable_capture: false,
        }
    }
}

/// Configuration for creating a [`KosmBusHost`] natively from Rust.
pub struct HostConfig {
    pub run_dir: PathBuf,
    pub service_mask: u32,
    pub callbacks: HostCallbacks,
    pub fs: Option<FsConfig>,
    pub net: Option<NetConfig>,
    pub audio: Option<AudioConfig>,
}

/// BAR 4 SHM slice descriptor returned by [`KosmBusHost::slices`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SliceInfo {
    pub fd: c_int,
    pub bar4_offset: u64,
    pub size: u64,
    pub service_id: u32,
    pub slice_id: u32,
}

/// Doorbell write-end FD descriptor returned by [`KosmBusHost::doorbells`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DoorbellInfo {
    pub fd: c_int,
    pub service_id: u32,
    pub queue_id: u32,
    pub bar0_offset: u32,
}

/// Host-side Kosm-Bus v1.0 PCIe hub core.
#[cfg(target_os = "macos")]
pub struct KosmBusHost {
    mmio: Arc<Mutex<MmioState>>,
    callbacks: Arc<HostCallbacks>,
    input: Option<InputService>,
    fs: Option<FsService>,
    stream: Option<StreamService>,
    net: Option<NetService>,
    audio: Option<AudioService>,
    _admin_shm: Arc<ShmRegion>,
    slices: Vec<SliceInfo>,
    doorbells: Vec<DoorbellInfo>,
}

#[cfg(not(target_os = "macos"))]
pub struct KosmBusHost {
    slices: Vec<SliceInfo>,
    doorbells: Vec<DoorbellInfo>,
}

#[cfg(target_os = "macos")]
impl KosmBusHost {
    /// Creates and starts all configured Kosm-Bus host services rooted in `cfg.run_dir`.
    pub fn create(cfg: HostConfig) -> io::Result<Self> {
        let meta = std::fs::metadata(&cfg.run_dir).map_err(|e| {
            io::Error::new(
                e.kind(),
                format!("kosm-bus run_dir {} unavailable: {e}", cfg.run_dir.display()),
            )
        })?;
        if !meta.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                format!("kosm-bus run_dir {} is not a directory", cfg.run_dir.display()),
            ));
        }

        let callbacks = Arc::new(cfg.callbacks);
        let input_enabled = (cfg.service_mask & KOSM_BUS_HOST_SVC_INPUT) != 0;
        let fs_enabled = (cfg.service_mask & KOSM_BUS_HOST_SVC_FS) != 0;
        let stream_enabled = (cfg.service_mask & KOSM_BUS_HOST_SVC_STREAM) != 0;
        let net_enabled = (cfg.service_mask & KOSM_BUS_HOST_SVC_NET) != 0;
        let audio_enabled = (cfg.service_mask & KOSM_BUS_HOST_SVC_AUDIO) != 0;

        let admin_shm = Arc::new(ShmRegion::create_anonymous_unlinked(
            &cfg.run_dir,
            "kosm-admin",
            KOSM_BUS_BAR4_ADMIN_SIZE as usize,
        )?);

        let mmio = Arc::new(Mutex::new(MmioState::new(
            MmioServices {
                input: input_enabled,
                fs: fs_enabled,
                stream: stream_enabled,
                net: net_enabled,
                audio: audio_enabled,
            },
            Arc::clone(&admin_shm),
            Arc::clone(&callbacks),
        )));

        let input = if input_enabled {
            Some(InputService::start(&cfg.run_dir, Arc::clone(&callbacks))?)
        } else {
            None
        };

        let fs = if fs_enabled {
            let fs_cfg = cfg.fs.as_ref().ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "KOSM_BUS_HOST_SVC_FS enabled without FsConfig",
                )
            })?;
            let mmio_for_fs = Arc::clone(&mmio);
            let on_fs_epoch_bump: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
                if let Ok(mut guard) = mmio_for_fs.lock() {
                    let _ = guard.bump_service_epoch(KOSM_BUS_SVC_FS);
                }
            });
            Some(FsService::start_with_epoch_hook(
                &cfg.run_dir,
                fs_cfg,
                Arc::clone(&callbacks),
                Some(on_fs_epoch_bump),
            )?)
        } else {
            None
        };

        let stream = if stream_enabled {
            Some(StreamService::start(&cfg.run_dir, Arc::clone(&callbacks))?)
        } else {
            None
        };

        let net = if net_enabled {
            let net_cfg = cfg.net.unwrap_or_default();
            Some(NetService::start(&cfg.run_dir, &net_cfg, Arc::clone(&callbacks))?)
        } else {
            None
        };

        let audio = if audio_enabled {
            let audio_cfg = cfg.audio.unwrap_or_default();
            Some(AudioService::start(&cfg.run_dir, &audio_cfg, Arc::clone(&callbacks))?)
        } else {
            None
        };

        let mut slices = Vec::new();
        if let Some(ref inp) = input {
            slices.push(SliceInfo {
                fd: inp.shm_fd(),
                bar4_offset: KOSM_BUS_BAR4_INPUT_OFFSET,
                size: KOSM_BUS_BAR4_INPUT_SIZE,
                service_id: KOSM_BUS_SVC_INPUT,
                slice_id: 0,
            });
        }
        if let Some(ref fs_svc) = fs {
            slices.push(SliceInfo {
                fd: fs_svc.shm_fd(),
                bar4_offset: KOSM_BUS_BAR4_FS_OFFSET,
                size: KOSM_BUS_BAR4_FS_SIZE,
                service_id: KOSM_BUS_SVC_FS,
                slice_id: 0,
            });
        }
        if let Some(ref st) = stream {
            slices.push(SliceInfo {
                fd: st.vdec_shm_fd(),
                bar4_offset: KOSM_BUS_BAR4_VDEC_OFFSET,
                size: KOSM_BUS_BAR4_VDEC_SIZE,
                service_id: KOSM_BUS_SVC_STREAM,
                slice_id: 0,
            });
            slices.push(SliceInfo {
                fd: st.stream_shm_fd(),
                bar4_offset: KOSM_BUS_BAR4_STREAM_OFFSET,
                size: KOSM_BUS_BAR4_STREAM_SIZE,
                service_id: KOSM_BUS_SVC_STREAM,
                slice_id: 1,
            });
        }
        if let Some(ref net_svc) = net {
            slices.push(SliceInfo {
                fd: net_svc.shm_fd(),
                bar4_offset: KOSM_BUS_BAR4_NET_OFFSET,
                size: KOSM_BUS_BAR4_NET_SIZE,
                service_id: KOSM_BUS_SVC_NET,
                slice_id: 0,
            });
        }
        if let Some(ref audio_svc) = audio {
            slices.push(SliceInfo {
                fd: audio_svc.shm_fd(),
                bar4_offset: KOSM_BUS_BAR4_AUDIO_OFFSET,
                size: KOSM_BUS_BAR4_AUDIO_SIZE,
                service_id: KOSM_BUS_SVC_AUDIO,
                slice_id: 0,
            });
        }
        slices.push(SliceInfo {
            fd: admin_shm.as_raw_fd(),
            bar4_offset: KOSM_BUS_BAR4_ADMIN_OFFSET,
            size: KOSM_BUS_BAR4_ADMIN_SIZE,
            service_id: KOSM_BUS_SVC_ADMIN,
            slice_id: 0,
        });

        let mut doorbells = Vec::new();
        if let Some(ref fs_svc) = fs {
            for q in 0..KOSM_FS_NUM_QUEUES {
                if let (Some(fd), Some(bar0_off)) =
                    (fs_svc.doorbell_write_fd(q), doorbell_offset(KOSM_BUS_SVC_FS, q))
                {
                    doorbells.push(DoorbellInfo {
                        fd,
                        service_id: KOSM_BUS_SVC_FS,
                        queue_id: q,
                        bar0_offset: bar0_off,
                    });
                }
            }
        }
        if let Some(ref st) = stream {
            for q in 0..KOSM_STREAM_NUM_QUEUES {
                if let (Some(fd), Some(bar0_off)) =
                    (st.doorbell_write_fd(q), doorbell_offset(KOSM_BUS_SVC_STREAM, q))
                {
                    doorbells.push(DoorbellInfo {
                        fd,
                        service_id: KOSM_BUS_SVC_STREAM,
                        queue_id: q,
                        bar0_offset: bar0_off,
                    });
                }
            }
        }
        if let Some(ref net_svc) = net {
            for q in 0..KOSM_NET_MAX_DOORBELL_QUEUES {
                if let (Some(fd), Some(bar0_off)) =
                    (net_svc.doorbell_write_fd(q), doorbell_offset(KOSM_BUS_SVC_NET, q))
                {
                    doorbells.push(DoorbellInfo {
                        fd,
                        service_id: KOSM_BUS_SVC_NET,
                        queue_id: q,
                        bar0_offset: bar0_off,
                    });
                }
            }
        }
        if let Some(ref audio_svc) = audio {
            for q in 0..KOSM_AUDIO_NUM_QUEUES {
                if let (Some(fd), Some(bar0_off)) =
                    (audio_svc.doorbell_write_fd(q), doorbell_offset(KOSM_BUS_SVC_AUDIO, q))
                {
                    doorbells.push(DoorbellInfo {
                        fd,
                        service_id: KOSM_BUS_SVC_AUDIO,
                        queue_id: q,
                        bar0_offset: bar0_off,
                    });
                }
            }
        }

        Ok(Self {
            mmio,
            callbacks,
            input,
            fs,
            stream,
            net,
            audio,
            _admin_shm: admin_shm,
            slices,
            doorbells,
        })
    }

    /// Resets MMIO registers, Service Directory state, and per-service ring epochs.
    pub fn reset(&self) {
        if let Ok(mut guard) = self.mmio.lock() {
            guard.reset();
        }
        self.reset_service_backends(None);
    }

    /// Updates VM running/paused state, refreshing the Admin Page clock seqlock and
    /// asserting Admin MSI-X vector 0 on resume (`running == true`).
    pub fn vm_state_change(&self, running: bool) {
        if let Some(ref audio_svc) = self.audio {
            audio_svc.vm_state_change(running);
        }
        let should_notify = self
            .mmio
            .lock()
            .map(|mut guard| guard.vm_state_change(running))
            .unwrap_or(false);
        if should_notify {
            self.callbacks.raise_msix(u32::from(KOSM_BUS_MSIX_ADMIN));
        }
    }

    /// Handles BAR 0 MMIO read (`Page 0` registers and Service Directory).
    pub fn mmio_read(&self, offset: u64, size: u32) -> u64 {
        self.mmio.lock().map(|mut guard| guard.read(offset, size)).unwrap_or(0)
    }

    /// Handles BAR 0 MMIO write (`Page 0` registers and Doorbell Pages `1..16`).
    pub fn mmio_write(&self, offset: u64, value: u64, size: u32) {
        let db_base = u64::from(KOSM_BUS_DOORBELL_BASE);
        let db_end = u64::from(KOSM_BUS_DOORBELL_END);
        if (db_base..db_end).contains(&offset) {
            let rel = offset - db_base;
            let service_id = (rel / u64::from(KOSM_BUS_PAGE_SIZE)) as u32;
            let page_off = (rel % u64::from(KOSM_BUS_PAGE_SIZE)) as u32;
            let queue_id = page_off / KOSM_BUS_DOORBELL_STRIDE;
            self.doorbell_kick(service_id, queue_id, value);
            return;
        }

        let action = self
            .mmio
            .lock()
            .map(|mut guard| guard.write(offset, value, size))
            .unwrap_or(MmioWriteAction::None);

        match action {
            MmioWriteAction::None => {}
            MmioWriteAction::ResetDevice => self.reset_service_backends(None),
            MmioWriteAction::ResetService(svc) => self.reset_service_backends(Some(svc)),
        }
    }

    /// Lock-free non-blocking doorbell kick for `(service_id, queue_id)`.
    pub fn doorbell_kick(&self, service_id: u32, queue_id: u32, _value: u64) {
        match service_id {
            KOSM_BUS_SVC_FS => {
                if let Some(ref fs_svc) = self.fs {
                    fs_svc.kick_doorbell(queue_id);
                }
            }
            KOSM_BUS_SVC_STREAM => {
                if let Some(ref st) = self.stream {
                    st.kick_doorbell(queue_id);
                }
            }
            KOSM_BUS_SVC_NET => {
                if let Some(ref net_svc) = self.net {
                    net_svc.kick_doorbell(queue_id);
                }
            }
            KOSM_BUS_SVC_AUDIO => {
                if let Some(ref audio_svc) = self.audio {
                    audio_svc.kick_doorbell(queue_id);
                }
            }
            _ => {}
        }
    }

    /// Reads and/or updates the atomic Kosm-Audio mixer volume (`0..=255`) and mute state.
    /// Returns `None` if the audio service is not enabled.
    #[inline]
    pub fn audio_mixer(&self, set: bool, level: u8, muted: bool) -> Option<(u8, bool)> {
        self.audio.as_ref().map(|a| a.mixer(set, level, muted))
    }

    /// Returns the immutable list of BAR 4 SHM slices owned by this host.
    #[inline]
    pub fn slices(&self) -> &[SliceInfo] {
        &self.slices
    }

    /// Returns the immutable list of doorbell write-end descriptors owned by this host.
    #[inline]
    pub fn doorbells(&self) -> &[DoorbellInfo] {
        &self.doorbells
    }

    fn reset_service_backends(&self, target_svc: Option<u32>) {
        if (target_svc.is_none() || target_svc == Some(KOSM_BUS_SVC_INPUT))
            && let Some(ref inp) = self.input
        {
            inp.reset();
        }
        if (target_svc.is_none() || target_svc == Some(KOSM_BUS_SVC_FS))
            && let Some(ref fs_svc) = self.fs
        {
            fs_svc.reset();
        }
        if (target_svc.is_none() || target_svc == Some(KOSM_BUS_SVC_STREAM))
            && let Some(ref st) = self.stream
        {
            st.reset();
        }
        if (target_svc.is_none() || target_svc == Some(KOSM_BUS_SVC_NET))
            && let Some(ref net_svc) = self.net
        {
            net_svc.reset();
        }
        if (target_svc.is_none() || target_svc == Some(KOSM_BUS_SVC_AUDIO))
            && let Some(ref audio_svc) = self.audio
        {
            audio_svc.reset();
        }
    }
}

#[cfg(target_os = "macos")]
impl Drop for KosmBusHost {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.mmio.lock() {
            guard.mark_host_gone();
        }
        // Explicitly stop services before `_admin_shm` drops.
        self.input.take();
        self.fs.take();
        self.stream.take();
        self.net.take();
        self.audio.take();
    }
}

#[cfg(not(target_os = "macos"))]
impl KosmBusHost {
    pub fn create(_cfg: HostConfig) -> io::Result<Self> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "guesthouse-kosm-bus-host is only supported on macOS",
        ))
    }

    pub fn reset(&self) {}
    pub fn vm_state_change(&self, _running: bool) {}
    pub fn mmio_read(&self, _offset: u64, _size: u32) -> u64 {
        0
    }
    pub fn mmio_write(&self, _offset: u64, _value: u64, _size: u32) {}
    pub fn doorbell_kick(&self, _service_id: u32, _queue_id: u32, _value: u64) {}
    pub fn audio_mixer(&self, _set: bool, _level: u8, _muted: bool) -> Option<(u8, bool)> {
        None
    }
    pub fn slices(&self) -> &[SliceInfo] {
        &self.slices
    }
    pub fn doorbells(&self) -> &[DoorbellInfo] {
        &self.doorbells
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use crate::ffi::{
        KosmBusAudioConfig, KosmBusDoorbellInfo, KosmBusFsConfig, KosmBusHostConfig,
        KosmBusNetConfig, KosmBusNetGuestFwd, KosmBusNetHostFwd, KosmBusSliceInfo,
        kosm_bus_host_audio_mixer, kosm_bus_host_create, kosm_bus_host_destroy,
        kosm_bus_host_doorbell_kick, kosm_bus_host_list_doorbells, kosm_bus_host_list_slices,
        kosm_bus_host_mmio_read, kosm_bus_host_mmio_write, kosm_bus_host_reset,
        kosm_bus_host_vm_state_change,
    };
    use guesthouse_kosm_bus_proto::{
        KOSM_AUDIO_MAGIC, KOSM_BUS_ADMIN_MAGIC, KOSM_BUS_BAR4_DEFAULT_SIZE,
        KOSM_BUS_F_CLOCK_SYNC, KOSM_BUS_F_MSIX, KOSM_BUS_F_SHM_BAR4, KOSM_BUS_F_SVC_ADMIN,
        KOSM_BUS_F_SVC_AUDIO, KOSM_BUS_F_SVC_FS, KOSM_BUS_F_SVC_INPUT, KOSM_BUS_F_SVC_NET,
        KOSM_BUS_F_SVC_STREAM, KOSM_BUS_HOST_PAUSED, KOSM_BUS_HOST_READY, KOSM_BUS_MAGIC,
        KOSM_BUS_MSIX_INPUT_BASE, KOSM_BUS_MSIX_STREAM_AGENT, KOSM_BUS_MSIX_STREAM_DROP,
        KOSM_BUS_MSIX_STREAM_VDEC, KOSM_BUS_PROTO_VER, KOSM_BUS_REG_ACK_FEATURES_LO,
        KOSM_BUS_REG_DEVICE_STATUS, KOSM_BUS_REG_FEATURES_LO, KOSM_BUS_REG_MAGIC,
        KOSM_BUS_REG_NUM_SERVICES, KOSM_BUS_REG_PROTO_VER, KOSM_BUS_REG_SHM_BAR4_SIZE,
        KOSM_BUS_REG_SVC_ARG0_LO, KOSM_BUS_REG_SVC_CMD, KOSM_BUS_REG_SVC_SELECT,
        KOSM_BUS_REG_SVC_STATUS, KOSM_BUS_REG_VTIMER_OFFSET, KOSM_BUS_REG_VTIMER_OFFSET_HI,
        KOSM_BUS_REG_VTIMER_OFFSET_LO, KOSM_BUS_RING_MAGIC, KOSM_BUS_STATUS_GUEST_OK,
        KOSM_BUS_STATUS_HOST_READY, KOSM_BUS_STATUS_PAUSED, KOSM_BUS_SVC_CMD_BIND_RING,
        KOSM_BUS_SVC_CMD_DISABLE_SVC, KOSM_BUS_SVC_CMD_ENABLE_SVC, KOSM_BUS_SVC_CMD_RESET_SVC,
        KOSM_BUS_SVC_COUNT_V1, KOSM_BUS_SVC_F_BAR4_SHM, KOSM_BUS_SVC_F_ENABLED,
        KOSM_BUS_SVC_F_ISOLATED_FD, KOSM_BUS_SVC_STATE_ACTIVE, KOSM_BUS_SVC_STATE_OFFLINE,
        KOSM_BUS_SVC_STATE_READY, KOSM_BUS_SVC_STATUS_EINVAL, KOSM_BUS_SVC_STATUS_ENOENT,
        KOSM_BUS_SVC_STATUS_ENOSYS, KOSM_BUS_SVC_STATUS_OK, KOSM_DROP_SPACE_WAKE_FILE,
        KOSM_FS_CTRL_MAGIC, KOSM_FS_CTRL_OFF, KOSM_INPUT_CAP_KBD, KOSM_INPUT_CAP_MOUSE,
        KOSM_INPUT_CAP_TABLET, KOSM_INPUT_SHM_FILE, KOSM_INPUT_SLICE_CAPACITY,
        KOSM_INPUT_SLICE_DESC_OFFSET, KOSM_INPUT_SLICE_ENTRY_SIZE, KOSM_INPUT_SVC_STATE_CAPS_OFF,
        KOSM_INPUT_WAKE_FILE, KOSM_IRQ_ALWAYS, KOSM_IRQ_FIRED, KOSM_NET_DEFAULT_GUEST_IPV4,
        KOSM_NET_MAGIC, KOSM_STREAM_AGENT_RX_DATA_SIZE, KOSM_STREAM_AGENT_RX_OFFSET,
        KOSM_STREAM_AGENT_SOCK, KOSM_STREAM_AGENT_TX_DATA_SIZE, KOSM_STREAM_AGENT_TX_OFFSET,
        KOSM_STREAM_CH_AGENT, KOSM_STREAM_CH_DROP, KOSM_STREAM_CH_VDEC,
        KOSM_STREAM_DROP_RX_DATA_SIZE, KOSM_STREAM_DROP_RX_OFFSET, KOSM_STREAM_DROP_TX_OFFSET,
        KOSM_STREAM_RING_DATA_OFFSET, KOSM_STREAM_SHM_FILE, KOSM_STREAM_STATE_DIRECT_SHM_OFF,
        KOSM_STREAM_STATE_HOST_CONN_OFF, KOSM_STREAM_VDEC_RX_DATA_SIZE,
        KOSM_STREAM_VDEC_RX_OFFSET, KOSM_STREAM_VDEC_SOCK, KOSM_STREAM_VDEC_TX_DATA_SIZE,
        KOSM_STREAM_VDEC_TX_OFFSET, KOSM_STREAM_WAKE_FILE, KOSM_VDEC_SHM_MAGIC,
        KOSM_VDEC_SHM_NUM_FDS, KOSM_VDEC_SHM_VERSION, KosmAdminPage, KosmAudioHeader,
        KosmFsCtrlHeader, KosmInputEvent, KosmNetHeader, KosmRingHdr, KosmVdecShmHello,
        dekker_mark_sleeping, dekker_try_wake, irq_arm, irq_try_fire, svc_dir_offset,
    };
    use std::ffi::{CStr, CString, c_char};
    use std::io::{Read, Write};
    use std::mem::{align_of, offset_of, size_of};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::net::UnixStream;
    use std::path::Path;
    use std::process::Command;
    use std::sync::Condvar;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread;
    use std::time::{Duration, Instant};

    struct TempRunDir(PathBuf);

    impl TempRunDir {
        fn new(label: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            // Keep path short (< 60 bytes) so Unix socket sun_path stays well under 104 bytes.
            let dir = PathBuf::from(format!(
                "/tmp/kbh_{}_{}_{}",
                label,
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("create temp run_dir");
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempRunDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct MsixRecorder {
        counts: Mutex<[u64; 64]>,
        cv: Condvar,
    }

    impl MsixRecorder {
        fn new() -> Arc<Self> {
            Arc::new(Self { counts: Mutex::new([0; 64]), cv: Condvar::new() })
        }

        fn record(&self, vec: u32) {
            if let Ok(mut g) = self.counts.lock() {
                if (vec as usize) < g.len() {
                    g[vec as usize] += 1;
                }
                self.cv.notify_all();
            }
        }

        fn count(&self, vec: u32) -> u64 {
            self.counts.lock().unwrap()[vec as usize]
        }

        fn wait_at_least(&self, vec: u32, min_count: u64, timeout: Duration) -> u64 {
            let deadline = Instant::now() + timeout;
            let mut g = self.counts.lock().unwrap();
            while g[vec as usize] < min_count {
                let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                    break;
                };
                let (next, res) = self.cv.wait_timeout(g, rem).unwrap();
                g = next;
                if res.timed_out() {
                    break;
                }
            }
            g[vec as usize]
        }
    }

    struct MappedView {
        ptr: *mut u8,
        len: usize,
    }

    unsafe impl Send for MappedView {}
    unsafe impl Sync for MappedView {}

    impl MappedView {
        fn map_fd(fd: RawFd, len: usize) -> Self {
            let ptr = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    len,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_SHARED,
                    fd,
                    0,
                )
            };
            assert_ne!(ptr, libc::MAP_FAILED, "mmap failed: {}", io::Error::last_os_error());
            Self { ptr: ptr.cast(), len }
        }

        fn ring_hdr(&self, offset: usize) -> &KosmRingHdr {
            assert!(offset + size_of::<KosmRingHdr>() <= self.len);
            unsafe { &*self.ptr.add(offset).cast::<KosmRingHdr>() }
        }

        fn admin_page(&self) -> &KosmAdminPage {
            assert!(size_of::<KosmAdminPage>() <= self.len);
            unsafe { &*self.ptr.cast::<KosmAdminPage>() }
        }

        fn fs_ctrl_header(&self) -> &KosmFsCtrlHeader {
            let off = KOSM_FS_CTRL_OFF as usize;
            assert!(off + size_of::<KosmFsCtrlHeader>() <= self.len);
            unsafe { &*self.ptr.add(off).cast::<KosmFsCtrlHeader>() }
        }

        fn net_header(&self) -> &KosmNetHeader {
            assert!(size_of::<KosmNetHeader>() <= self.len);
            unsafe { &*self.ptr.cast::<KosmNetHeader>() }
        }

        fn audio_header(&self) -> &KosmAudioHeader {
            assert!(size_of::<KosmAudioHeader>() <= self.len);
            unsafe { &*self.ptr.cast::<KosmAudioHeader>() }
        }
    }

    impl Drop for MappedView {
        fn drop(&mut self) {
            unsafe {
                libc::munmap(self.ptr.cast(), self.len);
            }
        }
    }

    fn make_host(
        run_dir: &Path,
        service_mask: u32,
        msix: Arc<MsixRecorder>,
        clock_val: Arc<AtomicU64>,
    ) -> KosmBusHost {
        let m = Arc::clone(&msix);
        let c = Arc::clone(&clock_val);
        KosmBusHost::create(HostConfig {
            run_dir: run_dir.to_path_buf(),
            service_mask,
            callbacks: HostCallbacks {
                raise_msix: RaiseMsixHandler::Rust(Arc::new(move |v| m.record(v))),
                clock_offset: ClockOffsetHandler::Rust(Arc::new(move || c.load(Ordering::Relaxed))),
            },
            fs: None,
            net: None,
            audio: None,
        })
        .expect("create KosmBusHost")
    }

    #[test]
    fn mmio_service_directory_and_admin_clock_resume() {
        let dir = TempRunDir::new("mmio");
        let msix = MsixRecorder::new();
        let clock = Arc::new(AtomicU64::new(0x1122_3344_5566_7788));
        let host = make_host(
            dir.path(),
            KOSM_BUS_HOST_SVC_INPUT | KOSM_BUS_HOST_SVC_STREAM,
            Arc::clone(&msix),
            Arc::clone(&clock),
        );

        // Global identification & geometry registers
        assert_eq!(host.mmio_read(u64::from(KOSM_BUS_REG_MAGIC), 4), u64::from(KOSM_BUS_MAGIC));
        assert_eq!(
            host.mmio_read(u64::from(KOSM_BUS_REG_PROTO_VER), 4),
            u64::from(KOSM_BUS_PROTO_VER)
        );
        assert_eq!(
            host.mmio_read(u64::from(KOSM_BUS_REG_DEVICE_STATUS), 4),
            u64::from(KOSM_BUS_STATUS_HOST_READY)
        );
        assert_eq!(
            host.mmio_read(u64::from(KOSM_BUS_REG_NUM_SERVICES), 4),
            u64::from(KOSM_BUS_SVC_COUNT_V1)
        );
        assert_eq!(
            host.mmio_read(u64::from(KOSM_BUS_REG_SHM_BAR4_SIZE), 8),
            KOSM_BUS_BAR4_DEFAULT_SIZE
        );

        // Features negotiation masks out unsupported bits
        let offered = host.mmio_read(u64::from(KOSM_BUS_REG_FEATURES_LO), 8);
        assert_ne!(offered & KOSM_BUS_F_MSIX, 0);
        assert_ne!(offered & KOSM_BUS_F_SHM_BAR4, 0);
        assert_ne!(offered & KOSM_BUS_F_CLOCK_SYNC, 0);
        assert_ne!(offered & KOSM_BUS_F_SVC_ADMIN, 0);
        assert_ne!(offered & KOSM_BUS_F_SVC_INPUT, 0);
        assert_ne!(offered & KOSM_BUS_F_SVC_STREAM, 0);

        host.mmio_write(u64::from(KOSM_BUS_REG_ACK_FEATURES_LO), u64::MAX, 8);
        assert_eq!(host.mmio_read(u64::from(KOSM_BUS_REG_ACK_FEATURES_LO), 8), offered);

        // Guest marks GUEST_OK while host keeps HOST_READY
        host.mmio_write(
            u64::from(KOSM_BUS_REG_DEVICE_STATUS),
            u64::from(KOSM_BUS_STATUS_GUEST_OK),
            4,
        );
        assert_eq!(
            host.mmio_read(u64::from(KOSM_BUS_REG_DEVICE_STATUS), 4),
            u64::from(KOSM_BUS_STATUS_HOST_READY | KOSM_BUS_STATUS_GUEST_OK)
        );

        // Paired LO/HI and 64-bit VTIMER_OFFSET reads
        assert_eq!(host.mmio_read(u64::from(KOSM_BUS_REG_VTIMER_OFFSET), 8), 0x1122_3344_5566_7788);
        let lo = host.mmio_read(u64::from(KOSM_BUS_REG_VTIMER_OFFSET_LO), 4);
        let hi = host.mmio_read(u64::from(KOSM_BUS_REG_VTIMER_OFFSET_HI), 4);
        assert_eq!(lo | (hi << 32), 0x1122_3344_5566_7788);

        // Service Directory entries: Input (2), Stream (4), offline FS (3)
        let stream_dir = u64::from(svc_dir_offset(KOSM_BUS_SVC_STREAM).unwrap());
        assert_eq!(host.mmio_read(stream_dir, 4), u64::from(KOSM_BUS_SVC_STREAM));
        let stream_flags = host.mmio_read(stream_dir + 8, 4) as u32;
        assert_ne!(stream_flags & KOSM_BUS_SVC_F_ENABLED, 0);
        assert_ne!(stream_flags & KOSM_BUS_SVC_F_BAR4_SHM, 0);
        assert_ne!(stream_flags & KOSM_BUS_SVC_F_ISOLATED_FD, 0);
        assert_eq!(host.mmio_read(stream_dir + 12, 4), u64::from(KOSM_BUS_SVC_STATE_READY));
        assert_eq!(host.mmio_read(stream_dir + 16, 2), u64::from(KOSM_STREAM_NUM_QUEUES));
        assert_eq!(host.mmio_read(stream_dir + 18, 2), 10); // msix_base
        assert_eq!(host.mmio_read(stream_dir + 20, 2), 6); // msix_count
        assert_eq!(host.mmio_read(stream_dir + 22, 2), 5); // doorbell_page = svc_id + 1
        assert_eq!(host.mmio_read(stream_dir + 24, 8), KOSM_BUS_BAR4_STREAM_OFFSET);
        assert_eq!(host.mmio_read(stream_dir + 32, 8), KOSM_BUS_BAR4_STREAM_SIZE);

        let fs_dir = u64::from(svc_dir_offset(KOSM_BUS_SVC_FS).unwrap());
        assert_eq!(host.mmio_read(fs_dir + 8, 4), 0);
        assert_eq!(host.mmio_read(fs_dir + 12, 4), u64::from(KOSM_BUS_SVC_STATE_OFFLINE));

        // SVC_CMD state transitions
        host.mmio_write(u64::from(KOSM_BUS_REG_SVC_SELECT), u64::from(KOSM_BUS_SVC_STREAM), 4);
        host.mmio_write(u64::from(KOSM_BUS_REG_SVC_CMD), u64::from(KOSM_BUS_SVC_CMD_ENABLE_SVC), 4);
        assert_eq!(
            host.mmio_read(u64::from(KOSM_BUS_REG_SVC_STATUS), 4),
            u64::from(KOSM_BUS_SVC_STATUS_OK)
        );
        assert_eq!(host.mmio_read(stream_dir + 12, 4), u64::from(KOSM_BUS_SVC_STATE_ACTIVE));

        host.mmio_write(u64::from(KOSM_BUS_REG_SVC_ARG0_LO), 9, 8);
        host.mmio_write(u64::from(KOSM_BUS_REG_SVC_CMD), u64::from(KOSM_BUS_SVC_CMD_BIND_RING), 4);
        assert_eq!(
            host.mmio_read(u64::from(KOSM_BUS_REG_SVC_STATUS), 4),
            u64::from(KOSM_BUS_SVC_STATUS_OK)
        );

        host.mmio_write(u64::from(KOSM_BUS_REG_SVC_ARG0_LO), 10, 8);
        host.mmio_write(u64::from(KOSM_BUS_REG_SVC_CMD), u64::from(KOSM_BUS_SVC_CMD_BIND_RING), 4);
        assert_eq!(
            host.mmio_read(u64::from(KOSM_BUS_REG_SVC_STATUS), 4),
            u64::from(KOSM_BUS_SVC_STATUS_EINVAL)
        );

        let epoch_before = host.mmio_read(stream_dir + 48, 4);
        host.mmio_write(u64::from(KOSM_BUS_REG_SVC_CMD), u64::from(KOSM_BUS_SVC_CMD_RESET_SVC), 4);
        assert_eq!(host.mmio_read(stream_dir + 48, 4), epoch_before + 1);
        assert_eq!(host.mmio_read(stream_dir + 12, 4), u64::from(KOSM_BUS_SVC_STATE_READY));

        host.mmio_write(
            u64::from(KOSM_BUS_REG_SVC_CMD),
            u64::from(KOSM_BUS_SVC_CMD_DISABLE_SVC),
            4,
        );
        assert_eq!(
            host.mmio_read(u64::from(KOSM_BUS_REG_SVC_STATUS), 4),
            u64::from(KOSM_BUS_SVC_STATUS_OK)
        );

        host.mmio_write(u64::from(KOSM_BUS_REG_SVC_CMD), 99, 4);
        assert_eq!(
            host.mmio_read(u64::from(KOSM_BUS_REG_SVC_STATUS), 4),
            u64::from(KOSM_BUS_SVC_STATUS_ENOSYS)
        );

        host.mmio_write(u64::from(KOSM_BUS_REG_SVC_SELECT), u64::from(KOSM_BUS_SVC_FS), 4);
        host.mmio_write(u64::from(KOSM_BUS_REG_SVC_CMD), u64::from(KOSM_BUS_SVC_CMD_ENABLE_SVC), 4);
        assert_eq!(
            host.mmio_read(u64::from(KOSM_BUS_REG_SVC_STATUS), 4),
            u64::from(KOSM_BUS_SVC_STATUS_ENOENT)
        );

        // Verify slices & admin page clock seqlock update on vm_state_change(true)
        assert_eq!(host.slices().len(), 4);
        assert_eq!(host.doorbells().len(), KOSM_STREAM_NUM_QUEUES as usize);
        let admin_slice = host
            .slices()
            .iter()
            .find(|s| s.service_id == KOSM_BUS_SVC_ADMIN)
            .expect("admin slice");
        let admin_map = MappedView::map_fd(admin_slice.fd, admin_slice.size as usize);
        let admin_page = admin_map.admin_page();
        assert_eq!(admin_page.magic.load(Ordering::Acquire), KOSM_BUS_ADMIN_MAGIC);
        assert_eq!(admin_page.active_features.load(Ordering::Acquire), offered);

        host.vm_state_change(false);
        assert_ne!(
            host.mmio_read(u64::from(KOSM_BUS_REG_DEVICE_STATUS), 4)
                & u64::from(KOSM_BUS_STATUS_PAUSED),
            0
        );
        assert_eq!(admin_page.host_state.load(Ordering::Acquire), KOSM_BUS_HOST_PAUSED);

        clock.store(0xfeed_face_cafe_babe, Ordering::Relaxed);
        host.vm_state_change(true);
        assert_eq!(
            host.mmio_read(u64::from(KOSM_BUS_REG_DEVICE_STATUS), 4)
                & u64::from(KOSM_BUS_STATUS_PAUSED),
            0
        );
        assert_eq!(admin_page.host_state.load(Ordering::Acquire), KOSM_BUS_HOST_READY);
        let sample = admin_page.read_clock(8).expect("clock sample after resume");
        assert_eq!(sample.vtimer_offset, 0xfeed_face_cafe_babe);
        assert!(sample.host_counter > 0);
        assert!(sample.counter_frequency > 0);
        assert_eq!(msix.count(u32::from(KOSM_BUS_MSIX_ADMIN)), 1);
    }

    #[test]
    fn input_slice_wake_raises_msix_4_with_coalescing() {
        let dir = TempRunDir::new("input");
        let msix = MsixRecorder::new();
        let host = make_host(
            dir.path(),
            KOSM_BUS_HOST_SVC_INPUT,
            Arc::clone(&msix),
            Arc::new(AtomicU64::new(0)),
        );

        let inp_slice = host
            .slices()
            .iter()
            .find(|s| s.service_id == KOSM_BUS_SVC_INPUT)
            .expect("input slice");
        assert_eq!(inp_slice.bar4_offset, KOSM_BUS_BAR4_INPUT_OFFSET);
        assert_eq!(inp_slice.size, KOSM_BUS_BAR4_INPUT_SIZE);
        assert!(dir.path().join(KOSM_INPUT_SHM_FILE).is_file());

        let view = MappedView::map_fd(inp_slice.fd, inp_slice.size as usize);
        let hdr = view.ring_hdr(0);
        assert_eq!(hdr.magic.load(Ordering::Acquire), KOSM_BUS_RING_MAGIC);
        assert_eq!(hdr.capacity.load(Ordering::Relaxed), KOSM_INPUT_SLICE_CAPACITY);
        assert_eq!(hdr.entry_size.load(Ordering::Relaxed), KOSM_INPUT_SLICE_ENTRY_SIZE);
        assert_eq!(hdr.desc_offset.load(Ordering::Relaxed), KOSM_INPUT_SLICE_DESC_OFFSET);
        assert_eq!(hdr.msix_vector.load(Ordering::Relaxed), u32::from(KOSM_BUS_MSIX_INPUT_BASE));
        assert_eq!(
            hdr.svc_state_load_u32(KOSM_INPUT_SVC_STATE_CAPS_OFF, Ordering::Acquire),
            KOSM_INPUT_CAP_MOUSE | KOSM_INPUT_CAP_TABLET | KOSM_INPUT_CAP_KBD
        );

        // Write a KosmInputEvent into slot 0 and wake via kosm-input.wake
        let ev = KosmInputEvent { kind: 8, flags: 1, pad: 0, code: 12, value: -7, seq_or_ts: 1 };
        unsafe {
            std::ptr::write(
                view.ptr.add(KOSM_INPUT_SLICE_DESC_OFFSET as usize).cast::<KosmInputEvent>(),
                ev,
            );
        }
        hdr.head.store(1, Ordering::Release);

        let c_wake = CString::new(dir.path().join(KOSM_INPUT_WAKE_FILE).as_os_str().as_bytes())
            .expect("c_wake");
        let wake_fd = unsafe {
            let raw = libc::open(c_wake.as_ptr(), libc::O_WRONLY | libc::O_NONBLOCK | libc::O_CLOEXEC);
            assert!(raw >= 0, "open kosm-input.wake failed: {}", io::Error::last_os_error());
            OwnedFd::from_raw_fd(raw)
        };

        // 1. Default KOSM_IRQ_ALWAYS fires MSI-X 4
        let one = [1u8; 1];
        assert_eq!(unsafe { libc::write(wake_fd.as_raw_fd(), one.as_ptr().cast(), 1) }, 1);
        assert_eq!(
            msix.wait_at_least(u32::from(KOSM_BUS_MSIX_INPUT_BASE), 1, Duration::from_secs(2)),
            1
        );

        // 2. Direct wake while ARMED transitions ARMED -> FIRED and raises MSI-X 4.
        irq_arm(&hdr.irq_state);
        assert_eq!(unsafe { libc::write(wake_fd.as_raw_fd(), one.as_ptr().cast(), 1) }, 1);
        assert_eq!(
            msix.wait_at_least(u32::from(KOSM_BUS_MSIX_INPUT_BASE), 2, Duration::from_secs(2)),
            2
        );
        assert_eq!(hdr.irq_state.load(Ordering::Acquire), KOSM_IRQ_FIRED);

        // 3. Producer-side ARMED -> FIRED CAS (matching mac/host InputRingWriter) followed
        //    by writing `kosm-input.wake` MUST still deliver MSI-X 4 (no double-CAS drop).
        irq_arm(&hdr.irq_state);
        assert!(irq_try_fire(&hdr.irq_state));
        assert_eq!(hdr.irq_state.load(Ordering::Acquire), KOSM_IRQ_FIRED);
        assert_eq!(unsafe { libc::write(wake_fd.as_raw_fd(), one.as_ptr().cast(), 1) }, 1);
        assert_eq!(
            msix.wait_at_least(u32::from(KOSM_BUS_MSIX_INPUT_BASE), 3, Duration::from_secs(2)),
            3
        );
    }

    /// Guest-side helper writing `data` into a byte-stream TX ring with Dekker wakeup.
    fn guest_stream_write_all(
        view: &MappedView,
        ring_off: usize,
        cap: usize,
        data: &[u8],
        kick_tx: impl Fn(),
    ) {
        let hdr = view.ring_hdr(ring_off);
        let data_base = unsafe { view.ptr.add(ring_off + KOSM_STREAM_RING_DATA_OFFSET as usize) };
        let mask = (cap - 1) as u64;
        let mut written = 0usize;

        while written < data.len() {
            let head = hdr.head.load(Ordering::Relaxed);
            let tail = hdr.tail.load(Ordering::Acquire);
            let used = head.wrapping_sub(tail) as usize;
            let free = cap - used;
            if free == 0 {
                dekker_mark_sleeping(&hdr.prod_sleeping);
                if (head.wrapping_sub(hdr.tail.load(Ordering::Acquire)) as usize) < cap {
                    hdr.prod_sleeping.store(0, Ordering::Release);
                    continue;
                }
                kick_tx();
                thread::sleep(Duration::from_micros(200));
                continue;
            }
            let chunk = free.min(data.len() - written);
            let pos = (head & mask) as usize;
            let first = chunk.min(cap - pos);
            let second = chunk - first;
            unsafe {
                std::ptr::copy_nonoverlapping(
                    data.as_ptr().add(written),
                    data_base.add(pos),
                    first,
                );
                if second > 0 {
                    std::ptr::copy_nonoverlapping(
                        data.as_ptr().add(written + first),
                        data_base,
                        second,
                    );
                }
            }
            hdr.head.store(head.wrapping_add(chunk as u64), Ordering::Release);
            if dekker_try_wake(&hdr.cons_sleeping) {
                kick_tx();
            }
            written += chunk;
        }
    }

    /// Guest-side helper reading exactly `total` bytes from a byte-stream RX ring.
    fn guest_stream_read_exact(
        view: &MappedView,
        ring_off: usize,
        cap: usize,
        total: usize,
        kick_rx: impl Fn(),
    ) -> Vec<u8> {
        let hdr = view.ring_hdr(ring_off);
        let data_base = unsafe { view.ptr.add(ring_off + KOSM_STREAM_RING_DATA_OFFSET as usize) };
        let mask = (cap - 1) as u64;
        let mut out = vec![0u8; total];
        let mut got = 0usize;
        let deadline = Instant::now() + Duration::from_secs(10);

        while got < total {
            assert!(Instant::now() < deadline, "timed out reading stream RX ring ({got}/{total})");
            let tail = hdr.tail.load(Ordering::Relaxed);
            let head = hdr.head.load(Ordering::Acquire);
            let avail = head.wrapping_sub(tail) as usize;
            if avail == 0 {
                thread::sleep(Duration::from_micros(100));
                continue;
            }
            let chunk = avail.min(total - got);
            let pos = (tail & mask) as usize;
            let first = chunk.min(cap - pos);
            let second = chunk - first;
            unsafe {
                std::ptr::copy_nonoverlapping(
                    data_base.add(pos),
                    out.as_mut_ptr().add(got),
                    first,
                );
                if second > 0 {
                    std::ptr::copy_nonoverlapping(
                        data_base,
                        out.as_mut_ptr().add(got + first),
                        second,
                    );
                }
            }
            hdr.tail.store(tail.wrapping_add(chunk as u64), Ordering::Release);
            if dekker_try_wake(&hdr.prod_sleeping) {
                kick_rx();
            }
            got += chunk;
        }
        out
    }

    fn pattern_bytes(len: usize, seed: u8) -> Vec<u8> {
        (0..len).map(|i| seed.wrapping_add((i as u8).wrapping_mul(31)).wrapping_add((i >> 8) as u8)).collect()
    }

    #[test]
    fn agent_socket_bidirectional_loopback_64k_and_4m() {
        let dir = TempRunDir::new("agent");
        let msix = MsixRecorder::new();
        let host = Arc::new(make_host(
            dir.path(),
            KOSM_BUS_HOST_SVC_STREAM,
            Arc::clone(&msix),
            Arc::new(AtomicU64::new(0)),
        ));

        let stream_slice = host
            .slices()
            .iter()
            .find(|s| s.service_id == KOSM_BUS_SVC_STREAM && s.bar4_offset == KOSM_BUS_BAR4_STREAM_OFFSET)
            .expect("stream slice");
        let view = Arc::new(MappedView::map_fd(stream_slice.fd, stream_slice.size as usize));
        let tx_hdr = view.ring_hdr(KOSM_STREAM_AGENT_TX_OFFSET as usize);
        let rx_hdr = view.ring_hdr(KOSM_STREAM_AGENT_RX_OFFSET as usize);
        assert_eq!(tx_hdr.svc_state_load_u32(KOSM_STREAM_STATE_HOST_CONN_OFF, Ordering::Acquire), 0);
        assert_eq!(tx_hdr.svc_state_load_u32(KOSM_STREAM_STATE_DIRECT_SHM_OFF, Ordering::Acquire), 0);

        let sock_path = dir.path().join(KOSM_STREAM_AGENT_SOCK);
        let mut client = UnixStream::connect(&sock_path).expect("connect agent.sock");
        client.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        client.set_write_timeout(Some(Duration::from_secs(5))).unwrap();

        // Wait for host_connected = 1 and MSI-X 10
        assert!(
            msix.wait_at_least(u32::from(KOSM_BUS_MSIX_STREAM_AGENT), 1, Duration::from_secs(2))
                >= 1
        );
        assert_eq!(tx_hdr.svc_state_load_u32(KOSM_STREAM_STATE_HOST_CONN_OFF, Ordering::Acquire), 1);
        assert_eq!(rx_hdr.svc_state_load_u32(KOSM_STREAM_STATE_HOST_CONN_OFF, Ordering::Acquire), 1);

        let tx_db_off = u64::from(doorbell_offset(KOSM_BUS_SVC_STREAM, KOSM_STREAM_CH_AGENT * 2).unwrap());
        let rx_db_off = u64::from(doorbell_offset(KOSM_BUS_SVC_STREAM, KOSM_STREAM_CH_AGENT * 2 + 1).unwrap());

        // Phase 1: 64 KiB bidirectional test
        let tx_64k = pattern_bytes(64 * 1024, 0x17);
        let rx_64k = pattern_bytes(64 * 1024, 0xA3);
        guest_stream_write_all(
            &view,
            KOSM_STREAM_AGENT_TX_OFFSET as usize,
            KOSM_STREAM_AGENT_TX_DATA_SIZE as usize,
            &tx_64k,
            || host.mmio_write(tx_db_off, 1, 4),
        );
        let mut host_got_64k = vec![0u8; tx_64k.len()];
        client.read_exact(&mut host_got_64k).expect("host read 64k");
        assert_eq!(host_got_64k, tx_64k);

        client.write_all(&rx_64k).expect("host write 64k");
        let guest_got_64k = guest_stream_read_exact(
            &view,
            KOSM_STREAM_AGENT_RX_OFFSET as usize,
            KOSM_STREAM_AGENT_RX_DATA_SIZE as usize,
            rx_64k.len(),
            || host.mmio_write(rx_db_off, 1, 4),
        );
        assert_eq!(guest_got_64k, rx_64k);

        // Phase 2: 4 MiB simultaneous full-duplex stream (8x ring capacity -> wrap + backpressure)
        let tx_4m = pattern_bytes(4 * 1024 * 1024, 0x55);
        let rx_4m = pattern_bytes(4 * 1024 * 1024, 0xCC);

        let mut client_reader = client.try_clone().expect("clone socket");
        let tx_4m_expected = tx_4m.clone();
        let rx_4m_to_send = rx_4m.clone();

        let host_rx_thr = thread::spawn(move || {
            let mut got = vec![0u8; tx_4m_expected.len()];
            client_reader.read_exact(&mut got).expect("host read 4m");
            assert_eq!(got, tx_4m_expected);
        });
        let host_tx_thr = thread::spawn(move || {
            client.write_all(&rx_4m_to_send).expect("host write 4m");
            // Drop socket after write completes to test clean EOF detection below.
            drop(client);
        });

        let view_tx = Arc::clone(&view);
        let host_tx = Arc::clone(&host);
        let guest_tx_thr = thread::spawn(move || {
            guest_stream_write_all(
                &view_tx,
                KOSM_STREAM_AGENT_TX_OFFSET as usize,
                KOSM_STREAM_AGENT_TX_DATA_SIZE as usize,
                &tx_4m,
                || host_tx.mmio_write(tx_db_off, 1, 4),
            );
        });

        let guest_got_4m = guest_stream_read_exact(
            &view,
            KOSM_STREAM_AGENT_RX_OFFSET as usize,
            KOSM_STREAM_AGENT_RX_DATA_SIZE as usize,
            rx_4m.len(),
            || host.mmio_write(rx_db_off, 1, 4),
        );
        assert_eq!(guest_got_4m, rx_4m);

        guest_tx_thr.join().expect("guest tx join");
        host_rx_thr.join().expect("host rx join");
        host_tx_thr.join().expect("host tx join");

        // Once both ends of the host UnixStream are dropped, host_connected must return to 0.
        let deadline = Instant::now() + Duration::from_secs(2);
        while tx_hdr.svc_state_load_u32(KOSM_STREAM_STATE_HOST_CONN_OFF, Ordering::Acquire) != 0 {
            assert!(Instant::now() < deadline, "host_connected did not clear after disconnect");
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(rx_hdr.svc_state_load_u32(KOSM_STREAM_STATE_HOST_CONN_OFF, Ordering::Acquire), 0);
    }

    #[test]
    fn stream_wake_drop_ch2_raises_msix_12_and_space_wake() {
        let dir = TempRunDir::new("drop");
        let msix = MsixRecorder::new();
        let host = make_host(
            dir.path(),
            KOSM_BUS_HOST_SVC_STREAM,
            Arc::clone(&msix),
            Arc::new(AtomicU64::new(0)),
        );

        let stream_slice = host
            .slices()
            .iter()
            .find(|s| s.service_id == KOSM_BUS_SVC_STREAM && s.bar4_offset == KOSM_BUS_BAR4_STREAM_OFFSET)
            .expect("stream slice");
        assert!(dir.path().join(KOSM_STREAM_SHM_FILE).is_file());

        let view = MappedView::map_fd(stream_slice.fd, stream_slice.size as usize);
        let drop_tx = view.ring_hdr(KOSM_STREAM_DROP_TX_OFFSET as usize);
        let drop_rx = view.ring_hdr(KOSM_STREAM_DROP_RX_OFFSET as usize);
        assert_eq!(drop_rx.capacity.load(Ordering::Relaxed), KOSM_STREAM_DROP_RX_DATA_SIZE);
        assert_eq!(drop_tx.svc_state_load_u32(KOSM_STREAM_STATE_HOST_CONN_OFF, Ordering::Acquire), 1);
        assert_eq!(drop_rx.svc_state_load_u32(KOSM_STREAM_STATE_HOST_CONN_OFF, Ordering::Acquire), 1);
        assert_eq!(drop_tx.svc_state_load_u32(KOSM_STREAM_STATE_DIRECT_SHM_OFF, Ordering::Acquire), 1);
        assert_eq!(drop_rx.svc_state_load_u32(KOSM_STREAM_STATE_DIRECT_SHM_OFF, Ordering::Acquire), 1);

        let c_wake = CString::new(dir.path().join(KOSM_STREAM_WAKE_FILE).as_os_str().as_bytes())
            .expect("c_wake");
        let wake_fd = unsafe {
            let raw = libc::open(c_wake.as_ptr(), libc::O_WRONLY | libc::O_NONBLOCK | libc::O_CLOEXEC);
            assert!(raw >= 0, "open kosm-stream.wake failed");
            OwnedFd::from_raw_fd(raw)
        };

        // 1. Direct wake while ARMED transitions ARMED -> FIRED and raises MSI-X 12.
        irq_arm(&drop_rx.irq_state);
        let ch_byte = [KOSM_STREAM_CH_DROP as u8];
        assert_eq!(unsafe { libc::write(wake_fd.as_raw_fd(), ch_byte.as_ptr().cast(), 1) }, 1);
        assert_eq!(
            msix.wait_at_least(u32::from(KOSM_BUS_MSIX_STREAM_DROP), 1, Duration::from_secs(2)),
            1
        );
        assert_eq!(drop_rx.irq_state.load(Ordering::Acquire), KOSM_IRQ_FIRED);

        // 2. Producer-side ARMED -> FIRED CAS (matching mac/host guest_files.rs DropShmWriter)
        //    followed by wake byte 2 MUST still raise MSI-X 12 (no double-CAS drop).
        irq_arm(&drop_rx.irq_state);
        assert!(irq_try_fire(&drop_rx.irq_state));
        assert_eq!(drop_rx.irq_state.load(Ordering::Acquire), KOSM_IRQ_FIRED);
        assert_eq!(unsafe { libc::write(wake_fd.as_raw_fd(), ch_byte.as_ptr().cast(), 1) }, 1);
        assert_eq!(
            msix.wait_at_least(u32::from(KOSM_BUS_MSIX_STREAM_DROP), 2, Duration::from_secs(2)),
            2
        );

        // 3. Switch back to ALWAYS -> fires immediately
        drop_rx.irq_state.store(KOSM_IRQ_ALWAYS, Ordering::Release);
        assert_eq!(unsafe { libc::write(wake_fd.as_raw_fd(), ch_byte.as_ptr().cast(), 1) }, 1);
        assert_eq!(
            msix.wait_at_least(u32::from(KOSM_BUS_MSIX_STREAM_DROP), 3, Duration::from_secs(2)),
            3
        );

        // Verify VMM->host space wakeup via kosm-drop-space.wake when prod_sleeping == 1
        let c_space =
            CString::new(dir.path().join(KOSM_DROP_SPACE_WAKE_FILE).as_os_str().as_bytes())
                .expect("c_space");
        let space_fd = unsafe {
            let raw = libc::open(c_space.as_ptr(), libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC);
            assert!(raw >= 0, "open kosm-drop-space.wake failed");
            OwnedFd::from_raw_fd(raw)
        };
        dekker_mark_sleeping(&drop_rx.prod_sleeping);
        host.doorbell_kick(KOSM_BUS_SVC_STREAM, KOSM_STREAM_CH_DROP * 2 + 1, 0);

        let mut pfd = libc::pollfd { fd: space_fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        assert_eq!(unsafe { libc::poll(&mut pfd, 1, 2000) }, 1);
        let mut got = [0u8; 4];
        let n = unsafe { libc::read(space_fd.as_raw_fd(), got.as_mut_ptr().cast(), got.len()) };
        assert_eq!(n, 1);
        assert_eq!(got[0], (KOSM_STREAM_CH_DROP * 2 + 1) as u8);
        assert_eq!(drop_rx.prod_sleeping.load(Ordering::Acquire), 0);
    }

    fn recv_vdec_hello(sock: &UnixStream) -> (KosmVdecShmHello, [OwnedFd; KOSM_VDEC_SHM_NUM_FDS]) {
        let mut hello = KosmVdecShmHello::default();
        let mut iov = libc::iovec {
            iov_base: (&mut hello as *mut KosmVdecShmHello).cast(),
            iov_len: size_of::<KosmVdecShmHello>(),
        };

        #[repr(C, align(8))]
        struct Ctrl([u8; 128]);
        let mut ctrl = Ctrl([0u8; 128]);
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = ctrl.0.as_mut_ptr().cast();
        msg.msg_controllen = ctrl.0.len() as libc::socklen_t;

        let n = unsafe { libc::recvmsg(sock.as_raw_fd(), &mut msg, 0) };
        assert_eq!(
            n,
            size_of::<KosmVdecShmHello>() as isize,
            "recvmsg failed: {}",
            io::Error::last_os_error()
        );

        let cmsg = unsafe { libc::CMSG_FIRSTHDR(&msg) };
        assert!(!cmsg.is_null(), "missing SCM_RIGHTS control message");
        let (level, ty, len) = unsafe { ((*cmsg).cmsg_level, (*cmsg).cmsg_type, (*cmsg).cmsg_len) };
        assert_eq!(level, libc::SOL_SOCKET);
        assert_eq!(ty, libc::SCM_RIGHTS);
        let expected_len = unsafe {
            libc::CMSG_LEN((KOSM_VDEC_SHM_NUM_FDS * size_of::<libc::c_int>()) as libc::c_uint)
        };
        assert_eq!(len, expected_len);

        let mut raw_fds = [-1 as libc::c_int; KOSM_VDEC_SHM_NUM_FDS];
        unsafe {
            let data = libc::CMSG_DATA(cmsg);
            std::ptr::copy_nonoverlapping(
                data,
                raw_fds.as_mut_ptr().cast::<u8>(),
                KOSM_VDEC_SHM_NUM_FDS * size_of::<libc::c_int>(),
            );
        }
        let owned = [
            unsafe { OwnedFd::from_raw_fd(raw_fds[0]) },
            unsafe { OwnedFd::from_raw_fd(raw_fds[1]) },
            unsafe { OwnedFd::from_raw_fd(raw_fds[2]) },
        ];
        (hello, owned)
    }

    #[test]
    fn vdec_scm_rights_handshake_irq_and_crash_restart() {
        let dir = TempRunDir::new("vdec");
        let msix = MsixRecorder::new();
        let host = make_host(
            dir.path(),
            KOSM_BUS_HOST_SVC_STREAM,
            Arc::clone(&msix),
            Arc::new(AtomicU64::new(0)),
        );

        let sock_path = dir.path().join(KOSM_STREAM_VDEC_SOCK);
        let client1 = UnixStream::connect(&sock_path).expect("connect vdec.sock #1");
        client1.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let (hello, [vdec_shm_fd, kick_rx_fd, irq_tx_fd]) = recv_vdec_hello(&client1);

        assert_eq!(hello.magic, KOSM_VDEC_SHM_MAGIC);
        assert_eq!(hello.version, KOSM_VDEC_SHM_VERSION);
        assert_eq!(hello.slice_size, KOSM_BUS_BAR4_VDEC_SIZE);

        // Verify vdec_shm_fd is 4 MiB and maps valid VDEC TX/RX rings
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        assert_eq!(unsafe { libc::fstat(vdec_shm_fd.as_raw_fd(), &mut st) }, 0);
        assert_eq!(st.st_size as u64, KOSM_BUS_BAR4_VDEC_SIZE);

        let view = MappedView::map_fd(vdec_shm_fd.as_raw_fd(), KOSM_BUS_BAR4_VDEC_SIZE as usize);
        let tx = view.ring_hdr(KOSM_STREAM_VDEC_TX_OFFSET as usize);
        let rx = view.ring_hdr(KOSM_STREAM_VDEC_RX_OFFSET as usize);
        assert_eq!(tx.magic.load(Ordering::Acquire), KOSM_BUS_RING_MAGIC);
        assert_eq!(tx.capacity.load(Ordering::Relaxed), KOSM_STREAM_VDEC_TX_DATA_SIZE);
        assert_eq!(rx.magic.load(Ordering::Acquire), KOSM_BUS_RING_MAGIC);
        assert_eq!(rx.capacity.load(Ordering::Relaxed), KOSM_STREAM_VDEC_RX_DATA_SIZE);
        assert_eq!(tx.svc_state_load_u32(KOSM_STREAM_STATE_DIRECT_SHM_OFF, Ordering::Acquire), 1);

        // Wait for host_connected = 1 and initial connect MSI-X 13
        let c1 = msix.wait_at_least(u32::from(KOSM_BUS_MSIX_STREAM_VDEC), 1, Duration::from_secs(2));
        assert!(c1 >= 1);
        assert_eq!(tx.svc_state_load_u32(KOSM_STREAM_STATE_HOST_CONN_OFF, Ordering::Acquire), 1);

        // Doorbell Page 4 queue 6 & queue 7 wake kick_rx_fd
        host.doorbell_kick(KOSM_BUS_SVC_STREAM, KOSM_STREAM_CH_VDEC * 2, 0);
        let mut pfd = libc::pollfd { fd: kick_rx_fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        assert_eq!(unsafe { libc::poll(&mut pfd, 1, 1000) }, 1);
        let mut b = [0u8; 8];
        assert!(unsafe { libc::read(kick_rx_fd.as_raw_fd(), b.as_mut_ptr().cast(), b.len()) } >= 1);

        host.doorbell_kick(KOSM_BUS_SVC_STREAM, KOSM_STREAM_CH_VDEC * 2 + 1, 0);
        assert_eq!(unsafe { libc::poll(&mut pfd, 1, 1000) }, 1);
        assert!(unsafe { libc::read(kick_rx_fd.as_raw_fd(), b.as_mut_ptr().cast(), b.len()) } >= 1);

        // Writing irq_tx_fd raises MSI-X 13
        let prev_irqs = msix.count(u32::from(KOSM_BUS_MSIX_STREAM_VDEC));
        let wake = [1u8; 1];
        assert_eq!(unsafe { libc::write(irq_tx_fd.as_raw_fd(), wake.as_ptr().cast(), 1) }, 1);
        assert!(
            msix.wait_at_least(
                u32::from(KOSM_BUS_MSIX_STREAM_VDEC),
                prev_irqs + 1,
                Duration::from_secs(2),
            ) > prev_irqs
        );

        // Simulate crash-restart: drop client1 and its FDs -> host_connected -> 0, epoch bumps
        let epoch_before = tx.epoch.load(Ordering::Acquire);
        drop(irq_tx_fd);
        drop(kick_rx_fd);
        drop(client1);

        let deadline = Instant::now() + Duration::from_secs(2);
        while tx.svc_state_load_u32(KOSM_STREAM_STATE_HOST_CONN_OFF, Ordering::Acquire) != 0 {
            assert!(Instant::now() < deadline, "vdec host_connected did not clear on crash");
            thread::sleep(Duration::from_millis(5));
        }
        assert!(tx.epoch.load(Ordering::Acquire) > epoch_before);

        // Reconnect client2 -> fresh SCM_RIGHTS handshake + working IRQ path
        let client2 = UnixStream::connect(&sock_path).expect("connect vdec.sock #2");
        client2.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let (hello2, [_shm2, _kick2, irq_tx2]) = recv_vdec_hello(&client2);
        assert_eq!(hello2, hello);

        let deadline = Instant::now() + Duration::from_secs(2);
        while tx.svc_state_load_u32(KOSM_STREAM_STATE_HOST_CONN_OFF, Ordering::Acquire) != 1 {
            assert!(Instant::now() < deadline, "vdec host_connected did not restore on reconnect");
            thread::sleep(Duration::from_millis(5));
        }
        let prev2 = msix.count(u32::from(KOSM_BUS_MSIX_STREAM_VDEC));
        assert_eq!(unsafe { libc::write(irq_tx2.as_raw_fd(), wake.as_ptr().cast(), 1) }, 1);
        assert!(
            msix.wait_at_least(
                u32::from(KOSM_BUS_MSIX_STREAM_VDEC),
                prev2 + 1,
                Duration::from_secs(2),
            ) > prev2
        );
    }

    #[test]
    fn c_ffi_lifecycle_error_reporting_and_header_abi_parity() {
        // 1. Error reporting with null config & nonexistent run_dir
        let mut err_buf = [0 as c_char; 256];
        let null_host = unsafe { kosm_bus_host_create(std::ptr::null(), err_buf.as_mut_ptr(), err_buf.len()) };
        assert!(null_host.is_null());
        let err_msg = unsafe { CStr::from_ptr(err_buf.as_ptr()) }.to_str().unwrap();
        assert!(err_msg.contains("null"), "unexpected error msg: {err_msg}");

        let bad_dir = CString::new("/nonexistent/kosm_bus_host_dir_12345").unwrap();
        let bad_cfg = KosmBusHostConfig {
            run_dir: bad_dir.as_ptr(),
            service_mask: KOSM_BUS_HOST_SVC_INPUT,
            _reserved: 0,
            raise_msix: None,
            clock_offset: None,
            opaque: std::ptr::null_mut(),
            fs: std::ptr::null(),
            net: std::ptr::null(),
            audio: std::ptr::null(),
        };
        let bad_host = unsafe { kosm_bus_host_create(&bad_cfg, err_buf.as_mut_ptr(), err_buf.len()) };
        assert!(bad_host.is_null());
        let err_msg2 = unsafe { CStr::from_ptr(err_buf.as_ptr()) }.to_str().unwrap();
        assert!(!err_msg2.is_empty());

        // 2. Full C FFI create -> list -> mmio -> doorbell -> vm_state_change -> reset -> destroy
        struct FfiCtx {
            admin_irqs: AtomicU64,
            offset: AtomicU64,
        }
        unsafe extern "C" fn c_raise_msix(opaque: *mut c_void, vector: u32) {
            let ctx = unsafe { &*opaque.cast::<FfiCtx>() };
            if vector == u32::from(KOSM_BUS_MSIX_ADMIN) {
                ctx.admin_irqs.fetch_add(1, Ordering::Relaxed);
            }
        }
        unsafe extern "C" fn c_clock_offset(opaque: *mut c_void) -> u64 {
            let ctx = unsafe { &*opaque.cast::<FfiCtx>() };
            ctx.offset.load(Ordering::Relaxed)
        }

        let dir = TempRunDir::new("ffi");
        let c_dir = CString::new(dir.path().as_os_str().as_bytes()).unwrap();
        let ctx = FfiCtx { admin_irqs: AtomicU64::new(0), offset: AtomicU64::new(0x1234_5678_9abc_def0) };
        let cfg = KosmBusHostConfig {
            run_dir: c_dir.as_ptr(),
            service_mask: KOSM_BUS_HOST_SVC_INPUT | KOSM_BUS_HOST_SVC_STREAM,
            _reserved: 0,
            raise_msix: Some(c_raise_msix),
            clock_offset: Some(c_clock_offset),
            opaque: (&ctx as *const FfiCtx).cast_mut().cast(),
            fs: std::ptr::null(),
            net: std::ptr::null(),
            audio: std::ptr::null(),
        };
        let host = unsafe { kosm_bus_host_create(&cfg, err_buf.as_mut_ptr(), err_buf.len()) };
        assert!(!host.is_null(), "create failed: {:?}", unsafe { CStr::from_ptr(err_buf.as_ptr()) });

        let total_slices = unsafe { kosm_bus_host_list_slices(host, std::ptr::null_mut(), 0) };
        assert_eq!(total_slices, 4);
        let mut slices = [KosmBusSliceInfo { fd: -1, bar4_offset: 0, size: 0, service_id: 0, slice_id: 0 }; 8];
        let written_slices = unsafe { kosm_bus_host_list_slices(host, slices.as_mut_ptr(), slices.len()) };
        assert_eq!(written_slices, 4);

        let total_dbs = unsafe { kosm_bus_host_list_doorbells(host, std::ptr::null_mut(), 0) };
        assert_eq!(total_dbs, KOSM_STREAM_NUM_QUEUES as usize);
        let mut dbs = [KosmBusDoorbellInfo { fd: -1, service_id: 0, queue_id: 0, bar0_offset: 0 }; 16];
        let written_dbs = unsafe { kosm_bus_host_list_doorbells(host, dbs.as_mut_ptr(), dbs.len()) };
        assert_eq!(written_dbs, KOSM_STREAM_NUM_QUEUES as usize);

        assert_eq!(
            unsafe { kosm_bus_host_mmio_read(host, u64::from(KOSM_BUS_REG_MAGIC), 4) },
            u64::from(KOSM_BUS_MAGIC)
        );
        assert_eq!(
            unsafe { kosm_bus_host_mmio_read(host, u64::from(KOSM_BUS_REG_VTIMER_OFFSET), 8) },
            0x1234_5678_9abc_def0
        );
        unsafe {
            kosm_bus_host_mmio_write(host, u64::from(KOSM_BUS_REG_DEVICE_STATUS), u64::from(KOSM_BUS_STATUS_GUEST_OK), 4);
            kosm_bus_host_doorbell_kick(host, KOSM_BUS_SVC_STREAM, 0, 0);
            kosm_bus_host_vm_state_change(host, true);
            kosm_bus_host_reset(host);
            kosm_bus_host_destroy(host);
            // Null safety check
            kosm_bus_host_destroy(std::ptr::null_mut());
            kosm_bus_host_reset(std::ptr::null_mut());
            kosm_bus_host_vm_state_change(std::ptr::null_mut(), true);
            kosm_bus_host_doorbell_kick(std::ptr::null_mut(), 0, 0, 0);
            assert_eq!(kosm_bus_host_mmio_read(std::ptr::null_mut(), 0, 4), 0);
            assert!(!kosm_bus_host_audio_mixer(
                std::ptr::null_mut(),
                false,
                0,
                false,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            ));
        }
        assert_eq!(ctx.admin_irqs.load(Ordering::Relaxed), 1);

        // 3. Verify C header kosm_bus_host.h compiles with -std=c11 -Wall -Wextra -Wpedantic -Werror
        //    and matches Rust FFI struct layouts byte-for-byte.
        let inc = std::env::var("CARGO_MANIFEST_DIR")
            .ok()
            .map(|d| PathBuf::from(d).join("include"))
            .filter(|p| p.join("kosm_bus_host.h").is_file())
            .unwrap_or_else(|| {
                Path::new(file!()).parent().unwrap().parent().unwrap().join("include")
            });
        assert!(inc.join("kosm_bus_host.h").is_file(), "missing kosm_bus_host.h in {}", inc.display());

        let tag = format!("kosm_bus_host_abi_{}", std::process::id());
        let src = std::env::temp_dir().join(format!("{tag}.c"));
        let bin = std::env::temp_dir().join(format!("{tag}.bin"));
        let c_code = r#"
#include <stdalign.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include "kosm_bus_host.h"

int main(void) {
    printf("svc=%u:%u:%u:%u:%u:%u\n",
           KOSM_BUS_HOST_SVC_INPUT, KOSM_BUS_HOST_SVC_FS,
           KOSM_BUS_HOST_SVC_STREAM, KOSM_BUS_HOST_SVC_NET,
           KOSM_BUS_HOST_SVC_AUDIO, KOSM_BUS_HOST_SVC_MEMCTRL);
    printf("fs_cfg=%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu\n",
           sizeof(KosmBusFsConfig), alignof(KosmBusFsConfig),
           offsetof(KosmBusFsConfig, share_path),
           offsetof(KosmBusFsConfig, fsd_bin),
           offsetof(KosmBusFsConfig, tag),
           offsetof(KosmBusFsConfig, cache_ms),
           offsetof(KosmBusFsConfig, writable),
           offsetof(KosmBusFsConfig, project),
           offsetof(KosmBusFsConfig, noflush),
           offsetof(KosmBusFsConfig, quarantine));
    printf("net_hfwd=%zu:%zu:%zu:%zu:%zu:%zu\n",
           sizeof(KosmBusNetHostFwd), alignof(KosmBusNetHostFwd),
           offsetof(KosmBusNetHostFwd, host_port),
           offsetof(KosmBusNetHostFwd, guest_port),
           offsetof(KosmBusNetHostFwd, udp),
           offsetof(KosmBusNetHostFwd, _pad));
    printf("net_gfwd=%zu:%zu:%zu:%zu:%zu:%zu\n",
           sizeof(KosmBusNetGuestFwd), alignof(KosmBusNetGuestFwd),
           offsetof(KosmBusNetGuestFwd, guest_ipv4),
           offsetof(KosmBusNetGuestFwd, guest_port),
           offsetof(KosmBusNetGuestFwd, _pad),
           offsetof(KosmBusNetGuestFwd, unix_path));
    printf("net_cfg=%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu\n",
           sizeof(KosmBusNetConfig), alignof(KosmBusNetConfig),
           offsetof(KosmBusNetConfig, mac),
           offsetof(KosmBusNetConfig, num_queues),
           offsetof(KosmBusNetConfig, mtu),
           offsetof(KosmBusNetConfig, host_loopback),
           offsetof(KosmBusNetConfig, _pad),
           offsetof(KosmBusNetConfig, host_fwds),
           offsetof(KosmBusNetConfig, host_fwd_count),
           offsetof(KosmBusNetConfig, guest_fwds),
           offsetof(KosmBusNetConfig, guest_fwd_count));
    printf("audio_cfg=%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu\n",
           sizeof(KosmBusAudioConfig), alignof(KosmBusAudioConfig),
           offsetof(KosmBusAudioConfig, sample_rate),
           offsetof(KosmBusAudioConfig, channels),
           offsetof(KosmBusAudioConfig, initial_volume),
           offsetof(KosmBusAudioConfig, initial_muted),
           offsetof(KosmBusAudioConfig, enable_capture),
           offsetof(KosmBusAudioConfig, _pad));
    printf("cfg=%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu\n",
           sizeof(KosmBusHostConfig), alignof(KosmBusHostConfig),
           offsetof(KosmBusHostConfig, run_dir),
           offsetof(KosmBusHostConfig, service_mask),
           offsetof(KosmBusHostConfig, _reserved),
           offsetof(KosmBusHostConfig, raise_msix),
           offsetof(KosmBusHostConfig, clock_offset),
           offsetof(KosmBusHostConfig, opaque),
           offsetof(KosmBusHostConfig, fs),
           offsetof(KosmBusHostConfig, net),
           offsetof(KosmBusHostConfig, audio));
    printf("slice=%zu:%zu:%zu:%zu:%zu:%zu:%zu\n",
           sizeof(KosmBusSliceInfo), alignof(KosmBusSliceInfo),
           offsetof(KosmBusSliceInfo, fd),
           offsetof(KosmBusSliceInfo, bar4_offset),
           offsetof(KosmBusSliceInfo, size),
           offsetof(KosmBusSliceInfo, service_id),
           offsetof(KosmBusSliceInfo, slice_id));
    printf("db=%zu:%zu:%zu:%zu:%zu:%zu\n",
           sizeof(KosmBusDoorbellInfo), alignof(KosmBusDoorbellInfo),
           offsetof(KosmBusDoorbellInfo, fd),
           offsetof(KosmBusDoorbellInfo, service_id),
           offsetof(KosmBusDoorbellInfo, queue_id),
           offsetof(KosmBusDoorbellInfo, bar0_offset));
    return 0;
}
"#;
        std::fs::write(&src, c_code).expect("write C probe");
        let cc = Command::new("/usr/bin/clang")
            .args(["-std=c11", "-Wall", "-Wextra", "-Wpedantic", "-Werror", "-I"])
            .arg(&inc)
            .arg(&src)
            .arg("-o")
            .arg(&bin)
            .output()
            .expect("run clang");
        assert!(cc.status.success(), "clang failed:\n{}", String::from_utf8_lossy(&cc.stderr));
        let out = Command::new(&bin).output().expect("run C probe");
        let _ = std::fs::remove_file(&src);
        let _ = std::fs::remove_file(&bin);
        assert!(out.status.success());

        let actual = String::from_utf8(out.stdout).unwrap();
        let expected = format!(
            concat!(
                "svc={}:{}:{}:{}:{}:{}\n",
                "fs_cfg={}:{}:{}:{}:{}:{}:{}:{}:{}:{}\n",
                "net_hfwd={}:{}:{}:{}:{}:{}\n",
                "net_gfwd={}:{}:{}:{}:{}:{}\n",
                "net_cfg={}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}\n",
                "audio_cfg={}:{}:{}:{}:{}:{}:{}:{}\n",
                "cfg={}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}\n",
                "slice={}:{}:{}:{}:{}:{}:{}\n",
                "db={}:{}:{}:{}:{}:{}\n",
            ),
            KOSM_BUS_HOST_SVC_INPUT,
            KOSM_BUS_HOST_SVC_FS,
            KOSM_BUS_HOST_SVC_STREAM,
            KOSM_BUS_HOST_SVC_NET,
            KOSM_BUS_HOST_SVC_AUDIO,
            KOSM_BUS_HOST_SVC_MEMCTRL,
            size_of::<KosmBusFsConfig>(),
            align_of::<KosmBusFsConfig>(),
            offset_of!(KosmBusFsConfig, share_path),
            offset_of!(KosmBusFsConfig, fsd_bin),
            offset_of!(KosmBusFsConfig, tag),
            offset_of!(KosmBusFsConfig, cache_ms),
            offset_of!(KosmBusFsConfig, writable),
            offset_of!(KosmBusFsConfig, project),
            offset_of!(KosmBusFsConfig, noflush),
            offset_of!(KosmBusFsConfig, quarantine),
            size_of::<KosmBusNetHostFwd>(),
            align_of::<KosmBusNetHostFwd>(),
            offset_of!(KosmBusNetHostFwd, host_port),
            offset_of!(KosmBusNetHostFwd, guest_port),
            offset_of!(KosmBusNetHostFwd, udp),
            offset_of!(KosmBusNetHostFwd, _pad),
            size_of::<KosmBusNetGuestFwd>(),
            align_of::<KosmBusNetGuestFwd>(),
            offset_of!(KosmBusNetGuestFwd, guest_ipv4),
            offset_of!(KosmBusNetGuestFwd, guest_port),
            offset_of!(KosmBusNetGuestFwd, _pad),
            offset_of!(KosmBusNetGuestFwd, unix_path),
            size_of::<KosmBusNetConfig>(),
            align_of::<KosmBusNetConfig>(),
            offset_of!(KosmBusNetConfig, mac),
            offset_of!(KosmBusNetConfig, num_queues),
            offset_of!(KosmBusNetConfig, mtu),
            offset_of!(KosmBusNetConfig, host_loopback),
            offset_of!(KosmBusNetConfig, _pad),
            offset_of!(KosmBusNetConfig, host_fwds),
            offset_of!(KosmBusNetConfig, host_fwd_count),
            offset_of!(KosmBusNetConfig, guest_fwds),
            offset_of!(KosmBusNetConfig, guest_fwd_count),
            size_of::<KosmBusAudioConfig>(),
            align_of::<KosmBusAudioConfig>(),
            offset_of!(KosmBusAudioConfig, sample_rate),
            offset_of!(KosmBusAudioConfig, channels),
            offset_of!(KosmBusAudioConfig, initial_volume),
            offset_of!(KosmBusAudioConfig, initial_muted),
            offset_of!(KosmBusAudioConfig, enable_capture),
            offset_of!(KosmBusAudioConfig, _pad),
            size_of::<KosmBusHostConfig>(),
            align_of::<KosmBusHostConfig>(),
            offset_of!(KosmBusHostConfig, run_dir),
            offset_of!(KosmBusHostConfig, service_mask),
            offset_of!(KosmBusHostConfig, _reserved),
            offset_of!(KosmBusHostConfig, raise_msix),
            offset_of!(KosmBusHostConfig, clock_offset),
            offset_of!(KosmBusHostConfig, opaque),
            offset_of!(KosmBusHostConfig, fs),
            offset_of!(KosmBusHostConfig, net),
            offset_of!(KosmBusHostConfig, audio),
            size_of::<KosmBusSliceInfo>(),
            align_of::<KosmBusSliceInfo>(),
            offset_of!(KosmBusSliceInfo, fd),
            offset_of!(KosmBusSliceInfo, bar4_offset),
            offset_of!(KosmBusSliceInfo, size),
            offset_of!(KosmBusSliceInfo, service_id),
            offset_of!(KosmBusSliceInfo, slice_id),
            size_of::<KosmBusDoorbellInfo>(),
            align_of::<KosmBusDoorbellInfo>(),
            offset_of!(KosmBusDoorbellInfo, fd),
            offset_of!(KosmBusDoorbellInfo, service_id),
            offset_of!(KosmBusDoorbellInfo, queue_id),
            offset_of!(KosmBusDoorbellInfo, bar0_offset),
        );
        assert_eq!(actual, expected, "kosm_bus_host.h and Rust FFI ABI diverged");
    }

    #[test]
    fn fs_net_audio_config_ffi_slices_and_audio_mixer() {
        let dir = TempRunDir::new("w2cfg");
        let c_dir = CString::new(dir.path().as_os_str().as_bytes()).unwrap();
        let c_share = CString::new(dir.path().as_os_str().as_bytes()).unwrap();
        let c_tag = CString::new("share0").unwrap();
        let c_unix = CString::new("/tmp/guestfwd.sock").unwrap();

        let fs_cfg = KosmBusFsConfig {
            share_path: c_share.as_ptr(),
            fsd_bin: std::ptr::null(),
            tag: c_tag.as_ptr(),
            cache_ms: 1000,
            writable: true,
            project: false,
            noflush: true,
            quarantine: false,
        };
        let host_fwds = [KosmBusNetHostFwd {
            host_port: 2223,
            guest_port: 22,
            udp: false,
            _pad: [0; 3],
        }];
        let guest_fwds = [KosmBusNetGuestFwd {
            guest_ipv4: KOSM_NET_DEFAULT_GUEST_IPV4,
            guest_port: 80,
            _pad: 0,
            unix_path: c_unix.as_ptr(),
        }];
        let net_cfg = KosmBusNetConfig {
            mac: [0x52, 0x54, 0x00, 0xde, 0xad, 0xbe],
            num_queues: 2,
            mtu: 32_768,
            host_loopback: false,
            _pad: [0; 3],
            host_fwds: host_fwds.as_ptr(),
            host_fwd_count: host_fwds.len(),
            guest_fwds: guest_fwds.as_ptr(),
            guest_fwd_count: guest_fwds.len(),
        };
        let audio_cfg = KosmBusAudioConfig {
            sample_rate: 48_000,
            channels: 2,
            initial_volume: 180,
            initial_muted: false,
            enable_capture: true,
            _pad: [0; 3],
        };
        let cfg = KosmBusHostConfig {
            run_dir: c_dir.as_ptr(),
            service_mask: KOSM_BUS_HOST_SVC_FS | KOSM_BUS_HOST_SVC_NET | KOSM_BUS_HOST_SVC_AUDIO,
            _reserved: 0,
            raise_msix: None,
            clock_offset: None,
            opaque: std::ptr::null_mut(),
            fs: &fs_cfg,
            net: &net_cfg,
            audio: &audio_cfg,
        };

        let mut err_buf = [0 as c_char; 256];
        let host = unsafe { kosm_bus_host_create(&cfg, err_buf.as_mut_ptr(), err_buf.len()) };
        assert!(
            !host.is_null(),
            "create failed: {:?}",
            unsafe { CStr::from_ptr(err_buf.as_ptr()) }
        );

        // Offered features advertise FS, Net, and Audio
        let offered = unsafe { kosm_bus_host_mmio_read(host, u64::from(KOSM_BUS_REG_FEATURES_LO), 8) };
        assert_ne!(offered & KOSM_BUS_F_SVC_FS, 0);
        assert_ne!(offered & KOSM_BUS_F_SVC_NET, 0);
        assert_ne!(offered & KOSM_BUS_F_SVC_AUDIO, 0);

        // 4 slices: FS, Net, Audio, Admin
        let mut slices =
            [KosmBusSliceInfo { fd: -1, bar4_offset: 0, size: 0, service_id: 0, slice_id: 0 }; 8];
        let n_slices = unsafe { kosm_bus_host_list_slices(host, slices.as_mut_ptr(), slices.len()) };
        assert_eq!(n_slices, 4);

        // Doorbells: FS (2) + Net (2 TX + 2 RX = 4) + Audio (2) = 8
        let n_dbs = unsafe { kosm_bus_host_list_doorbells(host, std::ptr::null_mut(), 0) };
        assert_eq!(n_dbs, 8);

        // Inspect mapped FS, Net, Audio headers
        let fs_slice = slices[..n_slices].iter().find(|s| s.service_id == KOSM_BUS_SVC_FS).unwrap();
        let fs_view = MappedView::map_fd(fs_slice.fd, fs_slice.size as usize);
        let fs_hdr = fs_view.fs_ctrl_header();
        assert_eq!(fs_hdr.magic.load(Ordering::Acquire), KOSM_FS_CTRL_MAGIC);
        assert_eq!(&fs_hdr.tag_bytes()[..7], b"share0\0");

        let net_slice = slices[..n_slices].iter().find(|s| s.service_id == KOSM_BUS_SVC_NET).unwrap();
        let net_view = MappedView::map_fd(net_slice.fd, net_slice.size as usize);
        let net_hdr = net_view.net_header();
        assert_eq!(net_hdr.magic.load(Ordering::Acquire), KOSM_NET_MAGIC);
        assert_eq!(net_hdr.mac_bytes(), [0x52, 0x54, 0x00, 0xde, 0xad, 0xbe]);
        assert_eq!(net_hdr.num_queues.load(Ordering::Acquire), 2);

        let audio_slice =
            slices[..n_slices].iter().find(|s| s.service_id == KOSM_BUS_SVC_AUDIO).unwrap();
        let audio_view = MappedView::map_fd(audio_slice.fd, audio_slice.size as usize);
        let audio_hdr = audio_view.audio_header();
        assert_eq!(audio_hdr.magic.load(Ordering::Acquire), KOSM_AUDIO_MAGIC);

        // Atomic mixer read + write via C FFI
        let mut out_lvl = 0u8;
        let mut out_muted = true;
        assert!(unsafe {
            kosm_bus_host_audio_mixer(host, false, 0, false, &mut out_lvl, &mut out_muted)
        });
        assert_eq!(out_lvl, 180);
        assert!(!out_muted);

        assert!(unsafe {
            kosm_bus_host_audio_mixer(host, true, 96, true, &mut out_lvl, &mut out_muted)
        });
        assert_eq!(out_lvl, 96);
        assert!(out_muted);
        assert_eq!(audio_hdr.mixer_volume.load(Ordering::Acquire), 96);
        assert_eq!(audio_hdr.mixer_muted.load(Ordering::Acquire), 1);

        unsafe {
            kosm_bus_host_destroy(host);
        }
    }
}
