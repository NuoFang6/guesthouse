// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0

use super::manager::{BackendPreference, SILENCE_TIMEOUT_NS};
use super::mic::{MIC_PCM_BUF_CAP, MicIngest};
use super::render::render_playback_frames;
use super::*;
use crate::RaiseMsixHandler;
use crate::shm::{shm_read_bytes, shm_write_bytes};
use guesthouse_kosm_bus_proto::{
    KOSM_AUDIO_FMT_F32_LE, KOSM_AUDIO_RING_DATA_OFF, KOSM_IRQ_ALWAYS, KOSM_IRQ_ARMED, KOSM_IRQ_FIRED,
};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::time::{Duration, Instant};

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
        shm_write_bytes(data_ptr.add(pos), &bytes[..first]);
        if second > 0 {
            shm_write_bytes(data_ptr, &bytes[first..]);
        }
    }
    ring.head.store(head.wrapping_add(bytes.len() as u64), Ordering::Release);
}

fn read_capture_bytes(shm: &ShmRegion, max_bytes: usize) -> Vec<u8> {
    let ring = shm.ring_hdr_at(KOSM_AUDIO_CAPTURE_RING_OFF as usize);
    let cap = KOSM_AUDIO_CAPTURE_RING_CAP as usize;
    let mask = cap - 1;
    let data_off = KOSM_AUDIO_CAPTURE_RING_OFF as usize + KOSM_AUDIO_RING_DATA_OFF as usize;
    let data_ptr = shm.ptr_at(data_off, cap).expect("capture ring data");

    let head = ring.head.load(Ordering::Acquire);
    let tail = ring.tail.load(Ordering::Relaxed);
    let avail = head.wrapping_sub(tail) as usize;
    let to_read = avail.min(max_bytes);
    let mut out = vec![0u8; to_read];
    if to_read == 0 {
        return out;
    }

    let pos = (tail as usize) & mask;
    let first = to_read.min(cap - pos);
    let second = to_read - first;
    // SAFETY: `pos + first <= cap` and `second <= cap` inside the mapped capture buffer.
    unsafe {
        shm_read_bytes(data_ptr.add(pos), &mut out[..first]);
        if second > 0 {
            shm_read_bytes(data_ptr, &mut out[first..]);
        }
    }
    ring.tail.store(tail.wrapping_add(to_read as u64), Ordering::Release);
    out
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
        None,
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
    svc.render_state().set_playback_tail_for_test(wrap_start);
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
    let is_silence = render_playback_frames(svc.render_state(), &mut out);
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
    svc.render_state().set_playback_tail_for_test(wrap_f32);
    hdr.playback_format.store(KOSM_AUDIO_FMT_F32_LE, Ordering::Release);

    let mut f32_bytes = Vec::with_capacity(6 * 8);
    for _ in 0..6 {
        f32_bytes.extend_from_slice(&0.75_f32.to_le_bytes());
        f32_bytes.extend_from_slice(&(-0.25_f32).to_le_bytes());
    }
    write_playback_bytes(&svc.shm, &f32_bytes);

    assert_eq!(svc.mixer(true, 255, false), (255, false));
    let mut out_f32 = [0.0_f32; 4 * 2];
    assert!(!render_playback_frames(svc.render_state(), &mut out_f32));
    for frame in out_f32.as_chunks::<2>().0 {
        assert!((frame[0] - 0.75).abs() < 1e-6);
        assert!((frame[1] + 0.25).abs() < 1e-6);
    }

    // Mute with volume 255 -> output MUST be exact 0.0 and flagged as silence.
    assert_eq!(svc.mixer(true, 255, true), (255, true));
    let mut out_muted = [1.0_f32; 2 * 2];
    let muted_silence = render_playback_frames(svc.render_state(), &mut out_muted);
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
        None,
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
        wait_until(Duration::from_secs(2), || { hdr.host_playback_running.load(Ordering::Acquire) == 1 }),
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
        wait_until(Duration::from_secs(2), || { hdr.host_playback_running.load(Ordering::Acquire) == 0 }),
        "host_playback_running did not auto-stop after 500 ms silence"
    );
    let elapsed = stop_t0.elapsed();
    assert!(elapsed >= Duration::from_millis(450), "auto-stop fired too early: {elapsed:?}");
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
        wait_until(Duration::from_secs(2), || { hdr.host_playback_running.load(Ordering::Acquire) == 0 }),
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
        Some(dir.path().join("mic.sock")),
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
        hdr.playback_frames_consumed.load(Ordering::Acquire) >= 512 && pb_irqs.load(Ordering::Relaxed) >= 1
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
    assert!(wait_until(Duration::from_secs(1), || { hdr.host_capture_running.load(Ordering::Acquire) == 0 }));

    // 4. Corrupt out-of-bounds ring head resyncs safely without panicking.
    let ring = svc.shm.ring_hdr_at(KOSM_AUDIO_PLAYBACK_RING_OFF as usize);
    let bad_head =
        ring.tail.load(Ordering::Acquire).wrapping_add(u64::from(KOSM_AUDIO_PLAYBACK_RING_CAP) + 64);
    ring.head.store(bad_head, Ordering::Release);
    let mut out = [1.0_f32; 16];
    assert!(render_playback_frames(svc.render_state(), &mut out));
    assert!(out.iter().all(|&s| s == 0.0));
    assert_eq!(ring.tail.load(Ordering::Acquire), bad_head);
}

#[test]
fn t_audio_1_host_private_mixer_authority_resists_guest_shm_tampering() {
    let dir = TempAudioDir::new("t_audio_1");
    let callbacks = Arc::new(HostCallbacks::default());
    let cfg = AudioConfig {
        sample_rate: 48_000,
        channels: 2,
        initial_volume: 180,
        initial_muted: false,
        enable_capture: false,
    };
    let svc = AudioService::start_internal(
        dir.path(),
        &cfg,
        None,
        callbacks,
        BackendPreference::SoftwareSinkOnly,
        SILENCE_TIMEOUT_NS,
    )
    .expect("start audio service");

    let hdr = svc.shm.audio_header();

    // 1. Host mutes mixer.
    assert_eq!(svc.mixer(true, 180, true), (180, true));

    // 2. Malicious guest overwrites BAR 4 SHM to unmute at max volume.
    hdr.mixer_muted.store(0, Ordering::Release);
    hdr.mixer_volume.store(255, Ordering::Release);

    // Host mixer query must still report authoritative muted state.
    assert_eq!(svc.mixer(false, 0, false), (180, true));

    // Queue loud non-zero S16_LE PCM and render: output MUST be exact +0.0 zeros.
    hdr.playback_format.store(KOSM_AUDIO_FMT_S16_LE, Ordering::Release);
    hdr.playback_active.store(1, Ordering::Release);
    let mut s16_pcm = Vec::with_capacity(16 * 4);
    for _ in 0..16 {
        s16_pcm.extend_from_slice(&32767i16.to_le_bytes());
        s16_pcm.extend_from_slice(&(-32768i16).to_le_bytes());
    }
    write_playback_bytes(&svc.shm, &s16_pcm);

    let mut out_s16 = [1.0_f32; 16 * 2];
    let silence_s16 = render_playback_frames(svc.render_state(), &mut out_s16);
    assert!(silence_s16, "muted render must report silence even after guest SHM overwrite");
    assert!(out_s16.iter().all(|&s| s.to_bits() == 0), "muted S16 output must be exact +0.0");

    // Repeat with F32_LE PCM while guest keeps overwriting SHM mixer fields.
    hdr.mixer_muted.store(0, Ordering::Release);
    hdr.mixer_volume.store(255, Ordering::Release);
    hdr.playback_format.store(KOSM_AUDIO_FMT_F32_LE, Ordering::Release);
    let mut f32_pcm = Vec::with_capacity(8 * 8);
    for _ in 0..8 {
        f32_pcm.extend_from_slice(&1.0_f32.to_le_bytes());
        f32_pcm.extend_from_slice(&(-1.0_f32).to_le_bytes());
    }
    write_playback_bytes(&svc.shm, &f32_pcm);

    let mut out_f32 = [-1.0_f32; 8 * 2];
    let silence_f32 = render_playback_frames(svc.render_state(), &mut out_f32);
    assert!(silence_f32);
    assert!(out_f32.iter().all(|&s| s.to_bits() == 0), "muted F32 output must be exact +0.0");

    // 3. Host unmutes at low volume (32/255); guest tries to crank BAR 4 volume to 255.
    assert_eq!(svc.mixer(true, 32, false), (32, false));
    hdr.mixer_volume.store(255, Ordering::Release);
    write_playback_bytes(&svc.shm, &f32_pcm);
    let mut out_low = [0.0_f32; 8 * 2];
    assert!(!render_playback_frames(svc.render_state(), &mut out_low));
    let expected = 32.0_f32 / 255.0_f32;
    for frame in out_low.as_chunks::<2>().0 {
        assert!((frame[0] - expected).abs() < 1e-6, "left={}", frame[0]);
        assert!((frame[1] + expected).abs() < 1e-6, "right={}", frame[1]);
    }
}

#[test]
fn audio_clamping_host_private_tail_and_rt_irq_offload() {
    use super::render::{
        MAX_AUDIO_PERIOD_FRAMES, MAX_AUDIO_RATE, MIN_AUDIO_PERIOD_FRAMES, MIN_AUDIO_RATE, clamp_audio_period,
        clamp_audio_rate, render_playback_frames_rt,
    };

    // Parameter clamping bounds (SEC-KB-10 / SEC-KB-13)
    assert_eq!(clamp_audio_period(0), KOSM_AUDIO_DEFAULT_PERIOD_FRAMES);
    assert_eq!(clamp_audio_period(1), MIN_AUDIO_PERIOD_FRAMES);
    assert_eq!(clamp_audio_period(u32::MAX), MAX_AUDIO_PERIOD_FRAMES);
    assert_eq!(clamp_audio_rate(0, 48_000), 48_000);
    assert_eq!(clamp_audio_rate(1, 48_000), MIN_AUDIO_RATE);
    assert_eq!(clamp_audio_rate(u32::MAX, 48_000), MAX_AUDIO_RATE);

    let dir = TempAudioDir::new("clamp_tail_rt");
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
        None,
        callbacks,
        BackendPreference::SoftwareSinkOnly,
        SILENCE_TIMEOUT_NS,
    )
    .expect("start audio service");

    let hdr = svc.shm.audio_header();
    let ring = svc.shm.ring_hdr_at(KOSM_AUDIO_PLAYBACK_RING_OFF as usize);
    hdr.playback_format.store(KOSM_AUDIO_FMT_S16_LE, Ordering::Release);
    // Guest tries to set period = 1 to cause an IRQ storm; clamped to 64 frames.
    hdr.playback_period_frames.store(1, Ordering::Release);
    ring.irq_state.store(KOSM_IRQ_ALWAYS, Ordering::Release);

    // Queue 96 stereo S16_LE frames with distinct sample value on frame 0 vs frame 32.
    let mut pcm = Vec::with_capacity(96 * 4);
    for i in 0..96i16 {
        let s = (i + 1) * 100;
        pcm.extend_from_slice(&s.to_le_bytes());
        pcm.extend_from_slice(&s.to_le_bytes());
    }
    write_playback_bytes(&svc.shm, &pcm);

    // Tamper with `ring.tail` in BAR 4 SHM; host must ignore it and use private `pb_tail == 0`.
    ring.tail.store(12345, Ordering::Release);
    let mut out1 = [0.0_f32; 32 * 2];
    assert!(!render_playback_frames(svc.render_state(), &mut out1));
    assert!((out1[0] - (100.0_f32 / 32768.0_f32)).abs() < 1e-5);
    assert_eq!(ring.tail.load(Ordering::Acquire), 32 * 4);
    // 32 frames < clamped min period (64) and not drained to empty -> 0 IRQs fired yet.
    assert_eq!(pb_irqs.load(Ordering::Relaxed), 0);

    // Next 64 frames via RT offloaded path crosses period (64) and delivers MSI-X via `kosm-audio-mgr`.
    ring.tail.store(0, Ordering::Release); // Guest tries to rewind tail to replay frame 0.
    let mut out2 = [0.0_f32; 64 * 2];
    assert!(!render_playback_frames_rt(svc.render_state(), &mut out2));
    // Must read frame 32 (value 3300), NOT replayed frame 0 (value 100).
    assert!((out2[0] - (3300.0_f32 / 32768.0_f32)).abs() < 1e-5);
    assert_eq!(ring.tail.load(Ordering::Acquire), 96 * 4);
    assert!(
        wait_until(Duration::from_secs(2), || pb_irqs.load(Ordering::Relaxed) >= 1),
        "RT offloaded playback MSI-X was not delivered by kosm-audio-mgr"
    );
}

#[test]
fn mic_ingest_security_single_client_overflow_and_odd_byte_framing() {
    let dir = TempAudioDir::new("mic_unit");

    // Reject existing symlink and directory paths before bind.
    let sym_path = dir.path().join("sym.sock");
    std::os::unix::fs::symlink(dir.path().join("target.sock"), &sym_path).unwrap();
    assert_eq!(MicIngest::bind(sym_path).err().unwrap().kind(), io::ErrorKind::PermissionDenied);

    let sub_dir = dir.path().join("dir.sock");
    std::fs::create_dir(&sub_dir).unwrap();
    assert_eq!(MicIngest::bind(sub_dir).err().unwrap().kind(), io::ErrorKind::PermissionDenied);

    // Foreign UID rejection via getpeereid check.
    let bad_uid_path = dir.path().join("uid.sock");
    // SAFETY: `geteuid` is always safe to call.
    let wrong_uid = unsafe { libc::geteuid() }.wrapping_add(1);
    let mut bad_uid_mic = MicIngest::bind_with_expected_uid(bad_uid_path.clone(), wrong_uid).unwrap();
    let _foreign = UnixStream::connect(&bad_uid_path).unwrap();
    assert!(bad_uid_mic.on_listener_readable().is_none());
    assert!(!bad_uid_mic.is_host_connected());
    drop(bad_uid_mic);
    assert!(!bad_uid_path.exists());

    // Normal 0600 bind, single-client enforcement, odd-byte framing, and bounded overflow.
    let sock_path = dir.path().join("mic.sock");
    let mut mic = MicIngest::bind(sock_path.clone()).expect("bind mic.sock");
    let meta = std::fs::symlink_metadata(&sock_path).expect("lstat mic.sock");
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    assert!(!mic.is_host_connected());

    let mut c1 = UnixStream::connect(&sock_path).unwrap();
    assert!(mic.on_listener_readable().is_some());
    assert!(mic.is_host_connected());

    // Second viewer connects while c1 is active -> closed cleanly, c1 stays active.
    let mut c2 = UnixStream::connect(&sock_path).unwrap();
    c2.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    assert!(mic.on_listener_readable().is_none());
    assert!(mic.is_host_connected());
    let mut probe = [0u8; 4];
    let n2 = std::io::Read::read(&mut c2, &mut probe).unwrap_or(0);
    assert_eq!(n2, 0, "second concurrent mic viewer must be closed cleanly");

    // Odd-byte split writes preserve exact S16_LE sample alignment.
    let raw_samples = [0x1234i16, -0x2345i16, 0x7fffi16];
    let raw_bytes: Vec<u8> = raw_samples.iter().flat_map(|s| s.to_le_bytes()).collect();
    c1.write_all(&raw_bytes[..3]).unwrap();
    assert!(wait_until(Duration::from_secs(1), || {
        let _ = mic.on_client_readable();
        mic.buffered_bytes() == 3
    }));
    c1.write_all(&raw_bytes[3..]).unwrap();
    assert!(wait_until(Duration::from_secs(1), || {
        let _ = mic.on_client_readable();
        mic.buffered_bytes() == 6
    }));
    let mut popped = [0i16; 3];
    assert_eq!(mic.pop_mono_s16(&mut popped), 3);
    assert_eq!(popped, raw_samples);

    // Bounded 64 KiB overflow: write > 64 KiB and verify oldest dropped, newest intact!
    let total_samples = (MIC_PCM_BUF_CAP / 2) + 500;
    let mut big = Vec::with_capacity(total_samples * 2);
    for i in 0..total_samples {
        big.extend_from_slice(&((i % 30_000) as i16).to_le_bytes());
    }
    let writer = thread::spawn(move || {
        c1.write_all(&big).unwrap();
        c1
    });
    assert!(wait_until(Duration::from_secs(2), || {
        let _ = mic.on_client_readable();
        mic.buffered_bytes() == MIC_PCM_BUF_CAP
    }));
    let c1 = writer.join().unwrap();
    // Drain any final chunk that arrived after reaching cap.
    assert!(mic.on_client_readable());
    assert_eq!(mic.buffered_bytes(), MIC_PCM_BUF_CAP);
    let mut kept = vec![0i16; MIC_PCM_BUF_CAP / 2];
    assert_eq!(mic.pop_mono_s16(&mut kept), MIC_PCM_BUF_CAP / 2);
    let expected_first = 500i16;
    let expected_last = ((total_samples - 1) % 30_000) as i16;
    assert_eq!(kept[0], expected_first);
    assert_eq!(*kept.last().unwrap(), expected_last);

    // Disconnect immediately clears host-connected gate and drops any buffered PCM.
    drop(c1);
    assert!(wait_until(Duration::from_secs(1), || !mic.on_client_readable()));
    assert!(!mic.is_host_connected());
    assert_eq!(mic.buffered_bytes(), 0);

    drop(mic);
    assert!(!sock_path.exists(), "MicIngest::drop must unlink mic.sock");
}

#[test]
fn mic_host_gate_capture_channels_formats_and_disconnect_silence() {
    let dir = TempAudioDir::new("mic_gate");
    let cap_irqs = Arc::new(AtomicU64::new(0));
    let cap_c = Arc::clone(&cap_irqs);
    let callbacks = Arc::new(HostCallbacks {
        raise_msix: RaiseMsixHandler::Rust(Arc::new(move |vec| {
            if vec == u32::from(KOSM_BUS_MSIX_AUDIO_CAPTURE) {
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
    let mic_path = dir.path().join("mic.sock");
    let svc = AudioService::start_internal(
        dir.path(),
        &cfg,
        Some(mic_path.clone()),
        callbacks,
        BackendPreference::SoftwareSinkOnly,
        SILENCE_TIMEOUT_NS,
    )
    .expect("start audio service with mic.sock");
    assert!(mic_path.exists());

    let hdr = svc.shm.audio_header();
    let cap_ring = svc.shm.ring_hdr_at(KOSM_AUDIO_CAPTURE_RING_OFF as usize);
    cap_ring.irq_state.store(KOSM_IRQ_ALWAYS, Ordering::Release);
    hdr.capture_period_frames.store(64, Ordering::Release);
    hdr.capture_channels.store(1, Ordering::Release);
    hdr.capture_format.store(KOSM_AUDIO_FMT_S16_LE, Ordering::Release);

    // 1. Guest activates capture WITHOUT any host viewer on mic.sock -> MUST get exact +0 silence!
    hdr.capture_active.store(1, Ordering::Release);
    svc.kick_doorbell(KOSM_AUDIO_QUEUE_CAPTURE);
    assert!(wait_until(Duration::from_secs(2), || {
        hdr.capture_frames_produced.load(Ordering::Acquire) >= 256 && cap_irqs.load(Ordering::Relaxed) >= 1
    }));
    let silent = read_capture_bytes(&svc.shm, 64 * 1024);
    assert!(!silent.is_empty());
    assert!(silent.iter().all(|&b| b == 0), "disconnected mic must emit exact +0 silence");

    // 2. Host viewer connects and streams 48 kHz mono S16_LE -> guest receives stereo F32_LE!
    hdr.capture_active.store(0, Ordering::Release);
    svc.kick_doorbell(KOSM_AUDIO_QUEUE_CAPTURE);
    assert!(wait_until(Duration::from_secs(1), || hdr.host_capture_running.load(Ordering::Acquire) == 0));
    let _ = read_capture_bytes(&svc.shm, KOSM_AUDIO_CAPTURE_RING_CAP as usize);

    hdr.capture_channels.store(2, Ordering::Release);
    hdr.capture_format.store(KOSM_AUDIO_FMT_F32_LE, Ordering::Release);
    let mut viewer = UnixStream::connect(&mic_path).expect("connect mic viewer");
    let pattern: Vec<i16> = (0..1024).map(|_| 16384i16).collect(); // +0.5 in F32_LE
    let pattern_bytes: Vec<u8> = pattern.iter().flat_map(|s| s.to_le_bytes()).collect();
    viewer.write_all(&pattern_bytes).unwrap();
    // Allow manager loop to accept and buffer PCM before guest starts capture.
    thread::sleep(Duration::from_millis(20));

    hdr.capture_active.store(1, Ordering::Release);
    svc.kick_doorbell(KOSM_AUDIO_QUEUE_CAPTURE);
    let mut saw_stereo_half = false;
    assert!(
        wait_until(Duration::from_secs(2), || {
            let bytes = read_capture_bytes(&svc.shm, 8192);
            for chunk in bytes.as_chunks::<8>().0 {
                let l = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                let r = f32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
                if (l - 0.5).abs() < 1e-6 && (r - 0.5).abs() < 1e-6 {
                    saw_stereo_half = true;
                    return true;
                }
            }
            false
        }),
        "guest did not receive duplicated stereo F32_LE mic PCM"
    );
    assert!(saw_stereo_half);

    // 3. Host viewer disconnects -> subsequent frames immediately revert to exact +0 silence!
    drop(viewer);
    thread::sleep(Duration::from_millis(30));
    let _ = read_capture_bytes(&svc.shm, KOSM_AUDIO_CAPTURE_RING_CAP as usize);
    assert!(wait_until(Duration::from_secs(1), || {
        let bytes = read_capture_bytes(&svc.shm, 4096);
        bytes.len() >= 64 * 8 && bytes.iter().all(|&b| b == 0)
    }));

    drop(svc);
    assert!(!mic_path.exists(), "AudioService::drop must unlink mic.sock");
}
