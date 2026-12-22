// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Unit tests for `InputRingWriter` across legacy QEMU and Kosm-Bus BAR 4 shared-memory rings.

use super::test_support::{FakeKosmInputServer, FakeRingServer};
use super::*;
use std::fs;
use std::thread;

#[test]
fn round_trip_events_wrap_around_and_dekker_wake() {
    let dir = tempfile::tempdir().unwrap();
    let ring_path = dir.path().join("input.ring");
    let server = FakeRingServer::create(
        ring_path.clone(),
        64,
        KOSM_INPUT_CAP_MOUSE | KOSM_INPUT_CAP_TABLET | KOSM_INPUT_CAP_KBD | KOSM_INPUT_CAP_VIRTIO,
    )
    .unwrap();

    let mut writer = InputRingWriter::open(&ring_path).unwrap();
    assert!(writer.has_mouse());
    assert!(writer.is_alive());
    assert_eq!(writer.capacity(), 64);

    // Push 200 events across multiple wrap-arounds of the 64-slot ring.
    let mut received = Vec::new();
    for i in 0..200i32 {
        assert!(writer.push(RingEvent::rel_xy(i, -i)).unwrap());
        if i % 32 == 31 || i == 199 {
            received.extend(server.drain(100));
        }
    }
    assert_eq!(received.len(), 200);
    for (i, ev) in received.iter().enumerate() {
        assert_eq!(ev.kind, KIND_REL_XY);
        assert_eq!(ev.code as i32, i as i32);
        assert_eq!(ev.value, -(i as i32));
    }
    assert_eq!(writer.dropped_full(), 0);
    assert_eq!(writer.events_consumed(), 200);
    // Only the first event in each burst while sleeping should have needed a wake byte.
    assert!(writer.wakes_sent() <= 20, "too many wakes: {}", writer.wakes_sent());
}

#[test]
fn dekker_suppresses_wakes_while_consumer_is_awake() {
    let dir = tempfile::tempdir().unwrap();
    let ring_path = dir.path().join("input.ring");
    let server = FakeRingServer::create(ring_path.clone(), 256, KOSM_INPUT_CAP_MOUSE).unwrap();
    let mut writer = InputRingWriter::open(&ring_path).unwrap();

    // Mark consumer awake (reader_sleeping = 0): producer must emit zero wake syscalls.
    server.header().reader_sleeping.store(0, Ordering::Release);
    for i in 0..100 {
        assert!(writer.push(RingEvent::abs_xy(i, i)).unwrap());
    }
    assert_eq!(writer.wakes_sent(), 0);
    assert_eq!(server.drain(0).len(), 100);
}

#[test]
fn full_ring_drops_gracefully_without_overwriting_unread_slots() {
    let dir = tempfile::tempdir().unwrap();
    let ring_path = dir.path().join("input.ring");
    let server = FakeRingServer::create(ring_path.clone(), 64, KOSM_INPUT_CAP_MOUSE).unwrap();
    let mut writer = InputRingWriter::open(&ring_path).unwrap();

    for i in 0..64 {
        assert!(writer.push(RingEvent::abs_xy(i, i)).unwrap());
    }
    assert!(!writer.push(RingEvent::abs_xy(999, 999)).unwrap());
    assert_eq!(writer.dropped_full(), 1);

    let drained = server.drain(0);
    assert_eq!(drained.len(), 64);
    assert_eq!(drained[0].code, 0);
    assert_eq!(drained[63].code, 63);
}

#[test]
fn malformed_ring_headers_are_rejected() {
    let dir = tempfile::tempdir().unwrap();

    // 1. Truncated file
    let p = dir.path().join("short.ring");
    fs::write(&p, vec![0u8; 128]).unwrap();
    assert!(InputRingWriter::open(&p).is_err());

    // 2. Bad magic
    let mut buf = vec![0u8; ring_bytes(64)];
    buf[0..4].copy_from_slice(&0xDEAD_BEEFu32.to_ne_bytes());
    buf[4..8].copy_from_slice(&KOSM_INPUT_VERSION.to_ne_bytes());
    buf[8..12].copy_from_slice(&64u32.to_ne_bytes());
    buf[12..16].copy_from_slice(&(KOSM_INPUT_ENTRY_SIZE as u32).to_ne_bytes());
    let p = dir.path().join("bad_magic.ring");
    fs::write(&p, &buf).unwrap();
    assert!(InputRingWriter::open(&p).is_err());

    // 3. Non-power-of-two capacity
    buf[0..4].copy_from_slice(&KOSM_INPUT_MAGIC.to_ne_bytes());
    buf[8..12].copy_from_slice(&100u32.to_ne_bytes());
    let p = dir.path().join("bad_cap.ring");
    fs::write(&p, &buf).unwrap();
    assert!(InputRingWriter::open(&p).is_err());

    // 4. Capacity larger than file size
    buf[8..12].copy_from_slice(&4096u32.to_ne_bytes());
    let p = dir.path().join("trunc_cap.ring");
    fs::write(&p, &buf).unwrap();
    assert!(InputRingWriter::open(&p).is_err());

    // 5. Wrong entry size
    buf[8..12].copy_from_slice(&64u32.to_ne_bytes());
    buf[12..16].copy_from_slice(&32u32.to_ne_bytes());
    let p = dir.path().join("bad_esize.ring");
    fs::write(&p, &buf).unwrap();
    assert!(InputRingWriter::open(&p).is_err());
}

#[test]
fn dead_server_is_detected_cleanly_without_sigpipe() {
    let dir = tempfile::tempdir().unwrap();
    let ring_path = dir.path().join("input.ring");
    let server = FakeRingServer::create(ring_path.clone(), 64, KOSM_INPUT_CAP_MOUSE).unwrap();
    let mut writer = InputRingWriter::open(&ring_path).unwrap();
    assert!(writer.is_alive());
    drop(server);
    assert!(!writer.is_alive());
    assert!(writer.push(RingEvent::rel_xy(1, 2)).is_err());
}

#[test]
fn concurrent_producer_consumer_loses_zero_events_across_threads() {
    let dir = tempfile::tempdir().unwrap();
    let ring_path = dir.path().join("input.ring");
    let server = FakeRingServer::create(ring_path.clone(), 512, KOSM_INPUT_CAP_MOUSE).unwrap();
    let mut writer = InputRingWriter::open(&ring_path).unwrap();

    let consumer = thread::spawn(move || {
        let mut got = 0usize;
        let mut sum_x = 0i64;
        let mut sum_y = 0i64;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while got < 10_000 && std::time::Instant::now() < deadline {
            for ev in server.drain(20) {
                if ev.kind == KIND_REL_XY {
                    got += 1;
                    sum_x += ev.code as i32 as i64;
                    sum_y += ev.value as i64;
                }
            }
        }
        (got, sum_x, sum_y)
    });

    for i in 1..=10_000i32 {
        while !writer.push(RingEvent::rel_xy(1, -2).with_ts(i as u32)).unwrap() {
            thread::yield_now();
        }
    }
    let (got, sum_x, sum_y) = consumer.join().unwrap();
    assert_eq!(got, 10_000);
    assert_eq!(sum_x, 10_000);
    assert_eq!(sum_y, -20_000);
}

#[test]
fn derives_ring_and_wake_paths() {
    assert_eq!(
        ring_path_for_qmp(Path::new("/s/Run/vm/input.sock")),
        Some(PathBuf::from("/s/Run/vm/input.ring"))
    );
    assert_eq!(ring_path_for_qmp(Path::new("/s/Run/vm/rmhost-qmp.sock")), None);
    assert_eq!(wake_path_for_ring(Path::new("/s/Run/vm/input.ring")), PathBuf::from("/s/Run/vm/input.wake"));
    assert_eq!(
        wake_path_for_ring(Path::new("/s/Run/vm/kosm-input.shm")),
        PathBuf::from("/s/Run/vm/kosm-input.wake")
    );
}

#[test]
fn prefers_kosm_bus_shm_ahead_of_legacy_ring_and_coalesces_irq_state() {
    let dir = tempfile::tempdir().unwrap();
    let legacy_path = dir.path().join("input.ring");
    let shm_path = dir.path().join(KOSM_BUS_INPUT_SHM_FILE);
    let qmp_path = dir.path().join("input.sock");

    // Both legacy input.ring and kosm-input.shm exist in the same run_dir.
    let _legacy = FakeRingServer::create(legacy_path.clone(), 64, 0).unwrap();
    let server = FakeKosmInputServer::create(
        shm_path.clone(),
        KOSM_BUS_INPUT_DEFAULT_CAPACITY,
        KOSM_INPUT_CAP_MOUSE | KOSM_INPUT_CAP_TABLET | KOSM_INPUT_CAP_KBD,
    )
    .unwrap();

    let mut writer = InputRingWriter::open(&legacy_path).unwrap();
    assert!(writer.is_kosm_bus(), "must prefer kosm-input.shm ahead of input.ring");
    assert!(writer.has_mouse(), "has_mouse must read caps bit 0 from svc_state[4..8]");
    assert!(writer.is_alive());
    assert_eq!(writer.capacity(), KOSM_BUS_INPUT_DEFAULT_CAPACITY);

    // open_for_qmp also picks kosm-input.shm directly.
    let writer_qmp = InputRingWriter::open_for_qmp(&qmp_path).unwrap();
    assert!(writer_qmp.is_kosm_bus());
    drop(writer_qmp);

    // Initial irq_state is ARMED (1): first push transitions ARMED -> FIRED (2) and fires 1 wake byte.
    assert_eq!(server.header().irq_state.load(Ordering::Acquire), KOSM_IRQ_ARMED);
    assert!(writer.push(RingEvent::rel_xy(17, -9)).unwrap());
    assert_eq!(server.header().irq_state.load(Ordering::Acquire), KOSM_IRQ_FIRED);
    assert_eq!(writer.wakes_sent(), 1);
    assert_eq!(server.read_wake_bytes(), 1);

    // Verify exact 16-byte RingEvent written at offset 4096 (slot 0).
    let ev0 = server.read_event_at(0);
    assert_eq!(ev0.kind, KIND_REL_XY);
    assert_eq!(ev0.code as i32, 17);
    assert_eq!(ev0.value, -9);

    // Subsequent pushes while irq_state == FIRED (2) must emit ZERO duplicate wake bytes.
    for i in 1..50i32 {
        assert!(writer.push(RingEvent::abs_xy(i as u32, (i * 2) as u32)).unwrap());
    }
    assert_eq!(writer.wakes_sent(), 1);
    assert_eq!(server.read_wake_bytes(), 0);

    let drained = server.drain();
    assert_eq!(drained.len(), 50);
    assert_eq!(writer.events_consumed(), 50);
    assert_eq!(writer.batches_drained(), 1);

    // Re-arming to ALWAYS (0) fires a wake on every push.
    server.header().irq_state.store(KOSM_IRQ_ALWAYS, Ordering::Release);
    assert!(writer.push(RingEvent::key(30, true, true)).unwrap());
    assert!(writer.push(RingEvent::key(30, false, true)).unwrap());
    assert_eq!(writer.wakes_sent(), 3);
    assert_eq!(server.read_wake_bytes(), 2);

    // Clearing mouse bit in svc_state[4..8] updates has_mouse() live.
    server.header().caps.store(KOSM_INPUT_CAP_TABLET, Ordering::Release);
    assert!(!writer.has_mouse());

    // Dropping server zeroes magic and unlinks kosm-input.shm -> is_alive() becomes false.
    drop(server);
    assert!(!writer.is_alive());
    assert!(writer.push(RingEvent::sync()).is_err());
}
