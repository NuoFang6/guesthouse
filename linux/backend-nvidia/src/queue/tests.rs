use super::*;
use guesthouse_backend::MemoryError;

/// Where a ring entry's upper word keeps its length.
const ONE_WORD_SHIFT: u32 = 10;

/// Reports every list as present, full of one-word entries, and remembers what was asked.
#[derive(Default)]
struct ListHost {
    asked: std::cell::Cell<usize>,
    reads: std::cell::Cell<usize>,
    /// Whether addresses are in shared pages.
    ring: bool,
}

impl HostServices for ListHost {
    fn take_gpu_addresses(&mut self, _: u64, _: u64) -> Result<u64, guesthouse_backend::BackendError> {
        Ok(0)
    }
    fn read_at_gpu_address(&self, _: SpaceId, _: u64, out: &mut [u8]) -> Option<usize> {
        self.asked.set(out.len());
        self.reads.set(self.reads.get() + 1);
        let one_word = 1u64 << (u32::BITS + ONE_WORD_SHIFT);
        out.chunks_mut(ENTRY_SIZE)
            .for_each(|entry| entry.copy_from_slice(&one_word.to_le_bytes()[..entry.len()]));
        Some(out.len())
    }
    fn shared_span(&self, _: SpaceId, _: u64) -> Option<guesthouse_backend::SharedSpan> {
        self.ring.then_some(guesthouse_backend::SharedSpan {
            guest_address: 0,
            offset_in_mapping: 0,
            mapping_length: 0,
        })
    }
    fn guest_span(&self, _: SpaceId, _: u64) -> Option<guesthouse_backend::GuestSpan> {
        None
    }
    fn read_guest_span(&self, space: SpaceId, address: u64, out: &mut [u8]) -> Option<usize> {
        self.read_at_gpu_address(space, address, out)
    }
    fn write_guest_span(&mut self, _: SpaceId, _: u64, _: u32) -> bool {
        true
    }
    fn write_u32(&mut self, _: u64, _: u32) -> Result<(), MemoryError> {
        Ok(())
    }
    fn write_u64(&mut self, _: u64, _: u64) -> Result<(), MemoryError> {
        Ok(())
    }
    fn read_guest(&self, _: u64, _: &mut [u8]) -> usize {
        0
    }
    fn fence_value(&self, _: u64) -> Result<u64, MemoryError> {
        Ok(0)
    }
}

fn private_data(entries: u32) -> Vec<u8> {
    let mut private = vec![0; SMALLEST_PRIVATE_DATA];
    private[ENTRIES..ENTRIES + 4].copy_from_slice(&entries.to_le_bytes());
    private[LIST_ADDRESS..LIST_ADDRESS + 8].copy_from_slice(&0x1000u64.to_le_bytes());
    private
}

fn work(private: &[u8]) -> Work<'_> {
    Work {
        source: WorkSource::HardwareQueue,
        queue: 1,
        space: SpaceId(1),
        node: 1,
        client_hint: 0,
        context: 0,
        context_queues: 1,
        private,
        commands: None,
        fence: 0,
        fence_gpu_address: 0,
        fence_value: 1,
        may_run: true,
        queue_failed: false,
    }
}

#[test]
fn only_a_graphics_channel_whose_context_has_other_queues_gets_the_shared_slice() {
    assert_eq!(shared_context_timeslice(Engine::Graphics, 3, 0, 250), Some(250));
    assert_eq!(shared_context_timeslice(Engine::Graphics, 2, 0, 250), Some(250));
    assert_eq!(shared_context_timeslice(Engine::Graphics, 1, 0, 250), None, "a lone queue");
    assert_eq!(shared_context_timeslice(Engine::Copy, 3, 0, 250), None);
    assert_eq!(shared_context_timeslice(Engine::Graphics, 3, 0, 0), None, "switched off");
    assert_eq!(shared_context_timeslice(Engine::Graphics, 3, 4000, 250), None, "everyone's slice wins");
}

#[test]
fn a_ring_gap_can_start_at_the_last_position_there_is() {
    let mut host = ListHost { ring: true, ..ListHost::default() };
    NvidiaBackend::<crate::rm::fake::FakeRm>::clear_ring_gap(&mut host, SpaceId(1), 0, 8, u32::MAX, 3, true);
}

#[test]
fn a_list_as_long_as_the_ring_is_read() {
    let host = ListHost::default();
    let private = private_data(ListChannel::RING_ENTRIES);
    // With no list before it there's nothing to mend it from, but all of it was read first.
    let listing = NvidiaBackend::<crate::rm::fake::FakeRm>::listing(&host, &work(&private), None);
    assert_eq!(listing, Err(WorkStart::QueueFailed));
    assert_eq!(host.asked.get(), ListChannel::RING_ENTRIES as usize * ENTRY_SIZE);
}

#[test]
fn a_longer_list_stops_the_queue_before_any_room_is_made_for_it() {
    let host = ListHost::default();
    let private = private_data(ListChannel::RING_ENTRIES + 1);
    let listing = NvidiaBackend::<crate::rm::fake::FakeRm>::listing(&host, &work(&private), None);
    assert_eq!(listing, Err(WorkStart::QueueFailed));
    assert_eq!(host.asked.get(), 0);
}

#[test]
fn a_submission_longer_than_any_ring_is_not_walked_when_standing_in() {
    let mut host = ListHost::default();
    let entries = ListChannel::RING_ENTRIES + 1;
    let mut private = private_data(entries);
    private[RING_END..RING_END + 4].copy_from_slice(&entries.to_le_bytes());
    NvidiaBackend::<crate::rm::fake::FakeRm>::stand_in(&mut host, SpaceId(1), &private);
    assert_eq!(host.reads.get(), 1, "the ring itself, and no entry in it");
}

#[test]
fn a_ring_is_the_largest_power_of_two_that_fits() {
    assert_eq!(ring_entries_of(0x10000), Some(0x2000));
    assert_eq!(ring_entries_of(0x10008), Some(0x2000));
    assert_eq!(ring_entries_of(0xFFF8), Some(0x1000));
}

#[test]
fn a_ring_a_channel_could_not_count_is_not_used() {
    assert_eq!(ring_entries_of(1 << 34), Some(1 << 31));
    assert_eq!(ring_entries_of(1 << 35), None);
}

mod extended_base {
    use super::*;
    use crate::fake_guest::{fake_backend, start_on_card};
    use crate::profile::{ADA, AMPERE, BLACKWELL, TURING};
    use crate::pushbuffer::ring_entry;
    use crate::rm::fake::FakeRm;
    use crate::rm::fake_card::{FAKE_ADA, FAKE_AMPERE};
    use guesthouse_backend::{Backend, GpuRange, SharedSpan};

    const COMMANDS: u64 = 0x82_1F23_0000;
    const GPU_RANGE: GpuRange = GpuRange { start: 0x1_0000_0000, end: 0x2_0000_0000 };
    const RING: u64 = 0x1_0010_0000;
    const RING_ENTRIES: u32 = 8;
    const CHANNEL_AREA: u64 = 0x1_0040_0000;
    /// The pretend cards' graphics node, whose queues run on the guest's ring.
    const GRAPHICS_NODE: u32 = 0;
    /// The same opcode with a base that isn't zero.
    const ANOTHER_EXTENDED_BASE: u64 = ZERO_EXTENDED_BASE | 1 << 8;

    fn listing(entries: &[u64]) -> Vec<u8> {
        entries.iter().flat_map(|entry| entry.to_le_bytes()).collect()
    }

    #[test]
    fn a_zero_extended_base_is_left_out_of_a_list_for_a_channel_that_has_none() {
        let sent = listing(&[ZERO_EXTENDED_BASE, ring_entry(COMMANDS, 27)]);
        for generation in [&ADA, &AMPERE, &TURING] {
            let kept = without_zero_extended_bases(generation.channel_class, &sent);
            assert_eq!(kept, listing(&[ring_entry(COMMANDS, 27)]), "{}", generation.name);
        }
    }

    #[test]
    fn a_channel_that_has_the_extended_base_gets_the_list_as_it_came() {
        let sent = listing(&[ZERO_EXTENDED_BASE, ring_entry(COMMANDS, 27)]);
        let kept = without_zero_extended_bases(BLACKWELL.channel_class, &sent);
        assert!(matches!(kept, Cow::Borrowed(_)), "and nothing was copied");
        assert_eq!(kept, sent);
    }

    #[test]
    fn a_list_with_no_extended_base_is_not_copied() {
        let sent = listing(&[ring_entry(COMMANDS, 27), ring_entry(COMMANDS + 0x100, 4)]);
        let kept = without_zero_extended_bases(AMPERE.channel_class, &sent);
        assert!(matches!(kept, Cow::Borrowed(_)));
    }

    #[test]
    fn any_other_entry_without_commands_stays_in_a_list() {
        let odd = [ANOTHER_EXTENDED_BASE, ZERO_EXTENDED_BASE | 1 << 63, 0, 5 << 32];
        let sent = listing(&[&odd[..], &[ZERO_EXTENDED_BASE, ring_entry(COMMANDS, 27)]].concat());
        let kept = without_zero_extended_bases(AMPERE.channel_class, &sent);
        assert_eq!(kept, listing(&[&odd[..], &[ring_entry(COMMANDS, 27)]].concat()));
    }

    #[test]
    fn the_end_of_a_list_that_is_not_a_whole_entry_stays() {
        let mut sent = listing(&[ZERO_EXTENDED_BASE, ring_entry(COMMANDS, 27)]);
        sent.extend_from_slice(&[7, 7, 7]);
        let kept = without_zero_extended_bases(AMPERE.channel_class, &sent);
        assert_eq!(kept[..ENTRY_SIZE], ring_entry(COMMANDS, 27).to_le_bytes());
        assert_eq!(kept[ENTRY_SIZE..], [7, 7, 7]);
    }

    /// Plays a guest whose ring is in shared pages at its own address.
    struct RingHost {
        ring: Vec<u64>,
    }

    impl RingHost {
        fn index(address: u64) -> usize {
            ((address - RING) / ENTRY_SIZE as u64) as usize
        }
    }

    impl HostServices for RingHost {
        fn take_gpu_addresses(&mut self, _: u64, _: u64) -> Result<u64, guesthouse_backend::BackendError> {
            Ok(CHANNEL_AREA)
        }
        fn read_at_gpu_address(&self, _: SpaceId, _: u64, _: &mut [u8]) -> Option<usize> {
            None
        }
        fn shared_span(&self, _: SpaceId, address: u64) -> Option<SharedSpan> {
            let mapping_length = self.ring.len() as u64 * ENTRY_SIZE as u64;
            (address == RING).then_some(SharedSpan {
                guest_address: RING,
                offset_in_mapping: 0,
                mapping_length,
            })
        }
        fn guest_span(&self, _: SpaceId, _: u64) -> Option<guesthouse_backend::GuestSpan> {
            None
        }
        fn read_guest_span(&self, _: SpaceId, _: u64, _: &mut [u8]) -> Option<usize> {
            None
        }
        fn write_guest_span(&mut self, _: SpaceId, _: u64, _: u32) -> bool {
            true
        }
        fn write_u32(&mut self, _: u64, _: u32) -> Result<(), MemoryError> {
            Ok(())
        }
        fn write_u64(&mut self, address: u64, value: u64) -> Result<(), MemoryError> {
            self.ring[Self::index(address)] = value;
            Ok(())
        }
        fn read_guest(&self, address: u64, out: &mut [u8]) -> usize {
            out.copy_from_slice(&self.ring[Self::index(address)].to_le_bytes());
            out.len()
        }
        fn fence_value(&self, _: u64) -> Result<u64, MemoryError> {
            Ok(0)
        }
    }

    fn cleared(ring: [u64; RING_ENTRIES as usize], entries: u32, end: u32) -> Vec<u64> {
        let mut host = RingHost { ring: ring.to_vec() };
        NvidiaBackend::<FakeRm>::clear_zero_extended_bases(
            &mut host,
            SpaceId(1),
            RING,
            RING_ENTRIES,
            entries,
            end,
        );
        host.ring
    }

    #[test]
    fn a_zero_extended_base_on_a_guests_ring_is_zeroed_where_it_lies() {
        let work = ring_entry(COMMANDS, 27);
        let ring = [0, 0, ZERO_EXTENDED_BASE, work, 0, 0, 0, 0];
        assert_eq!(cleared(ring, 2, 4), [0, 0, 0, work, 0, 0, 0, 0]);
    }

    #[test]
    fn only_this_submissions_entries_on_a_ring_are_looked_at() {
        let work = ring_entry(COMMANDS, 27);
        let ring = [0, ZERO_EXTENDED_BASE, work, work, ZERO_EXTENDED_BASE, 0, 0, 0];
        assert_eq!(cleared(ring, 2, 4), ring);
    }

    #[test]
    fn a_submission_that_wraps_the_ring_is_cleared_on_both_sides() {
        let work = ring_entry(COMMANDS, 27);
        let ring = [ZERO_EXTENDED_BASE, work, 0, 0, 0, 0, work, ZERO_EXTENDED_BASE];
        assert_eq!(cleared(ring, 4, 2), [0, work, 0, 0, 0, 0, work, 0]);
    }

    #[test]
    fn another_base_stays_on_a_ring_for_the_channel_to_refuse() {
        let ring = [ANOTHER_EXTENDED_BASE, ring_entry(COMMANDS, 27), 0, 0, 0, 0, 0, 0];
        assert_eq!(cleared(ring, 2, 2), ring);
    }

    /// The guest's ring after a first submission of a zero extended base and one entry of
    /// commands, at positions 1 and 2. The prelude takes the place before them.
    fn ring_after_a_submission(mut backend: NvidiaBackend<FakeRm>) -> Vec<u64> {
        let ring = vec![0, ZERO_EXTENDED_BASE, ring_entry(COMMANDS, 27), 0, 0, 0, 0, 0];
        let mut host = RingHost { ring };
        let space = backend.create_address_space(&[GPU_RANGE]).unwrap();
        let mut private = vec![0; SMALLEST_PRIVATE_DATA];
        private[ENTRIES..ENTRIES + 4].copy_from_slice(&2u32.to_le_bytes());
        private[RING_END..RING_END + 4].copy_from_slice(&3u32.to_le_bytes());
        private[RING_ADDRESS..RING_ADDRESS + 8].copy_from_slice(&RING.to_le_bytes());
        let started = backend.start_work(&mut host, &Work { space, node: GRAPHICS_NODE, ..work(&private) });
        assert_eq!(started, WorkStart::Started { doorbell: 3, work: 2 });
        host.ring
    }

    #[test]
    fn a_submission_on_a_ring_has_lost_its_zero_extended_base_on_ada_and_ampere_when_it_starts() {
        for card in [&FAKE_ADA, &FAKE_AMPERE] {
            let backend = start_on_card(FakeRm::new(), card, card.device as u16);
            let ring = ring_after_a_submission(backend.map_err(|refusal| refusal.0).unwrap());
            assert_eq!(ring[1..3], [0, ring_entry(COMMANDS, 27)], "{}", card.name);
        }
    }

    #[test]
    fn a_submission_on_a_ring_keeps_its_extended_base_on_blackwell() {
        let ring = ring_after_a_submission(fake_backend(FakeRm::new()));
        assert_eq!(ring[1..3], [ZERO_EXTENDED_BASE, ring_entry(COMMANDS, 27)]);
    }
}

mod moves {
    use super::*;
    use crate::fake_guest::fake_backend;
    use crate::rm::classes::CONTROL_DEFERRED_API;
    use crate::rm::fake::{Call, FakeRm};
    use guesthouse_backend::{Backend, GpuRange, MemoryId, SharedSpan};
    use std::cell::Cell;

    const QUEUE: u32 = 1;
    /// The pretend card's graphics node, whose channels can move.
    const GRAPHICS_NODE: u32 = 0;
    const GPU_RANGE: GpuRange = GpuRange { start: 0x1_0000_0000, end: 0x2_0000_0000 };
    const OLD_RING: u64 = 0x1_0010_0000;
    const OLD_RING_BYTES: u64 = 0x1000;
    const NEW_RING: u64 = 0x1_0020_0000;
    const NEW_RING_BYTES: u64 = 0x8_0000;
    const NEW_RING_ENTRIES: u32 = (NEW_RING_BYTES / ENTRY_SIZE as u64) as u32;
    const CHANNEL_AREA: u64 = 0x1_0040_0000;
    const MOVE: u32 = 0xC1D0_4242;
    const FENCE: u64 = 0x9000;
    /// The fence value the move submission signals.
    const MOVED: u64 = 2;
    /// Long enough for the guest's driver's move submission, with its move handle.
    const MOVE_PRIVATE_DATA: usize = 0x118;

    /// Plays a guest whose rings are in shared pages at their own addresses, and keeps every
    /// 64-bit write.
    struct MoveHost {
        fence: Cell<Result<u64, MemoryError>>,
        writes: Vec<(u64, u64)>,
    }

    impl MoveHost {
        fn new() -> Self {
            Self { fence: Cell::new(Ok(0)), writes: Vec::new() }
        }
    }

    impl HostServices for MoveHost {
        fn take_gpu_addresses(&mut self, _: u64, _: u64) -> Result<u64, guesthouse_backend::BackendError> {
            Ok(CHANNEL_AREA)
        }
        fn read_at_gpu_address(&self, _: SpaceId, _: u64, _: &mut [u8]) -> Option<usize> {
            None
        }
        fn shared_span(&self, _: SpaceId, address: u64) -> Option<SharedSpan> {
            let length = match address {
                OLD_RING => OLD_RING_BYTES,
                NEW_RING => NEW_RING_BYTES,
                THIRD_RING => THIRD_BYTES,
                _ => return None,
            };
            Some(SharedSpan { guest_address: address, offset_in_mapping: 0, mapping_length: length })
        }
        fn guest_span(&self, _: SpaceId, _: u64) -> Option<guesthouse_backend::GuestSpan> {
            None
        }
        fn read_guest_span(&self, _: SpaceId, _: u64, _: &mut [u8]) -> Option<usize> {
            None
        }
        fn write_guest_span(&mut self, _: SpaceId, _: u64, _: u32) -> bool {
            true
        }
        fn write_u32(&mut self, _: u64, _: u32) -> Result<(), MemoryError> {
            Ok(())
        }
        fn write_u64(&mut self, address: u64, value: u64) -> Result<(), MemoryError> {
            self.writes.push((address, value));
            Ok(())
        }
        fn read_guest(&self, address: u64, data: &mut [u8]) -> usize {
            // A wrapped gap has a stale entry in the old ring. The same
            // index in the new ring already contains the continuation.
            if matches!(address, OLD_RING | NEW_RING) && data.len() == ENTRY_SIZE {
                data.copy_from_slice(&1u64.to_le_bytes());
                return ENTRY_SIZE;
            }
            0
        }
        fn fence_value(&self, _: u64) -> Result<u64, MemoryError> {
            let value = self.fence.replace(Ok(0));
            self.fence.set(value);
            value
        }
    }

    fn submission(ring: u64, entries: u32, end: u32, handle: u32) -> Vec<u8> {
        let mut private = vec![0; MOVE_PRIVATE_DATA];
        private[ENTRIES..ENTRIES + 4].copy_from_slice(&entries.to_le_bytes());
        private[RING_END..RING_END + 4].copy_from_slice(&end.to_le_bytes());
        private[RING_ADDRESS..RING_ADDRESS + 8].copy_from_slice(&ring.to_le_bytes());
        private[MOVE_HANDLE..MOVE_HANDLE + 4].copy_from_slice(&handle.to_le_bytes());
        private
    }

    fn ring_work(space: SpaceId, private: &[u8], fence_value: u64) -> Work<'_> {
        Work { space, queue: QUEUE, node: GRAPHICS_NODE, fence: FENCE, fence_value, ..work(private) }
    }

    /// A backend with a queue running on the old ring up to entry 3, and the new ring asked for.
    fn on_old_ring(host: &mut MoveHost) -> (NvidiaBackend<FakeRm>, SpaceId) {
        let mut backend = fake_backend(FakeRm::new());
        let space = backend.create_address_space(&[GPU_RANGE]).unwrap();
        let first = submission(OLD_RING, 2, 3, 0);
        let started = backend.start_work(host, &ring_work(space, &first, 1));
        assert_eq!(started, WorkStart::Started { doorbell: 3, work: 2 });
        backend.ring_moves.answered(MemoryId(0x77), MOVE, NEW_RING_BYTES);
        backend.ring_moves.mapped(space, MemoryId(0x77), NEW_RING);
        (backend, space)
    }

    /// Adds the submission that names the new ring and still ends on the old one, at 6.
    fn moving(host: &mut MoveHost) -> (NvidiaBackend<FakeRm>, SpaceId) {
        let (mut backend, space) = on_old_ring(host);
        let private = submission(NEW_RING, 3, 6, MOVE);
        let started = backend.start_work(host, &ring_work(space, &private, MOVED));
        assert_eq!(started, WorkStart::Started { doorbell: 6, work: 3 });
        backend.ring(QUEUE, 6);
        (backend, space)
    }

    fn queue(backend: &NvidiaBackend<FakeRm>) -> &LiveQueue {
        &backend.queues[&QUEUE]
    }

    #[test]
    fn a_gap_before_the_move_belongs_to_the_running_ring() {
        let mut host = MoveHost::new();
        let (mut backend, space) = on_old_ring(&mut host);
        host.writes.clear();
        // The previous put was 3. Entries 3 and 4 are free, then three
        // entries on the old ring run up to 8, including the move itself.
        let private = submission(NEW_RING, 3, 8, MOVE);
        let started = backend.start_work(&mut host, &ring_work(space, &private, MOVED));
        assert_eq!(started, WorkStart::Started { doorbell: 8, work: 3 });
        assert!(host.writes.iter().all(|&(at, _)| !(NEW_RING..NEW_RING + NEW_RING_BYTES).contains(&at)));
        assert!(host.writes.iter().any(|&(at, _)| at == OLD_RING + 4 * ENTRY_SIZE as u64));
    }

    #[test]
    fn a_wrapped_move_gap_leaves_the_new_rings_first_entry_intact() {
        let mut host = MoveHost::new();
        let (mut backend, space) = on_old_ring(&mut host);
        let size = (OLD_RING_BYTES / ENTRY_SIZE as u64) as u32;
        backend.queues.get_mut(&QUEUE).unwrap().position = Some(size - 1);
        host.writes.clear();
        let private = submission(NEW_RING, 3, 4, MOVE);
        let started = backend.start_work(&mut host, &ring_work(space, &private, MOVED));
        assert_eq!(started, WorkStart::Started { doorbell: 4, work: 3 });
        assert!(host.writes.contains(&(OLD_RING, 0)));
        assert!(host.writes.iter().all(|&(at, _)| at != NEW_RING));
    }

    #[test]
    fn the_submission_naming_a_new_ring_registers_the_move_and_runs_on_the_old_one() {
        let mut host = MoveHost::new();
        let (backend, _) = moving(&mut host);
        let registered = backend.device.rm.calls.iter().any(|call| {
            matches!(call, Call::Control { command, params, .. }
                if *command == CONTROL_DEFERRED_API && word(params, 0) == MOVE)
        });
        assert!(registered, "the move went to the deferred API object");
        let pending = queue(&backend).pending_move.expect("a move is pending");
        assert_eq!((pending.ring_address, pending.ring_entries), (NEW_RING, NEW_RING_ENTRIES));
        assert_eq!((pending.fence, pending.reached), (FENCE, MOVED));
        assert_eq!(backend.queue_ring(QUEUE), Some(OLD_RING));
        assert_eq!(queue(&backend).position, Some(6));
    }

    #[test]
    fn later_work_waits_for_the_move_and_stores_no_doorbell() {
        let mut host = MoveHost::new();
        let (mut backend, space) = moving(&mut host);
        host.fence.set(Ok(MOVED - 1));
        let doorbells = backend.device.rm.doorbells().len();
        let next = submission(NEW_RING, 2, 3, 0);
        let started = backend.start_work(&mut host, &ring_work(space, &next, MOVED + 1));
        assert_eq!(started, WorkStart::Busy);
        assert_eq!(backend.device.rm.doorbells().len(), doorbells);
        assert_eq!(backend.queue_ring(QUEUE), Some(OLD_RING));
        assert_eq!(queue(&backend).position, Some(6));
        assert!(queue(&backend).pending_move.is_some());
    }

    #[test]
    fn once_the_move_retires_the_queue_counts_on_the_new_ring_from_one() {
        let mut host = MoveHost::new();
        let (mut backend, _) = moving(&mut host);
        host.fence.set(Ok(MOVED));
        assert_eq!(backend.settle_move(&host, QUEUE, Instant::now()), Ok(()));
        assert_eq!(queue(&backend).position, Some(FIRST_POSITION_ON_NEW_RING));
        assert_eq!(backend.queue_ring(QUEUE), Some(NEW_RING));
        let QueueChannel::Ring { channel, .. } = &queue(&backend).channel else { panic!("a ring channel") };
        assert_eq!(channel.ring_entries(), NEW_RING_ENTRIES);
        assert_eq!(queue(&backend).pending_move, None);
    }

    #[test]
    fn the_next_submission_after_the_move_starts_on_the_new_ring() {
        let mut host = MoveHost::new();
        let (mut backend, space) = moving(&mut host);
        host.fence.set(Ok(MOVED));
        let next = submission(NEW_RING, 2, 3, 0);
        let started = backend.start_work(&mut host, &ring_work(space, &next, MOVED + 1));
        assert_eq!(started, WorkStart::Started { doorbell: 3, work: 2 });
        assert_eq!(queue(&backend).position, Some(3));
        assert_eq!(backend.queue_ring(QUEUE), Some(NEW_RING));
    }

    #[test]
    fn a_move_that_never_retires_fails_the_queue_after_its_time() {
        let mut host = MoveHost::new();
        let (mut backend, _) = moving(&mut host);
        let soon = Instant::now() + MOVE_TIMEOUT / 2;
        assert_eq!(backend.settle_move(&host, QUEUE, soon), Err(WorkStart::Busy));
        let late = Instant::now() + MOVE_TIMEOUT + Duration::from_secs(1);
        assert_eq!(backend.settle_move(&host, QUEUE, late), Err(WorkStart::QueueFailed));
        assert_eq!(queue(&backend).pending_move, None);
    }

    #[test]
    fn a_fence_that_cant_be_read_fails_the_move_at_once() {
        let mut host = MoveHost::new();
        let (mut backend, _) = moving(&mut host);
        host.fence.set(Err(MemoryError::Outside(FENCE)));
        assert_eq!(backend.settle_move(&host, QUEUE, Instant::now()), Err(WorkStart::QueueFailed));
    }

    #[test]
    fn a_move_naming_another_handle_fails_the_queue() {
        let mut host = MoveHost::new();
        let (mut backend, space) = on_old_ring(&mut host);
        let private = submission(NEW_RING, 3, 6, MOVE + 1);
        let started = backend.start_work(&mut host, &ring_work(space, &private, MOVED));
        assert_eq!(started, WorkStart::QueueFailed);
        assert_eq!(queue(&backend).pending_move, None);
    }

    #[test]
    fn a_move_to_a_ring_nobody_asked_for_fails_the_queue() {
        let mut host = MoveHost::new();
        let mut backend = fake_backend(FakeRm::new());
        let space = backend.create_address_space(&[GPU_RANGE]).unwrap();
        let first = submission(OLD_RING, 2, 3, 0);
        backend.start_work(&mut host, &ring_work(space, &first, 1));
        let private = submission(NEW_RING, 3, 6, MOVE);
        let started = backend.start_work(&mut host, &ring_work(space, &private, MOVED));
        assert_eq!(started, WorkStart::QueueFailed);
    }

    const THIRD_RING: u64 = 0x1_0100_0000;
    const THIRD_BYTES: u64 = 0x40_0000;

    mod growth;

    #[test]
    fn a_short_submission_leaves_the_rest_of_the_ring_stale() {
        let kept = |entries: u32| 8192 - entries - UNFINISHED_ENTRIES_LIMIT as u32;
        assert_eq!(NvidiaBackend::<FakeRm>::stale_entries(8192, 3), kept(3));
        assert_eq!(NvidiaBackend::<FakeRm>::stale_entries(8192, 100), kept(100));
    }

    #[test]
    fn a_submission_longer_than_what_is_left_leaves_nothing_stale() {
        assert_eq!(NvidiaBackend::<FakeRm>::stale_entries(8192, 8043), 0);
        assert_eq!(NvidiaBackend::<FakeRm>::stale_entries(8192, 4192), 0);
        assert_eq!(NvidiaBackend::<FakeRm>::stale_entries(8192, 4191), 1);
    }

    #[test]
    fn the_stale_count_never_underflows() {
        assert_eq!(NvidiaBackend::<FakeRm>::stale_entries(8192, 9000), 0);
        assert_eq!(NvidiaBackend::<FakeRm>::stale_entries(512, 3), 0);
        assert_eq!(NvidiaBackend::<FakeRm>::stale_entries(0, 0), 0);
    }

    #[test]
    fn clearing_entries_wraps_at_the_end_of_the_ring() {
        let mut host = MoveHost::new();
        NvidiaBackend::<FakeRm>::clear_entries(&mut host, SpaceId(1), OLD_RING, 8, 6, 4);
        let at = |index: u64| OLD_RING + index * ENTRY_SIZE as u64;
        assert_eq!(host.writes, [(at(6), 0), (at(7), 0), (at(0), 0), (at(1), 0)]);
    }
}

mod context_groups {
    use super::*;
    use crate::fake_guest::fake_backend;
    use crate::pushbuffer::{increasing, ring_entry};
    use crate::rm::classes::{CHANNEL_GROUP, CONTROL_SET_TIMESLICE};
    use crate::rm::fake::{Call, FakeRm};
    use guesthouse_backend::{Backend, GpuRange, SharedSpan};
    use std::collections::HashMap;

    const GPU_RANGE: GpuRange = GpuRange { start: 0x1_0000_0000, end: 0x2_0000_0000 };
    const GRAPHICS_NODE: u32 = 0;
    const RINGS: u64 = 0x1_0010_0000;
    const RING_BYTES: u64 = 0x40;
    const AREAS: u64 = 0x1_0040_0000;
    const COMMANDS: u64 = 0x1_0080_0000;
    const CONTEXT: u32 = 0x4000_0100;
    const DRAWS: u32 = 0x100;
    const COMPUTES: u32 = 0x601;

    /// Plays a guest with a ring for each queue, in shared pages, and commands it can read.
    #[derive(Default)]
    struct Guest {
        rings: HashMap<u64, [u64; 8]>,
        commands: HashMap<u64, Vec<u32>>,
        areas: u64,
    }

    impl HostServices for Guest {
        fn take_gpu_addresses(&mut self, _: u64, _: u64) -> Result<u64, guesthouse_backend::BackendError> {
            self.areas += 1;
            Ok(AREAS + self.areas * 0x100_0000)
        }
        fn read_at_gpu_address(&self, _: SpaceId, _: u64, _: &mut [u8]) -> Option<usize> {
            None
        }
        fn shared_span(&self, _: SpaceId, address: u64) -> Option<SharedSpan> {
            self.rings.contains_key(&address).then_some(SharedSpan {
                guest_address: address,
                offset_in_mapping: 0,
                mapping_length: RING_BYTES,
            })
        }
        fn guest_span(&self, _: SpaceId, _: u64) -> Option<guesthouse_backend::GuestSpan> {
            None
        }
        fn read_guest_span(&self, _: SpaceId, address: u64, out: &mut [u8]) -> Option<usize> {
            let words = self.commands.get(&address)?;
            let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
            let read = out.len().min(bytes.len());
            out[..read].copy_from_slice(&bytes[..read]);
            Some(read)
        }
        fn write_guest_span(&mut self, _: SpaceId, _: u64, _: u32) -> bool {
            true
        }
        fn write_u32(&mut self, _: u64, _: u32) -> Result<(), MemoryError> {
            Ok(())
        }
        fn write_u64(&mut self, address: u64, value: u64) -> Result<(), MemoryError> {
            let ring = address & !(RING_BYTES - 1);
            let entries = self.rings.get_mut(&ring).ok_or(MemoryError::Outside(address))?;
            entries[((address - ring) / ENTRY_SIZE as u64) as usize] = value;
            Ok(())
        }
        fn read_guest(&self, address: u64, out: &mut [u8]) -> usize {
            let ring = address & !(RING_BYTES - 1);
            let Some(entries) = self.rings.get(&ring) else { return 0 };
            out.copy_from_slice(&entries[((address - ring) / ENTRY_SIZE as u64) as usize].to_le_bytes());
            out.len()
        }
        fn fence_value(&self, _: u64) -> Result<u64, MemoryError> {
            Ok(0)
        }
    }

    struct Lab {
        backend: NvidiaBackend<FakeRm>,
        guest: Guest,
        space: SpaceId,
    }

    impl Lab {
        fn new(grouped: bool) -> Self {
            let mut backend = fake_backend(FakeRm::new());
            backend.set_context_groups(grouped);
            backend.set_shared_context_timeslice(250);
            let space = backend.create_address_space(&[GPU_RANGE]).unwrap();
            Self { backend, guest: Guest::default(), space }
        }

        /// A hardware queue whose private data carries this placing word.
        fn queue(&mut self, queue: u32, place: Option<u32>) {
            let mut data = vec![0; 0xB4];
            if let Some(place) = place {
                data[..4].copy_from_slice(&0x4E56_4441u32.to_le_bytes());
                data[6] = 1;
                data[8] = 0xB4;
                data[0xC..0x10].copy_from_slice(&0x4E56_4458u32.to_le_bytes());
                data[0x10..0x14].copy_from_slice(&place.to_le_bytes());
            }
            self.backend.finish_queue_data(queue, &mut data, queue).unwrap();
        }

        /// The queue's next submission: one entry running `words`, at the ring's next place.
        fn submit(&mut self, queue: u32, context: u32, context_queues: u32, words: &[u32]) -> WorkStart {
            let ring = RINGS + u64::from(queue) * 0x1000;
            let commands = COMMANDS + u64::from(queue) * 0x1000;
            self.guest.commands.insert(commands, words.to_vec());
            let entries = self.guest.rings.entry(ring).or_default();
            let at = entries.iter().skip(1).position(|entry| *entry == 0).unwrap() + 1;
            entries[at] = ring_entry(commands, words.len() as u32);
            let mut private = vec![0; SMALLEST_PRIVATE_DATA];
            private[ENTRIES..ENTRIES + 4].copy_from_slice(&1u32.to_le_bytes());
            private[RING_END..RING_END + 4].copy_from_slice(&(at as u32 + 1).to_le_bytes());
            private[RING_ADDRESS..RING_ADDRESS + 8].copy_from_slice(&ring.to_le_bytes());
            let work = Work {
                queue,
                space: self.space,
                node: GRAPHICS_NODE,
                context,
                context_queues,
                ..work(&private)
            };
            self.backend.start_work(&mut self.guest, &work)
        }

        fn channel(&self, queue: u32) -> &Channel {
            self.backend.queues[&queue].channel.channel().expect("the queue has a channel")
        }

        fn groups_made(&self) -> usize {
            let calls = self.backend.device.rm.calls.iter();
            calls.filter(|call| matches!(call, Call::Alloc { class: CHANNEL_GROUP, .. })).count()
        }

        fn slices(&self) -> usize {
            let calls = self.backend.device.rm.calls.iter();
            calls.filter(|call| matches!(call, Call::Control { command: CONTROL_SET_TIMESLICE, .. })).count()
        }
    }

    fn compute_work() -> [u32; 2] {
        [increasing(1, 0x2B4, 1), 0]
    }

    fn drawing_work() -> [u32; 2] {
        [increasing(0, 0x200, 1), 0]
    }

    fn copy_work() -> [u32; 2] {
        [increasing(4, 0x300, 1), 0]
    }

    #[test]
    fn the_queues_of_a_context_share_one_group_on_the_seats_their_data_names() {
        let mut lab = Lab::new(true);
        let before = lab.groups_made();
        lab.queue(1, Some(DRAWS));
        lab.queue(2, Some(COMPUTES));
        lab.queue(3, Some(COMPUTES + 1));
        assert!(matches!(lab.submit(1, CONTEXT, 3, &drawing_work()), WorkStart::Started { .. }));
        assert!(matches!(lab.submit(2, CONTEXT, 3, &compute_work()), WorkStart::Started { .. }));
        assert!(matches!(lab.submit(3, CONTEXT, 3, &compute_work()), WorkStart::Started { .. }));
        assert_eq!(lab.groups_made() - before, 1);
        assert_eq!(lab.backend.device.context_groups.members(CONTEXT), 3);
        assert_eq!(lab.channel(1).missing_objects(), None);
        assert!(lab.channel(2).missing_objects().is_some() && lab.channel(3).missing_objects().is_some());
        assert_eq!(lab.slices(), 0, "they wait inside the group, on the RM's own slice");
    }

    #[test]
    fn another_contexts_queue_gets_another_group() {
        let mut lab = Lab::new(true);
        let before = lab.groups_made();
        lab.queue(1, Some(DRAWS));
        lab.queue(2, Some(DRAWS));
        lab.submit(1, CONTEXT, 1, &drawing_work());
        lab.submit(2, CONTEXT + 0x40, 1, &drawing_work());
        assert_eq!(lab.groups_made() - before, 2);
        assert_eq!(lab.backend.device.context_groups.len(), 2);
    }

    #[test]
    fn with_the_setting_off_every_queue_has_a_group_of_its_own_and_the_shared_slice() {
        let mut lab = Lab::new(false);
        let before = lab.groups_made();
        lab.queue(1, Some(DRAWS));
        lab.queue(2, Some(COMPUTES));
        assert!(matches!(lab.submit(1, CONTEXT, 2, &drawing_work()), WorkStart::Started { .. }));
        assert!(matches!(lab.submit(2, CONTEXT, 2, &compute_work()), WorkStart::Started { .. }));
        assert_eq!(lab.groups_made() - before, 2);
        assert!(lab.backend.device.context_groups.is_empty());
        assert!(!lab.channel(1).in_context_group() && lab.channel(2).missing_objects().is_none());
        assert_eq!(lab.slices(), 2);
    }

    #[test]
    fn a_queue_whose_data_names_no_seat_keeps_a_group_of_its_own() {
        let mut lab = Lab::new(true);
        lab.queue(1, Some(DRAWS));
        lab.queue(2, None);
        lab.queue(3, Some(0x200));
        lab.queue(4, Some(0x101));
        for queue in 1..=4 {
            let started = lab.submit(queue, CONTEXT, 4, &compute_work());
            assert!(matches!(started, WorkStart::Started { .. }), "queue {queue}");
        }
        assert_eq!(lab.backend.device.context_groups.members(CONTEXT), 1);
        assert!((2..=4).all(|queue| !lab.channel(queue).in_context_group()));
        assert_eq!(lab.slices(), 4, "the ones alone and the group they wait for get the shared slice");
    }

    #[test]
    fn an_unseated_queue_made_after_the_group_gives_it_the_shared_slice() {
        let mut lab = Lab::new(true);
        lab.queue(1, Some(DRAWS));
        lab.queue(2, None);
        lab.submit(1, CONTEXT, 2, &drawing_work());
        assert_eq!(lab.slices(), 0, "a seated group has the RM's slice");
        assert!(matches!(lab.submit(2, CONTEXT, 2, &compute_work()), WorkStart::Started { .. }));
        assert_eq!(lab.slices(), 2, "the group's, and the queue's own");
    }

    #[test]
    fn an_unseated_queue_made_before_the_group_gives_it_the_shared_slice() {
        let mut lab = Lab::new(true);
        lab.queue(1, Some(DRAWS));
        lab.queue(2, None);
        assert!(matches!(lab.submit(2, CONTEXT, 2, &compute_work()), WorkStart::Started { .. }));
        assert_eq!(lab.slices(), 1, "the queue's own");
        lab.submit(1, CONTEXT, 2, &drawing_work());
        assert!(lab.channel(1).in_context_group());
        assert_eq!(lab.slices(), 2, "and the group's, when its channel is made");
    }

    #[test]
    fn a_lone_unseated_queue_or_one_with_the_layout_off_changes_nothing() {
        let mut lab = Lab::new(true);
        lab.queue(1, None);
        lab.submit(1, CONTEXT, 1, &compute_work());
        assert_eq!(lab.slices(), 0);
        assert!(!lab.backend.device.context_groups.is_split(CONTEXT));
        let mut off = Lab::new(false);
        off.queue(1, Some(DRAWS));
        off.queue(2, None);
        off.submit(1, CONTEXT, 2, &drawing_work());
        off.submit(2, CONTEXT, 2, &compute_work());
        assert!(!off.backend.device.context_groups.is_split(CONTEXT));
    }

    #[test]
    fn a_queue_with_no_context_is_not_seated() {
        let mut lab = Lab::new(true);
        lab.queue(1, Some(DRAWS));
        lab.submit(1, 0, 1, &drawing_work());
        assert!(lab.backend.device.context_groups.is_empty());
    }

    #[test]
    fn a_seat_the_rm_refuses_falls_back_to_a_group_of_its_own() {
        let mut lab = Lab::new(true);
        lab.queue(1, Some(DRAWS));
        lab.queue(2, Some(COMPUTES));
        lab.submit(1, CONTEXT, 2, &drawing_work());
        let before = lab.groups_made();
        // As GSP on a branch that takes no compute beside a group's drawing: the class is
        // refused on the seat, once.
        lab.backend.device.rm.refuse_class_once = Some(lab.backend.generation.compute_class);
        assert!(matches!(lab.submit(2, CONTEXT, 2, &compute_work()), WorkStart::Started { .. }));
        assert_eq!(lab.groups_made() - before, 1, "a group of its own");
        assert_eq!(lab.backend.device.context_groups.members(CONTEXT), 1);
        assert!(!lab.channel(2).in_context_group());
        assert_eq!(lab.channel(2).missing_objects(), None, "with every class, as before");
        assert_eq!(lab.slices(), 2, "and the shared slice, as the group it left now has too");
        // A queue seated later in that context waits across groups as well.
        lab.queue(3, Some(COMPUTES + 1));
        assert!(matches!(lab.submit(3, CONTEXT, 3, &compute_work()), WorkStart::Started { .. }));
        assert!(lab.channel(3).in_context_group());
        assert_eq!(lab.slices(), 3);
    }

    #[test]
    fn a_compute_seat_never_gets_commands_for_an_object_it_has_not_got() {
        let mut lab = Lab::new(true);
        lab.queue(1, Some(DRAWS));
        lab.queue(2, Some(COMPUTES));
        lab.submit(1, CONTEXT, 2, &drawing_work());
        assert!(matches!(lab.submit(2, CONTEXT, 2, &compute_work()), WorkStart::Started { .. }));
        // A settings change can introduce an indirect payload after thousands
        // of compute submissions. Keep the queue alive and its guards intact.
        let mut indirect = [0; 68];
        indirect[0] = increasing(1, 0x2b4, 3);
        indirect[4] = increasing(0, 0x400, 0x140c);
        assert!(matches!(lab.submit(2, CONTEXT, 2, &indirect), WorkStart::Started { .. }));
        let doorbells = lab.backend.device.rm.doorbells().len();
        // A subchannel no graphics channel has an object on is as it always was.
        let software = [increasing(6, 0x100, 1), 0, increasing(7, 0x100, 1), 0];
        assert!(matches!(lab.submit(2, CONTEXT, 2, &software), WorkStart::Started { .. }));
        assert_eq!(lab.submit(2, CONTEXT, 2, &copy_work()), WorkStart::QueueFailed);
        assert_eq!(lab.submit(2, CONTEXT, 2, &drawing_work()), WorkStart::QueueFailed);
        assert_eq!(lab.backend.device.rm.doorbells().len(), doorbells);
        // The drawing seat takes anything, as a channel alone does.
        assert!(matches!(lab.submit(1, CONTEXT, 2, &copy_work()), WorkStart::Started { .. }));
    }

    #[test]
    fn a_compute_queue_that_starts_with_a_copy_keeps_a_group_of_its_own() {
        let mut lab = Lab::new(true);
        lab.queue(1, Some(DRAWS));
        lab.queue(2, Some(COMPUTES));
        lab.queue(3, Some(0x1603));
        lab.submit(1, CONTEXT, 3, &drawing_work());
        assert!(matches!(lab.submit(2, CONTEXT, 3, &compute_work()), WorkStart::Started { .. }));
        let before = lab.groups_made();
        // Marathon's queue on subcontext 3 of an RTX 3070: compute and copy in its first commands.
        let both = [increasing(1, 0x2B4, 1), 0, increasing(4, 0x300, 1), 0];
        assert!(matches!(lab.submit(3, CONTEXT, 3, &both), WorkStart::Started { .. }));
        assert_eq!(lab.groups_made() - before, 1);
        assert_eq!(lab.backend.device.context_groups.members(CONTEXT), 2, "the other two stay seated");
        assert!(!lab.channel(3).in_context_group());
        assert_eq!(lab.channel(3).missing_objects(), None, "with every class");
        assert!(matches!(lab.submit(3, CONTEXT, 3, &copy_work()), WorkStart::Started { .. }));
        assert_eq!(lab.slices(), 2, "the shared slice for it and for the group it waits for");
    }

    #[test]
    fn closing_the_queues_empties_the_group() {
        let mut lab = Lab::new(true);
        lab.queue(1, Some(DRAWS));
        lab.queue(2, Some(COMPUTES));
        lab.submit(1, CONTEXT, 2, &drawing_work());
        lab.submit(2, CONTEXT, 2, &compute_work());
        lab.backend.close(1);
        assert_eq!(lab.backend.device.context_groups.members(CONTEXT), 1);
        lab.backend.close(2);
        assert!(lab.backend.device.context_groups.is_empty());
    }
}
