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

use crate::shm::{PipePair, ShmRegion, set_cloexec};
use crate::{AudioConfig, HostCallbacks};
use guesthouse_kosm_bus_proto::{
    KOSM_AUDIO_CAP_CAPTURE, KOSM_AUDIO_CAP_FMT_F32_LE, KOSM_AUDIO_CAP_FMT_S16_LE,
    KOSM_AUDIO_CAP_PLAYBACK, KOSM_AUDIO_CAPTURE_REGION_SIZE, KOSM_AUDIO_CAPTURE_RING_CAP,
    KOSM_AUDIO_CAPTURE_RING_OFF, KOSM_AUDIO_DEFAULT_CHANNELS, KOSM_AUDIO_DEFAULT_PERIOD_FRAMES,
    KOSM_AUDIO_DEFAULT_RATE, KOSM_AUDIO_FMT_F32_LE, KOSM_AUDIO_FMT_S16_LE, KOSM_AUDIO_MAGIC,
    KOSM_AUDIO_MAX_VOLUME, KOSM_AUDIO_NUM_QUEUES, KOSM_AUDIO_PLAYBACK_REGION_SIZE,
    KOSM_AUDIO_PLAYBACK_RING_CAP, KOSM_AUDIO_PLAYBACK_RING_OFF, KOSM_AUDIO_QUEUE_CAPTURE,
    KOSM_AUDIO_QUEUE_PLAYBACK, KOSM_AUDIO_RING_DATA_OFF, KOSM_AUDIO_VERSION,
    KOSM_BUS_BAR4_AUDIO_SIZE, KOSM_BUS_MSIX_AUDIO_CAPTURE, KOSM_BUS_MSIX_AUDIO_PLAYBACK,
    KOSM_BUS_PAGE_SIZE, KOSM_BUS_RING_F_GUEST_TO_HOST, KOSM_BUS_RING_F_HOST_TO_GUEST,
    KOSM_BUS_RING_F_IRQ_COALESCE, KOSM_BUS_RING_MAGIC, KOSM_BUS_RING_VERSION, KOSM_BUS_SVC_AUDIO,
    KOSM_IRQ_ALWAYS, KOSM_STREAM_RING_ENTRY_SIZE, KosmRingHdr, RingGeometry, doorbell_offset,
    irq_try_fire,
};
use std::ffi::c_void;
use std::io;
use std::mem::{align_of, size_of};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::Path;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering, fence};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

// ---------------------------------------------------------------------------
// CoreAudio / AudioToolbox FFI (macOS)
// ---------------------------------------------------------------------------

const fn fourcc(bytes: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*bytes)
}

const K_AUDIO_UNIT_TYPE_OUTPUT: u32 = fourcc(b"auou");
const K_AUDIO_UNIT_SUBTYPE_DEFAULT_OUTPUT: u32 = fourcc(b"def ");
const K_AUDIO_UNIT_MANUFACTURER_APPLE: u32 = fourcc(b"appl");
const K_AUDIO_FORMAT_LINEAR_PCM: u32 = fourcc(b"lpcm");
const K_AUDIO_DEVICE_PROPERTY_BUFFER_FRAME_SIZE: u32 = fourcc(b"fsiz");

const K_AUDIO_UNIT_SCOPE_GLOBAL: u32 = 0;
const K_AUDIO_UNIT_SCOPE_INPUT: u32 = 1;

const K_AUDIO_UNIT_PROPERTY_STREAM_FORMAT: u32 = 8;
const K_AUDIO_UNIT_PROPERTY_SET_RENDER_CALLBACK: u32 = 23;

const K_AUDIO_FORMAT_FLAG_IS_FLOAT: u32 = 1 << 0;
const K_AUDIO_FORMAT_FLAG_IS_PACKED: u32 = 1 << 3;
const K_AUDIO_UNIT_RENDER_ACTION_OUTPUT_IS_SILENCE: u32 = 1 << 4;

const OS_STATUS_NO_ERR: OSStatus = 0;

type AudioComponent = *mut c_void;
type AudioComponentInstance = *mut c_void;
type AudioUnit = AudioComponentInstance;
type OSStatus = i32;

#[repr(C)]
struct AudioComponentDescription {
    component_type: u32,
    component_sub_type: u32,
    component_manufacturer: u32,
    component_flags: u32,
    component_flags_mask: u32,
}

#[repr(C)]
struct AudioStreamBasicDescription {
    m_sample_rate: f64,
    m_format_id: u32,
    m_format_flags: u32,
    m_bytes_per_packet: u32,
    m_frames_per_packet: u32,
    m_bytes_per_frame: u32,
    m_channels_per_frame: u32,
    m_bits_per_channel: u32,
    m_reserved: u32,
}

#[repr(C)]
struct AudioBuffer {
    m_number_channels: u32,
    m_data_byte_size: u32,
    m_data: *mut c_void,
}

#[repr(C)]
struct AudioBufferList {
    m_number_buffers: u32,
    m_buffers: [AudioBuffer; 1],
}

type AuRenderCallback = unsafe extern "C" fn(
    in_ref_con: *mut c_void,
    io_action_flags: *mut u32,
    in_time_stamp: *const c_void,
    in_bus_number: u32,
    in_number_frames: u32,
    io_data: *mut AudioBufferList,
) -> OSStatus;

#[repr(C)]
struct AuRenderCallbackStruct {
    input_proc: Option<AuRenderCallback>,
    input_proc_ref_con: *mut c_void,
}

#[repr(C)]
struct MachTimebaseInfo {
    numer: u32,
    denom: u32,
}

unsafe extern "C" {
    fn mach_absolute_time() -> u64;
    fn mach_timebase_info(info: *mut MachTimebaseInfo) -> libc::c_int;

    fn AudioComponentFindNext(
        in_component: AudioComponent,
        in_desc: *const AudioComponentDescription,
    ) -> AudioComponent;
    fn AudioComponentInstanceNew(
        in_component: AudioComponent,
        out_instance: *mut AudioComponentInstance,
    ) -> OSStatus;
    fn AudioComponentInstanceDispose(in_instance: AudioComponentInstance) -> OSStatus;
    fn AudioUnitSetProperty(
        in_unit: AudioUnit,
        in_id: u32,
        in_scope: u32,
        in_element: u32,
        in_data: *const c_void,
        in_data_size: u32,
    ) -> OSStatus;
    fn AudioUnitInitialize(in_unit: AudioUnit) -> OSStatus;
    fn AudioUnitUninitialize(in_unit: AudioUnit) -> OSStatus;
    fn AudioOutputUnitStart(ci: AudioUnit) -> OSStatus;
    fn AudioOutputUnitStop(ci: AudioUnit) -> OSStatus;
}

// ---------------------------------------------------------------------------
// Timing, kqueue, and Manager Constants
// ---------------------------------------------------------------------------

const SILENCE_TIMEOUT_NS: u64 = 500_000_000; // 500 ms
const COREAUDIO_IDLE_POLL: Duration = Duration::from_millis(100);
const SW_PACE_MIN_MS: u64 = 2;
const SW_PACE_MAX_MS: u64 = 8;
const SW_MAX_FRAMES_PER_TICK: usize = 2048;
const CTRL_WAIT_TIMEOUT: Duration = Duration::from_secs(2);

const TAG_STOP: usize = 1;
const TAG_CTRL: usize = 2;
const TAG_DB_PLAYBACK: usize = 3;
const TAG_DB_CAPTURE: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BackendPreference {
    CoreAudioWithFallback,
    #[cfg(test)]
    SoftwareSinkOnly,
}

#[derive(Clone, Copy)]
struct MonotonicClock {
    numer: u64,
    denom: u64,
}

impl MonotonicClock {
    fn new() -> Self {
        let mut tb = MachTimebaseInfo { numer: 0, denom: 0 };
        // SAFETY: `tb` is a valid mutable `MachTimebaseInfo` struct.
        let rc = unsafe { mach_timebase_info(&mut tb) };
        if rc == 0 && tb.numer > 0 && tb.denom > 0 {
            Self { numer: u64::from(tb.numer), denom: u64::from(tb.denom) }
        } else {
            Self { numer: 1, denom: 1 }
        }
    }

    /// Lock-free, zero-syscall monotonic nanoseconds safe on the CoreAudio RT thread.
    #[inline]
    fn now_ns(&self) -> u64 {
        // SAFETY: `mach_absolute_time` is a lock-free userspace counter read on macOS.
        let ticks = unsafe { mach_absolute_time() };
        ((u128::from(ticks) * u128::from(self.numer)) / u128::from(self.denom)) as u64
    }
}

struct AudioKqueue {
    fd: OwnedFd,
}

impl AudioKqueue {
    fn new() -> io::Result<Self> {
        // SAFETY: `kqueue` takes no arguments and returns a new descriptor or -1.
        let raw = unsafe { libc::kqueue() };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw` was just returned by `kqueue`.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        set_cloexec(fd.as_raw_fd())?;
        Ok(Self { fd })
    }

    fn add_read(&self, fd: RawFd, tag: usize) -> io::Result<()> {
        let kev = libc::kevent {
            ident: fd as libc::uintptr_t,
            filter: libc::EVFILT_READ,
            flags: libc::EV_ADD | libc::EV_ENABLE,
            fflags: 0,
            data: 0,
            udata: tag as *mut libc::c_void,
        };
        // SAFETY: `kev` points to one initialized `kevent` struct.
        let rc = unsafe {
            libc::kevent(
                self.fd.as_raw_fd(),
                &kev,
                1,
                ptr::null_mut(),
                0,
                ptr::null(),
            )
        };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Waits for events. When `timeout` is `None`, blocks indefinitely (0 wakeups/s).
    fn wait(&self, events: &mut [libc::kevent], timeout: Option<Duration>) -> io::Result<usize> {
        let ts = timeout.map(|d| libc::timespec {
            tv_sec: d.as_secs() as libc::time_t,
            tv_nsec: d.subsec_nanos() as libc::c_long,
        });
        let ts_ptr = match ts.as_ref() {
            Some(t) => t as *const libc::timespec,
            None => ptr::null(),
        };
        loop {
            // SAFETY: `events` is a valid mutable slice and `ts_ptr` is either null or valid.
            let n = unsafe {
                libc::kevent(
                    self.fd.as_raw_fd(),
                    ptr::null(),
                    0,
                    events.as_mut_ptr(),
                    events.len() as libc::c_int,
                    ts_ptr,
                )
            };
            if n >= 0 {
                return Ok(n as usize);
            }
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(err);
        }
    }
}

// ---------------------------------------------------------------------------
// Real-Time Shared Render State (Lock-Free)
// ---------------------------------------------------------------------------

struct PlaybackRenderState {
    shm: Arc<ShmRegion>,
    callbacks: Arc<HostCallbacks>,
    clock: MonotonicClock,
    channels: u32,
    sample_rate: u32,
    last_audio_ns: AtomicU64,
    frames_since_irq: AtomicU64,
    vm_paused: AtomicBool,
    reset_requested: AtomicBool,
}

impl PlaybackRenderState {
    fn new(
        shm: Arc<ShmRegion>,
        callbacks: Arc<HostCallbacks>,
        clock: MonotonicClock,
        sample_rate: u32,
        channels: u32,
    ) -> Self {
        Self {
            shm,
            callbacks,
            clock,
            channels,
            sample_rate,
            last_audio_ns: AtomicU64::new(0),
            frames_since_irq: AtomicU64::new(0),
            vm_paused: AtomicBool::new(false),
            reset_requested: AtomicBool::new(false),
        }
    }

    #[inline]
    fn now_ns(&self) -> u64 {
        self.clock.now_ns()
    }
}

struct ControlSync {
    state: Mutex<ControlSyncState>,
    cv: Condvar,
}

struct ControlSyncState {
    req_seq: u64,
    ack_seq: u64,
    exited: bool,
}

impl ControlSync {
    fn new() -> Self {
        Self {
            state: Mutex::new(ControlSyncState { req_seq: 0, ack_seq: 0, exited: false }),
            cv: Condvar::new(),
        }
    }

    fn bump_request(&self) -> u64 {
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        g.req_seq = g.req_seq.wrapping_add(1);
        g.req_seq
    }

    fn current_request(&self) -> u64 {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).req_seq
    }

    fn ack(&self, seq: u64) {
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if seq > g.ack_seq {
            g.ack_seq = seq;
        }
        self.cv.notify_all();
    }

    fn mark_exited(&self) {
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        g.exited = true;
        g.ack_seq = g.req_seq;
        self.cv.notify_all();
    }

    fn wait_for(&self, target_seq: u64) {
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut remaining = CTRL_WAIT_TIMEOUT;
        while !g.exited && g.ack_seq < target_seq && !remaining.is_zero() {
            let start = std::time::Instant::now();
            let (next, res) = self
                .cv
                .wait_timeout(g, remaining)
                .unwrap_or_else(|e| e.into_inner());
            g = next;
            if res.timed_out() {
                break;
            }
            remaining = remaining.saturating_sub(start.elapsed());
        }
    }
}

// ---------------------------------------------------------------------------
// CoreAudio DefaultOutput Wrapper (Owned exclusively by `kosm-audio-mgr`)
// ---------------------------------------------------------------------------

struct CoreAudioOutput {
    unit: AudioUnit,
    started: bool,
}

impl CoreAudioOutput {
    /// Instantiates, configures, and initializes a `DefaultOutput` CoreAudio `AudioUnit`
    /// without starting it.
    ///
    /// # Safety
    /// `render_state_ptr` must remain valid until this `CoreAudioOutput` is dropped.
    unsafe fn new(
        sample_rate: u32,
        channels: u32,
        render_state_ptr: *const PlaybackRenderState,
    ) -> Result<Self, OSStatus> {
        let desc = AudioComponentDescription {
            component_type: K_AUDIO_UNIT_TYPE_OUTPUT,
            component_sub_type: K_AUDIO_UNIT_SUBTYPE_DEFAULT_OUTPUT,
            component_manufacturer: K_AUDIO_UNIT_MANUFACTURER_APPLE,
            component_flags: 0,
            component_flags_mask: 0,
        };

        // SAFETY: `desc` is a valid `AudioComponentDescription`.
        let comp = unsafe { AudioComponentFindNext(ptr::null_mut(), &desc) };
        if comp.is_null() {
            return Err(-1);
        }

        let mut unit: AudioUnit = ptr::null_mut();
        // SAFETY: `comp` is non-null and `unit` receives the newly instantiated component.
        let rc = unsafe { AudioComponentInstanceNew(comp, &mut unit) };
        if rc != OS_STATUS_NO_ERR || unit.is_null() {
            return Err(if rc != OS_STATUS_NO_ERR { rc } else { -1 });
        }

        let bytes_per_frame = channels * size_of::<f32>() as u32;
        let asbd = AudioStreamBasicDescription {
            m_sample_rate: f64::from(sample_rate),
            m_format_id: K_AUDIO_FORMAT_LINEAR_PCM,
            m_format_flags: K_AUDIO_FORMAT_FLAG_IS_FLOAT | K_AUDIO_FORMAT_FLAG_IS_PACKED,
            m_bytes_per_packet: bytes_per_frame,
            m_frames_per_packet: 1,
            m_bytes_per_frame: bytes_per_frame,
            m_channels_per_frame: channels,
            m_bits_per_channel: 32,
            m_reserved: 0,
        };

        // SAFETY: `unit` is valid and `asbd` matches `kAudioUnitProperty_StreamFormat`.
        let rc = unsafe {
            AudioUnitSetProperty(
                unit,
                K_AUDIO_UNIT_PROPERTY_STREAM_FORMAT,
                K_AUDIO_UNIT_SCOPE_INPUT,
                0,
                (&asbd as *const AudioStreamBasicDescription).cast(),
                size_of::<AudioStreamBasicDescription>() as u32,
            )
        };
        if rc != OS_STATUS_NO_ERR {
            // SAFETY: `unit` was created by `AudioComponentInstanceNew`.
            unsafe { AudioComponentInstanceDispose(unit) };
            return Err(rc);
        }

        let cb_struct = AuRenderCallbackStruct {
            input_proc: Some(coreaudio_render_callback),
            input_proc_ref_con: render_state_ptr.cast_mut().cast(),
        };
        // SAFETY: `unit` is valid and `cb_struct` matches `kAudioUnitProperty_SetRenderCallback`.
        let rc = unsafe {
            AudioUnitSetProperty(
                unit,
                K_AUDIO_UNIT_PROPERTY_SET_RENDER_CALLBACK,
                K_AUDIO_UNIT_SCOPE_INPUT,
                0,
                (&cb_struct as *const AuRenderCallbackStruct).cast(),
                size_of::<AuRenderCallbackStruct>() as u32,
            )
        };
        if rc != OS_STATUS_NO_ERR {
            // SAFETY: `unit` was created by `AudioComponentInstanceNew`.
            unsafe { AudioComponentInstanceDispose(unit) };
            return Err(rc);
        }

        // Best-effort low-latency IO buffer frame hint (256 frames = 5.33 ms @ 48 kHz).
        // Ignore errors on devices with fixed hardware buffer sizes (e.g. Bluetooth).
        let target_frames: u32 = KOSM_AUDIO_DEFAULT_PERIOD_FRAMES;
        // SAFETY: `unit` is valid and `target_frames` is a 4-byte `UInt32`.
        let _ = unsafe {
            AudioUnitSetProperty(
                unit,
                K_AUDIO_DEVICE_PROPERTY_BUFFER_FRAME_SIZE,
                K_AUDIO_UNIT_SCOPE_GLOBAL,
                0,
                (&target_frames as *const u32).cast(),
                size_of::<u32>() as u32,
            )
        };

        // SAFETY: `unit` is configured and ready for initialization.
        let rc = unsafe { AudioUnitInitialize(unit) };
        if rc != OS_STATUS_NO_ERR {
            // SAFETY: `unit` was created by `AudioComponentInstanceNew`.
            unsafe { AudioComponentInstanceDispose(unit) };
            return Err(rc);
        }

        Ok(Self { unit, started: false })
    }

    fn start(&mut self) -> Result<(), OSStatus> {
        if self.started {
            return Ok(());
        }
        // SAFETY: `self.unit` is an initialized AudioUnit.
        let rc = unsafe { AudioOutputUnitStart(self.unit) };
        if rc == OS_STATUS_NO_ERR {
            self.started = true;
            Ok(())
        } else {
            Err(rc)
        }
    }

    fn stop(&mut self) {
        if self.started {
            // SAFETY: `self.unit` is a started AudioUnit.
            let _ = unsafe { AudioOutputUnitStop(self.unit) };
            self.started = false;
        }
    }
}

impl Drop for CoreAudioOutput {
    fn drop(&mut self) {
        self.stop();
        // SAFETY: `self.unit` was initialized in `CoreAudioOutput::new`.
        unsafe {
            let _ = AudioUnitUninitialize(self.unit);
            let _ = AudioComponentInstanceDispose(self.unit);
        }
    }
}

/// Real-time CoreAudio render callback.
///
/// Performs ZERO locks, ZERO heap allocations, and ZERO blocking syscalls.
unsafe extern "C" fn coreaudio_render_callback(
    in_ref_con: *mut c_void,
    io_action_flags: *mut u32,
    _in_time_stamp: *const c_void,
    _in_bus_number: u32,
    in_number_frames: u32,
    io_data: *mut AudioBufferList,
) -> OSStatus {
    if in_ref_con.is_null() || io_data.is_null() || in_number_frames == 0 {
        return OS_STATUS_NO_ERR;
    }

    // SAFETY: `in_ref_con` points to the manager-owned `Arc<PlaybackRenderState>` which
    // outlives `CoreAudioOutput` (stopped and disposed before the thread exits).
    let state = unsafe { &*in_ref_con.cast::<PlaybackRenderState>() };

    // SAFETY: CoreAudio passes a valid non-null `AudioBufferList` for this callback.
    let num_buffers = unsafe { (*io_data).m_number_buffers } as usize;
    if num_buffers == 0 {
        return OS_STATUS_NO_ERR;
    }

    // SAFETY: `num_buffers >= 1`, so element 0 of the flexible `m_buffers` array is valid.
    let buffers_ptr = unsafe { ptr::addr_of_mut!((*io_data).m_buffers).cast::<AudioBuffer>() };
    // SAFETY: index 0 is within `0..num_buffers`.
    let buf0 = unsafe { &mut *buffers_ptr };

    // Zero any unexpected extra buffers defensively.
    for idx in 1..num_buffers {
        // SAFETY: `idx < num_buffers` inside CoreAudio's `AudioBufferList`.
        let extra = unsafe { &mut *buffers_ptr.add(idx) };
        if !extra.m_data.is_null() && extra.m_data_byte_size > 0 {
            // SAFETY: `extra.m_data` is writable for `extra.m_data_byte_size` bytes.
            unsafe { ptr::write_bytes(extra.m_data.cast::<u8>(), 0, extra.m_data_byte_size as usize) };
        }
    }

    if buf0.m_data.is_null() || buf0.m_data_byte_size == 0 {
        return OS_STATUS_NO_ERR;
    }

    let channels = state.channels.max(1) as usize;
    let max_samples = (buf0.m_data_byte_size as usize) / size_of::<f32>();
    let req_samples = (in_number_frames as usize).saturating_mul(channels);
    let out_samples = max_samples.min(req_samples);
    let aligned_frames = out_samples / channels;
    let total_samples = aligned_frames * channels;

    if total_samples == 0 || !(buf0.m_data as usize).is_multiple_of(align_of::<f32>()) {
        // SAFETY: `buf0.m_data` is writable for `buf0.m_data_byte_size` bytes.
        unsafe { ptr::write_bytes(buf0.m_data.cast::<u8>(), 0, buf0.m_data_byte_size as usize) };
        if !io_action_flags.is_null() {
            // SAFETY: `io_action_flags` is non-null per check above.
            unsafe { *io_action_flags |= K_AUDIO_UNIT_RENDER_ACTION_OUTPUT_IS_SILENCE };
        }
        return OS_STATUS_NO_ERR;
    }

    // SAFETY: `buf0.m_data` is 4-byte aligned and writable for `total_samples * 4` bytes.
    let out_slice = unsafe { std::slice::from_raw_parts_mut(buf0.m_data.cast::<f32>(), total_samples) };
    let is_silence = render_playback_frames(state, out_slice);

    // Zero any trailing bytes beyond `total_samples * 4` if CoreAudio over-sized the buffer.
    let written_bytes = total_samples * size_of::<f32>();
    let byte_cap = buf0.m_data_byte_size as usize;
    if written_bytes < byte_cap {
        // SAFETY: `written_bytes < byte_cap` inside `buf0.m_data[0..byte_cap]`.
        unsafe {
            ptr::write_bytes(buf0.m_data.cast::<u8>().add(written_bytes), 0, byte_cap - written_bytes);
        }
    }

    if is_silence && !io_action_flags.is_null() {
        // SAFETY: `io_action_flags` is non-null per check above.
        unsafe { *io_action_flags |= K_AUDIO_UNIT_RENDER_ACTION_OUTPUT_IS_SILENCE };
    }

    OS_STATUS_NO_ERR
}

// ---------------------------------------------------------------------------
// Lock-Free PCM Ring Conversion & Period Notification
// ---------------------------------------------------------------------------

#[inline]
fn read_ring_bytes<const N: usize>(data_ptr: *const u8, mask: usize, pos: usize) -> [u8; N] {
    let mut out = [0u8; N];
    for (i, slot) in out.iter_mut().enumerate() {
        let idx = pos.wrapping_add(i) & mask;
        // SAFETY: `idx <= mask < cap`, within the mapped PCM ring buffer.
        *slot = unsafe { *data_ptr.add(idx) };
    }
    out
}

/// Renders interleaved Float32 audio from the BAR 4 playback ring into `out`.
///
/// Returns `true` when the rendered output buffer is all zeros (silence).
/// Completely lock-free, allocation-free, and panic-free.
fn render_playback_frames(state: &PlaybackRenderState, out: &mut [f32]) -> bool {
    let out_ch = state.channels.max(1) as usize;
    let frames_needed = out.len() / out_ch;
    if frames_needed == 0 {
        return true;
    }

    if state.vm_paused.load(Ordering::Acquire) {
        out.fill(0.0);
        return true;
    }

    let hdr = state.shm.audio_header();
    let ring = state.shm.ring_hdr_at(KOSM_AUDIO_PLAYBACK_RING_OFF as usize);
    let cap = KOSM_AUDIO_PLAYBACK_RING_CAP as usize;
    let mask = cap - 1;
    let data_off = KOSM_AUDIO_PLAYBACK_RING_OFF as usize + KOSM_AUDIO_RING_DATA_OFF as usize;
    let Some(data_ptr) = state.shm.ptr_at(data_off, cap) else {
        out.fill(0.0);
        return true;
    };

    let vol = hdr.mixer_volume.load(Ordering::Acquire).min(KOSM_AUDIO_MAX_VOLUME);
    let muted = hdr.mixer_muted.load(Ordering::Acquire) != 0;
    let gain: f32 = if muted { 0.0 } else { (vol as f32) / (KOSM_AUDIO_MAX_VOLUME as f32) };

    let active = hdr.playback_active.load(Ordering::Acquire) != 0;
    let fmt = hdr.playback_format.load(Ordering::Acquire);
    let raw_guest_ch = usize::from(hdr.playback_channels.load(Ordering::Acquire));
    let guest_ch = if raw_guest_ch == 1 || raw_guest_ch == 2 { raw_guest_ch } else { out_ch };
    let is_f32 = fmt == KOSM_AUDIO_FMT_F32_LE;
    let sample_bytes = if is_f32 { 4usize } else { 2usize };
    let bytes_per_frame = sample_bytes * guest_ch;

    let tail = ring.tail.load(Ordering::Relaxed);
    let head = ring.head.load(Ordering::Acquire);
    let avail = head.wrapping_sub(tail);

    if avail > cap as u64 {
        // Reject untrusted out-of-bounds ring indices without panicking.
        ring.tail.store(head, Ordering::Release);
        out.fill(0.0);
        return true;
    }

    let avail_frames = (avail as usize) / bytes_per_frame;
    let frames_to_read = avail_frames.min(frames_needed);
    let bytes_to_read = frames_to_read * bytes_per_frame;

    let mut source_has_nonzero = false;
    let mut output_has_nonzero = false;
    let data_const = data_ptr as *const u8;
    let mut pos = (tail as usize) & mask;

    for frame_idx in 0..frames_to_read {
        let (s_left, s_right) = if is_f32 {
            let b0 = read_ring_bytes::<4>(data_const, mask, pos);
            let raw0 = f32::from_le_bytes(b0);
            let clamped0 = if raw0.is_finite() { raw0.clamp(-1.0, 1.0) } else { 0.0 };
            if clamped0 != 0.0 {
                source_has_nonzero = true;
            }
            let left = clamped0 * gain;

            let right = if guest_ch == 2 {
                let b1 = read_ring_bytes::<4>(data_const, mask, pos.wrapping_add(4));
                let raw1 = f32::from_le_bytes(b1);
                let clamped1 = if raw1.is_finite() { raw1.clamp(-1.0, 1.0) } else { 0.0 };
                if clamped1 != 0.0 {
                    source_has_nonzero = true;
                }
                clamped1 * gain
            } else {
                left
            };
            (left, right)
        } else {
            let b0 = read_ring_bytes::<2>(data_const, mask, pos);
            let raw0 = i16::from_le_bytes(b0);
            if raw0 != 0 {
                source_has_nonzero = true;
            }
            let left = (f32::from(raw0) / 32768.0_f32) * gain;

            let right = if guest_ch == 2 {
                let b1 = read_ring_bytes::<2>(data_const, mask, pos.wrapping_add(2));
                let raw1 = i16::from_le_bytes(b1);
                if raw1 != 0 {
                    source_has_nonzero = true;
                }
                (f32::from(raw1) / 32768.0_f32) * gain
            } else {
                left
            };
            (left, right)
        };

        let base = frame_idx * out_ch;
        if out_ch == 2 {
            if let Some(slot) = out.get_mut(base..base + 2) {
                slot[0] = s_left;
                slot[1] = s_right;
            }
            if s_left != 0.0 || s_right != 0.0 {
                output_has_nonzero = true;
            }
        } else {
            let mono = if guest_ch == 2 { (s_left + s_right) * 0.5_f32 } else { s_left };
            if let Some(slot) = out.get_mut(base) {
                *slot = mono;
            }
            if mono != 0.0 {
                output_has_nonzero = true;
            }
        }

        pos = pos.wrapping_add(bytes_per_frame) & mask;
    }

    // Zero-fill remainder on underrun or trailing drain.
    let filled_samples = frames_to_read * out_ch;
    if filled_samples < out.len() {
        out[filled_samples..].fill(0.0);
    }

    if frames_to_read < frames_needed && active {
        hdr.playback_underruns.fetch_add(1, Ordering::Relaxed);
    }

    if frames_to_read > 0 {
        let new_tail = tail.wrapping_add(bytes_to_read as u64);
        ring.tail.store(new_tail, Ordering::Release);
        ring.cons_batches.fetch_add(1, Ordering::Relaxed);
        hdr.playback_frames_consumed
            .fetch_add(frames_to_read as u64, Ordering::Release);

        // Refresh activity timestamp when real PCM audio was consumed or guest playback is active.
        // All-zero PCM with `playback_active == 0` intentionally does NOT extend the 500 ms timer.
        if source_has_nonzero || active {
            state.last_audio_ns.store(state.now_ns(), Ordering::Release);
        }

        let raw_period = hdr.playback_period_frames.load(Ordering::Acquire);
        let period = u64::from(if raw_period == 0 {
            KOSM_AUDIO_DEFAULT_PERIOD_FRAMES
        } else {
            raw_period
        });
        let prev_since = state
            .frames_since_irq
            .fetch_add(frames_to_read as u64, Ordering::Relaxed);
        let new_since = prev_since.saturating_add(frames_to_read as u64);
        let drained_to_empty = avail_frames == frames_to_read;

        if new_since >= period || drained_to_empty {
            let next_since = if new_since >= period { new_since % period } else { 0 };
            state.frames_since_irq.store(next_since, Ordering::Relaxed);
            if irq_try_fire(&ring.irq_state) {
                ring.cons_irqs.fetch_add(1, Ordering::Relaxed);
                state
                    .callbacks
                    .raise_msix(u32::from(KOSM_BUS_MSIX_AUDIO_PLAYBACK));
            }
        }
    }

    !output_has_nonzero
}

/// Produces silent PCM frames into the capture ring at exact sample-rate cadence
/// when `enable_capture == true` and the guest has started capture.
fn produce_capture_silence(
    shm: &ShmRegion,
    callbacks: &HostCallbacks,
    frames_to_write: usize,
    frames_since_irq: &mut u64,
    default_channels: u32,
) {
    if frames_to_write == 0 {
        return;
    }

    let hdr = shm.audio_header();
    let ring = shm.ring_hdr_at(KOSM_AUDIO_CAPTURE_RING_OFF as usize);
    let cap = KOSM_AUDIO_CAPTURE_RING_CAP as usize;
    let mask = cap - 1;
    let data_off = KOSM_AUDIO_CAPTURE_RING_OFF as usize + KOSM_AUDIO_RING_DATA_OFF as usize;
    let Some(data_ptr) = shm.ptr_at(data_off, cap) else {
        return;
    };

    let fmt = hdr.capture_format.load(Ordering::Acquire);
    let raw_ch = usize::from(hdr.capture_channels.load(Ordering::Acquire));
    let ch = if raw_ch == 1 || raw_ch == 2 { raw_ch } else { default_channels.max(1) as usize };
    let sample_bytes = if fmt == KOSM_AUDIO_FMT_F32_LE { 4usize } else { 2usize };
    let bytes_per_frame = sample_bytes * ch;

    let head = ring.head.load(Ordering::Relaxed);
    let tail = ring.tail.load(Ordering::Acquire);
    let used = head.wrapping_sub(tail);
    if used > cap as u64 {
        return;
    }

    let free_bytes = cap - used as usize;
    let free_frames = free_bytes / bytes_per_frame;
    let frames = frames_to_write.min(free_frames);
    if frames < frames_to_write {
        hdr.capture_overruns.fetch_add(1, Ordering::Relaxed);
    }
    if frames == 0 {
        return;
    }

    let bytes = frames * bytes_per_frame;
    let pos = (head as usize) & mask;
    let first = bytes.min(cap - pos);
    let second = bytes - first;

    // SAFETY: `pos + first <= cap` and `second <= cap` inside the mapped capture PCM buffer.
    unsafe {
        ptr::write_bytes(data_ptr.add(pos), 0, first);
        if second > 0 {
            ptr::write_bytes(data_ptr, 0, second);
        }
    }

    ring.head
        .store(head.wrapping_add(bytes as u64), Ordering::Release);
    hdr.capture_frames_produced
        .fetch_add(frames as u64, Ordering::Release);

    let raw_period = hdr.capture_period_frames.load(Ordering::Acquire);
    let period = u64::from(if raw_period == 0 {
        KOSM_AUDIO_DEFAULT_PERIOD_FRAMES
    } else {
        raw_period
    });
    *frames_since_irq = frames_since_irq.saturating_add(frames as u64);
    if *frames_since_irq >= period {
        *frames_since_irq %= period;
        if irq_try_fire(&ring.irq_state) {
            ring.cons_irqs.fetch_add(1, Ordering::Relaxed);
            callbacks.raise_msix(u32::from(KOSM_BUS_MSIX_AUDIO_CAPTURE));
        }
    }
}

#[inline]
fn playback_ring_unread_bytes(shm: &ShmRegion) -> u64 {
    let ring = shm.ring_hdr_at(KOSM_AUDIO_PLAYBACK_RING_OFF as usize);
    let head = ring.head.load(Ordering::Acquire);
    let tail = ring.tail.load(Ordering::Acquire);
    let avail = head.wrapping_sub(tail);
    if avail <= u64::from(KOSM_AUDIO_PLAYBACK_RING_CAP) { avail } else { 0 }
}

fn init_audio_ring(
    hdr: &KosmRingHdr,
    queue_id: u32,
    cap: u32,
    region_size: u32,
    direction_flag: u32,
    msix_vector: u16,
) {
    let geom = RingGeometry {
        magic: KOSM_BUS_RING_MAGIC,
        version: KOSM_BUS_RING_VERSION,
        service_id: KOSM_BUS_SVC_AUDIO,
        queue_id,
        capacity: cap,
        entry_size: KOSM_STREAM_RING_ENTRY_SIZE,
        desc_offset: 0,
        data_offset: KOSM_AUDIO_RING_DATA_OFF,
        data_size: cap,
        flags: KOSM_BUS_RING_F_IRQ_COALESCE | direction_flag,
        msix_vector: u32::from(msix_vector),
        doorbell_offset: doorbell_offset(KOSM_BUS_SVC_AUDIO, queue_id)
            .expect("audio doorbell offset"),
        region_size: u64::from(region_size),
    };
    debug_assert_eq!(geom.validate_byte_stream_in_slice(KOSM_BUS_BAR4_AUDIO_SIZE), Ok(()));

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

    hdr.publish_geometry(&geom);
}

// ---------------------------------------------------------------------------
// Audio Manager Thread (`kosm-audio-mgr`)
// ---------------------------------------------------------------------------

struct PacingClock {
    last_ns: u64,
    frac_ns: u128,
}

impl PacingClock {
    fn new(now_ns: u64) -> Self {
        Self { last_ns: now_ns, frac_ns: 0 }
    }

    fn reset(&mut self, now_ns: u64) {
        self.last_ns = now_ns;
        self.frac_ns = 0;
    }

    fn take_frames(&mut self, now_ns: u64, sample_rate: u32) -> usize {
        let elapsed_ns = u128::from(now_ns.saturating_sub(self.last_ns));
        self.last_ns = now_ns;
        let scaled = elapsed_ns * u128::from(sample_rate) + self.frac_ns;
        let frames = (scaled / 1_000_000_000u128) as usize;
        self.frac_ns = scaled % 1_000_000_000u128;
        frames
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PlaybackRunMode {
    Stopped,
    CoreAudio,
    SoftwareSink,
}

struct ManagerRuntime {
    shm: Arc<ShmRegion>,
    callbacks: Arc<HostCallbacks>,
    render_state: Arc<PlaybackRenderState>,
    enable_capture: bool,
    backend_pref: BackendPreference,
    silence_timeout_ns: u64,
    coreaudio: Option<CoreAudioOutput>,
    playback_mode: PlaybackRunMode,
    sw_pb_pace: PacingClock,
    sw_scratch: Vec<f32>,
    capture_running: bool,
    cap_pace: PacingClock,
    cap_frames_since_irq: u64,
}

impl ManagerRuntime {
    fn start_playback(&mut self) {
        if self.playback_mode != PlaybackRunMode::Stopped {
            return;
        }
        let now_ns = self.render_state.now_ns();
        self.render_state
            .last_audio_ns
            .store(now_ns, Ordering::Release);

        let started_hw = if self.backend_pref == BackendPreference::CoreAudioWithFallback {
            self.try_start_coreaudio()
        } else {
            false
        };

        if started_hw {
            self.playback_mode = PlaybackRunMode::CoreAudio;
        } else {
            self.sw_pb_pace.reset(now_ns);
            self.playback_mode = PlaybackRunMode::SoftwareSink;
        }

        let hdr = self.shm.audio_header();
        let pb_ring = self.shm.ring_hdr_at(KOSM_AUDIO_PLAYBACK_RING_OFF as usize);
        pb_ring.cons_sleeping.store(0, Ordering::Release);
        hdr.host_playback_running.store(1, Ordering::Release);
    }

    fn try_start_coreaudio(&mut self) -> bool {
        if let Some(ref mut au) = self.coreaudio {
            if au.start().is_ok() {
                return true;
            }
            // Device may have changed; recreate once before falling back.
            self.coreaudio = None;
        }

        let state_ptr = Arc::as_ptr(&self.render_state);
        // SAFETY: `self.render_state` is owned by `ManagerRuntime` and dropped strictly
        // after `self.coreaudio` is dropped in `shutdown()`.
        let Ok(mut au) = (unsafe {
            CoreAudioOutput::new(
                self.render_state.sample_rate,
                self.render_state.channels,
                state_ptr,
            )
        }) else {
            return false;
        };

        if au.start().is_ok() {
            self.coreaudio = Some(au);
            true
        } else {
            drop(au);
            false
        }
    }

    fn stop_playback(&mut self) {
        if self.playback_mode == PlaybackRunMode::Stopped {
            return;
        }
        if let Some(ref mut au) = self.coreaudio {
            au.stop();
        }
        self.playback_mode = PlaybackRunMode::Stopped;

        let hdr = self.shm.audio_header();
        let pb_ring = self.shm.ring_hdr_at(KOSM_AUDIO_PLAYBACK_RING_OFF as usize);
        pb_ring.cons_sleeping.store(1, Ordering::Release);
        hdr.host_playback_running.store(0, Ordering::Release);
    }

    fn start_capture(&mut self) {
        if !self.enable_capture || self.capture_running {
            return;
        }
        let now_ns = self.render_state.now_ns();
        self.cap_pace.reset(now_ns);
        self.cap_frames_since_irq = 0;
        self.capture_running = true;
        self.shm
            .audio_header()
            .host_capture_running
            .store(1, Ordering::Release);
    }

    fn stop_capture(&mut self) {
        if !self.capture_running {
            return;
        }
        self.capture_running = false;
        self.shm
            .audio_header()
            .host_capture_running
            .store(0, Ordering::Release);
    }

    fn handle_playback_doorbell(&mut self) {
        if self.render_state.vm_paused.load(Ordering::Acquire) {
            return;
        }
        let hdr = self.shm.audio_header();
        let active = hdr.playback_active.load(Ordering::Acquire) != 0;
        let unread = playback_ring_unread_bytes(&self.shm);
        if active || unread > 0 {
            let now_ns = self.render_state.now_ns();
            self.render_state
                .last_audio_ns
                .store(now_ns, Ordering::Release);
            if self.playback_mode == PlaybackRunMode::Stopped {
                self.start_playback();
            }
        }
    }

    fn handle_capture_doorbell(&mut self) {
        if !self.enable_capture || self.render_state.vm_paused.load(Ordering::Acquire) {
            return;
        }
        let active = self.shm.audio_header().capture_active.load(Ordering::Acquire) != 0;
        if active {
            self.start_capture();
        } else {
            self.stop_capture();
        }
    }

    fn handle_ctrl(&mut self) {
        if self
            .render_state
            .reset_requested
            .swap(false, Ordering::AcqRel)
        {
            self.stop_playback();
            self.stop_capture();

            let hdr = self.shm.audio_header();
            hdr.playback_active.store(0, Ordering::Release);
            hdr.capture_active.store(0, Ordering::Release);

            let pb_ring = self.shm.ring_hdr_at(KOSM_AUDIO_PLAYBACK_RING_OFF as usize);
            pb_ring.head.store(0, Ordering::Release);
            pb_ring.tail.store(0, Ordering::Release);
            pb_ring.irq_state.store(KOSM_IRQ_ALWAYS, Ordering::Release);
            pb_ring.epoch.fetch_add(1, Ordering::AcqRel);

            let cap_ring = self.shm.ring_hdr_at(KOSM_AUDIO_CAPTURE_RING_OFF as usize);
            cap_ring.head.store(0, Ordering::Release);
            cap_ring.tail.store(0, Ordering::Release);
            cap_ring.irq_state.store(KOSM_IRQ_ALWAYS, Ordering::Release);
            cap_ring.epoch.fetch_add(1, Ordering::AcqRel);

            self.render_state.frames_since_irq.store(0, Ordering::Relaxed);
            self.cap_frames_since_irq = 0;
        }

        if self.render_state.vm_paused.load(Ordering::Acquire) {
            self.stop_playback();
            self.stop_capture();
            return;
        }

        // VM resumed: restart playback/capture if still active or buffered.
        let (pb_active, cap_active) = {
            let hdr = self.shm.audio_header();
            (
                hdr.playback_active.load(Ordering::Acquire) != 0,
                hdr.capture_active.load(Ordering::Acquire) != 0,
            )
        };
        let unread = playback_ring_unread_bytes(&self.shm);
        if (pb_active || unread > 0) && self.playback_mode == PlaybackRunMode::Stopped {
            self.start_playback();
        }
        if self.enable_capture && cap_active && !self.capture_running {
            self.start_capture();
        }
    }

    fn tick_active(&mut self) {
        if self.render_state.vm_paused.load(Ordering::Acquire) {
            self.stop_playback();
            self.stop_capture();
            return;
        }

        let now_ns = self.render_state.now_ns();

        // Advance software playback pacing sink when active.
        if self.playback_mode == PlaybackRunMode::SoftwareSink {
            let mut frames_due = self
                .sw_pb_pace
                .take_frames(now_ns, self.render_state.sample_rate)
                .min(SW_MAX_FRAMES_PER_TICK * 4);
            let ch = self.render_state.channels.max(1) as usize;
            while frames_due > 0 {
                let chunk = frames_due.min(SW_MAX_FRAMES_PER_TICK);
                let sample_len = chunk * ch;
                if self.sw_scratch.len() < sample_len {
                    self.sw_scratch.resize(sample_len, 0.0);
                }
                let _ = render_playback_frames(&self.render_state, &mut self.sw_scratch[..sample_len]);
                frames_due -= chunk;
            }
        }

        // Advance capture silent pacing when enabled & active.
        if self.capture_running {
            let hdr = self.shm.audio_header();
            if hdr.capture_active.load(Ordering::Acquire) == 0 {
                self.stop_capture();
            } else {
                let cap_rate = hdr.capture_rate.load(Ordering::Acquire);
                let rate = if cap_rate == 0 { self.render_state.sample_rate } else { cap_rate };
                let frames_due = self.cap_pace.take_frames(now_ns, rate).min(SW_MAX_FRAMES_PER_TICK * 4);
                produce_capture_silence(
                    &self.shm,
                    &self.callbacks,
                    frames_due,
                    &mut self.cap_frames_since_irq,
                    self.render_state.channels,
                );
            }
        }

        // Enforce 500 ms silence/emptiness auto-stop for playback.
        if self.playback_mode != PlaybackRunMode::Stopped {
            let check_ns = self.render_state.now_ns();
            let last_ns = self.render_state.last_audio_ns.load(Ordering::Acquire);
            let idle_ns = check_ns.saturating_sub(last_ns);
            let active = self.shm.audio_header().playback_active.load(Ordering::Acquire) != 0;
            let unread = playback_ring_unread_bytes(&self.shm);

            if idle_ns >= self.silence_timeout_ns && (unread == 0 || !active) {
                self.stop_playback();
                // Dekker barrier: ensure any bytes pushed concurrently by the guest
                // immediately before observing `host_playback_running == 0` are not missed.
                fence(Ordering::SeqCst);
                let new_unread = playback_ring_unread_bytes(&self.shm);
                let new_active =
                    self.shm.audio_header().playback_active.load(Ordering::Acquire) != 0;
                if new_unread > unread || (new_active && !active) {
                    self.start_playback();
                }
            }
        }
    }

    fn next_timeout(&self) -> Option<Duration> {
        if self.playback_mode == PlaybackRunMode::SoftwareSink || self.capture_running {
            let hdr = self.shm.audio_header();
            let period = hdr.playback_period_frames.load(Ordering::Acquire);
            let period_frames = if period == 0 { KOSM_AUDIO_DEFAULT_PERIOD_FRAMES } else { period };
            let rate = self.render_state.sample_rate.max(1);
            let period_ms = (u64::from(period_frames) * 1000 / u64::from(rate))
                .clamp(SW_PACE_MIN_MS, SW_PACE_MAX_MS);
            return Some(Duration::from_millis(period_ms));
        }
        if self.playback_mode == PlaybackRunMode::CoreAudio {
            return Some(COREAUDIO_IDLE_POLL);
        }
        // Completely idle: block in kevent(timeout = NULL) -> 0.0 wakeups/s.
        None
    }

    fn shutdown(&mut self) {
        self.stop_playback();
        self.stop_capture();
        // Explicitly dispose the AudioUnit BEFORE `render_state` can be dropped.
        self.coreaudio = None;
    }
}

#[allow(clippy::too_many_arguments)]
fn audio_manager_loop(
    kq: AudioKqueue,
    doorbells: Arc<[PipePair; KOSM_AUDIO_NUM_QUEUES as usize]>,
    stop_pipe: Arc<PipePair>,
    ctrl_pipe: Arc<PipePair>,
    ctrl_sync: Arc<ControlSync>,
    mut rt: ManagerRuntime,
) {
    // SAFETY: `libc::kevent` is a plain C struct safe to zero-initialize.
    let mut events = [unsafe { std::mem::zeroed::<libc::kevent>() }; 8];

    loop {
        let timeout = rt.next_timeout();
        let Ok(n) = kq.wait(&mut events, timeout) else {
            break;
        };

        let mut should_stop = false;
        let mut saw_ctrl = false;
        let mut saw_pb_db = false;
        let mut saw_cap_db = false;

        for ev in &events[..n] {
            match ev.udata as usize {
                TAG_STOP => {
                    stop_pipe.drain();
                    should_stop = true;
                    break;
                }
                TAG_CTRL => {
                    ctrl_pipe.drain();
                    saw_ctrl = true;
                }
                TAG_DB_PLAYBACK => {
                    doorbells[KOSM_AUDIO_QUEUE_PLAYBACK as usize].drain();
                    saw_pb_db = true;
                }
                TAG_DB_CAPTURE => {
                    doorbells[KOSM_AUDIO_QUEUE_CAPTURE as usize].drain();
                    saw_cap_db = true;
                }
                _ => {}
            }
        }

        if should_stop {
            break;
        }

        if saw_ctrl {
            let seq = ctrl_sync.current_request();
            rt.handle_ctrl();
            ctrl_sync.ack(seq);
        }
        if saw_pb_db {
            rt.handle_playback_doorbell();
        }
        if saw_cap_db {
            rt.handle_capture_doorbell();
        }

        rt.tick_active();
    }

    rt.shutdown();
    ctrl_sync.mark_exited();
}

// ---------------------------------------------------------------------------
// Public `AudioService` API
// ---------------------------------------------------------------------------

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
    pub fn start(
        run_dir: &Path,
        cfg: &AudioConfig,
        callbacks: Arc<HostCallbacks>,
    ) -> io::Result<Self> {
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
        let rate = if cfg.sample_rate == 0 { KOSM_AUDIO_DEFAULT_RATE } else { cfg.sample_rate };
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

        let mut caps =
            KOSM_AUDIO_CAP_PLAYBACK | KOSM_AUDIO_CAP_FMT_S16_LE | KOSM_AUDIO_CAP_FMT_F32_LE;
        if cfg.enable_capture {
            caps |= KOSM_AUDIO_CAP_CAPTURE;
        }

        let hdr = shm.audio_header();
        hdr.version.store(KOSM_AUDIO_VERSION, Ordering::Relaxed);
        hdr.capabilities.store(caps, Ordering::Relaxed);
        hdr.playback_rate.store(rate, Ordering::Relaxed);
        hdr.playback_channels.store(channels, Ordering::Relaxed);
        hdr.playback_format.store(KOSM_AUDIO_FMT_S16_LE, Ordering::Relaxed);
        hdr.playback_period_frames
            .store(KOSM_AUDIO_DEFAULT_PERIOD_FRAMES, Ordering::Relaxed);
        hdr.capture_rate.store(rate, Ordering::Relaxed);
        hdr.capture_channels.store(channels, Ordering::Relaxed);
        hdr.capture_format.store(KOSM_AUDIO_FMT_S16_LE, Ordering::Relaxed);
        hdr.capture_period_frames
            .store(KOSM_AUDIO_DEFAULT_PERIOD_FRAMES, Ordering::Relaxed);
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
        let ctrl_sync = Arc::new(ControlSync::new());

        let kq = AudioKqueue::new()?;
        kq.add_read(stop_pipe.read_fd(), TAG_STOP)?;
        kq.add_read(ctrl_pipe.read_fd(), TAG_CTRL)?;
        kq.add_read(doorbells[KOSM_AUDIO_QUEUE_PLAYBACK as usize].read_fd(), TAG_DB_PLAYBACK)?;
        kq.add_read(doorbells[KOSM_AUDIO_QUEUE_CAPTURE as usize].read_fd(), TAG_DB_CAPTURE)?;

        let clock = MonotonicClock::new();
        let now_ns = clock.now_ns();
        let render_state = Arc::new(PlaybackRenderState::new(
            Arc::clone(&shm),
            Arc::clone(&callbacks),
            clock,
            rate,
            u32::from(channels),
        ));

        let w_shm = Arc::clone(&shm);
        let w_render = Arc::clone(&render_state);
        let w_dbs = Arc::clone(&doorbells);
        let w_stop = Arc::clone(&stop_pipe);
        let w_ctrl = Arc::clone(&ctrl_pipe);
        let w_sync = Arc::clone(&ctrl_sync);
        let enable_capture = cfg.enable_capture;

        let worker = thread::Builder::new()
            .name("kosm-audio-mgr".to_owned())
            .spawn(move || {
                let rt = ManagerRuntime {
                    shm: w_shm,
                    callbacks,
                    render_state: w_render,
                    enable_capture,
                    backend_pref,
                    silence_timeout_ns,
                    coreaudio: None,
                    playback_mode: PlaybackRunMode::Stopped,
                    sw_pb_pace: PacingClock::new(now_ns),
                    sw_scratch: Vec::new(),
                    capture_running: false,
                    cap_pace: PacingClock::new(now_ns),
                    cap_frames_since_irq: 0,
                };
                audio_manager_loop(kq, w_dbs, w_stop, w_ctrl, w_sync, rt);
            })?;

        Ok(Self {
            shm,
            doorbells,
            stop_pipe,
            ctrl_pipe,
            ctrl_sync,
            render_state,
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

    /// Reads and/or atomically updates the mixer volume (`0..=255`) and mute flag.
    pub fn mixer(&self, set: bool, level: u8, muted: bool) -> (u8, bool) {
        let hdr = self.shm.audio_header();
        if set {
            hdr.mixer_volume.store(u32::from(level), Ordering::Release);
            hdr.mixer_muted.store(u32::from(muted), Ordering::Release);
            (level, muted)
        } else {
            let vol = hdr.mixer_volume.load(Ordering::Acquire).min(KOSM_AUDIO_MAX_VOLUME) as u8;
            let is_muted = hdr.mixer_muted.load(Ordering::Acquire) != 0;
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

// ---------------------------------------------------------------------------
// Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RaiseMsixHandler;
    use guesthouse_kosm_bus_proto::{KOSM_IRQ_ARMED, KOSM_IRQ_FIRED};
    use std::path::PathBuf;
    use std::sync::atomic::AtomicU64;
    use std::time::Instant;

    struct TempAudioDir(PathBuf);

    impl TempAudioDir {
        fn new(label: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let dir = PathBuf::from(format!(
                "/tmp/kaud_{}_{}_{}",
                label,
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("create temp audio run_dir");
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempAudioDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn write_playback_bytes(shm: &ShmRegion, bytes: &[u8]) {
        let ring = shm.ring_hdr_at(KOSM_AUDIO_PLAYBACK_RING_OFF as usize);
        let cap = KOSM_AUDIO_PLAYBACK_RING_CAP as usize;
        let mask = cap - 1;
        let data_off = KOSM_AUDIO_PLAYBACK_RING_OFF as usize + KOSM_AUDIO_RING_DATA_OFF as usize;
        let data_ptr = shm.ptr_at(data_off, cap).expect("playback ring data");

        let head = ring.head.load(Ordering::Relaxed);
        let pos = (head as usize) & mask;
        let first = bytes.len().min(cap - pos);
        let second = bytes.len() - first;

        // SAFETY: `pos + first <= cap` and `second <= cap` inside the mapped playback buffer.
        unsafe {
            ptr::copy_nonoverlapping(bytes.as_ptr(), data_ptr.add(pos), first);
            if second > 0 {
                ptr::copy_nonoverlapping(bytes.as_ptr().add(first), data_ptr, second);
            }
        }
        ring.head
            .store(head.wrapping_add(bytes.len() as u64), Ordering::Release);
    }

    fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if pred() {
                return true;
            }
            thread::sleep(Duration::from_millis(5));
        }
        pred()
    }

    #[test]
    fn s16_and_f32_circular_wrap_and_mixer_gain_mute() {
        let dir = TempAudioDir::new("pcm");
        let pb_irqs = Arc::new(AtomicU64::new(0));
        let irqs_clone = Arc::clone(&pb_irqs);
        let callbacks = Arc::new(HostCallbacks {
            raise_msix: RaiseMsixHandler::Rust(Arc::new(move |vec| {
                if vec == u32::from(KOSM_BUS_MSIX_AUDIO_PLAYBACK) {
                    irqs_clone.fetch_add(1, Ordering::Relaxed);
                }
            })),
            ..HostCallbacks::default()
        });

        let cfg = AudioConfig {
            sample_rate: 48_000,
            channels: 2,
            initial_volume: 255,
            initial_muted: false,
            enable_capture: false,
        };
        let svc = AudioService::start_internal(
            dir.path(),
            &cfg,
            Arc::clone(&callbacks),
            BackendPreference::SoftwareSinkOnly,
            SILENCE_TIMEOUT_NS,
        )
        .expect("start audio service");

        // Position ring near the 512 KiB boundary so writes wrap across offset 0.
        let cap = u64::from(KOSM_AUDIO_PLAYBACK_RING_CAP);
        let ring = svc.shm.ring_hdr_at(KOSM_AUDIO_PLAYBACK_RING_OFF as usize);
        let hdr = svc.shm.audio_header();
        let wrap_start = cap - 12; // 3 stereo S16_LE frames before wrap
        ring.head.store(wrap_start, Ordering::Relaxed);
        ring.tail.store(wrap_start, Ordering::Relaxed);
        ring.irq_state.store(KOSM_IRQ_ARMED, Ordering::Release);
        hdr.playback_format.store(KOSM_AUDIO_FMT_S16_LE, Ordering::Release);
        hdr.playback_period_frames.store(8, Ordering::Release);
        hdr.playback_active.store(1, Ordering::Release);

        // 8 stereo S16_LE frames wrapping across the ring end: L=+16384 (+0.5), R=-16384 (-0.5).
        let mut s16_bytes = Vec::with_capacity(8 * 4);
        for _ in 0..8 {
            s16_bytes.extend_from_slice(&16384i16.to_le_bytes());
            s16_bytes.extend_from_slice(&(-16384i16).to_le_bytes());
        }
        write_playback_bytes(&svc.shm, &s16_bytes);

        // Half volume: mixer(true, 128, false) => gain = 128 / 255.0.
        assert_eq!(svc.mixer(true, 128, false), (128, false));
        let expected_gain = 128.0_f32 / 255.0_f32;
        let mut out = [0.0_f32; 8 * 2];
        let is_silence = render_playback_frames(&svc.render_state, &mut out);
        assert!(!is_silence);
        for frame in out.as_chunks::<2>().0 {
            assert!((frame[0] - 0.5 * expected_gain).abs() < 1e-5, "left={}", frame[0]);
            assert!((frame[1] + 0.5 * expected_gain).abs() < 1e-5, "right={}", frame[1]);
        }
        assert_eq!(hdr.playback_frames_consumed.load(Ordering::Acquire), 8);
        assert_eq!(ring.irq_state.load(Ordering::Acquire), KOSM_IRQ_FIRED);
        assert_eq!(pb_irqs.load(Ordering::Relaxed), 1);

        // Switch to F32_LE near wrap boundary and test full gain + mute = exact 0.0.
        let wrap_f32 = cap * 2 - 16; // 2 stereo F32_LE frames before wrap
        ring.head.store(wrap_f32, Ordering::Relaxed);
        ring.tail.store(wrap_f32, Ordering::Relaxed);
        hdr.playback_format.store(KOSM_AUDIO_FMT_F32_LE, Ordering::Release);

        let mut f32_bytes = Vec::with_capacity(6 * 8);
        for _ in 0..6 {
            f32_bytes.extend_from_slice(&0.75_f32.to_le_bytes());
            f32_bytes.extend_from_slice(&(-0.25_f32).to_le_bytes());
        }
        write_playback_bytes(&svc.shm, &f32_bytes);

        assert_eq!(svc.mixer(true, 255, false), (255, false));
        let mut out_f32 = [0.0_f32; 4 * 2];
        assert!(!render_playback_frames(&svc.render_state, &mut out_f32));
        for frame in out_f32.as_chunks::<2>().0 {
            assert!((frame[0] - 0.75).abs() < 1e-6);
            assert!((frame[1] + 0.25).abs() < 1e-6);
        }

        // Mute with volume 255 -> output MUST be exact 0.0 and flagged as silence.
        assert_eq!(svc.mixer(true, 255, true), (255, true));
        let mut out_muted = [1.0_f32; 2 * 2];
        let muted_silence = render_playback_frames(&svc.render_state, &mut out_muted);
        assert!(muted_silence);
        assert!(out_muted.iter().all(|&s| s == 0.0));
        assert_eq!(hdr.playback_frames_consumed.load(Ordering::Acquire), 14);
    }

    #[test]
    fn on_demand_start_msix_vm_pause_and_500ms_silence_autostop() {
        let dir = TempAudioDir::new("lifecycle");
        let pb_irqs = Arc::new(AtomicU64::new(0));
        let irqs_clone = Arc::clone(&pb_irqs);
        let callbacks = Arc::new(HostCallbacks {
            raise_msix: RaiseMsixHandler::Rust(Arc::new(move |vec| {
                if vec == u32::from(KOSM_BUS_MSIX_AUDIO_PLAYBACK) {
                    irqs_clone.fetch_add(1, Ordering::Relaxed);
                }
            })),
            ..HostCallbacks::default()
        });

        let cfg = AudioConfig {
            sample_rate: 48_000,
            channels: 2,
            initial_volume: 128,
            initial_muted: true,
            enable_capture: false,
        };
        let svc = AudioService::start_internal(
            dir.path(),
            &cfg,
            callbacks,
            BackendPreference::SoftwareSinkOnly,
            SILENCE_TIMEOUT_NS,
        )
        .expect("start audio service");

        let hdr = svc.shm.audio_header();
        let ring = svc.shm.ring_hdr_at(KOSM_AUDIO_PLAYBACK_RING_OFF as usize);

        // 1. At boot, playback MUST NOT be running (0 idle wakeups/s).
        assert_eq!(hdr.magic.load(Ordering::Acquire), KOSM_AUDIO_MAGIC);
        assert_eq!(hdr.host_playback_running.load(Ordering::Acquire), 0);

        // 2. Write 1024 stereo S16_LE frames (~21 ms), set playback_active=1, kick Doorbell 0.
        let mut pcm = Vec::with_capacity(1024 * 4);
        for i in 0..1024i16 {
            let sample = (i.wrapping_mul(31)) ^ 0x1234;
            pcm.extend_from_slice(&sample.to_le_bytes());
            pcm.extend_from_slice(&(-sample).to_le_bytes());
        }
        hdr.playback_period_frames.store(256, Ordering::Release);
        ring.irq_state.store(KOSM_IRQ_ALWAYS, Ordering::Release);
        write_playback_bytes(&svc.shm, &pcm);
        hdr.playback_active.store(1, Ordering::Release);
        svc.kick_doorbell(KOSM_AUDIO_QUEUE_PLAYBACK);

        // Host transitions 0 -> 1, consumes all 1024 frames, and raises MSI-X 24.
        assert!(
            wait_until(Duration::from_secs(2), || {
                hdr.host_playback_running.load(Ordering::Acquire) == 1
            }),
            "host_playback_running did not transition 0 -> 1"
        );
        assert!(
            wait_until(Duration::from_secs(2), || {
                hdr.playback_frames_consumed.load(Ordering::Acquire) >= 1024
                    && pb_irqs.load(Ordering::Relaxed) >= 1
            }),
            "frames_consumed={} irqs={}",
            hdr.playback_frames_consumed.load(Ordering::Acquire),
            pb_irqs.load(Ordering::Relaxed)
        );

        // 3. VM pause immediately stops host playback; VM resume restarts while playback_active == 1.
        svc.vm_state_change(false);
        assert_eq!(hdr.host_playback_running.load(Ordering::Acquire), 0);

        svc.vm_state_change(true);
        assert_eq!(hdr.host_playback_running.load(Ordering::Acquire), 1);

        // 4. Stop guest playback -> after ~500 ms silence, host auto-stops back to 0.
        let stop_t0 = Instant::now();
        hdr.playback_active.store(0, Ordering::Release);
        svc.kick_doorbell(KOSM_AUDIO_QUEUE_PLAYBACK);

        assert!(
            wait_until(Duration::from_secs(2), || {
                hdr.host_playback_running.load(Ordering::Acquire) == 0
            }),
            "host_playback_running did not auto-stop after 500 ms silence"
        );
        let elapsed = stop_t0.elapsed();
        assert!(
            elapsed >= Duration::from_millis(450),
            "auto-stop fired too early: {elapsed:?}"
        );
    }

    #[test]
    fn coreaudio_or_fallback_production_entrypoint_muted_roundtrip() {
        let dir = TempAudioDir::new("prod");
        let pb_irqs = Arc::new(AtomicU64::new(0));
        let irqs_clone = Arc::clone(&pb_irqs);
        let callbacks = Arc::new(HostCallbacks {
            raise_msix: RaiseMsixHandler::Rust(Arc::new(move |vec| {
                if vec == u32::from(KOSM_BUS_MSIX_AUDIO_PLAYBACK) {
                    irqs_clone.fetch_add(1, Ordering::Relaxed);
                }
            })),
            ..HostCallbacks::default()
        });

        // Muted so production CoreAudio (if present on host) emits exact silence.
        let cfg = AudioConfig {
            sample_rate: 48_000,
            channels: 2,
            initial_volume: 0,
            initial_muted: true,
            enable_capture: true,
        };
        let svc = AudioService::start(dir.path(), &cfg, callbacks).expect("start audio service");
        let hdr = svc.shm.audio_header();

        assert_eq!(hdr.host_playback_running.load(Ordering::Acquire), 0);
        assert_eq!(hdr.host_capture_running.load(Ordering::Acquire), 0);

        // Feed 2048 stereo S16_LE frames (~42.6 ms) and start playback.
        let mut pcm = Vec::with_capacity(2048 * 4);
        for _ in 0..2048 {
            pcm.extend_from_slice(&1000i16.to_le_bytes());
            pcm.extend_from_slice(&(-1000i16).to_le_bytes());
        }
        write_playback_bytes(&svc.shm, &pcm);
        hdr.playback_active.store(1, Ordering::Release);
        svc.kick_doorbell(KOSM_AUDIO_QUEUE_PLAYBACK);

        assert!(
            wait_until(Duration::from_secs(2), || {
                hdr.host_playback_running.load(Ordering::Acquire) == 1
                    && hdr.playback_frames_consumed.load(Ordering::Acquire) >= 2048
                    && pb_irqs.load(Ordering::Relaxed) >= 1
            }),
            "running={} consumed={} irqs={}",
            hdr.host_playback_running.load(Ordering::Acquire),
            hdr.playback_frames_consumed.load(Ordering::Acquire),
            pb_irqs.load(Ordering::Relaxed)
        );

        // Stop guest playback and verify 500 ms silence auto-stop transitions 1 -> 0.
        hdr.playback_active.store(0, Ordering::Release);
        svc.kick_doorbell(KOSM_AUDIO_QUEUE_PLAYBACK);
        assert!(
            wait_until(Duration::from_secs(2), || {
                hdr.host_playback_running.load(Ordering::Acquire) == 0
            }),
            "production AudioUnit did not auto-stop after 500 ms silence"
        );

        // Restart briefly and verify reset() stops playback immediately.
        hdr.playback_active.store(1, Ordering::Release);
        svc.kick_doorbell(KOSM_AUDIO_QUEUE_PLAYBACK);
        assert!(wait_until(Duration::from_secs(2), || {
            hdr.host_playback_running.load(Ordering::Acquire) == 1
        }));
        svc.reset();
        assert_eq!(hdr.host_playback_running.load(Ordering::Acquire), 0);
        assert_eq!(hdr.playback_active.load(Ordering::Acquire), 0);
    }

    #[test]
    fn empty_ring_autostop_restarts_on_new_kick_and_capture_pacing() {
        let dir = TempAudioDir::new("cap_restart");
        let pb_irqs = Arc::new(AtomicU64::new(0));
        let cap_irqs = Arc::new(AtomicU64::new(0));
        let pb_c = Arc::clone(&pb_irqs);
        let cap_c = Arc::clone(&cap_irqs);
        let callbacks = Arc::new(HostCallbacks {
            raise_msix: RaiseMsixHandler::Rust(Arc::new(move |vec| {
                if vec == u32::from(KOSM_BUS_MSIX_AUDIO_PLAYBACK) {
                    pb_c.fetch_add(1, Ordering::Relaxed);
                } else if vec == u32::from(KOSM_BUS_MSIX_AUDIO_CAPTURE) {
                    cap_c.fetch_add(1, Ordering::Relaxed);
                }
            })),
            ..HostCallbacks::default()
        });

        let cfg = AudioConfig {
            sample_rate: 48_000,
            channels: 2,
            initial_volume: 204,
            initial_muted: true,
            enable_capture: true,
        };
        let svc = AudioService::start_internal(
            dir.path(),
            &cfg,
            callbacks,
            BackendPreference::SoftwareSinkOnly,
            150_000_000, // 150 ms for fast restart test coverage
        )
        .expect("start audio service");

        let hdr = svc.shm.audio_header();

        // 1. Even with playback_active == 1, empty ring auto-stops after timeout.
        hdr.playback_active.store(1, Ordering::Release);
        svc.kick_doorbell(KOSM_AUDIO_QUEUE_PLAYBACK);
        assert!(wait_until(Duration::from_secs(1), || {
            hdr.host_playback_running.load(Ordering::Acquire) == 1
        }));
        assert!(wait_until(Duration::from_secs(1), || {
            hdr.host_playback_running.load(Ordering::Acquire) == 0
        }));

        // 2. Pushing fresh PCM and kicking Doorbell 0 wakes it right back up.
        let mut pcm = Vec::with_capacity(512 * 4);
        for _ in 0..512 {
            pcm.extend_from_slice(&4096i16.to_le_bytes());
            pcm.extend_from_slice(&4096i16.to_le_bytes());
        }
        write_playback_bytes(&svc.shm, &pcm);
        svc.kick_doorbell(KOSM_AUDIO_QUEUE_PLAYBACK);
        assert!(wait_until(Duration::from_secs(1), || {
            hdr.playback_frames_consumed.load(Ordering::Acquire) >= 512
                && pb_irqs.load(Ordering::Relaxed) >= 1
        }));

        // 3. Capture pacing starts on Doorbell 1, emits MSI-X 25, and stops cleanly.
        hdr.capture_active.store(1, Ordering::Release);
        svc.kick_doorbell(KOSM_AUDIO_QUEUE_CAPTURE);
        assert!(wait_until(Duration::from_secs(1), || {
            hdr.host_capture_running.load(Ordering::Acquire) == 1
                && hdr.capture_frames_produced.load(Ordering::Acquire) >= 256
                && cap_irqs.load(Ordering::Relaxed) >= 1
        }));
        hdr.capture_active.store(0, Ordering::Release);
        svc.kick_doorbell(KOSM_AUDIO_QUEUE_CAPTURE);
        assert!(wait_until(Duration::from_secs(1), || {
            hdr.host_capture_running.load(Ordering::Acquire) == 0
        }));

        // 4. Corrupt out-of-bounds ring head resyncs safely without panicking.
        let ring = svc.shm.ring_hdr_at(KOSM_AUDIO_PLAYBACK_RING_OFF as usize);
        let bad_head = ring
            .tail
            .load(Ordering::Acquire)
            .wrapping_add(u64::from(KOSM_AUDIO_PLAYBACK_RING_CAP) + 64);
        ring.head.store(bad_head, Ordering::Release);
        let mut out = [1.0_f32; 16];
        assert!(render_playback_frames(&svc.render_state, &mut out));
        assert!(out.iter().all(|&s| s == 0.0));
        assert_eq!(ring.tail.load(Ordering::Acquire), bad_head);
    }
}
