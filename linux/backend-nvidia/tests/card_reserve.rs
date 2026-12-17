//! Memory pressure between slow sensor updates, using the pretend RM throughout.
#![cfg(target_os = "linux")]

use guesthouse_backend::{Backend, MemoryKind};
use guesthouse_backend_nvidia::NvidiaBackend;
use guesthouse_backend_nvidia::fake_guest::{create_surfaces, fake_backend};
use guesthouse_backend_nvidia::rm::classes::MEMORY_LOCAL_USER;
use guesthouse_backend_nvidia::rm::fake::FakeRm;
use guesthouse_backend_nvidia::sensors::{Snapshot, SnapshotReader};
use guesthouse_backend_standin::SparseMemory;
use guesthouse_core::{Answer, Config, MemoryLimits, ReplyTicket, Session};
use guesthouse_messages::Status;
use guesthouse_messages::wire::u32_at;

const MIB: u64 = 1 << 20;
const TOTAL: u64 = 16 << 30;
const RESERVE: u64 = 768 * MIB;

struct Reading(Option<Snapshot>);

impl SnapshotReader for Reading {
    fn latest(&self) -> Option<Snapshot> {
        self.0
    }
}

fn report(backend: &mut NvidiaBackend<FakeRm>, taken_at: u64, free: u64) {
    backend.set_sensors(Box::new(Reading(Some(Snapshot {
        taken_at,
        memory_total_bytes: Some(TOTAL),
        memory_used_bytes: Some(TOTAL - free),
        ..Snapshot::default()
    }))));
}

#[test]
fn fast_sensor_updates_do_not_forgive_new_allocations() {
    let mut backend = fake_backend(FakeRm::new());
    backend.track_card_usage();
    report(&mut backend, 0, 96 * MIB);
    assert_eq!(backend.card_memory_free(), Some(96 * MIB));
    backend.device_mut().rm.round_memory_to = MIB;
    let (first, given) = backend.allocate_video_memory(32 * MIB - 1, MemoryKind::PLAIN).unwrap();
    assert_eq!(given, 32 * MIB);
    report(&mut backend, 500, 96 * MIB);
    assert_eq!(backend.card_memory_free(), Some(64 * MIB));

    // Shader pools bypass guest allocation requests but use the same local memory.
    let (pool, _) = backend.device_mut().alloc_video_memory(32 * MIB, MemoryKind::PLAIN).unwrap();
    assert_eq!(backend.card_memory_free(), Some(32 * MIB));
    backend.release_memory(first);
    assert_eq!(backend.card_memory_free(), Some(64 * MIB));
    backend.device_mut().free(pool).unwrap();
    assert_eq!(backend.card_memory_free(), Some(96 * MIB));
}

#[test]
fn updated_readings_already_include_earlier_allocations() {
    let mut backend = fake_backend(FakeRm::new());
    backend.track_card_usage();
    report(&mut backend, 0, 96 * MIB);
    assert_eq!(backend.card_memory_free(), Some(96 * MIB));
    let (memory, _) = backend.allocate_video_memory(32 * MIB, MemoryKind::PLAIN).unwrap();
    report(&mut backend, 1000, 48 * MIB);
    assert_eq!(backend.card_memory_free(), Some(48 * MIB));
    backend.release_memory(memory);
    assert_eq!(backend.card_memory_free(), Some(48 * MIB), "wait for the sensor before claiming more");
    report(&mut backend, 2000, 80 * MIB);
    assert_eq!(backend.card_memory_free(), Some(80 * MIB));
    backend.allocate_video_memory(96 * MIB, MemoryKind::PLAIN).unwrap();
    assert_eq!(backend.card_memory_free(), Some(0));
}

#[test]
fn no_estimate_without_sensors_and_no_charge_for_refusals_or_spill() {
    let mut backend = fake_backend(FakeRm::new());
    backend.track_card_usage();
    assert_eq!(backend.card_memory_free(), None);
    report(&mut backend, 0, RESERVE);
    assert_eq!(backend.card_memory_free(), Some(RESERVE));
    backend.device_mut().rm.refuse_class = Some(MEMORY_LOCAL_USER);
    assert!(backend.allocate_video_memory(MIB, MemoryKind::PLAIN).is_err());
    let (spill, _) = backend.allocate_spill_memory(MIB, MemoryKind::PLAIN).unwrap();
    assert_eq!(backend.card_memory_free(), Some(RESERVE));
    backend.release_memory(spill);
    backend.set_sensors(Box::new(Reading(None)));
    assert_eq!(backend.card_memory_free(), None);
}

#[test]
fn the_default_backend_reports_the_sensor_unchanged() {
    let mut backend = fake_backend(FakeRm::new());
    report(&mut backend, 0, RESERVE);
    assert_eq!(backend.card_memory_free(), Some(RESERVE));
    backend.allocate_video_memory(MIB, MemoryKind::PLAIN).unwrap();
    assert_eq!(backend.card_memory_free(), Some(RESERVE));
}

#[test]
fn two_surfaces_in_one_message_share_one_allowance_and_respect_the_spill_cap() {
    let mut backend = fake_backend(FakeRm::new());
    backend.track_card_usage();
    const SURFACE: u64 = 16 * MIB;
    report(&mut backend, 0, RESERVE + SURFACE);
    // A small test budget limits spill to a single surface.
    let mut config = Config::new(MemoryLimits::new(backend.facts(), None, 2 * SURFACE));
    config.card_reserve = RESERVE;
    let mut session = Session::new(backend, SparseMemory::new(1 << 40), config);
    for expected_local in [SURFACE, 3 * SURFACE] {
        let mut reply = Vec::new();
        let surfaces = create_surfaces(2048, 2048);
        let answer = session.handle_message(&surfaces, Some(ReplyTicket::default()), &mut reply);
        assert_eq!(answer, Answer::Now);
        assert_eq!(u32_at(&reply, 0), Ok(Status::SUCCESS.0));
        assert_eq!(session.video_use().spilled, SURFACE);
        assert_eq!(session.video_use().on_card, expected_local);
    }
}

#[test]
fn a_surfaces_first_gpu_map_can_use_free_card_memory_after_a_burst() {
    use guesthouse_backend_nvidia::fake_guest::{message, set_io_space, surface_handles};
    use guesthouse_messages::Command;
    use guesthouse_messages::wire::set_u32;

    const WINDOW: u64 = 1 << 40;
    const SURFACE: u64 = 16 * MIB;
    let mut backend = fake_backend(FakeRm::new());
    backend.track_card_usage();
    report(&mut backend, 0, RESERVE);
    let mut config = Config::new(MemoryLimits::new(backend.facts(), None, 16 << 30));
    config.card_reserve = RESERVE;
    let mut session = Session::new(backend, SparseMemory::new(WINDOW + (1 << 30)), config);
    let mut reply = Vec::new();
    let ticket = Some(ReplyTicket::default());
    assert_eq!(session.handle_message(&set_io_space(WINDOW), ticket, &mut reply), Answer::Now);
    assert_eq!(u32_at(&reply, 0), Ok(Status::SUCCESS.0));
    reply.clear();
    let create = create_surfaces(2048, 2048);
    assert_eq!(session.handle_message(&create, ticket, &mut reply), Answer::Now);
    assert_eq!(u32_at(&reply, 0), Ok(Status::SUCCESS.0));
    let (primary, other) = surface_handles(&reply);
    assert_eq!(session.video_use().spilled, 2 * SURFACE);

    // A primary stays in place. Only the second, still private surface moves.
    report(session.backend_mut(), 1000, RESERVE + 512 * MIB);
    for (handle, local) in [(primary, 0), (other, SURFACE)] {
        let mut map = message(Command::MapGpuAddresses, 0x50);
        set_u32(&mut map, 0x38, handle);
        reply.clear();
        assert_eq!(session.handle_message(&map, ticket, &mut reply), Answer::Now);
        assert_eq!(u32_at(&reply, 16), Ok(Status::SUCCESS.0));
        assert_eq!(session.video_use().on_card, local);
        assert_eq!(session.video_use().spilled, 2 * SURFACE - local);
    }
}
