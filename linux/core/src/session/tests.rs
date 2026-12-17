//! Whole messages through a session with the stand-in backend.

use super::*;
use crate::{FENCE_AREA, MemoryLimits, Waiting};
use guesthouse_backend::{MemoryKind, SurfaceShape};
use guesthouse_backend_standin::{REGISTRY_NAME, SparseMemory, StandIn, VENDOR_ANSWER, VENDOR_ONLY_QUERY};
use guesthouse_messages::adapter::AdapterQuery;
use guesthouse_messages::allocation::{CACHED_FOR_CPU, PRIMARY};
use guesthouse_messages::notice::Notice;
use guesthouse_messages::wire::{put_utf16_terminated, set_u32, set_u64, u32_at, u64_at};
use guesthouse_messages::{HEADER_SIZE, standard};
use std::time::{Duration, Instant};

const IO_SPACE: u64 = 1 << 40;
const WINDOW_END: u64 = IO_SPACE + (1 << 30);
const PROCESS: u32 = 0x4000_2000;
const SUCCESS: u32 = Status::SUCCESS.0;

type TestSession = Session<StandIn, SparseMemory>;

/// A message with room for `size` bytes, and its command and process filled in.
fn message(command: Command, size: usize) -> Vec<u8> {
    let mut bytes = vec![0; size.max(HEADER_SIZE)];
    set_u32(&mut bytes, 8, PROCESS);
    set_u32(&mut bytes, 16, command.to_wire());
    bytes
}

fn session_with(cap: Option<u64>) -> TestSession {
    session_of(MemoryLimits::new(StandIn::new().facts(), cap, 16 << 30))
}

fn session_of(limits: MemoryLimits) -> TestSession {
    let backend = StandIn::new();
    let mut config = Config::new(limits);
    config.frame_wait = Duration::ZERO;
    let mut session = Session::new(backend, SparseMemory::new(WINDOW_END), config);
    let mut request = message(Command::SetIoSpace, HEADER_SIZE + 16);
    set_u64(&mut request, HEADER_SIZE, IO_SPACE);
    set_u64(&mut request, HEADER_SIZE + 8, 8 << 30);
    assert_eq!(send(&mut session, &request), SUCCESS.to_le_bytes());
    session
}

fn session() -> TestSession {
    session_with(None)
}

fn send(session: &mut TestSession, message: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let answer = session.handle_message(message, Some(ReplyTicket::default()), &mut out);
    assert_eq!(answer, Answer::Now, "use send_held for what may be held");
    out
}

fn status_of(reply: &[u8]) -> u32 {
    u32_at(reply, 0).unwrap()
}

/// Stand-in private data asking for `size` bytes.
fn private(size: u64) -> Vec<u8> {
    let mut data = size.to_le_bytes().to_vec();
    data.resize(17, 0);
    data
}

/// As much memory as the surface needs.
fn surface_private(width: u32, height: u32) -> Vec<u8> {
    let mut data = private((u64::from(width) * u64::from(height) * 4).max(0x10000));
    set_u32(&mut data, 8, width);
    set_u32(&mut data, 12, height);
    data
}

fn create_message(flags: u32, blocks: &[Vec<u8>]) -> Vec<u8> {
    let mut request = message(Command::CreateAllocation, 0x40);
    set_u32(&mut request, 0x28, blocks.len() as u32);
    set_u32(&mut request, 0x2C, flags);
    for block in blocks {
        request.extend_from_slice(&[0; 4]);
        request.extend_from_slice(&(block.len() as u32).to_le_bytes());
        request.extend_from_slice(&[0; 4]);
    }
    blocks.iter().for_each(|block| request.extend_from_slice(block));
    request
}

/// A request whose one entry claims to be a screen's primary surface.
fn primary_request(block: Vec<u8>) -> Vec<u8> {
    let mut request = create_message(0, &[block]);
    set_u32(&mut request, 0x40, PRIMARY);
    request
}

/// Makes one allocation in a resource of its own. Returns (resource, allocation).
fn allocate(session: &mut TestSession, block: Vec<u8>) -> (u32, u32) {
    let reply = send(session, &create_message(0, &[block]));
    assert_eq!(status_of(&reply), SUCCESS);
    (u32_at(&reply, 4).unwrap(), u32_at(&reply, 0x10).unwrap())
}

/// The same, for a surface the guest makes to be shown.
fn allocate_primary(session: &mut TestSession, block: Vec<u8>) -> (u32, u32) {
    let reply = send(session, &primary_request(block));
    assert_eq!(status_of(&reply), SUCCESS);
    (u32_at(&reply, 4).unwrap(), u32_at(&reply, 0x10).unwrap())
}

fn map(session: &mut TestSession, allocation: u32, address: u64, first_page: u64, pages: u64) -> (u64, u32) {
    let mut request = message(Command::MapGpuAddresses, 0x50);
    set_u64(&mut request, 0x20, address);
    set_u32(&mut request, 0x38, allocation);
    set_u64(&mut request, 0x40, first_page);
    set_u64(&mut request, 0x48, pages);
    let reply = send(session, &request);
    (u64_at(&reply, 0).unwrap(), u32_at(&reply, 16).unwrap())
}

/// A map the host places, inside the window the guest gives.
fn map_within(session: &mut TestSession, allocation: u32, lowest: u64, limit: u64) -> (u64, u32) {
    let mut request = message(Command::MapGpuAddresses, 0x50);
    set_u64(&mut request, 0x28, lowest);
    set_u64(&mut request, 0x30, limit);
    set_u32(&mut request, 0x38, allocation);
    let reply = send(session, &request);

    (u64_at(&reply, 0).unwrap(), u32_at(&reply, 16).unwrap())
}

fn lock(session: &mut TestSession, allocation: u32) -> (u32, u64) {
    let mut request = message(Command::LockForCpu, 0x20);
    set_u32(&mut request, 0x1C, allocation);
    let reply = send(session, &request);
    (status_of(&reply), u64_at(&reply, 8).unwrap())
}

fn destroy(session: &mut TestSession, resource: u32, handles: &[u32]) {
    let mut request = message(Command::DestroyAllocation, 0x28);
    set_u32(&mut request, 0x1C, resource);
    set_u32(&mut request, 0x20, handles.len() as u32);
    handles.iter().for_each(|handle| request.extend_from_slice(&handle.to_le_bytes()));
    assert_eq!(status_of(&send(session, &request)), SUCCESS);
}

/// Returns (handle, GPU address, fence).
fn create_fence(session: &mut TestSession, initial: u64) -> (u32, u64, u64) {
    let mut request = message(Command::CreateSyncObject, 0x30);
    set_u32(&mut request, 0x20, 5);
    set_u64(&mut request, 0x28, initial);
    let reply = send(session, &request);
    assert_eq!(u32_at(&reply, 0), u32_at(&reply, 4));
    (u32_at(&reply, 0).unwrap(), u64_at(&reply, 8).unwrap(), u64_at(&reply, 16).unwrap())
}

fn destroy_sync(session: &mut TestSession, handle: u32) {
    let mut request = message(Command::DestroySyncObject, 0x20);
    set_u32(&mut request, 0x18, handle);
    send(session, &request);
}

fn create_context(session: &mut TestSession, node: u32) -> u32 {
    let mut request = message(Command::CreateContext, 0x34);
    set_u32(&mut request, 0x20, node);
    u32_at(&send(session, &request), 0x18).unwrap()
}

/// Returns (queue, progress sync object, fence).
fn create_queue(session: &mut TestSession, context: u32) -> (u32, u32, u64) {
    let mut request = message(Command::CreateHardwareQueue, 0x48);
    set_u32(&mut request, 0x38, context);
    set_u32(&mut request, 0x40, 4);
    let reply = send(session, &request);
    assert_eq!(u32_at(&reply, 0x18), Ok(SUCCESS));
    (u32_at(&reply, 0x1C).unwrap(), u32_at(&reply, 0x20).unwrap(), u64_at(&reply, 0x28).unwrap())
}

fn submit(session: &mut TestSession, queue: u32, value: u64) {
    let mut request = message(Command::SubmitToHardwareQueue, 0x50);
    set_u32(&mut request, 0x18, queue);
    set_u64(&mut request, 0x20, value);
    assert_eq!(send(session, &request), SUCCESS.to_le_bytes());
}

/// Holds a queue or context's later work back until a sync object reaches a value.
fn gpu_wait(session: &mut TestSession, handle: u32, object: u32, value: u64) {
    let mut request = message(Command::WaitOnGpu, 0x28);
    set_u32(&mut request, 0x18, handle);
    set_u32(&mut request, 0x1C, 1);
    request.extend_from_slice(&value.to_le_bytes());
    request.extend_from_slice(&object.to_le_bytes());
    assert_eq!(status_of(&send(session, &request)), SUCCESS);
}

fn signal_message(objects: &[u32], contexts: &[u32], values: &[u64]) -> Vec<u8> {
    let mut request = message(Command::SignalSyncObject, 0x38);
    set_u32(&mut request, 0x18, objects.len() as u32);
    set_u32(&mut request, 0x20, contexts.len() as u32);
    objects.iter().chain(contexts).for_each(|word| request.extend_from_slice(&word.to_le_bytes()));
    values.iter().for_each(|value| request.extend_from_slice(&value.to_le_bytes()));
    request
}

mod clock;
mod copy_bounds;
mod declared_sizes;
mod dispatch;
mod failing;
mod first_lock;
mod frame_ring;
mod freeing;
mod full_card;
mod gate_order;
mod handles;
mod indirect;
mod io_space;
mod map_bounds;
mod memory_told;
mod opening;
mod pause;
mod range_view;
mod restart;
mod ring_owner;
mod state_limits;
mod statistics;
mod video_guard;
mod waiting_limits;

mod adapter {
    use super::*;

    fn query(session: &mut TestSession, kind: u32, size: u32, data: &[u8]) -> Vec<u8> {
        let mut request = message(Command::QueryAdapter, HEADER_SIZE + 8);
        set_u32(&mut request, HEADER_SIZE, kind);
        set_u32(&mut request, HEADER_SIZE + 4, size);
        request.extend_from_slice(data);
        send(session, &request)
    }

    #[test]
    fn the_vendor_is_asked_first() {
        let reply = query(&mut session(), VENDOR_ONLY_QUERY, 4, &[0; 4]);
        assert_eq!(&reply[4..], VENDOR_ANSWER);
    }

    #[test]
    fn neutral_queries_need_no_vendor() {
        let mut session = session();
        assert_eq!(u32_at(&query(&mut session, AdapterQuery::PHYSICAL_ADAPTER_COUNT, 4, &[]), 4), Ok(1));
        assert_eq!(u32_at(&query(&mut session, AdapterQuery::DRIVER_MODEL, 4, &[]), 4), Ok(3000));
        assert_eq!(query(&mut session, AdapterQuery::DIRECT_FLIP, 12, &[]), [0; 16]);
    }

    #[test]
    fn the_guest_driver_version_comes_from_the_facts() {
        let mut session = session();
        session.backend_mut();
        let facts = guesthouse_backend::AdapterFacts {
            guest_driver_version: 0x1234,
            ..session.backend().facts().clone()
        };
        session.backend = StandIn::with_facts(facts);
        for kind in [AdapterQuery::DRIVER_VERSION, AdapterQuery::USER_DRIVER_VERSION] {
            assert_eq!(u64_at(&query(&mut session, kind, 8, &[]), 4), Ok(0x1234));
        }
    }

    #[test]
    fn unknown_queries_are_a_bare_status() {
        assert_eq!(query(&mut session(), 9999, 4, &[0; 4]), Status::NOT_SUPPORTED.0.to_le_bytes());
    }

    fn registry_buffer(name: &str, value_type: u32) -> Vec<u8> {
        let mut buffer = vec![0; 544 + 64];
        let mut text = Vec::new();
        put_utf16_terminated(&mut text, name);
        buffer[8..8 + text.len()].copy_from_slice(&text);
        set_u32(&mut buffer, 528, value_type);
        buffer
    }

    #[test]
    fn registry_names_ignore_case() {
        let buffer = registry_buffer(&REGISTRY_NAME.to_uppercase(), 1);
        let reply = query(&mut session(), AdapterQuery::REGISTRY, buffer.len() as u32, &buffer);
        assert_eq!(status_of(&reply), SUCCESS);
        assert_eq!(u32_at(&reply, 4 + 536), Ok(10));
    }

    #[test]
    fn the_wrong_type_fails_so_a_loader_tries_the_other() {
        let buffer = registry_buffer(REGISTRY_NAME, 7);
        let reply = query(&mut session(), AdapterQuery::REGISTRY, buffer.len() as u32, &buffer);
        assert_eq!(status_of(&reply), Status::INVALID_PARAMETER.0);
        assert_eq!(&reply[4..], &buffer);
    }

    #[test]
    fn an_unknown_value_is_not_found_and_comes_back_unchanged() {
        let buffer = registry_buffer("nothing", 1);
        let reply = query(&mut session(), AdapterQuery::REGISTRY, buffer.len() as u32, &buffer);
        assert_eq!(status_of(&reply), Status::NOT_FOUND.0);
        assert_eq!(&reply[4..], &buffer);
    }

    #[test]
    fn identity_says_whether_messages_may_be_async() {
        let mut session = session();
        session.config.async_messages = true;
        session.config.keep_cpu_views = false;
        let reply = send(&mut session, &message(Command::GetAdapterIdentity, HEADER_SIZE));
        assert_eq!(u32_at(&reply, 12), Ok(0x40));
    }

    #[test]
    fn identity_tells_the_guest_to_keep_cpu_views_by_default() {
        let reply = send(&mut session(), &message(Command::GetAdapterIdentity, HEADER_SIZE));
        assert_eq!(u32_at(&reply, 12), Ok(0x20));
        let mut session = session();
        session.config.keep_cpu_views = false;
        let reply = send(&mut session, &message(Command::GetAdapterIdentity, HEADER_SIZE));
        assert_eq!(u32_at(&reply, 12), Ok(0));
    }

    #[test]
    fn node_count_reaches_the_physical_adapter_caps() {
        let mut request = message(Command::QueryDriverCaps, HEADER_SIZE + 12);
        set_u32(&mut request, HEADER_SIZE, 15);
        set_u32(&mut request, HEADER_SIZE + 8, 8);
        assert_eq!(u32_at(&send(&mut session(), &request), 0), Ok(8));
    }

    #[test]
    fn escapes_go_to_the_vendor_and_pad_to_eight_bytes() {
        let mut request = message(Command::DriverEscape, HEADER_SIZE + 24);
        set_u32(&mut request, HEADER_SIZE + 16, 3);
        request.extend_from_slice(&[1, 2, 3]);
        assert_eq!(send(&mut session(), &request), [0xFE, 0xFD, 0xFC, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn video_memory_usage_counts_allocations() {
        let mut session = session();
        allocate(&mut session, private(0x20000));
        let reply = send(&mut session, &message(Command::QueryVideoMemory, 0x20));
        assert_eq!(u64_at(&reply, 0), Ok(6 << 30));
        assert_eq!(u64_at(&reply, 8), Ok(0x20000));
        assert_eq!(u64_at(&reply, 24), Ok(3 << 30));
    }

    #[test]
    fn the_video_budget_follows_what_the_card_has_free() {
        let mut session = session();
        allocate(&mut session, private(0x20000));
        session.backend_mut().card_free = Some(2 << 30);
        let reply = send(&mut session, &message(Command::QueryVideoMemory, 0x20));
        // What the guest has on the card is its own, and 512 MiB is left for the host.
        assert_eq!(u64_at(&reply, 0), Ok(0x20000 + (2 << 30) - (512 << 20)));
    }

    #[test]
    fn a_card_with_plenty_free_leaves_the_budget_as_it_was() {
        let mut session = session();
        session.backend_mut().card_free = Some(100 << 30);
        let reply = send(&mut session, &message(Command::QueryVideoMemory, 0x20));
        assert_eq!(u64_at(&reply, 0), Ok(6 << 30));
    }

    fn reserve(session: &mut TestSession, group: u32, bytes: u64) -> u32 {
        let mut request = message(Command::ChangeVideoMemoryReservation, 0x38);
        set_u32(&mut request, 0x24, group);
        set_u64(&mut request, 0x28, bytes);
        status_of(&send(session, &request))
    }

    #[test]
    fn a_reservation_comes_back_in_the_usage_query() {
        let mut session = session();
        assert_eq!(reserve(&mut session, 0, 1 << 30), SUCCESS);
        let reply = send(&mut session, &message(Command::QueryVideoMemory, 0x20));
        assert_eq!(u64_at(&reply, 16), Ok(1 << 30));
        assert_eq!(reserve(&mut session, 0, 0), SUCCESS);
        let reply = send(&mut session, &message(Command::QueryVideoMemory, 0x20));
        assert_eq!(u64_at(&reply, 16), Ok(0));
    }

    #[test]
    fn a_reservation_up_to_what_the_query_offers_is_kept() {
        let mut session = session();
        let reply = send(&mut session, &message(Command::QueryVideoMemory, 0x20));
        let available = u64_at(&reply, 24).unwrap();
        assert_eq!(reserve(&mut session, 0, available), SUCCESS);
        assert_eq!(reserve(&mut session, 0, available + 1), Status::INVALID_PARAMETER.0);
    }

    #[test]
    fn a_reservation_goes_with_its_process() {
        let mut session = session();
        reserve(&mut session, 1, 1 << 20);
        send(&mut session, &message(Command::DestroyProcess, 0x20));
        assert!(session.reservations.is_empty());
    }

    #[test]
    fn the_system_group_reports_guest_ram() {
        let mut request = message(Command::QueryVideoMemory, 0x20);
        set_u32(&mut request, 0x1C, 1);
        let reply = send(&mut session(), &request);
        assert_eq!(u64_at(&reply, 0), Ok(16 << 30));
        assert_eq!(u64_at(&reply, 8), Ok(0));
    }
}

mod allocations {
    use super::*;

    #[test]
    fn a_resource_holds_its_allocations() {
        let mut session = session();
        let reply = send(&mut session, &create_message(0, &[private(0x1000), private(0x2000)]));
        assert_eq!(reply.len(), 0x10 + 2 * 0x48 + 2 * 17 + 6);
        let (first, second) = (u32_at(&reply, 0x10).unwrap(), u32_at(&reply, 0x58).unwrap());
        assert_eq!(session.resources[&u32_at(&reply, 4).unwrap()], [first, second]);
        assert_eq!(u64_at(&reply, 0x20), Ok(0x1000));
        assert_eq!(u64_at(&reply, 0x68), Ok(0x2000));
    }

    #[test]
    fn the_vendor_writes_back_into_the_private_data() {
        let reply = send(&mut session(), &create_message(0, &[private(0x1000)]));
        assert_eq!(reply[0x58], 0xFF);
    }

    #[test]
    fn every_allocation_is_cached_for_the_cpu_and_primaries_say_so() {
        let mut request = create_message(0, &[private(0x1000)]);
        set_u32(&mut request, 0x40, 1);
        let reply = send(&mut session(), &request);
        assert_eq!(u32_at(&reply, 0x18), Ok(1 | 0x80000));
    }

    #[test]
    fn a_surface_shape_reaches_the_answer() {
        let reply = send(&mut session(), &create_message(0, &[surface_private(640, 480)]));
        assert_eq!(u32_at(&reply, 0x30), Ok(640));
        assert_eq!(u32_at(&reply, 0x34), Ok(480));
        assert_eq!(u32_at(&reply, 0x3C), Ok(1));
        assert_eq!(u32_at(&reply, 0x44), Ok(60));
    }

    #[test]
    fn a_standard_record_is_ours_and_not_the_vendors() {
        let mut session = session();
        let mut describe = message(Command::DescribeStandardAllocation, 0x40);
        set_u32(&mut describe, 0x18, 1);
        set_u32(&mut describe, 0x1C, 32);
        set_u32(&mut describe, 0x28, 100);
        set_u32(&mut describe, 0x2C, 10);
        let answer = send(&mut session, &describe);
        let record = answer[36..68].to_vec();
        let reply = send(&mut session, &create_message(0, std::slice::from_ref(&record)));
        assert_eq!(u64_at(&reply, 0x20), Ok(0x10000));
        assert_eq!(&reply[0x58..0x58 + 32], record);
        assert_eq!(standard::StandardRecord::parse(&record).unwrap().pitch, 512);
    }

    /// The guest locks as much of the program's memory as the answer says, and the memory ends
    /// where the heap does.
    #[test]
    fn a_heap_of_guest_memory_is_made_at_its_own_size() {
        let mut session = session();
        let mut describe = message(Command::DescribeStandardAllocation, 0x40);
        set_u32(&mut describe, 0x18, 4);
        set_u32(&mut describe, 0x1C, 32);
        set_u32(&mut describe, 0x28, 0x20_0000);
        set_u32(&mut describe, 0x2C, 1);
        set_u32(&mut describe, 0x34, 7);
        let answer = send(&mut session, &describe);
        let record = answer[36..68].to_vec();
        let reply = send(&mut session, &create_message(0x20, &[record]));
        assert_eq!(status_of(&reply), SUCCESS);
        assert_eq!(u64_at(&reply, 0x20), Ok(0x20_0000));
    }

    #[test]
    fn a_vendors_data_for_a_standard_surface_is_known_when_handed_back() {
        let mut session = session();
        let vendor_data = vec![0xA5; 0x1E4];
        session.backend_mut().standard_data = Some(vendor_data.clone());
        session.backend_mut().refuse_private_data = true;
        let mut describe = message(Command::DescribeStandardAllocation, 0x40);
        set_u32(&mut describe, 0x18, 1);
        set_u32(&mut describe, 0x1C, 0x1E4);
        set_u32(&mut describe, 0x28, 100);
        set_u32(&mut describe, 0x2C, 10);
        let answer = send(&mut session, &describe);
        assert_eq!(u32_at(&answer, 4), Ok(0x1E4));
        let given = answer[36..36 + 0x1E4].to_vec();
        assert_eq!(given, vendor_data);
        let reply = send(&mut session, &create_message(0, &[given]));
        assert_eq!(status_of(&reply), SUCCESS);
        assert_eq!(u64_at(&reply, 0x20), Ok(0x10000));
    }

    #[test]
    fn a_standard_surface_the_vendor_lays_out_is_made_in_its_shape() {
        let mut session = session();
        let vendor_data = vec![0xA5; 0x24A];
        session.backend_mut().standard_data = Some(vendor_data.clone());
        let tiled = SurfaceShape {
            width: 100,
            height: 10,
            format: 21,
            pitch: 512,
            tiling: Some(4),
            refresh: (0, 0),
            samples: (1, 0),
            colour: 0,
        };
        let shape = AllocationShape {
            size: 0x20000,
            exact_size: 0x10000,
            surface: Some(tiled),
            gpu_cached: false,
            kind: MemoryKind::PLAIN,
            cpu_in_video: false,
        };
        session.backend_mut().standard_shape = Some(shape);
        let mut describe = message(Command::DescribeStandardAllocation, 0x40);
        set_u32(&mut describe, 0x18, 1);
        set_u32(&mut describe, 0x1C, 0x24A);
        set_u32(&mut describe, 0x28, 100);
        set_u32(&mut describe, 0x2C, 10);
        let given = send(&mut session, &describe)[36..36 + 0x24A].to_vec();
        let reply = send(&mut session, &create_message(0, &[given]));
        assert_eq!(status_of(&reply), SUCCESS);
        assert_eq!(u64_at(&reply, 0x20), Ok(0x20000));
        let allocation =
            session.allocations.values().find(|allocation| allocation.surface.is_some()).unwrap();
        assert_eq!(allocation.surface.unwrap().tiling, Some(4));
    }

    #[test]
    fn a_size_query_gets_the_vendors_size_and_no_data() {
        let mut session = session();
        session.backend_mut().standard_data = Some(vec![0xA5; 0x1E4]);
        let mut describe = message(Command::DescribeStandardAllocation, 0x40);
        set_u32(&mut describe, 0x18, 1);
        set_u32(&mut describe, 0x28, 100);
        set_u32(&mut describe, 0x2C, 10);
        let answer = send(&mut session, &describe);
        assert_eq!(u32_at(&answer, 4), Ok(0x1E4));
        assert_eq!(answer.len(), 40);
    }

    #[test]
    fn a_primary_stays_one_on_the_basic_display() {
        let reply = send(&mut session(), &primary_request(surface_private(1920, 1080)));
        assert_eq!(status_of(&reply), SUCCESS);
        assert_eq!(u32_at(&reply, 0x18), Ok(PRIMARY | CACHED_FOR_CPU));
    }

    #[test]
    fn the_video_cap_refuses_all_or_nothing() {
        let mut session = session_with(Some(0x3000));
        let reply = send(&mut session, &create_message(0, &[private(0x2000), private(0x2000)]));
        assert_eq!(status_of(&reply), Status::NO_VIDEO_MEMORY.0);
        assert_eq!(reply.len(), 0x10 + 2 * 0x48);
        assert!(session.allocations.is_empty());
        assert_eq!(session.backend().live_memory_blocks(), 0);
    }

    #[test]
    fn the_video_use_is_what_the_cap_counts() {
        let mut session = session_with(Some(0x3000));
        assert_eq!(session.video_use(), crate::VideoUse { on_card: 0, spilled: 0, cap: Some(0x3000) });
        let reply = send(&mut session, &create_message(0, &[private(0x2000)]));
        assert_eq!(status_of(&reply), SUCCESS);
        assert_eq!(session.video_use().on_card, 0x2000);
    }

    #[test]
    fn a_cap_refusal_says_why_in_the_log() {
        // Marathon's on a 4 GiB cap: 30 MiB more, with nearly all of it in use.
        let warning = super::allocation::cap_warning(4 << 30, (4 << 30) - (16 << 20), 30 << 20);
        assert_eq!(
            warning,
            "the machine's video memory cap of 4096 MiB refused 30 MiB more, with 4080 MiB in use. \
             The program that asked will likely fail. Raise the cap or set it to automatic in the \
             machine's settings"
        );
    }

    #[test]
    fn private_data_the_vendor_refuses_fails_the_whole_call() {
        let mut session = session();
        session.backend_mut().refuse_private_data = true;
        let reply = send(&mut session, &create_message(0, &[private(0x2000), private(0x2000)]));
        assert_eq!(status_of(&reply), Status::INVALID_PARAMETER.0);
        assert!(session.allocations.is_empty());
        assert_eq!(session.backend().live_memory_blocks(), 0);
    }

    #[test]
    fn our_own_records_are_not_offered_to_the_vendor() {
        let mut session = session();
        session.backend_mut().refuse_private_data = true;
        let mut describe = message(Command::DescribeStandardAllocation, 0x40);
        set_u32(&mut describe, 0x18, 1);
        set_u32(&mut describe, 0x1C, 32);
        set_u32(&mut describe, 0x28, 100);
        set_u32(&mut describe, 0x2C, 10);
        let record = send(&mut session, &describe)[36..68].to_vec();
        let reply = send(&mut session, &create_message(0, &[record]));
        assert_eq!(status_of(&reply), SUCCESS);
    }

    #[test]
    fn locked_memory_stops_counting_against_the_cap() {
        let mut session = session_with(Some(0x3000));
        let (_, handle) = allocate(&mut session, private(0x2000));
        lock(&mut session, handle);
        let reply = send(&mut session, &create_message(0, &[private(0x2000)]));
        assert_eq!(status_of(&reply), SUCCESS);
    }

    #[test]
    fn a_failed_allocation_answers_with_a_bare_failure() {
        let mut session = session();
        session.backend_mut().fail_next_allocation = true;
        let reply = send(&mut session, &create_message(0, &[private(0x1000)]));
        assert_eq!(reply, Status::UNSUCCESSFUL.0.to_le_bytes());
    }

    #[test]
    fn destroying_a_resource_frees_its_memory() {
        let mut session = session();
        let (resource, _) = allocate(&mut session, private(0x1000));
        destroy(&mut session, resource, &[]);
        assert_eq!(session.backend().live_memory_blocks(), 0);
        assert!(session.allocations.is_empty());
    }

    /// A guest reset with no goodbye: nothing is destroyed, and all of it has to go anyway.
    #[test]
    fn a_guest_that_restarts_frees_what_its_last_start_had() {
        let mut session = session();
        let (_, on_card) = allocate(&mut session, private(0x1000));
        map(&mut session, on_card, 0, 0, 0);
        let reply = send(&mut session, &create_message(0x20, &[private(0x2000)]));
        let guest_backed = u32_at(&reply, 0x10).unwrap();
        let mut pages = message(Command::SetGuestPages, 0x28);
        set_u32(&mut pages, 0x1C, guest_backed);
        set_u32(&mut pages, 0x20, 2);
        [7u64, 9].iter().for_each(|page| pages.extend_from_slice(&page.to_le_bytes()));
        assert_eq!(status_of(&send(&mut session, &pages)), SUCCESS);
        // The first map made the fences' block too, which is the daemon's own and stays.
        assert!(session.fences.block.is_some());
        assert_eq!(session.backend().live_memory_blocks(), 3);
        assert_eq!(session.memory().views.len(), 1);
        assert_eq!(session.backend().live_address_spaces(), 1);

        session.guest_reset();
        assert!(session.allocations.is_empty());
        assert!(session.resources.is_empty());
        assert_eq!(session.backend().live_memory_blocks(), 1);
        assert!(session.memory().views.is_empty());
        assert_eq!(session.backend().live_address_spaces(), 0);
        assert!(session.spaces.is_empty());

        // Each channel says the guest reset, so it comes twice, and the new start gets a fresh table.
        session.guest_reset();
        let (_, handle) = allocate(&mut session, private(0x1000));
        assert_eq!(map(&mut session, handle, 0, 0, 0).1, SUCCESS);
        assert_eq!(session.backend().live_memory_blocks(), 2);
    }

    #[test]
    fn naming_an_allocation_frees_it_and_its_resource_goes_with_the_last_one() {
        let mut session = session();
        let (_, handle) = allocate(&mut session, private(0x1000));
        destroy(&mut session, 0, &[handle]);
        assert!(session.allocations.is_empty());
        assert!(session.resources.is_empty());
    }

    fn open(session: &mut TestSession, shared: u32, count: u32) -> Vec<u8> {
        let mut request = message(Command::OpenResource, 0x28);
        set_u32(&mut request, 0x20, shared);
        set_u32(&mut request, 0x24, count);
        send(session, &request)
    }

    #[test]
    fn a_shared_resource_lasts_until_its_last_user() {
        let mut session = session();
        let (resource, handle) = super::opening::shared_by_global_handle(&mut session);
        assert_eq!(u32_at(&open(&mut session, resource, 1), 8), Ok(handle));
        destroy(&mut session, resource, &[]);
        assert!(session.allocations.contains_key(&handle));
        destroy(&mut session, resource, &[]);
        assert!(session.allocations.is_empty());
    }

    #[test]
    fn a_frame_another_process_opened_survives_its_maker_naming_it() {
        let mut session = session();
        let (resource, handle) = super::opening::shared_by_global_handle(&mut session);
        open(&mut session, resource, 1);
        destroy(&mut session, 0, &[handle]);
        assert!(session.allocations.contains_key(&handle));
        // The maker has gone, which leaves one user, and its second message must still free nothing.
        destroy(&mut session, resource, &[]);
        destroy(&mut session, 0, &[handle]);
        assert!(session.allocations.contains_key(&handle));
        destroy(&mut session, resource, &[]);
        assert!(session.allocations.is_empty());
        assert!(session.resources.is_empty() && session.resource_users.is_empty());
    }

    #[test]
    fn a_shared_object_keeps_a_named_allocation_until_it_goes() {
        let mut session = session();
        let (resource, handle) = allocate(&mut session, private(0x1000));
        let mut request = message(Command::CreateSharedObject, 0x20);
        set_u32(&mut request, 0x18, resource);
        let shared = status_of(&send(&mut session, &request));
        destroy(&mut session, 0, &[handle]);
        assert!(session.allocations.contains_key(&handle));
        let mut request = message(Command::DestroySharedObject, 0x20);
        set_u32(&mut request, 0x18, shared);
        send(&mut session, &request);
        destroy(&mut session, 0, &[handle]);
        assert!(session.allocations.is_empty());
    }

    #[test]
    fn opening_works_through_a_shared_handle() {
        let mut session = session();
        let (resource, handle) = allocate(&mut session, private(0x1000));
        let mut request = message(Command::CreateSharedObject, 0x20);
        set_u32(&mut request, 0x18, resource);
        let shared = status_of(&send(&mut session, &request));
        assert_eq!(u32_at(&open(&mut session, shared, 1), 8), Ok(handle));
    }

    #[test]
    fn a_resource_shared_by_a_global_handle_opens_by_the_one_in_the_answer() {
        let mut session = session();
        let reply = send(&mut session, &create_message(0x3, &[private(0x1000)]));
        let (global, handle) = (u32_at(&reply, 8).unwrap(), u32_at(&reply, 0x10).unwrap());
        assert_ne!(global, 0);
        assert_eq!(u32_at(&open(&mut session, global, 1), 8), Ok(handle));
    }

    #[test]
    fn only_a_resource_shared_by_a_global_handle_gets_one() {
        let mut session = session();
        for flags in [0, 0x1, 0x43] {
            let reply = send(&mut session, &create_message(flags, &[private(0x1000)]));
            assert_eq!(u32_at(&reply, 8), Ok(0), "flags {flags:#x}");
        }
    }

    #[test]
    fn opening_more_than_a_resource_holds_is_refused() {
        let mut session = session();
        let (resource, _) = allocate(&mut session, private(0x1000));
        let reply = open(&mut session, resource, 2);
        assert_eq!(u32_at(&reply, 4), Ok(Status::INVALID_PARAMETER.0));
        assert!(session.resource_users.is_empty());
    }

    #[test]
    fn guest_backed_allocations_wait_for_their_pages() {
        let mut session = session();
        let block = private(0x2000);
        let reply = send(&mut session, &create_message(0x20, &[block]));
        let handle = u32_at(&reply, 0x10).unwrap();
        assert_eq!(session.backend().live_memory_blocks(), 0);
        assert_eq!(lock(&mut session, handle).0, Status::INVALID_PARAMETER.0);

        let pages = |first: u32, list: &[u64]| {
            let mut request = message(Command::SetGuestPages, 0x28);
            set_u32(&mut request, 0x1C, handle);
            set_u32(&mut request, 0x20, list.len() as u32);
            set_u32(&mut request, 0x24, first);
            list.iter().for_each(|page| request.extend_from_slice(&page.to_le_bytes()));
            request
        };
        assert_eq!(status_of(&send(&mut session, &pages(0, &[7]))), SUCCESS);
        assert!(session.memory().views.is_empty());
        assert_eq!(status_of(&send(&mut session, &pages(1, &[9]))), SUCCESS);
        assert_eq!(session.memory().views.len(), 1);
        assert_eq!(session.backend().live_memory_blocks(), 1);

        let resource = u32_at(&reply, 4).unwrap();
        destroy(&mut session, resource, &[]);
        assert!(session.memory().views.is_empty());
    }

    /// A picture setup is 0x2800 bytes, and the guest maps it in whole pages, which is more. Those
    /// pages already hold what the guest wrote, so the map must keep them.
    #[test]
    fn guest_pages_stay_when_the_map_is_larger_than_the_size() {
        let mut session = session();
        let reply = send(&mut session, &create_message(0x20, &[private(0x2800)]));
        assert_eq!(status_of(&reply), SUCCESS);
        let handle = u32_at(&reply, 0x10).unwrap();
        let mut request = message(Command::SetGuestPages, 0x28);
        set_u32(&mut request, 0x1C, handle);
        set_u32(&mut request, 0x20, 3);
        set_u32(&mut request, 0x24, 0);
        for page in [7u64, 8, 9] {
            request.extend_from_slice(&page.to_le_bytes());
        }
        assert_eq!(status_of(&send(&mut session, &request)), SUCCESS);
        let memory = session.allocations[&handle].memory;
        assert!(memory.is_some());

        let (address, status) = map(&mut session, handle, 0, 0, 16);
        assert_eq!(status, SUCCESS);
        assert_ne!(address, 0);
        let allocation = &session.allocations[&handle];
        assert_eq!(allocation.memory, memory);
        assert_eq!(allocation.size, 0x2800);
        assert_eq!(allocation.mappings[0].length, 0x3000);
    }

    #[test]
    fn pages_for_an_unknown_allocation_are_refused() {
        let mut request = message(Command::SetGuestPages, 0x28);
        set_u32(&mut request, 0x1C, 0x999);
        assert_eq!(status_of(&send(&mut session(), &request)), Status::INVALID_PARAMETER.0);
    }

    #[test]
    fn locking_moves_memory_to_shared_pages_at_the_same_address() {
        let mut session = session();
        let (_, handle) = allocate(&mut session, private(0x10000));
        let (mapped, _) = map(&mut session, handle, 0, 0, 0);
        let before = session.backend().mapping_count();
        let (status, address) = lock(&mut session, handle);
        assert_eq!(status, SUCCESS);
        assert_eq!(address, IO_SPACE + FENCE_AREA);
        assert_eq!(session.allocations[&handle].mappings[0].address, mapped);
        assert_eq!(session.backend().mapping_count(), before + 1, "only the daemon's space is new");
        assert_eq!(session.backend().live_memory_blocks(), 2, "the shared pages and the fence block");
    }

    #[test]
    fn a_second_lock_answers_the_same_address() {
        let mut session = session();
        let (_, handle) = allocate(&mut session, private(0x1000));
        assert_eq!(lock(&mut session, handle), lock(&mut session, handle));
    }

    #[test]
    fn a_lock_after_an_unlock_answers_the_first_address() {
        // A guest told to keep CPU views uses only the first answer, so every later one must agree.
        let mut session = session();
        let (_, handle) = allocate(&mut session, private(0x1000));
        let first = lock(&mut session, handle);
        let mut unlock = message(Command::UnlockForCpu, 0x28);
        set_u32(&mut unlock, 0x1C, handle);
        assert_eq!(status_of(&send(&mut session, &unlock)), SUCCESS);
        assert_eq!(lock(&mut session, handle), first);
    }

    #[test]
    fn locking_an_unknown_allocation_is_refused() {
        assert_eq!(lock(&mut session(), 0x999).0, Status::INVALID_PARAMETER.0);
    }

    #[test]
    fn locking_past_the_window_runs_out_of_memory() {
        let mut session = session();
        let (_, handle) = allocate(&mut session, private(2 << 30));
        assert_eq!(lock(&mut session, handle), (Status::NO_MEMORY.0, 0));
    }

    #[test]
    fn freed_shared_memory_is_used_again_and_cleared() {
        let mut session = session();
        let (resource, handle) = allocate(&mut session, private(0x1000));
        let (_, first) = lock(&mut session, handle);
        session.memory_mut().write_u64(first, 0xDEAD).unwrap();
        destroy(&mut session, resource, &[]);
        let (_, handle) = allocate(&mut session, private(0x1000));
        let (_, second) = lock(&mut session, handle);
        assert_eq!(second, first);
        assert_eq!(session.memory().read_u64(second).unwrap(), 0);
    }

    #[test]
    fn a_hardware_queue_submissions_commands_reach_the_backend_and_a_contexts_names_none() {
        let mut session = session();
        let context = create_context(&mut session, 0);
        let (queue, _, _) = create_queue(&mut session, context);
        let mut request = message(Command::SubmitToHardwareQueue, 0x50);
        set_u32(&mut request, 0x18, queue);
        set_u64(&mut request, 0x20, 1);
        set_u64(&mut request, 0x28, 0x255_F13C_0000);
        set_u32(&mut request, 0x30, 0x1040);
        assert_eq!(send(&mut session, &request), SUCCESS.to_le_bytes());
        let named = guesthouse_backend::CommandBuffer { address: 0x255_F13C_0000, length: 0x1040 };
        assert_eq!(session.backend().last_commands, Some(named));
        let mut request = message(Command::SubmitToContext, 0x198);
        set_u32(&mut request, 0x34, context);
        send(&mut session, &request);
        assert_eq!(session.backend().last_commands, None);
    }

    fn submit_to_context(session: &mut TestSession, context: u32, commands: u64, length: u32) {
        let mut request = message(Command::SubmitToContext, 0x198);
        set_u64(&mut request, 0x18, commands);
        set_u32(&mut request, 0x20, length);
        set_u32(&mut request, 0x34, context);
        assert_eq!(send(session, &request), SUCCESS.to_le_bytes());
    }

    #[test]
    fn a_backend_that_runs_a_contexts_commands_is_given_them_and_each_submission_counts_up() {
        let mut session = session();
        session.backend_mut().context_commands = true;
        let context = create_context(&mut session, 0);
        submit_to_context(&mut session, context, 0x6_0001_0040, 0x400);
        let named = guesthouse_backend::CommandBuffer { address: 0x6_0001_0040, length: 0x400 };
        assert_eq!(session.backend().last_commands, Some(named));
        submit_to_context(&mut session, context, 0x6_0001_0040, 0);
        assert_eq!(session.backend().last_commands, None, "a length of zero names none");
        // The stand-in finishes each unrun, and the context's queue fence still counts up, so work
        // that does start after it has a value nothing has written yet.
        let queue = session.context_queues[&context][0];
        let fence = session.queues[&queue].fence;
        assert_eq!(session.memory().read_u64(fence).unwrap(), 2);
        session.backend_mut().run_work = true;
        submit_to_context(&mut session, context, 0x6_0001_0040, 0x400);
        assert_eq!(session.queues[&queue].last_fence, Some(3));
        assert_eq!(session.memory().read_u64(fence).unwrap(), 2, "running, so not written yet");
    }

    #[test]
    fn a_backend_that_doesnt_keeps_its_context_queue_fence_at_one() {
        let mut session = session();
        let context = create_context(&mut session, 0);
        submit_to_context(&mut session, context, 0x6_0001_0040, 0x400);
        submit_to_context(&mut session, context, 0x6_0001_0040, 0x400);
        let queue = session.context_queues[&context][0];
        assert_eq!(session.queues[&queue].last_fence, None);
        assert_eq!(session.memory().read_u64(session.queues[&queue].fence).unwrap(), 1);
    }

    #[test]
    fn a_monitored_fence_is_found_by_its_gpu_address_for_the_process_that_holds_it() {
        let mut session = session();
        let (_, gpu_address, fence) = create_fence(&mut session, 0);
        session.backend_mut().ask_monitored = Some(gpu_address);
        let context = create_context(&mut session, 0);
        submit_to_context(&mut session, context, 0, 0);
        assert_eq!(session.backend().monitored_found, Some(Some(fence)));
        session.backend_mut().ask_monitored = Some(gpu_address + 8);
        submit_to_context(&mut session, context, 0, 0);
        assert_eq!(session.backend().monitored_found, Some(None), "no fence there");
        // Another process's work may not name it.
        session.backend_mut().ask_monitored = Some(gpu_address);
        let mut request = message(Command::CreateContext, 0x34);
        set_u32(&mut request, 8, PROCESS + 0x1000);
        let other = u32_at(&send(&mut session, &request), 0x18).unwrap();
        let mut request = message(Command::SubmitToContext, 0x198);
        set_u32(&mut request, 8, PROCESS + 0x1000);
        set_u32(&mut request, 0x34, other);
        send(&mut session, &request);
        assert_eq!(session.backend().monitored_found, Some(None));
    }

    #[test]
    fn a_first_lock_waits_for_the_gpu_to_finish_in_its_space() {
        let mut session = session();
        session.backend_mut().run_work = true;
        let (_, mapped) = allocate(&mut session, private(0x1000));
        map(&mut session, mapped, 0, 0, 0);
        let context = create_context(&mut session, 0);
        let (queue, _, fence) = create_queue(&mut session, context);
        submit(&mut session, queue, 1);
        let mut request = message(Command::LockForCpu, 0x20);
        set_u32(&mut request, 0x1C, mapped);
        let mut out = Vec::new();
        let answer = session.handle_message(&request, Some(ReplyTicket::default()), &mut out);
        assert_eq!(answer, Answer::Held);
        assert!(session.backend().preserved.is_empty(), "the engine may still be writing it");
        session.memory_mut().write_u64(fence, 1).unwrap();
        let _ = session.poll(Instant::now());
        let _ = session.poll(Instant::now());
        assert_eq!(session.backend().preserved.len(), 1);
        assert_eq!(session.take_replies().count(), 1);
    }

    #[test]
    fn contents_move_only_once_work_has_run() {
        let mut session = session();
        session.backend_mut().run_work = true;
        let (_, unmapped) = allocate(&mut session, private(0x1000));
        let (_, mapped) = allocate(&mut session, private(0x1000));
        map(&mut session, mapped, 0, 0, 0);
        let context = create_context(&mut session, 0);
        let (queue, _, fence) = create_queue(&mut session, context);
        lock(&mut session, mapped);
        assert!(session.backend().preserved.is_empty());
        let (_, again) = allocate(&mut session, private(0x1000));
        map(&mut session, again, 0, 0, 0);
        submit(&mut session, queue, 1);
        session.memory_mut().write_u64(fence, 1).unwrap();
        lock(&mut session, unmapped);
        assert!(session.backend().preserved.is_empty(), "nothing was mapped, so nothing was written");
        lock(&mut session, again);
        assert_eq!(session.backend().preserved.len(), 1);
    }

    #[test]
    fn contents_move_once_work_has_run_to_the_end_before_its_answer() {
        let mut session = session();
        session.backend_mut().run_work = true;
        session.backend_mut().run_work_at_once = true;
        let (_, before) = allocate(&mut session, private(0x1000));
        map(&mut session, before, 0, 0, 0);
        let context = create_context(&mut session, 0);
        let (queue, _, _) = create_queue(&mut session, context);
        lock(&mut session, before);
        assert!(session.backend().preserved.is_empty(), "nothing has run, so nothing was written");
        let (_, written) = allocate(&mut session, private(0x1000));
        map(&mut session, written, 0, 0, 0);
        submit(&mut session, queue, 1);
        assert_eq!(lock(&mut session, written).0, Status::SUCCESS.0);
        assert_eq!(session.backend().preserved.len(), 1);
    }

    /// A session whose work runs to the end at once, on a card whose new memory is zero.
    fn on_zeroing_card() -> (TestSession, u32) {
        let mut session = session();
        session.backend_mut().run_work = true;
        session.backend_mut().run_work_at_once = true;
        session.backend_mut().new_memory_is_zero = true;
        let context = create_context(&mut session, 0);
        let (queue, _, _) = create_queue(&mut session, context);
        (session, queue)
    }

    #[test]
    fn memory_nothing_wrote_since_it_was_mapped_moves_without_a_copy() {
        let (mut session, queue) = on_zeroing_card();
        submit(&mut session, queue, 1);
        let (_, fresh) = allocate(&mut session, private(0x1000));
        map(&mut session, fresh, 0, 0, 0);
        let (status, address) = lock(&mut session, fresh);
        assert_eq!(status, Status::SUCCESS.0);
        assert!(session.backend().preserved.is_empty(), "the work ran before it was mapped");
        let mut pages = [0xFFu8; 0x1000];
        session.memory_mut().read_bytes(address, &mut pages);
        assert_eq!(pages, [0u8; 0x1000], "and the guest reads what new video memory holds");
    }

    #[test]
    fn memory_mapped_while_work_ran_is_copied_however_it_was_mapped_since() {
        let (mut session, queue) = on_zeroing_card();
        let (_, written) = allocate(&mut session, private(0x1000));
        map(&mut session, written, 0, 0, 0);
        submit(&mut session, queue, 1);
        // A second mapping, made after the work, doesn't make the first one's time forgotten.
        map(&mut session, written, 0, 0, 0);
        assert_eq!(lock(&mut session, written).0, Status::SUCCESS.0);
        assert_eq!(session.backend().preserved.len(), 1, "the work may have written it");
    }

    #[test]
    fn memory_in_a_space_with_work_that_never_ends_is_always_copied() {
        let (mut session, queue) = on_zeroing_card();
        session.backend_mut().run_work_at_once = false;
        session.backend_mut().work_stays = true;
        submit(&mut session, queue, 1);
        let (_, fresh) = allocate(&mut session, private(0x1000));
        map(&mut session, fresh, 0, 0, 0);
        assert_eq!(lock(&mut session, fresh).0, Status::SUCCESS.0);
        assert_eq!(session.backend().preserved.len(), 1, "the ring writes without a word here");
    }

    #[test]
    fn a_card_whose_new_memory_is_not_known_to_be_zero_is_always_copied() {
        let (mut session, queue) = on_zeroing_card();
        session.backend_mut().new_memory_is_zero = false;
        submit(&mut session, queue, 1);
        let (_, fresh) = allocate(&mut session, private(0x1000));
        map(&mut session, fresh, 0, 0, 0);
        assert_eq!(lock(&mut session, fresh).0, Status::SUCCESS.0);
        assert_eq!(session.backend().preserved.len(), 1);
    }
}

mod mappings {
    use super::*;

    #[test]
    fn a_range_with_no_allocation_echoes_its_address() {
        assert_eq!(map(&mut session(), 0, 0x5000_0000, 0, 0), (0x5000_0000, SUCCESS));
    }

    #[test]
    fn an_unknown_allocation_is_refused() {
        assert_eq!(map(&mut session(), 0x999, 0, 0, 0), (0, Status::INVALID_PARAMETER.0));
    }

    #[test]
    fn the_host_picks_an_address_after_the_fence_block() {
        let mut session = session();
        let (_, handle) = allocate(&mut session, private(0x1000));
        let (address, status) = map(&mut session, handle, 0, 0, 0);
        assert_eq!(status, SUCCESS);
        assert_eq!(address, crate::GPU_RANGES[0].start + FENCE_AREA);
    }

    #[test]
    fn big_allocations_get_a_large_alignment() {
        let mut session = session();
        let (_, small) = allocate(&mut session, private(0x1000));
        map(&mut session, small, 0, 0, 0);
        let (_, big) = allocate(&mut session, private(2 << 20));
        let (address, _) = map(&mut session, big, 0, 0, 0);
        assert_eq!(address % (2 << 20), 0);
    }

    #[test]
    fn later_maps_of_an_allocation_land_inside_the_first() {
        let mut session = session();
        let (_, handle) = allocate(&mut session, private(0x10000));
        let (base, _) = map(&mut session, handle, 0, 0, 1);
        assert_eq!(map(&mut session, handle, 0, 3, 1), (base + 0x3000, SUCCESS));
        assert_eq!(session.allocations[&handle].mappings.len(), 1);
    }

    #[test]
    fn an_allocation_too_small_for_the_map_grows_while_it_is_empty() {
        let mut session = session();
        let (_, handle) = allocate(&mut session, private(0x1000));
        map(&mut session, handle, 0, 0, 4);
        assert_eq!(session.allocations[&handle].size, 0x4000);
        assert_eq!(session.backend().live_memory_blocks(), 2, "the grown block and the fence block");
    }

    #[test]
    fn a_chosen_address_maps_only_what_was_asked() {
        let mut session = session();
        let (_, handle) = allocate(&mut session, private(0x10000));
        assert_eq!(map(&mut session, handle, 0x5000_0000, 2, 1), (0x5000_0000, SUCCESS));
        let mapping = session.allocations[&handle].mappings[0];
        assert_eq!((mapping.first, mapping.length), (0x2000, 0x1000));
    }

    #[test]
    fn a_chosen_address_outside_every_range_fails() {
        let mut session = session();
        let (_, handle) = allocate(&mut session, private(0x1000));
        assert_eq!(map(&mut session, handle, 0x1_0000_0000, 0, 1), (0, Status::UNSUCCESSFUL.0));
    }

    #[test]
    fn a_taken_chosen_address_is_cleared_first() {
        let mut session = session();
        let (_, first) = allocate(&mut session, private(0x4000));
        map(&mut session, first, 0x5000_0000, 0, 4);
        let (_, second) = allocate(&mut session, private(0x1000));
        assert_eq!(map(&mut session, second, 0x5000_1000, 0, 1), (0x5000_1000, SUCCESS));
        let mut pieces: Vec<_> =
            session.allocations[&first].mappings.iter().map(|m| (m.first, m.length)).collect();
        pieces.sort();
        assert_eq!(pieces, [(0, 0x1000), (0x2000, 0x2000)], "the old mapping keeps both sides");
    }

    #[test]
    fn reserving_rounds_and_advances() {
        let mut session = session();
        let mut request = message(Command::ReserveGpuAddresses, 0x40);
        set_u64(&mut request, 0x38, 1);
        send(&mut session, &request);
        let first = u64_at(&send(&mut session, &request), 0).unwrap();
        let second = u64_at(&send(&mut session, &request), 0).unwrap();
        assert_eq!(second - first, crate::ALLOCATION_ALIGN);
    }

    pub(super) fn operation(kind: u32, address: u64, size: u64, third: u64, offset: u64) -> Vec<u8> {
        let mut bytes = vec![0; 64];
        set_u32(&mut bytes, 0, kind);
        set_u64(&mut bytes, 8, address);
        set_u64(&mut bytes, 16, size);
        set_u64(&mut bytes, 24, third);
        set_u64(&mut bytes, 32, offset);
        bytes
    }

    pub(super) fn update(
        session: &mut TestSession,
        fence: u32,
        value: u64,
        operations: &[Vec<u8>],
    ) -> Vec<u8> {
        update_with_flags(session, fence, value, 0, operations)
    }

    pub(super) fn update_with_flags(
        session: &mut TestSession,
        fence: u32,
        value: u64,
        flags: u32,
        operations: &[Vec<u8>],
    ) -> Vec<u8> {
        let mut request = message(Command::UpdateGpuAddresses, 0x38);
        set_u64(&mut request, 0x18, value);
        set_u32(&mut request, 0x28, fence);
        set_u32(&mut request, 0x2C, operations.len() as u32);
        set_u32(&mut request, 0x30, flags);
        operations.iter().for_each(|operation| request.extend_from_slice(operation));
        send(session, &request)
    }

    #[test]
    fn an_update_told_not_to_wait_maps_before_its_fence_is_reached() {
        let mut session = session();
        let (_, handle) = allocate(&mut session, private(0x2000));
        let (sync, _, fence) = create_fence(&mut session, 0);
        let operations = [operation(0, 0x5000_0000, 0x2000, u64::from(handle), 0)];
        assert_eq!(status_of(&update_with_flags(&mut session, sync, 1, 1, &operations)), SUCCESS);
        assert_eq!(session.memory().read_u64(fence).unwrap(), 2);
        assert_eq!(session.allocations[&handle].mappings.len(), 1);
    }

    #[test]
    fn an_update_that_may_wait_stays_unmapped_until_its_fence_is_reached() {
        let mut session = session();
        let (_, handle) = allocate(&mut session, private(0x2000));
        let (sync, _, fence) = create_fence(&mut session, 0);
        let operations = [operation(0, 0x5000_0000, 0x2000, u64::from(handle), 0)];
        assert_eq!(status_of(&update(&mut session, sync, 1, &operations)), SUCCESS);
        assert_eq!(session.memory().read_u64(fence).unwrap(), 0);
        assert!(session.allocations[&handle].mappings.is_empty());
    }

    #[test]
    fn an_update_maps_and_raises_the_fence() {
        let mut session = session();
        let (_, handle) = allocate(&mut session, private(0x4000));
        let (sync, _, fence) = create_fence(&mut session, 5);
        let operations = [operation(0, 0x5000_0000, 0x2000, u64::from(handle), 0x1000)];
        assert_eq!(status_of(&update(&mut session, sync, 5, &operations)), SUCCESS);
        assert_eq!(session.memory().read_u64(fence).unwrap(), 6);
        let mapping = session.allocations[&handle].mappings[0];
        assert_eq!((mapping.address, mapping.first, mapping.length), (0x5000_0000, 0x1000, 0x2000));
    }

    #[test]
    fn mapping_what_is_already_there_changes_nothing() {
        let mut session = session();
        let (_, handle) = allocate(&mut session, private(0x4000));
        let (sync, _, _) = create_fence(&mut session, 0);
        let whole = operation(0, 0x5000_0000, 0x4000, u64::from(handle), 0);
        update(&mut session, sync, 0, &[whole]);
        let inner = operation(3, 0x5000_1000, 0x1000, u64::from(handle), 0x1000);
        update(&mut session, sync, 1, &[inner]);
        assert_eq!(session.allocations[&handle].mappings.len(), 1);
    }

    /// A protected map, which carries the driver's own protection value.
    pub(super) fn protected(
        address: u64,
        size: u64,
        handle: u32,
        offset: u64,
        driver_protection: u64,
    ) -> Vec<u8> {
        let mut bytes = operation(3, address, size, u64::from(handle), offset);
        set_u64(&mut bytes, 0x38, driver_protection);
        bytes
    }

    #[test]
    fn a_protected_map_passes_the_drivers_value_to_the_backend() {
        let mut session = session();
        let (_, handle) = allocate(&mut session, private(0x2000));
        let (sync, _, _) = create_fence(&mut session, 0);
        update(&mut session, sync, 0, &[protected(0x5000_0000, 0x1000, handle, 0, 0x0400)]);
        update(&mut session, sync, 1, &[operation(0, 0x5000_1000, 0x1000, u64::from(handle), 0x1000)]);
        let mapped = &session.backend_mut().mapped_protections;
        assert_eq!(mapped[mapped.len() - 2..], [(0x5000_0000, 0x0400), (0x5000_1000, 0)]);
        let held = session.allocations[&handle].mappings.iter().find(|m| m.address == 0x5000_0000);
        assert_eq!(held.map(|m| m.driver_protection), Some(0x0400));
    }

    #[test]
    fn repeating_a_protected_map_is_skipped_but_another_value_maps_again() {
        let mut session = session();
        session.backend_mut().protections_differ = true;
        let (_, handle) = allocate(&mut session, private(0x1000));
        let (sync, _, _) = create_fence(&mut session, 0);
        let first = protected(0x5000_0000, 0x1000, handle, 0, 0x0300);
        update(&mut session, sync, 0, std::slice::from_ref(&first));
        let made = session.backend_mut().mapped_protections.len();
        update(&mut session, sync, 1, &[first]);
        assert_eq!(session.backend_mut().mapped_protections.len(), made, "the repeat is skipped");
        update(&mut session, sync, 2, &[protected(0x5000_0000, 0x1000, handle, 0, 0x0500)]);
        let mapped = &session.backend_mut().mapped_protections;
        assert_eq!(mapped[made..], [(0x5000_0000, 0x0500)], "a new value maps again");
        assert_eq!(session.allocations[&handle].mappings.len(), 1);
    }

    #[test]
    fn a_value_the_backend_maps_the_same_is_skipped_and_keeps_the_stored_one() {
        let mut session = session();
        let (_, handle) = allocate(&mut session, private(0x1000));
        let (sync, _, _) = create_fence(&mut session, 0);
        update(&mut session, sync, 0, &[protected(0x5000_0000, 0x1000, handle, 0, 0x0300)]);
        let made = session.backend_mut().mapped_protections.len();
        update(&mut session, sync, 1, &[protected(0x5000_0000, 0x1000, handle, 0, 0x0500)]);
        assert_eq!(session.backend_mut().mapped_protections.len(), made);
        let held = session.allocations[&handle].mappings.iter().map(|m| m.driver_protection);
        assert_eq!(held.collect::<Vec<_>>(), [0x0300]);
    }

    #[test]
    fn a_copy_keeps_the_value_of_the_mapping_it_copies() {
        let mut session = session();
        let (_, handle) = allocate(&mut session, private(0x1000));
        let (sync, _, _) = create_fence(&mut session, 0);
        update(&mut session, sync, 0, &[protected(0x5000_0000, 0x1000, handle, 0, 0x0200)]);
        update(&mut session, sync, 1, &[operation(2, 0x5000_0000, 0x1000, 0x6000_0000, 0)]);
        let copied = session.allocations[&handle].mappings.iter().find(|m| m.address == 0x6000_0000);
        assert_eq!(copied.map(|m| m.driver_protection), Some(0x0200));
        assert_eq!(session.backend_mut().mapped_protections.last(), Some(&(0x6000_0000, 0x0200)));
    }

    #[test]
    fn cutting_a_protected_mapping_keeps_its_value_on_both_sides() {
        let mut session = session();
        let (_, handle) = allocate(&mut session, private(0x3000));
        let (sync, _, _) = create_fence(&mut session, 0);
        update(&mut session, sync, 0, &[protected(0x5000_0000, 0x3000, handle, 0, 0x0300)]);
        update(&mut session, sync, 1, &[operation(1, 0x5000_1000, 0x1000, 0, 0)]);
        let kept: Vec<_> =
            session.allocations[&handle].mappings.iter().map(|m| m.driver_protection).collect();
        assert_eq!(kept, [0x0300, 0x0300]);
    }

    #[test]
    fn an_update_unmaps_the_middle_of_a_mapping() {
        let mut session = session();
        let (_, handle) = allocate(&mut session, private(0x3000));
        let (sync, _, _) = create_fence(&mut session, 0);
        update(&mut session, sync, 0, &[operation(0, 0x5000_0000, 0x3000, u64::from(handle), 0)]);
        update(&mut session, sync, 1, &[operation(1, 0x5000_1000, 0x1000, 0, 0)]);
        let mut pieces: Vec<_> =
            session.allocations[&handle].mappings.iter().map(|m| (m.address, m.first)).collect();
        pieces.sort();
        assert_eq!(pieces, [(0x5000_0000, 0), (0x5000_2000, 0x2000)]);
    }

    #[test]
    fn a_range_comes_back_once_an_update_unmaps_the_guest_s_own_page_in_it() {
        use super::address_reuse::{map_buffer, padded_buffer};
        let mut session = session();
        let (base, buffer, _) = padded_buffer(&mut session);
        destroy(&mut session, buffer, &[]);
        let (elsewhere, status) = map_buffer(&mut session, PROCESS);
        assert_eq!(status, SUCCESS);
        assert_ne!(elsewhere, base);
        let (sync, _, _) = create_fence(&mut session, 0);
        update(&mut session, sync, 0, &[operation(1, base + 0x87_0000, 0x1_0000, 0, 0)]);
        assert_eq!(map_buffer(&mut session, PROCESS), (base, SUCCESS));
    }

    #[test]
    fn an_update_copies_mappings_and_skips_holes() {
        let mut session = session();
        let (_, handle) = allocate(&mut session, private(0x2000));
        let (sync, _, _) = create_fence(&mut session, 0);
        update(&mut session, sync, 0, &[operation(0, 0x5000_1000, 0x1000, u64::from(handle), 0x1000)]);
        update(&mut session, sync, 1, &[operation(2, 0x5000_0000, 0x2000, 0x6000_0000, 0)]);
        let copied = session.allocations[&handle].mappings.iter().find(|m| m.address == 0x6000_1000);
        assert_eq!(copied.map(|m| (m.first, m.length)), Some((0x1000, 0x1000)));
    }

    #[test]
    fn an_update_of_an_unknown_allocation_fails_and_frees_the_guest() {
        let mut session = session();
        let (sync, _, fence) = create_fence(&mut session, 0);
        let reply = update(&mut session, sync, 0, &[operation(0, 0x5000_0000, 0x1000, 0x999, 0)]);
        assert_eq!(reply, Status::UNSUCCESSFUL.0.to_le_bytes());
        assert_eq!(session.memory().read_u64(fence).unwrap(), 1);
    }

    /// A queue with work on the GPU, and an update that will run once its fence gets to 3.
    fn queue_behind_an_update(session: &mut TestSession) -> (u32, u64, u64) {
        session.backend_mut().run_work = true;
        let (_, handle) = allocate(session, private(0x1000));
        let context = create_context(session, 0);
        let (queue, _, queue_fence) = create_queue(session, context);
        submit(session, queue, 7);
        let (sync, _, fence) = create_fence(session, 1);
        let operations = [operation(0, 0x5000_0000, 0x1000, u64::from(handle), 0)];
        assert_eq!(status_of(&update(session, sync, 3, &operations)), SUCCESS);
        (queue, queue_fence, fence)
    }

    #[test]
    fn a_waiting_update_that_fails_takes_the_process_off_the_gpu_before_freeing_it() {
        let mut session = session();
        let (queue, queue_fence, fence) = queue_behind_an_update(&mut session);
        session.backend_mut().fail_next_map = true;
        session.memory_mut().write_u64(fence, 3).unwrap();
        session.poll(Instant::now());
        assert_eq!(session.backend().closed_queues, [queue]);
        assert!(session.queues[&queue].failed);
        assert_eq!(session.memory().read_u64(fence).unwrap(), 4);
        assert_eq!(session.memory().read_u64(queue_fence).unwrap(), 7);
    }

    #[test]
    fn nothing_reaches_the_gpu_after_a_failed_update() {
        let mut session = session();
        let (queue, queue_fence, fence) = queue_behind_an_update(&mut session);
        session.backend_mut().fail_next_map = true;
        session.memory_mut().write_u64(fence, 3).unwrap();
        session.poll(Instant::now());
        let rung = session.backend().doorbells.len();
        let mut request = message(Command::SubmitToHardwareQueue, 0x50);
        set_u32(&mut request, 0x18, queue);
        set_u64(&mut request, 0x20, 8);
        assert_eq!(status_of(&send(&mut session, &request)), Status::UNSUCCESSFUL.0);
        assert_eq!(session.backend().doorbells.len(), rung);
        assert_eq!(session.memory().read_u64(queue_fence).unwrap(), 8);
    }

    #[test]
    fn a_failed_update_does_not_count_towards_stopping_all_work() {
        let mut session = session();
        let (_, _, fence) = queue_behind_an_update(&mut session);
        session.backend_mut().fail_next_map = true;
        session.memory_mut().write_u64(fence, 3).unwrap();
        session.poll(Instant::now());
        assert!(session.failed_queues.is_empty());
        assert!(session.work_allowed());
    }

    #[test]
    fn an_update_that_fails_at_once_stops_the_queues_too() {
        let mut session = session();
        session.backend_mut().run_work = true;
        let (_, handle) = allocate(&mut session, private(0x1000));
        let context = create_context(&mut session, 0);
        let (queue, _, _) = create_queue(&mut session, context);
        let (sync, _, fence) = create_fence(&mut session, 0);
        session.backend_mut().fail_next_map = true;
        let reply = update(&mut session, sync, 0, &[operation(0, 0x5000_0000, 0x1000, u64::from(handle), 0)]);
        assert_eq!(reply, Status::UNSUCCESSFUL.0.to_le_bytes());
        assert!(session.queues[&queue].failed);
        assert_eq!(session.memory().read_u64(fence).unwrap(), 1);
    }

    #[test]
    fn an_update_waits_for_its_fence() {
        let mut session = session();
        let (_, handle) = allocate(&mut session, private(0x1000));
        let (sync, _, fence) = create_fence(&mut session, 1);
        let operations = [operation(0, 0x5000_0000, 0x1000, u64::from(handle), 0)];
        assert_eq!(status_of(&update(&mut session, sync, 3, &operations)), SUCCESS);
        assert!(session.poll(Instant::now()).any());
        assert!(session.allocations[&handle].mappings.is_empty());
        session.memory_mut().write_u64(fence, 3).unwrap();
        assert!(!session.poll(Instant::now()).any());
        assert_eq!(session.allocations[&handle].mappings.len(), 1);
        assert_eq!(session.memory().read_u64(fence).unwrap(), 4);
    }

    #[test]
    fn clearing_addresses_finishes_a_free_that_was_waiting_on_them() {
        let mut session = session();
        session.backend_mut().run_work = true;
        let context = create_context(&mut session, 0);
        let (queue, _, _) = create_queue(&mut session, context);
        let (resource, old) = allocate(&mut session, private(0x1000));
        map(&mut session, old, 0x5000_0000, 0, 1);
        submit(&mut session, queue, 1);
        destroy(&mut session, resource, &[]);
        assert_eq!(session.deferred.len(), 1);
        let (_, new) = allocate(&mut session, private(0x1000));
        assert_eq!(map(&mut session, new, 0x5000_0000, 0, 1), (0x5000_0000, SUCCESS));
    }
}

mod fences {
    use super::*;
    use guesthouse_backend::{FileRange, WINDOW_BASE};

    #[test]
    fn the_fence_block_goes_to_the_card_as_pages_of_the_window_file() {
        let mut session = session();
        let before = session.backend().adopted.len();
        let (_, _, fence) = create_fence(&mut session, 0);
        let adopted = &session.backend().adopted[before..];
        let whole_block = [FileRange { offset: fence - WINDOW_BASE, length: FENCE_AREA }];
        assert_eq!(adopted, [(FENCE_AREA, Some(whole_block.to_vec()))]);
        // Every space maps it, so the backend may give each its own.
        let block = session.fences.block.unwrap().memory;
        assert_eq!(session.backend().adopted_for_every_space, [block]);
    }

    #[test]
    fn monitored_fences_start_at_the_value_asked() {
        let mut session = session();
        let (_, gpu_address, fence) = create_fence(&mut session, 7);
        assert_eq!(fence, IO_SPACE);
        assert_eq!(gpu_address, crate::GPU_RANGES[0].start);
        assert_eq!(session.memory().read_u64(fence).unwrap(), 7);
    }

    #[test]
    fn each_fence_gets_its_own_page_in_the_block() {
        let mut session = session();
        let (_, first_gpu, first) = create_fence(&mut session, 0);
        let (_, second_gpu, second) = create_fence(&mut session, 0);
        assert_eq!(second - first, crate::FENCE_PAGE);
        assert_eq!(second_gpu - first_gpu, crate::FENCE_PAGE);
    }

    #[test]
    fn a_freed_fence_comes_back_zeroed() {
        let mut session = session();
        let (handle, _, fence) = create_fence(&mut session, 9);
        destroy_sync(&mut session, handle);
        let (_, _, again) = create_fence(&mut session, 0);
        assert_eq!(again, fence);
        assert_eq!(session.memory().read_u64(again).unwrap(), 0);
    }

    #[test]
    fn a_fence_stays_until_its_last_handle() {
        let mut session = session();
        let (handle, _, fence) = create_fence(&mut session, 0);
        let mut open = message(Command::OpenSyncObject, 0x20);
        set_u32(&mut open, 0x1C, handle);
        let reply = send(&mut session, &open);
        assert_eq!(u32_at(&reply, 4), Ok(SUCCESS));
        assert_eq!(u64_at(&reply, 16), Ok(fence));
        destroy_sync(&mut session, handle);
        assert_ne!(create_fence(&mut session, 0).2, fence);
        destroy_sync(&mut session, u32_at(&reply, 0).unwrap());
        assert_eq!(create_fence(&mut session, 0).2, fence);
    }

    #[test]
    fn opening_an_unknown_sync_object_is_refused() {
        let mut open = message(Command::OpenSyncObject, 0x20);
        set_u32(&mut open, 0x1C, 0x999);
        assert_eq!(u32_at(&send(&mut session(), &open), 4), Ok(Status::INVALID_PARAMETER.0));
    }

    #[test]
    fn fences_only_go_up() {
        let mut session = session();
        let (handle, _, fence) = create_fence(&mut session, 0);
        send(&mut session, &signal_message(&[handle], &[], &[5]));
        assert_eq!(session.memory().read_u64(fence).unwrap(), 5);
        send(&mut session, &signal_message(&[handle], &[], &[3]));
        assert_eq!(session.memory().read_u64(fence).unwrap(), 5);
    }

    #[test]
    fn a_signal_reaches_a_fence_through_a_shared_handle() {
        let mut session = session();
        let (handle, _, fence) = create_fence(&mut session, 0);
        let mut request = message(Command::CreateSharedObject, 0x20);
        set_u32(&mut request, 0x18, handle);
        let shared = status_of(&send(&mut session, &request));
        let mut signal = message(Command::SignalFence, 0x28);
        set_u32(&mut signal, 0x18, shared);
        set_u64(&mut signal, 0x20, 8);
        send(&mut session, &signal);
        assert_eq!(session.memory().read_u64(fence).unwrap(), 8);
    }

    fn notification(session: &mut TestSession, event: u64) -> u32 {
        let mut request = message(Command::CreateSyncObject, 0x30);
        set_u32(&mut request, 0x20, 4);
        set_u64(&mut request, 0x28, event);
        status_of(&send(session, &request))
    }

    #[test]
    fn a_notification_wakes_its_event_even_with_no_values() {
        let mut session = session();
        let handle = notification(&mut session, 0xE1);
        send(&mut session, &signal_message(&[handle], &[], &[]));
        let notices: Vec<_> = session.take_notices().collect();
        assert_eq!(notices, [Notice::WakeEvent { event: 0xE1, release: 0 }]);
    }

    pub(super) fn wait_message(objects: &[u32], values: &[u64], any: bool, event: u64) -> Vec<u8> {
        let mut request = message(Command::WaitOnCpu, 0x38);
        set_u32(&mut request, 0x1C, objects.len() as u32);
        set_u32(&mut request, 0x20, u32::from(any));
        set_u64(&mut request, 0x28, event);
        request[0x30] = 1;
        objects.iter().for_each(|object| request.extend_from_slice(&object.to_le_bytes()));
        values.iter().for_each(|value| request.extend_from_slice(&value.to_le_bytes()));
        request
    }

    #[test]
    fn a_wait_already_satisfied_wakes_at_once() {
        let mut session = session();
        let (handle, _, _) = create_fence(&mut session, 5);
        send(&mut session, &wait_message(&[handle], &[5], false, 0xE));
        let notices: Vec<_> = session.take_notices().collect();
        assert_eq!(notices, [Notice::WakeEvent { event: 0xE, release: 1 }]);
    }

    #[test]
    fn a_queue_progress_fence_can_be_signalled_and_waited_on() {
        let mut session = session();
        let context = create_context(&mut session, 0);
        let (_, progress, fence) = create_queue(&mut session, context);
        send(&mut session, &signal_message(&[progress], &[context], &[5]));
        assert_eq!(session.memory().read_u64(fence).unwrap(), 5);
        send(&mut session, &wait_message(&[progress], &[5], false, 0xE));
        let notices: Vec<_> = session.take_notices().collect();
        assert_eq!(notices, [Notice::WakeEvent { event: 0xE, release: 1 }]);
    }

    #[test]
    fn a_wait_on_all_needs_every_fence() {
        let mut session = session();
        let (first, _, first_fence) = create_fence(&mut session, 0);
        let (second, _, second_fence) = create_fence(&mut session, 0);
        send(&mut session, &wait_message(&[first, second], &[1, 1], false, 0xE));
        session.memory_mut().write_u64(first_fence, 1).unwrap();
        assert!(session.poll(Instant::now()).any());
        assert_eq!(session.take_notices().count(), 0);
        session.memory_mut().write_u64(second_fence, 1).unwrap();
        assert!(!session.poll(Instant::now()).any());
        assert_eq!(session.take_notices().count(), 1);
    }

    #[test]
    fn a_wait_on_any_needs_one_fence() {
        let mut session = session();
        let (first, _, fence) = create_fence(&mut session, 0);
        let (second, _, _) = create_fence(&mut session, 0);
        send(&mut session, &wait_message(&[first, second], &[1, 1], true, 0xE));
        assert_eq!(session.take_notices().count(), 0);
        session.memory_mut().write_u64(fence, 1).unwrap();
        let _ = session.poll(Instant::now());
        assert_eq!(session.take_notices().count(), 1);
    }

    #[test]
    fn an_unknown_object_counts_as_reached() {
        let mut session = session();
        send(&mut session, &wait_message(&[0x999], &[100], false, 0xE));
        assert_eq!(session.take_notices().count(), 1);
    }

    #[test]
    fn a_queues_progress_object_can_be_waited_on() {
        let mut session = session();
        session.backend_mut().run_work = true;
        let context = create_context(&mut session, 0);
        let (queue, progress, fence) = create_queue(&mut session, context);
        submit(&mut session, queue, 2);
        send(&mut session, &wait_message(&[progress], &[2], false, 0xE));
        assert_eq!(session.take_notices().count(), 0);
        session.memory_mut().write_u64(fence, 2).unwrap();
        let _ = session.poll(Instant::now());
        assert_eq!(session.take_notices().count(), 1);
    }

    #[test]
    fn paging_queues_reuse_their_fences_apart_from_the_others() {
        let mut session = session();
        let reply = send(&mut session, &message(Command::CreatePagingQueue, HEADER_SIZE));
        assert_eq!(reply.len(), 24);
        let (queue, fence) = (status_of(&reply), u64_at(&reply, 8).unwrap());
        session.memory_mut().write_u64(fence, 3).unwrap();
        let mut destroy = message(Command::DestroyPagingQueue, 0x20);
        set_u32(&mut destroy, 0x18, queue);
        send(&mut session, &destroy);
        assert_ne!(create_fence(&mut session, 0).2, fence);
        let reply = send(&mut session, &message(Command::CreatePagingQueue, HEADER_SIZE));
        assert_eq!(u64_at(&reply, 8), Ok(fence));
        assert_eq!(session.memory().read_u64(fence).unwrap(), 0);
    }
}

mod queues {
    use super::*;

    #[test]
    fn a_queue_the_vendor_refuses_leaves_nothing_behind() {
        let mut session = session();
        let context = create_context(&mut session, 0);
        session.backend_mut().refuse_private_data = true;
        let mut request = message(Command::CreateHardwareQueue, 0x48);
        set_u32(&mut request, 0x38, context);
        set_u32(&mut request, 0x40, 4);
        let reply = send(&mut session, &request);
        assert_ne!(u32_at(&reply, 0), Ok(SUCCESS));
        assert!(session.queues.is_empty());
        assert!(session.queue_progress.is_empty());
        assert!(session.context_queues.values().all(Vec::is_empty));
        session.backend_mut().refuse_private_data = false;
        create_queue(&mut session, context);
        assert_eq!(session.queues.len(), 1);
    }

    #[test]
    fn the_context_answer_is_its_message_with_a_handle() {
        let mut session = session();
        let context = create_context(&mut session, 3);
        assert_eq!(session.context_nodes[&context], 3);
    }

    #[test]
    fn a_queue_answer_has_its_handles_and_vendor_data() {
        let mut session = session();
        let context = create_context(&mut session, 0);
        let mut request = message(Command::CreateHardwareQueue, 0x48);
        set_u32(&mut request, 0x38, context);
        set_u32(&mut request, 0x40, 4);
        let reply = send(&mut session, &request);
        assert_eq!(u32_at(&reply, 0x20).unwrap() - u32_at(&reply, 0x1C).unwrap(), 0x40);
        assert_eq!(reply[0x44], 1, "the vendor saw the first queue's serial");
        assert_eq!(u32_at(&reply, 0x24), Ok(0));
    }

    #[test]
    fn work_that_does_not_reach_the_gpu_completes_its_fence() {
        let mut session = session();
        let context = create_context(&mut session, 0);
        let (queue, _, fence) = create_queue(&mut session, context);
        submit(&mut session, queue, 9);
        assert_eq!(session.memory().read_u64(fence).unwrap(), 9);
    }

    #[test]
    fn work_on_the_gpu_leaves_the_fence_to_it() {
        let mut session = session();
        session.backend_mut().run_work = true;
        let context = create_context(&mut session, 0);
        let (queue, _, fence) = create_queue(&mut session, context);
        submit(&mut session, queue, 9);
        assert_eq!(session.memory().read_u64(fence).unwrap(), 0);
        assert_eq!(session.backend().doorbells, [(queue, 9)]);
    }

    #[test]
    fn a_reply_can_go_before_the_doorbell_which_is_then_rung_in_order() {
        let mut session = session();
        session.backend_mut().run_work = true;
        let context = create_context(&mut session, 0);
        let (queue, _, _) = create_queue(&mut session, context);
        let mut request = message(Command::SubmitToHardwareQueue, 0x50);
        set_u32(&mut request, 0x18, queue);
        set_u64(&mut request, 0x20, 1);
        let mut out = Vec::new();
        let answer = session.handle_message_reply_first(&request, Some(ReplyTicket::default()), &mut out);
        assert_eq!((answer, out), (Answer::Now, SUCCESS.to_le_bytes().to_vec()));
        assert!(session.backend().doorbells.is_empty(), "the reply goes first");
        session.ring_after_reply();
        assert_eq!(session.backend().doorbells, [(queue, 1)]);
        // Nothing is left for later, and plain handling rings at once as before.
        session.ring_after_reply();
        submit(&mut session, queue, 2);
        assert_eq!(session.backend().doorbells, [(queue, 1), (queue, 2)]);
    }

    #[test]
    fn a_backend_can_take_gpu_addresses_for_its_channels() {
        let mut session = session();
        session.backend_mut().run_work = true;
        let context = create_context(&mut session, 0);
        let (queue, _, _) = create_queue(&mut session, context);
        submit(&mut session, queue, 1);
        let taken = session.backend().channel_address.unwrap();
        let (_, handle) = allocate(&mut session, private(0x1000));
        assert_eq!(map(&mut session, handle, 0, 0, 0).0, taken + 0x10000);
    }

    #[test]
    fn submitting_to_an_unknown_queue_succeeds_and_does_nothing() {
        submit(&mut session(), 0x999, 1);
    }

    #[test]
    fn a_context_without_a_queue_gets_one() {
        let mut session = session();
        let context = create_context(&mut session, 0);
        let mut request = message(Command::SubmitToContext, 0x198);
        set_u32(&mut request, 0x34, context);
        assert_eq!(status_of(&send(&mut session, &request)), SUCCESS);
        let queue = session.context_queues[&context][0];
        assert_eq!(session.memory().read_u64(session.queues[&queue].fence).unwrap(), 1);
        assert_eq!(status_of(&send(&mut session, &request)), SUCCESS);
        assert_eq!(session.context_queues[&context], [queue]);
    }

    #[test]
    fn a_doorbell_that_fails_stands_in_at_the_fence_and_stops_the_queue() {
        let mut session = session();
        session.backend_mut().run_work = true;
        session.backend_mut().fail_rings = true;
        let context = create_context(&mut session, 0);
        let (queue, _, fence) = create_queue(&mut session, context);
        submit(&mut session, queue, 3);
        assert_eq!(session.memory().read_u64(fence).unwrap(), 3);
        assert!(session.queues[&queue].failed);
        assert!(session.backend().doorbells.is_empty());
        session.backend_mut().fail_rings = false;
        let mut request = message(Command::SubmitToHardwareQueue, 0x50);
        set_u32(&mut request, 0x18, queue);
        set_u64(&mut request, 0x20, 4);
        send(&mut session, &request);
        assert!(session.backend().doorbells.is_empty(), "a failed queue runs nothing more");
        assert_eq!(session.memory().read_u64(fence).unwrap(), 4);
    }

    #[test]
    fn a_doorbell_refused_for_now_is_rung_again_before_later_work() {
        let mut session = session();
        session.backend_mut().run_work = true;
        session.backend_mut().refused_rings = 2;
        let context = create_context(&mut session, 0);
        let (queue, _, fence) = create_queue(&mut session, context);
        submit(&mut session, queue, 1);
        submit(&mut session, queue, 2);
        assert!(session.backend().doorbells.is_empty());
        let _ = session.poll(Instant::now());
        let _ = session.poll(Instant::now());
        assert_eq!(session.backend().doorbells, [(queue, 1), (queue, 2)]);
        assert!(!session.queues[&queue].failed);
        assert_eq!(session.memory().read_u64(fence).unwrap(), 0, "the GPU writes the fence, not the host");
        assert!(session.gates.is_empty());
    }

    #[test]
    fn a_doorbell_refused_until_a_time_is_rung_then_without_hurry_and_other_queues_go_on() {
        let mut session = session();
        session.backend_mut().run_work = true;
        let start = Instant::now();
        let not_before = start + Duration::from_millis(1500);
        session.backend_mut().ring_not_before = Some(not_before);
        let context = create_context(&mut session, 0);
        let (queue, _, _) = create_queue(&mut session, context);
        let (other, _, _) = create_queue(&mut session, context);
        submit(&mut session, queue, 1);
        submit(&mut session, queue, 2);
        assert!(session.backend().doorbells.is_empty());
        // Nothing is urgent while the queue waits for its time: the daemon polls at its own pace.
        assert_eq!(session.poll(start), Waiting::Background);
        // Another queue's work goes on at once.
        submit(&mut session, other, 1);
        assert_eq!(session.backend().doorbells, [(other, 1)]);
        // The doorbell isn't rung again before its time, which the stand-in would take.
        assert_eq!(session.poll(not_before - Duration::from_millis(1)), Waiting::Background);
        assert_eq!(session.backend().doorbells, [(other, 1)]);
        let _ = session.poll(not_before);
        assert_eq!(session.backend().doorbells, [(other, 1), (queue, 1), (queue, 2)]);
        assert!(session.gates.is_empty() && session.rings_not_before.is_empty());
    }

    #[test]
    fn a_queue_that_goes_while_it_waits_for_its_time_leaves_nothing_behind() {
        let mut session = session();
        session.backend_mut().run_work = true;
        let start = Instant::now();
        session.backend_mut().ring_not_before = Some(start + Duration::from_secs(1));
        let context = create_context(&mut session, 0);
        let (queue, _, _) = create_queue(&mut session, context);
        submit(&mut session, queue, 1);
        assert_eq!(session.rings_not_before.len(), 1);
        session.close_queue(queue);
        assert!(session.rings_not_before.is_empty());
        assert_eq!(session.poll(start + Duration::from_secs(2)), Waiting::Nothing);
        assert!(session.backend().doorbells.is_empty());
    }

    #[test]
    fn a_gate_holds_doorbells_until_its_fence_moves() {
        let mut session = session();
        session.backend_mut().run_work = true;
        let context = create_context(&mut session, 0);
        let (queue, _, _) = create_queue(&mut session, context);
        let (sync, _, fence) = create_fence(&mut session, 0);
        gpu_wait(&mut session, context, sync, 4);
        submit(&mut session, queue, 1);
        assert!(session.backend().doorbells.is_empty());
        assert!(session.poll(Instant::now()).any());
        session.memory_mut().write_u64(fence, 4).unwrap();
        let _ = session.poll(Instant::now());
        assert_eq!(session.backend().doorbells, [(queue, 1)]);
        assert!(session.gates.is_empty());
    }

    /// A mutex that starts free. Returns its handle.
    fn create_mutex(session: &mut TestSession) -> u32 {
        let mut request = message(Command::CreateSyncObject, 0x30);
        set_u32(&mut request, 0x20, guesthouse_messages::sync::KIND_MUTEX);
        set_u64(&mut request, 0x28, 1);
        u32_at(&send(session, &request), 0).unwrap()
    }

    fn signal_mutex(session: &mut TestSession, mutex: u32) {
        let mut request = message(Command::SignalSyncObject, 0x38);
        set_u32(&mut request, 0x18, 1);
        request.extend_from_slice(&mutex.to_le_bytes());
        assert_eq!(status_of(&send(session, &request)), SUCCESS);
    }

    #[test]
    fn made_and_destroyed_sync_objects_leave_nothing_in_the_table() {
        let mut session = session();
        for _ in 0..1000 {
            let mutex = create_mutex(&mut session);
            destroy_sync(&mut session, mutex);
        }
        assert_eq!(session.sync_objects.handles(), 0);
        assert!(session.sync_objects.places() <= 1);
    }

    #[test]
    fn sync_objects_stop_at_a_limit_and_a_destroy_makes_room() {
        use super::super::sync::MOST_SYNC_HANDLES;
        let mut session = session();
        let first = create_mutex(&mut session);
        for _ in 1..MOST_SYNC_HANDLES {
            create_mutex(&mut session);
        }
        let mut request = message(Command::CreateSyncObject, 0x30);
        set_u32(&mut request, 0x20, guesthouse_messages::sync::KIND_MUTEX);
        assert_ne!(status_of(&send(&mut session, &request)), SUCCESS);
        assert_eq!(session.sync_objects.handles(), MOST_SYNC_HANDLES);
        destroy_sync(&mut session, first);
        assert_ne!(u32_at(&send(&mut session, &request), 0), Ok(0));
    }

    #[test]
    fn a_process_that_ends_takes_its_sync_objects_with_it() {
        let mut session = session();
        let mutex = create_mutex(&mut session);
        send(&mut session, &message(Command::DestroyProcess, HEADER_SIZE));
        assert!(session.sync_objects.get(mutex).is_none());
    }

    #[test]
    fn a_mutex_lets_one_context_through_until_it_is_signalled() {
        let mut session = session();
        session.backend_mut().run_work = true;
        let (first, second) = (create_context(&mut session, 6), create_context(&mut session, 7));
        let (first_queue, _, _) = create_queue(&mut session, first);
        let (second_queue, _, _) = create_queue(&mut session, second);
        let mutex = create_mutex(&mut session);
        gpu_wait(&mut session, first, mutex, 0);
        gpu_wait(&mut session, second, mutex, 0);
        submit(&mut session, first_queue, 1);
        submit(&mut session, second_queue, 1);
        assert_eq!(session.backend().doorbells, [(first_queue, 1)], "the second is held");
        signal_mutex(&mut session, mutex);
        let _ = session.poll(Instant::now());
        assert_eq!(session.backend().doorbells, [(first_queue, 1), (second_queue, 1)]);
    }

    #[test]
    fn engines_get_a_mutex_in_the_order_they_asked() {
        let mut session = session();
        session.backend_mut().run_work = true;
        let contexts = [6, 7, 8].map(|node| create_context(&mut session, node));
        let queues = contexts.map(|context| create_queue(&mut session, context).0);
        let mutex = create_mutex(&mut session);
        contexts.iter().for_each(|&context| gpu_wait(&mut session, context, mutex, 0));
        queues.iter().for_each(|&queue| submit(&mut session, queue, 1));
        assert_eq!(session.backend().doorbells, [(queues[0], 1)]);
        signal_mutex(&mut session, mutex);
        let _ = session.poll(Instant::now());
        assert_eq!(session.backend().doorbells, [(queues[0], 1), (queues[1], 1)]);
        signal_mutex(&mut session, mutex);
        let _ = session.poll(Instant::now());
        assert_eq!(session.backend().doorbells.last(), Some(&(queues[2], 1)));
    }

    #[test]
    fn a_wait_on_a_context_takes_a_mutex_once_for_all_its_queues() {
        let mut session = session();
        session.backend_mut().run_work = true;
        let context = create_context(&mut session, 0);
        let queues = [(); 3].map(|_| create_queue(&mut session, context).0);
        let mutex = create_mutex(&mut session);
        gpu_wait(&mut session, context, mutex, 0);
        queues.iter().for_each(|&queue| submit(&mut session, queue, 1));
        assert_eq!(session.backend().doorbells, queues.map(|queue| (queue, 1)));
        assert!(session.gates.is_empty());
        assert!(session.shared_waits.is_empty());
    }

    #[test]
    fn a_context_waiting_on_a_held_mutex_lets_all_its_queues_go_on_one_signal() {
        let mut session = session();
        session.backend_mut().run_work = true;
        let (holder, waiter) = (create_context(&mut session, 6), create_context(&mut session, 0));
        create_queue(&mut session, holder);
        let queues = [(); 2].map(|_| create_queue(&mut session, waiter).0);
        let mutex = create_mutex(&mut session);
        gpu_wait(&mut session, holder, mutex, 0);
        gpu_wait(&mut session, waiter, mutex, 0);
        queues.iter().for_each(|&queue| submit(&mut session, queue, 1));
        assert!(session.backend().doorbells.is_empty());
        signal_mutex(&mut session, mutex);
        let _ = session.poll(Instant::now());
        assert_eq!(session.backend().doorbells, queues.map(|queue| (queue, 1)));
        assert!(session.shared_waits.is_empty());
        let object = session.sync_objects.get(mutex).unwrap();
        assert_eq!(object.tokens.unwrap().free, 0, "the waiter holds it once");
    }

    #[test]
    fn a_closed_queue_leaves_a_shared_wait_to_the_others() {
        let mut session = session();
        session.backend_mut().run_work = true;
        let (holder, waiter) = (create_context(&mut session, 6), create_context(&mut session, 0));
        create_queue(&mut session, holder);
        let queues = [(); 2].map(|_| create_queue(&mut session, waiter).0);
        let mutex = create_mutex(&mut session);
        gpu_wait(&mut session, holder, mutex, 0);
        gpu_wait(&mut session, waiter, mutex, 0);
        session.close_queue(queues[0]);
        submit(&mut session, queues[1], 1);
        signal_mutex(&mut session, mutex);
        let _ = session.poll(Instant::now());
        assert_eq!(session.backend().doorbells, [(queues[1], 1)]);
        assert!(session.shared_waits.is_empty());
    }

    #[test]
    fn a_held_mutex_is_given_up_on_at_the_gates_time_limit() {
        let mut session = session();
        session.backend_mut().run_work = true;
        let context = create_context(&mut session, 6);
        let (queue, _, _) = create_queue(&mut session, context);
        let mutex = create_mutex(&mut session);
        gpu_wait(&mut session, context, mutex, 0);
        gpu_wait(&mut session, context, mutex, 0);
        submit(&mut session, queue, 1);
        assert!(session.backend().doorbells.is_empty());
        let _ = session.poll(Instant::now() + crate::pending::GATE_TIMEOUT + Duration::from_secs(1));
        assert_eq!(session.backend().doorbells, [(queue, 1)]);
    }

    #[test]
    fn a_wait_on_a_context_with_no_queue_yet_still_holds_its_first_work() {
        let mut session = session();
        session.backend_mut().run_work = true;
        let context = create_context(&mut session, 6);
        let (sync, _, fence) = create_fence(&mut session, 0);
        gpu_wait(&mut session, context, sync, 4);
        assert_eq!(session.context_queues[&context].len(), 1);
        assert!(session.gates.contains_key(&session.context_queues[&context][0]));
        session.memory_mut().write_u64(fence, 4).unwrap();
        let _ = session.poll(Instant::now());
        assert!(session.gates.is_empty());
    }

    #[test]
    fn a_wait_already_reached_shuts_no_gate() {
        let mut session = session();
        let context = create_context(&mut session, 0);
        create_queue(&mut session, context);
        let (sync, _, _) = create_fence(&mut session, 4);
        gpu_wait(&mut session, context, sync, 4);
        assert!(session.gates.is_empty());
    }

    #[test]
    fn a_gate_gives_up_at_its_deadline() {
        let mut session = session();
        session.backend_mut().run_work = true;
        let context = create_context(&mut session, 0);
        let (queue, _, _) = create_queue(&mut session, context);
        let (sync, _, _) = create_fence(&mut session, 0);
        gpu_wait(&mut session, context, sync, 4);
        submit(&mut session, queue, 1);
        let _ = session.poll(Instant::now() + crate::pending::GATE_TIMEOUT + Duration::from_secs(1));
        assert_eq!(session.backend().doorbells, [(queue, 1)]);
    }

    #[test]
    fn a_signal_after_gpu_work_waits_for_that_work() {
        let mut session = session();
        session.backend_mut().run_work = true;
        let context = create_context(&mut session, 0);
        let (queue, _, queue_fence) = create_queue(&mut session, context);
        let (sync, _, fence) = create_fence(&mut session, 0);
        submit(&mut session, queue, 1);
        send(&mut session, &signal_message(&[sync], &[context], &[7]));
        assert_eq!(session.memory().read_u64(fence).unwrap(), 0);
        session.memory_mut().write_u64(queue_fence, 1).unwrap();
        let _ = session.poll(Instant::now());
        assert_eq!(session.memory().read_u64(fence).unwrap(), 7);
    }

    #[test]
    fn a_cpu_event_signal_wakes_with_release_and_leaves_the_objects() {
        let mut session = session();
        let (sync, _, fence) = create_fence(&mut session, 0);
        let mut request = signal_message(&[sync], &[], &[5]);
        set_u32(&mut request, 0x1C, 2);
        set_u64(&mut request, 0x30, 0xE);
        send(&mut session, &request);
        assert_eq!(session.memory().read_u64(fence).unwrap(), 0);
        let notices: Vec<_> = session.take_notices().collect();
        assert_eq!(notices, [Notice::WakeEvent { event: 0xE, release: 1 }]);
    }

    #[test]
    fn freeing_waits_for_the_gpu() {
        let mut session = session();
        session.backend_mut().run_work = true;
        let context = create_context(&mut session, 0);
        let (queue, _, queue_fence) = create_queue(&mut session, context);
        let (resource, _) = allocate(&mut session, private(0x1000));
        submit(&mut session, queue, 1);
        let blocks = session.backend().live_memory_blocks();
        destroy(&mut session, resource, &[]);
        assert_eq!(session.backend().live_memory_blocks(), blocks, "the GPU may still be using it");
        session.memory_mut().write_u64(queue_fence, 1).unwrap();
        submit(&mut session, queue, 1);
        assert_eq!(session.backend().live_memory_blocks(), blocks - 1);
    }

    #[test]
    fn a_stuck_queue_times_out_and_frees_the_guest() {
        let mut session = session();
        session.backend_mut().run_work = true;
        let context = create_context(&mut session, 0);
        let (queue, _, fence) = create_queue(&mut session, context);
        submit(&mut session, queue, 3);
        assert!(session.poll(Instant::now()).any());
        assert!(!session.poll(Instant::now() + crate::pending::QUEUE_TIMEOUT + Duration::from_secs(1)).any());
        assert_eq!(session.memory().read_u64(fence).unwrap(), 3);
        assert!(session.queues[&queue].failed);
    }

    #[test]
    fn destroying_a_context_closes_its_queues_and_frees_their_fences() {
        let mut session = session();
        let context = create_context(&mut session, 0);
        let (queue, _, fence) = create_queue(&mut session, context);
        let mut request = message(Command::DestroyContext, 0x20);
        set_u32(&mut request, 0x18, context);
        send(&mut session, &request);
        assert_eq!(session.backend().closed_queues, [queue]);
        assert_eq!(create_fence(&mut session, 0).2, fence);
    }

    #[test]
    fn a_dead_process_loses_its_address_space_at_the_next_deferred_run() {
        let mut session = session();
        let (_, handle) = allocate(&mut session, private(0x1000));
        map(&mut session, handle, 0, 0, 0);
        assert_eq!(session.backend().live_address_spaces(), 1);
        send(&mut session, &message(Command::DestroyProcess, HEADER_SIZE));
        assert_eq!(session.backend().live_address_spaces(), 1);
        submit(&mut session, 0x999, 1);
        assert_eq!(session.backend().live_address_spaces(), 0);
        assert!(session.allocations[&handle].mappings.is_empty());
    }

    fn copy_message(context: u32, source: u32, target: u32, private_size: u32) -> Vec<u8> {
        let mut request = message(Command::CopyToStaging, 0x50);
        set_u32(&mut request, 0x1C, context);
        set_u32(&mut request, 0x20, source);
        set_u32(&mut request, 0x24, target);
        set_u32(&mut request, 0x30, 640);
        set_u32(&mut request, 0x34, 480);
        set_u32(&mut request, 0x4C, private_size);
        request
    }

    #[test]
    fn a_copy_needs_two_known_surfaces() {
        let mut session = session();
        let (_, buffer) = allocate(&mut session, private(0x1000));
        let (_, surface) = allocate(&mut session, surface_private(640, 480));
        let reply = send(&mut session, &copy_message(0, surface, buffer, 0));
        assert_eq!(status_of(&reply), Status::INVALID_PARAMETER.0);
    }

    #[test]
    fn a_copy_maps_both_surfaces_once_in_the_daemons_space() {
        let mut session = session();
        let (_, source) = allocate(&mut session, surface_private(640, 480));
        let (_, target) = allocate(&mut session, surface_private(640, 480));
        assert_eq!(status_of(&send(&mut session, &copy_message(0, source, target, 0))), SUCCESS);
        assert_eq!(status_of(&send(&mut session, &copy_message(0, source, target, 0))), SUCCESS);
        let copies = &session.backend().copies;
        assert_eq!(copies.len(), 2);
        assert_eq!(copies[0].source_address, copies[1].source_address);
        assert_ne!(copies[0].source_address, copies[0].target_address);
        assert_eq!(session.allocations[&source].mappings.len(), 1);
        assert!(!copies[0].is_screen, "the target is not in the shared window");
    }

    #[test]
    fn a_copy_never_shares_an_address_space_with_a_process() {
        let mut session = session();
        let (_, source) = allocate(&mut session, surface_private(640, 480));
        let (_, target) = allocate(&mut session, surface_private(640, 480));
        let mut request = message(Command::MapGpuAddresses, 0x50);
        set_u32(&mut request, 8, 0);
        set_u64(&mut request, 0x20, 0x2000_0000);
        set_u32(&mut request, 0x38, source);
        set_u64(&mut request, 0x40, 1);
        set_u64(&mut request, 0x48, 1);
        assert_eq!(u32_at(&send(&mut session, &request), 16).unwrap(), SUCCESS);
        assert_eq!(status_of(&send(&mut session, &copy_message(0, source, target, 0))), SUCCESS);
        let address = session.backend().copies[0].source_address;
        let allocation = &session.allocations[&source];
        let mapping = allocation.mappings.iter().find(|mapping| mapping.address == address).unwrap();
        assert_eq!((mapping.first, mapping.length), (0, allocation.size), "the whole surface");
    }

    #[test]
    fn the_screen_is_a_primary_copied_to_a_locked_target_with_no_driver_data() {
        let mut session = session();
        let (_, source) = allocate_primary(&mut session, surface_private(640, 480));
        let (_, target) = allocate(&mut session, surface_private(640, 480));
        lock(&mut session, target);
        send(&mut session, &copy_message(0, source, target, 0));
        send(&mut session, &copy_message(0, source, target, 8));
        let copies = &session.backend().copies;
        assert!(copies[0].is_screen);
        assert!(!copies[1].is_screen);
    }

    #[test]
    fn a_windowed_programs_copy_to_its_own_staging_surface_is_not_the_screen() {
        // On the basic display an AMD program's present brings no driver data either, and its back
        // buffer is no primary. DWM puts the window on the screen afterwards.
        let mut session = session();
        let (_, back_buffer) = allocate(&mut session, surface_private(800, 600));
        let (_, staging) = allocate(&mut session, surface_private(800, 600));
        lock(&mut session, staging);
        send(&mut session, &copy_message(0, back_buffer, staging, 0));
        assert!(!session.backend().copies[0].is_screen);
    }
}

mod held_replies {
    use super::*;

    const TICKET: ReplyTicket = ReplyTicket { channel: 1, transaction: 0x77 };

    fn send_with_ticket(session: &mut TestSession, message: &[u8]) -> (Answer, Vec<u8>) {
        let mut out = Vec::new();
        let answer = session.handle_message(message, Some(TICKET), &mut out);
        (answer, out)
    }

    fn submission(queue: u32, value: u64) -> Vec<u8> {
        let mut request = message(Command::SubmitToHardwareQueue, 0x50);
        set_u32(&mut request, 0x18, queue);
        set_u64(&mut request, 0x20, value);
        request
    }

    fn busy_queue(limit: u64) -> (TestSession, u32, u64) {
        let mut session = session();
        let backend = session.backend_mut();
        backend.run_work = true;
        backend.work_per_submission = 100;
        backend.unfinished_limit = Some(limit);
        let context = create_context(&mut session, 0);
        let (queue, _, fence) = create_queue(&mut session, context);
        (session, queue, fence)
    }

    #[test]
    fn an_update_maps_over_a_free_still_waiting_for_the_gpu() {
        // Marathon on an RTX 3070: a freed allocation's unmap waited behind busy queues, its range
        // came back to the guest, and an update mapping something else there was refused by the
        // driver, as the old pages were still in place. The device failed straight after.
        let (mut session, queue, _) = busy_queue(1000);
        let (sync, _, _) = create_fence(&mut session, 0);
        let (first_resource, first) = allocate(&mut session, private(0x2000));
        let (_, second) = allocate(&mut session, private(0x2000));
        let at = 0x5000_0000;
        let map_first = [super::mappings::operation(0, at, 0x2000, u64::from(first), 0)];
        assert_eq!(
            status_of(&super::mappings::update_with_flags(&mut session, sync, 1, 1, &map_first)),
            SUCCESS
        );
        let _ = send_with_ticket(&mut session, &submission(queue, 1));
        destroy(&mut session, first_resource, &[first]);
        assert!(!session.deferred.is_empty(), "the free should wait for the queue");
        let map_second = [super::mappings::operation(0, at, 0x2000, u64::from(second), 0)];
        assert_eq!(
            status_of(&super::mappings::update_with_flags(&mut session, sync, 2, 1, &map_second)),
            SUCCESS
        );
        assert_eq!(session.allocations[&second].mappings.len(), 1);
    }

    #[test]
    fn a_ring_with_room_answers_at_once() {
        let (mut session, queue, _) = busy_queue(100);
        assert_eq!(send_with_ticket(&mut session, &submission(queue, 1)).0, Answer::Now);
    }

    #[test]
    fn a_full_ring_holds_the_reply_until_the_gpu_catches_up() {
        let (mut session, queue, fence) = busy_queue(100);
        let _ = send_with_ticket(&mut session, &submission(queue, 1));
        assert_eq!(send_with_ticket(&mut session, &submission(queue, 2)).0, Answer::Held);
        assert_eq!(session.poll(Instant::now()), Waiting::Urgent);
        assert_eq!(session.take_replies().count(), 0);
        session.memory_mut().write_u64(fence, 1).unwrap();
        let _ = session.poll(Instant::now());
        let replies: Vec<_> = session.take_replies().collect();
        assert_eq!(replies, [HeldReply { ticket: TICKET, bytes: SUCCESS.to_le_bytes().to_vec() }]);
    }

    #[test]
    fn a_submission_over_the_limit_on_its_own_is_answered_at_once() {
        let (mut session, queue, _) = busy_queue(50);
        assert_eq!(send_with_ticket(&mut session, &submission(queue, 1)).0, Answer::Now);
    }

    #[test]
    fn a_submission_over_the_limit_waits_only_for_the_work_ahead_of_it() {
        let (mut session, queue, fence) = busy_queue(50);
        let _ = send_with_ticket(&mut session, &submission(queue, 1));
        assert_eq!(send_with_ticket(&mut session, &submission(queue, 2)).0, Answer::Held);
        assert_eq!(session.take_replies().count(), 0);
        session.memory_mut().write_u64(fence, 1).unwrap();
        let _ = session.poll(Instant::now());
        let replies: Vec<_> = session.take_replies().collect();
        assert_eq!(replies, [HeldReply { ticket: TICKET, bytes: SUCCESS.to_le_bytes().to_vec() }]);
    }

    #[test]
    fn a_hold_leaves_other_messages_free_to_run() {
        let (mut session, queue, _) = busy_queue(100);
        let _ = send_with_ticket(&mut session, &submission(queue, 1));
        assert_eq!(send_with_ticket(&mut session, &submission(queue, 2)).0, Answer::Held);
        let (answer, reply) = send_with_ticket(&mut session, &message(Command::CreateDevice, HEADER_SIZE));
        assert_eq!(answer, Answer::Now);
        assert_eq!(reply.len(), 4);
    }

    #[test]
    fn a_hold_is_bounded() {
        let (mut session, queue, _) = busy_queue(100);
        let _ = send_with_ticket(&mut session, &submission(queue, 1));
        let _ = send_with_ticket(&mut session, &submission(queue, 2));
        let later = Instant::now() + crate::pending::RING_ROOM_TIMEOUT + Duration::from_millis(1);
        let _ = session.poll(later);
        assert_eq!(session.take_replies().count(), 1);
    }

    #[test]
    fn a_submission_refused_for_now_waits_and_goes_through() {
        let (mut session, queue, _) = busy_queue(1000);
        session.backend_mut().busy_starts = 3;
        assert_eq!(send_with_ticket(&mut session, &submission(queue, 1)).0, Answer::Held);
        for _ in 0..3 {
            let _ = session.poll(Instant::now());
        }
        let replies: Vec<_> = session.take_replies().collect();
        assert_eq!(replies, [HeldReply { ticket: TICKET, bytes: SUCCESS.to_le_bytes().to_vec() }]);
        assert_eq!(session.backend().doorbells, [(queue, 1)]);
        assert!(!session.queues[&queue].failed);
    }

    #[test]
    fn a_closed_queue_lets_its_held_reply_go() {
        let (mut session, queue, _) = busy_queue(100);
        let _ = send_with_ticket(&mut session, &submission(queue, 1));
        let _ = send_with_ticket(&mut session, &submission(queue, 2));
        let mut request = message(Command::DestroyHardwareQueue, 0x20);
        set_u32(&mut request, 0x18, queue);
        send(&mut session, &request);
        let _ = session.poll(Instant::now());
        assert_eq!(session.take_replies().count(), 1);
    }

    #[test]
    fn a_guest_that_wants_no_reply_is_not_held() {
        let (mut session, queue, _) = busy_queue(100);
        let mut out = Vec::new();
        let _ = session.handle_message(&submission(queue, 1), None, &mut out);
        assert_eq!(session.handle_message(&submission(queue, 2), None, &mut out), Answer::Now);
    }

    #[test]
    fn only_the_watch_on_the_gpu_is_not_urgent() {
        let (mut session, queue, _) = busy_queue(1000);
        let _ = send_with_ticket(&mut session, &submission(queue, 1));
        assert_eq!(session.poll(Instant::now()), Waiting::Background);
    }

    fn surfaces(session: &mut TestSession) -> (u32, u32, u32, u32) {
        session.set_copy_order(crate::CopyOrder::Held);
        let (source_resource, source) = allocate(session, surface_private(640, 480));
        let (target_resource, target) = allocate(session, surface_private(640, 480));
        (source_resource, source, target_resource, target)
    }

    fn copy(context: u32, source: u32, target: u32) -> Vec<u8> {
        let mut request = message(Command::CopyToStaging, 0x50);
        set_u32(&mut request, 0x1C, context);
        set_u32(&mut request, 0x20, source);
        set_u32(&mut request, 0x24, target);
        request
    }

    #[test]
    fn a_copy_that_takes_time_holds_its_reply() {
        let mut session = session();
        session.backend_mut().slow_copies = true;
        let (_, source, _, target) = surfaces(&mut session);
        assert_eq!(send_with_ticket(&mut session, &copy(0, source, target)).0, Answer::Held);
        assert_eq!(session.poll(Instant::now()), Waiting::Urgent);
        session.backend_mut().copy_done = true;
        let _ = session.poll(Instant::now());
        assert_eq!(session.take_replies().count(), 1);
    }

    #[test]
    fn a_copy_waits_for_its_frame_without_stopping_anything() {
        let mut session = session();
        session.backend_mut().run_work = true;
        session.config.frame_wait = Duration::from_secs(1);
        let context = create_context(&mut session, 0);
        let (queue, _, fence) = create_queue(&mut session, context);
        let (_, source, _, target) = surfaces(&mut session);
        submit(&mut session, queue, 1);
        assert_eq!(send_with_ticket(&mut session, &copy(context, source, target)).0, Answer::Held);
        assert!(session.backend().copies.is_empty());
        let _ = session.poll(Instant::now());
        assert!(session.backend().copies.is_empty(), "the frame is not done");
        session.memory_mut().write_u64(fence, 1).unwrap();
        let _ = session.poll(Instant::now());
        assert_eq!(session.backend().copies.len(), 1);
        assert_eq!(session.take_replies().count(), 1);
    }

    #[test]
    fn a_frame_that_never_finishes_is_copied_anyway() {
        let mut session = session();
        session.backend_mut().run_work = true;
        session.config.frame_wait = Duration::from_millis(1);
        let context = create_context(&mut session, 0);
        let (queue, _, _) = create_queue(&mut session, context);
        let (_, source, _, target) = surfaces(&mut session);
        submit(&mut session, queue, 1);
        let _ = send_with_ticket(&mut session, &copy(context, source, target));
        let _ = session.poll(Instant::now() + Duration::from_secs(1));
        assert_eq!(session.backend().copies.len(), 1);
    }

    #[test]
    fn a_blocking_copy_of_an_unfinished_frame_goes_to_a_card_that_holds_it() {
        let mut session = session();
        session.backend_mut().run_work = true;
        session.backend_mut().copies_after_work = true;
        session.config.frame_wait = Duration::from_secs(60);
        let context = create_context(&mut session, 0);
        let (queue, _, fence) = create_queue(&mut session, context);
        let (_, source, _, target) = surfaces(&mut session);
        session.set_copy_order(crate::CopyOrder::Blocking);
        submit(&mut session, queue, 1);
        let started = Instant::now();
        let (answer, reply) = send_with_ticket(&mut session, &copy(context, source, target));
        assert_eq!(answer, Answer::Now);
        assert_eq!(reply, Status::SUCCESS.0.to_le_bytes());
        assert!(started.elapsed() < Duration::from_secs(10), "the message thread didn't wait for the frame");
        assert_eq!(session.backend().copied_after, vec![vec![(fence, 1)]]);
        assert_eq!(session.backend().copies.len(), 1);
    }

    #[test]
    fn a_blocking_copy_of_a_finished_frame_is_copied_the_usual_way() {
        let mut session = session();
        session.backend_mut().run_work = true;
        session.backend_mut().copies_after_work = true;
        session.config.frame_wait = Duration::from_secs(60);
        let context = create_context(&mut session, 0);
        let (queue, _, fence) = create_queue(&mut session, context);
        let (_, source, _, target) = surfaces(&mut session);
        session.set_copy_order(crate::CopyOrder::Blocking);
        submit(&mut session, queue, 1);
        session.memory_mut().write_u64(fence, 1).unwrap();
        let _ = send_with_ticket(&mut session, &copy(context, source, target));
        assert!(session.backend().copied_after.is_empty());
        assert_eq!(session.backend().copies.len(), 1);
    }

    #[test]
    fn a_blocking_copy_waits_for_its_frame_when_the_card_cant_hold_it() {
        let mut session = session();
        session.backend_mut().run_work = true;
        session.config.frame_wait = Duration::from_millis(20);
        let context = create_context(&mut session, 0);
        let (queue, _, _) = create_queue(&mut session, context);
        let (_, source, _, target) = surfaces(&mut session);
        session.set_copy_order(crate::CopyOrder::Blocking);
        submit(&mut session, queue, 1);
        let started = Instant::now();
        let (answer, _) = send_with_ticket(&mut session, &copy(context, source, target));
        assert_eq!(answer, Answer::Now);
        assert!(started.elapsed() >= Duration::from_millis(20), "it waited out the frame's time");
        assert_eq!(session.backend().copies.len(), 1);
    }

    #[test]
    fn the_next_frame_waits_behind_a_copy_of_the_last() {
        let mut session = session();
        session.backend_mut().run_work = true;
        session.backend_mut().slow_copies = true;
        let context = create_context(&mut session, 0);
        let (queue, _, fence) = create_queue(&mut session, context);
        let (_, source, _, target) = surfaces(&mut session);
        submit(&mut session, queue, 1);
        session.memory_mut().write_u64(fence, 1).unwrap();
        let _ = send_with_ticket(&mut session, &copy(context, source, target));
        submit(&mut session, queue, 2);
        assert_eq!(session.backend().doorbells.len(), 1, "the gate holds the second");
        session.backend_mut().copy_done = true;
        let _ = session.poll(Instant::now());
        let _ = session.poll(Instant::now());
        assert_eq!(session.backend().doorbells.len(), 2);
    }

    #[test]
    fn a_surface_in_use_is_freed_only_after_its_copy() {
        let mut session = session();
        session.backend_mut().slow_copies = true;
        let (resource, source, _, target) = surfaces(&mut session);
        let _ = send_with_ticket(&mut session, &copy(0, source, target));
        let mut destroy = message(Command::DestroyAllocation, 0x28);
        set_u32(&mut destroy, 0x1C, resource);
        assert_eq!(send_with_ticket(&mut session, &destroy).0, Answer::Held);
        assert!(session.allocations.contains_key(&source));
        session.backend_mut().copy_done = true;
        let _ = session.poll(Instant::now());
        assert!(!session.allocations.contains_key(&source));
        assert_eq!(session.take_replies().count(), 2, "the copy's and the destroy's");
    }

    #[test]
    fn locking_a_surface_in_use_waits_for_its_copy() {
        let mut session = session();
        session.backend_mut().slow_copies = true;
        let (_, source, _, target) = surfaces(&mut session);
        let _ = send_with_ticket(&mut session, &copy(0, source, target));
        let mut lock = message(Command::LockForCpu, 0x20);
        set_u32(&mut lock, 0x1C, target);
        assert_eq!(send_with_ticket(&mut session, &lock).0, Answer::Held);
        session.backend_mut().copy_done = true;
        let _ = session.poll(Instant::now());
        let replies: Vec<_> = session.take_replies().collect();
        assert_eq!(replies.len(), 2);
        assert_eq!(replies[1].bytes.len(), 16, "the lock's own answer");
    }

    #[test]
    fn the_blocking_order_answers_at_once_and_runs_on_this_thread() {
        let mut session = session();
        let (_, source, _, target) = surfaces(&mut session);
        session.set_copy_order(crate::CopyOrder::Blocking);
        session.backend_mut().slow_copies = true;
        session.backend_mut().copy_done = true;
        let (answer, reply) = send_with_ticket(&mut session, &copy(0, source, target));
        assert_eq!((answer, reply), (Answer::Now, SUCCESS.to_le_bytes().to_vec()));
    }

    #[test]
    fn a_rectangle_the_wrong_way_up_or_too_big_is_refused() {
        let mut session = session();
        let (_, source, _, target) = surfaces(&mut session);
        session.set_copy_order(crate::CopyOrder::Blocking);
        for (left, right) in [(10i32, 5i32), (-1, 5), (0, 100_000)] {
            let mut request = copy(0, source, target);
            request[0x28..0x2C].copy_from_slice(&left.to_le_bytes());
            request[0x30..0x34].copy_from_slice(&right.to_le_bytes());
            assert_eq!(send(&mut session, &request), Status::UNSUCCESSFUL.0.to_le_bytes(), "{left} {right}");
        }
        assert!(session.backend().copies.is_empty());
    }
}

mod address_reuse {
    use super::*;

    fn reserve(session: &mut TestSession, size: u64) -> u64 {
        let mut request = message(Command::ReserveGpuAddresses, 0x40);
        set_u64(&mut request, 0x38, size);
        u64_at(&send(session, &request), 0).unwrap()
    }

    fn free(session: &mut TestSession, address: u64) {
        let mut request = message(Command::FreeGpuAddresses, 0x30);
        set_u64(&mut request, 0x20, address);
        assert_eq!(status_of(&send(session, &request)), SUCCESS);
    }

    #[test]
    fn a_range_given_back_is_reserved_again() {
        let mut session = session();
        let first = reserve(&mut session, 0x10000);
        free(&mut session, first);
        assert_eq!(reserve(&mut session, 0x10000), first);
    }

    #[test]
    fn a_range_of_another_size_stays_apart() {
        let mut session = session();
        let first = reserve(&mut session, 0x10000);
        free(&mut session, first);
        assert_ne!(reserve(&mut session, 0x20000), first);
    }

    #[test]
    fn freeing_what_was_not_reserved_changes_nothing() {
        let mut session = session();
        free(&mut session, 0x5000_0000);
        assert!(session.reserved_addresses.is_empty());
    }

    #[test]
    fn a_range_comes_back_only_after_the_gpu_has_finished() {
        let mut session = session();
        session.backend_mut().run_work = true;
        let context = create_context(&mut session, 0);
        let (queue, _, fence) = create_queue(&mut session, context);
        let first = reserve(&mut session, 0x10000);
        submit(&mut session, queue, 1);
        free(&mut session, first);
        assert_ne!(reserve(&mut session, 0x10000), first);
        session.memory_mut().write_u64(fence, 1).unwrap();
        submit(&mut session, queue, 1);
        assert_eq!(reserve(&mut session, 0x10000), first);
    }

    #[test]
    fn a_placed_map_stays_inside_the_guest_s_window() {
        let mut session = session();
        let (_, ahead) = allocate(&mut session, private(0x1000));
        assert_eq!(map_within(&mut session, ahead, 0x2_0000_0000, 0x3_0000_0000), (0x2_0000_0000, SUCCESS));
        // New addresses now start past that window's first, so this one has to be found in the space.
        let (resource, behind) = allocate(&mut session, private(0x1000));
        let (address, status) = map_within(&mut session, behind, 0x800_0000, 0x900_0000);
        assert_eq!(status, SUCCESS);
        assert!((0x800_0000..0x900_0000).contains(&address), "{address:#x}");
        destroy(&mut session, resource, &[]);
        let (_, again) = allocate(&mut session, private(0x1000));
        assert_eq!(map_within(&mut session, again, 0x800_0000, 0x900_0000), (address, SUCCESS));
    }

    #[test]
    fn a_placed_map_avoids_an_address_whose_free_is_waiting_for_the_gpu() {
        let mut session = session();
        session.backend_mut().run_work = true;
        let context = create_context(&mut session, 0);
        let (queue, _, fence) = create_queue(&mut session, context);
        let (_, ahead) = allocate(&mut session, private(0x1000));
        assert_eq!(map_within(&mut session, ahead, 0x2_0000_0000, 0x3_0000_0000), (0x2_0000_0000, SUCCESS));
        let (resource, old) = allocate(&mut session, private(0x1000));
        let (first, status) = map_within(&mut session, old, 0x800_0000, 0x900_0000);
        assert_eq!(status, SUCCESS);
        submit(&mut session, queue, 1);
        destroy(&mut session, resource, &[]);
        assert_eq!(session.deferred.len(), 1, "the free waits for the GPU");
        // Still mapped in the backend, so the new map must go somewhere else and succeed.
        let (_, new) = allocate(&mut session, private(0x1000));
        let (second, status) = map_within(&mut session, new, 0x800_0000, 0x900_0000);
        assert_eq!(status, SUCCESS);
        assert_ne!(second, first);
        session.memory_mut().write_u64(fence, 1).unwrap();
        submit(&mut session, queue, 2);
        assert!(session.deferred.is_empty());
        let (_, again) = allocate(&mut session, private(0x1000));
        assert_eq!(map_within(&mut session, again, 0x800_0000, 0x900_0000), (first, SUCCESS));
    }

    #[test]
    fn a_window_with_no_room_fails_the_map() {
        let mut session = session();
        let (_, handle) = allocate(&mut session, private(0x20000));
        assert_eq!(map_within(&mut session, handle, 0x800_0000, 0x801_0000), (0, Status::UNSUCCESSFUL.0));
    }

    #[test]
    fn a_mapping_address_comes_back_when_its_allocation_goes() {
        let mut session = session();
        let (resource, handle) = allocate(&mut session, private(0x1000));
        let (first, _) = map(&mut session, handle, 0, 0, 0);
        destroy(&mut session, resource, &[]);
        let (_, handle) = allocate(&mut session, private(0x1000));
        assert_eq!(map(&mut session, handle, 0, 0, 0).0, first);
    }

    #[test]
    fn a_mapping_address_that_held_locked_memory_stays_out_of_video_memory() {
        let mut session = session();
        let (resource, handle) = allocate(&mut session, private(0x1000));
        let (first, _) = map(&mut session, handle, 0, 0, 0);
        assert_eq!(lock(&mut session, handle).0, SUCCESS);
        destroy(&mut session, resource, &[]);
        let (_, handle) = allocate(&mut session, private(0x1000));
        assert_ne!(map(&mut session, handle, 0, 0, 0).0, first);
    }

    #[test]
    fn a_mapping_address_goes_back_to_the_memory_it_held_when_a_process_closes() {
        let mut session = session();
        let (_, handle) = allocate(&mut session, private(0x1000));
        let (first, _) = map(&mut session, handle, 0, 0, 0);
        assert_eq!(lock(&mut session, handle).0, SUCCESS);
        send(&mut session, &message(Command::DestroyProcess, HEADER_SIZE));
        submit(&mut session, 0x999, 1);
        let (_, handle) = allocate(&mut session, private(0x1000));
        assert_ne!(map(&mut session, handle, 0, 0, 0).0, first);
    }

    #[test]
    fn a_closed_process_gives_back_its_reservations_and_mappings() {
        let mut session = session();
        let reserved = reserve(&mut session, 0x10000);
        let (_, handle) = allocate(&mut session, private(0x1000));
        let (mapped, _) = map(&mut session, handle, 0, 0, 0);
        send(&mut session, &message(Command::DestroyProcess, HEADER_SIZE));
        submit(&mut session, 0x999, 1);
        assert_eq!(reserve(&mut session, 0x10000), reserved);
        let (_, handle) = allocate(&mut session, private(0x1000));
        assert_eq!(map(&mut session, handle, 0, 0, 0).0, mapped);
    }

    /// Intel's driver asks to map a page more than a buffer holds, then maps a page of its own over
    /// that last page. Returns where the buffer went, its resource, and the page's resource.
    pub(super) fn padded_buffer(session: &mut TestSession) -> (u64, u32, u32) {
        let (buffer_resource, buffer) = allocate(session, private(0x87_0000));
        let (base, status) = map(session, buffer, 0, 0, 0x880);
        assert_eq!(status, SUCCESS);
        let (pad_resource, pad) = allocate(session, private(0x1_0000));
        assert_eq!(map(session, pad, base + 0x87_0000, 0, 0x10), (base + 0x87_0000, SUCCESS));
        (base, buffer_resource, pad_resource)
    }

    /// A buffer as [`padded_buffer`] makes, mapped where the host chooses.
    pub(super) fn map_buffer(session: &mut TestSession, process: u32) -> (u64, u32) {
        let mut request = create_message(0, &[private(0x87_0000)]);
        set_u32(&mut request, 8, process);
        let reply = send(session, &request);
        assert_eq!(status_of(&reply), SUCCESS);
        let mut request = message(Command::MapGpuAddresses, 0x50);
        set_u32(&mut request, 8, process);
        set_u32(&mut request, 0x38, u32_at(&reply, 0x10).unwrap());
        set_u64(&mut request, 0x48, 0x880);
        let reply = send(session, &request);
        (u64_at(&reply, 0).unwrap(), u32_at(&reply, 16).unwrap())
    }

    #[test]
    fn a_freed_reservation_is_reserved_again_with_the_guest_s_pages_still_in_it() {
        let mut session = session();
        let range = reserve(&mut session, 0x2_0000);
        let (_, page) = allocate(&mut session, private(0x1_0000));
        assert_eq!(map(&mut session, page, range + 0x1_0000, 0, 0x10), (range + 0x1_0000, SUCCESS));
        free(&mut session, range);
        // The guest's next map there clears what it left, as it does in any range it holds.
        assert_eq!(reserve(&mut session, 0x2_0000), range);
    }

    #[test]
    fn a_range_with_the_guest_s_own_page_in_it_is_not_handed_out_again() {
        let mut session = session();
        let (base, buffer, _) = padded_buffer(&mut session);
        destroy(&mut session, buffer, &[]);
        let (address, status) = map_buffer(&mut session, PROCESS);
        assert_eq!(status, SUCCESS);
        assert_ne!(address, base, "the guest's page is still at {:#x}", base + 0x87_0000);
    }

    #[test]
    fn a_range_comes_back_once_the_guest_s_own_page_in_it_goes() {
        let mut session = session();
        let (base, buffer, pad) = padded_buffer(&mut session);
        destroy(&mut session, buffer, &[]);
        assert_eq!(map_buffer(&mut session, PROCESS).1, SUCCESS);
        destroy(&mut session, pad, &[]);
        assert_eq!(map_buffer(&mut session, PROCESS), (base, SUCCESS));
    }

    #[test]
    fn the_guest_s_own_page_in_a_range_keeps_it_from_other_processes_too() {
        let mut session = session();
        let (base, buffer, _) = padded_buffer(&mut session);
        destroy(&mut session, buffer, &[]);
        let (address, status) = map_buffer(&mut session, PROCESS + 0x1000);
        assert_eq!(status, SUCCESS);
        assert_ne!(address, base, "an address handed out has to work in every space");
    }
}

mod backend_polling {
    use super::*;

    #[test]
    fn work_only_polling_notices_is_polled_with_nothing_else_waiting_and_soon_again() {
        let mut session = session();
        assert_eq!(session.poll(Instant::now()), Waiting::Nothing);
        assert_eq!(session.backend().work_polls, 0, "nothing to look at");
        session.backend_mut().needs_polling = true;
        assert_eq!(session.poll(Instant::now()), Waiting::Background, "looked at again before long");
        assert_eq!(session.backend().work_polls, 1);
    }

    #[test]
    fn a_wake_from_the_gpu_is_handed_to_the_backend() {
        let mut session = session();
        session.gpu_woke(Instant::now());
        assert_eq!(session.backend().wakes, 1);
    }
}

mod reservations {
    use super::*;

    const WANTED: u64 = 0x3_0000_0000;
    const OTHER_PROCESS: u32 = 0x4000_3000;

    fn request(base: u64, lowest: u64, limit: u64, size: u64) -> Vec<u8> {
        let mut bytes = message(Command::ReserveGpuAddresses, 0x40);
        set_u64(&mut bytes, 0x20, base);
        set_u64(&mut bytes, 0x28, lowest);
        set_u64(&mut bytes, 0x30, limit);
        set_u64(&mut bytes, 0x38, size);
        bytes
    }

    fn reserve(session: &mut TestSession, bytes: &[u8]) -> u64 {
        u64_at(&send(session, bytes), 0).unwrap()
    }

    fn from_other_process(mut bytes: Vec<u8>) -> Vec<u8> {
        set_u32(&mut bytes, 8, OTHER_PROCESS);
        bytes
    }

    fn free(process: Option<u32>, address: u64) -> Vec<u8> {
        let mut bytes = message(Command::FreeGpuAddresses, 0x30);
        set_u64(&mut bytes, 0x20, address);
        if let Some(process) = process {
            set_u32(&mut bytes, 8, process);
        }
        bytes
    }

    #[test]
    fn a_named_address_is_given_exactly() {
        let mut session = session();
        assert_eq!(reserve(&mut session, &request(WANTED, 0, 0, 0x1_0000)), WANTED);
    }

    #[test]
    fn a_named_address_costs_the_hand_outs_nothing() {
        let mut session = session();
        let first = reserve(&mut session, &request(0, 0, 0, 0x1_0000));
        reserve(&mut session, &request(WANTED, 0, 0, 64 << 30));
        let second = reserve(&mut session, &request(0, 0, 0, 0x1_0000));
        assert_eq!(second, first + 0x1_0000);
    }

    #[test]
    fn two_processes_can_hold_the_same_range_and_one_in_one_process_cannot() {
        let mut session = session();
        assert_eq!(reserve(&mut session, &request(WANTED, 0, 0, 0x1_0000)), WANTED);
        assert_eq!(reserve(&mut session, &request(WANTED, 0, 0, 0x1_0000)), 0);
        let other = from_other_process(request(WANTED, 0, 0, 0x1_0000));
        assert_eq!(reserve(&mut session, &other), WANTED);
    }

    #[test]
    fn an_address_no_range_holds_is_refused() {
        let mut session = session();
        assert_eq!(reserve(&mut session, &request(0x1_0000_0000, 0, 0, 0x1000)), 0, "in the hole");
        assert_eq!(reserve(&mut session, &request(crate::GPU_RANGES[1].end, 0, 0, 0x1000)), 0);
        let past_the_end = crate::GPU_RANGES[1].end - 0x1000;
        assert_eq!(reserve(&mut session, &request(past_the_end, 0, 0, 0x2000)), 0);
    }

    #[test]
    fn a_size_that_cannot_be_rounded_is_refused() {
        let mut session = session();
        assert_eq!(reserve(&mut session, &request(WANTED, 0, 0, u64::MAX)), 0);
        assert_eq!(reserve(&mut session, &request(0, 0, 0, u64::MAX)), 0);
    }

    #[test]
    fn hand_outs_jump_over_a_range_held_in_any_process() {
        let mut session = session();
        let next = reserve(&mut session, &request(0, 0, 0, 0x1_0000)) + 0x1_0000;
        let holder = from_other_process(request(next, 0, 0, 0x2_0000));
        assert_eq!(reserve(&mut session, &holder), next);
        assert_eq!(reserve(&mut session, &request(0, 0, 0, 0x1_0000)), next + 0x2_0000);
    }

    #[test]
    fn a_window_that_holds_the_next_address_uses_it() {
        let mut session = session();
        let first = reserve(&mut session, &request(0, 0, 0, 0x1_0000));
        let second = reserve(&mut session, &request(0, first, 1 << 40, 0x1_0000));
        assert_eq!(second, first + 0x1_0000);
    }

    #[test]
    fn a_window_ahead_of_the_next_address_is_met() {
        let mut session = session();
        let address = reserve(&mut session, &request(0, WANTED, WANTED + 0x10_0000, 0x1_0000));
        assert_eq!(address, WANTED);
    }

    #[test]
    fn a_window_behind_the_next_address_finds_a_gap() {
        let mut session = session();
        let low = reserve(&mut session, &request(0, 0, 0, 0x1_0000));
        reserve(&mut session, &from_other_process(request(0, 0, 0, 0x1000_0000)));
        let address = reserve(&mut session, &request(0, low, low + 0x10_0000, 0x1_0000));
        assert_eq!(address, low + 0x1_0000, "past this process's own, and over the other's");
    }

    #[test]
    fn a_full_window_is_refused() {
        let mut session = session();
        let low = reserve(&mut session, &request(0, 0, 0, 0x1_0000));
        reserve(&mut session, &request(0, 0, 0, 0x1000_0000));
        assert_eq!(reserve(&mut session, &request(0, low, low + 0x1_0000, 0x1_0000)), 0);
    }

    #[test]
    fn a_window_past_every_range_gets_an_ordinary_place() {
        let mut session = session();
        let address = reserve(&mut session, &request(0, 1 << 40, 2 << 40, 0x40_0000));
        assert!(crate::GpuAddresses::in_a_range(address), "{address:#x}");
    }

    #[test]
    fn freeing_lets_go_only_of_this_processs_range() {
        let mut session = session();
        reserve(&mut session, &request(WANTED, 0, 0, 0x1_0000));
        reserve(&mut session, &from_other_process(request(WANTED, 0, 0, 0x1_0000)));
        send(&mut session, &free(Some(OTHER_PROCESS), WANTED));
        assert_eq!(reserve(&mut session, &request(WANTED, 0, 0, 0x1_0000)), 0, "this process keeps it");
        send(&mut session, &free(None, WANTED));
        assert_eq!(reserve(&mut session, &request(WANTED, 0, 0, 0x1_0000)), WANTED);
    }

    #[test]
    fn a_placed_range_does_not_go_on_the_shelf_for_hand_outs() {
        let mut session = session();
        reserve(&mut session, &request(WANTED, 0, 0, 0x1_0000));
        send(&mut session, &free(None, WANTED));
        assert_ne!(reserve(&mut session, &request(0, 0, 0, 0x1_0000)), WANTED);
    }
}
