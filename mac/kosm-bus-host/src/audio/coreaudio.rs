// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! macOS CoreAudio / AudioToolbox FFI and `DefaultOutput` AudioUnit wrapper.

use super::render::{PlaybackRenderState, render_playback_frames_rt};
use guesthouse_kosm_bus_proto::KOSM_AUDIO_DEFAULT_PERIOD_FRAMES;
use std::ffi::c_void;
use std::mem::{align_of, size_of};
use std::ptr;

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
pub(super) type OSStatus = i32;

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

unsafe extern "C" {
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

/// CoreAudio `DefaultOutput` wrapper owned exclusively by `kosm-audio-mgr`.
pub(super) struct CoreAudioOutput {
    unit: AudioUnit,
    started: bool,
}

impl CoreAudioOutput {
    /// Instantiates, configures, and initializes a `DefaultOutput` CoreAudio `AudioUnit`
    /// without starting it.
    ///
    /// # Safety
    /// `render_state_ptr` must remain valid until this `CoreAudioOutput` is dropped.
    pub(super) unsafe fn new(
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

    pub(super) fn start(&mut self) -> Result<(), OSStatus> {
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

    pub(super) fn stop(&mut self) {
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
    let is_silence = render_playback_frames_rt(state, out_slice);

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
