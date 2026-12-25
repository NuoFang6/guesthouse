use guesthouse_messages::allocation::CACHED_FOR_CPU;

use super::*;
use crate::guest::Span;
use crate::kernel::Call;
use crate::picture::{Backing, Gpu};
use crate::program::addresses::is_set_aside;

const PENDING: Status = Status(0x103);
const NEW_RESOURCE: u32 = 1;

pub fn lock_message(device: u32, allocation: u32) -> Message {
    Message::new(Command::LockForCpu).u32(0, device).u32(4, allocation).u64(8, 0)
}

#[test]
fn an_allocation_is_shown_once_and_goes_in_the_right_order() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let small = guest.allocation(device, 0x3000);
    let first = guest.ask(&lock_message(device, small));
    assert_eq!(status_at(&first, 0), Status::SUCCESS);
    let at = u64_at(&first, 8).unwrap();
    assert_eq!(lock(&guest.window.shown)[&at].1, 0x3000);
    assert!(lock(&guest.window.shown)[&at].2, "the guest may write there");
    assert_eq!(
        guest.status(&Message::new(Command::UnlockForCpu).u32(0, device).u32(4, small)),
        Status::SUCCESS
    );
    assert_eq!(guest.ask(&lock_message(device, small)), first, "it stays where it is");
    assert_eq!(guest.status(&destroy_allocations(device, 0, &[small])), Status::SUCCESS);
    assert!(lock(&guest.window.shown).is_empty());
    assert_eq!(guest.standin.left(), ["device"]);
    guest.finish();
}

#[test]
fn the_guest_hears_how_long_an_allocation_is_and_if_it_is_cached() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let (small, large) = (guest.private_data(0x3000), guest.private_data(0x20_0000));
    let answer = guest.ask(&create_allocations(device, 0, 0, &[&small, &large]));
    assert_eq!((entry(&answer, 0).bytes, entry(&answer, 0).flags), (0x3000, CACHED_FOR_CPU));
    // As on a card, whose memory is quick to write and slow to read.
    assert_eq!((entry(&answer, 1).bytes, entry(&answer, 1).flags), (0x20_0000, 0));
    guest.finish();
}

/// Windows says how long a region of memory is, and that can hold more than one allocation.
#[test]
fn the_guest_is_shown_an_allocation_and_not_what_lies_behind_it() {
    shown_alone(Vendor::Amd);
}

/// Its data doesn't say how long they are, so Windows is asked.
#[test]
fn nvidias_allocations_are_shown_alone_too() {
    shown_alone(Vendor::Nvidia);
}

fn shown_alone(vendor: Vendor) {
    let mut guest = Guest::new(vendor);
    guest.standin.lay_end_to_end(usize::MAX);
    let device = guest.device();
    let stated = [0x1000, 0x7800, 0x3000].map(|bytes| guest.private_data(bytes));
    let answer = guest.ask(&create_allocations(device, 0, 0, &[&stated[0], &stated[1], &stated[2]]));
    let entries = [0, 1, 2].map(|index| entry(&answer, index));
    // Whole pages, as there is nothing smaller to show.
    assert_eq!(entries.map(|entry| entry.bytes), [0x1000, 0x8000, 0x3000]);
    let counted = guest.program.session.purse.used(Goods::Memory);
    assert_eq!(counted, 0xC000, "the program has as much on its account");
    for (one, bytes) in entries.iter().zip([0x1000, 0x8000, 0x3000]) {
        let at = u64_at(&guest.ask(&lock_message(device, one.handle)), 8).unwrap();
        assert_eq!(lock(&guest.window.shown)[&at].1, bytes);
    }
    assert_eq!(
        guest.status(&destroy_allocations(device, 0, &entries.map(|one| one.handle))),
        Status::SUCCESS
    );
    guest.finish();
}

/// Rather nothing than too much.
#[test]
fn an_allocation_whose_size_nobody_knows_is_refused() {
    let mut guest = Guest::new(Vendor::Nvidia);
    let device = guest.device();
    let known = guest.allocation(device, 0x3000);
    let (left, counted) = (guest.standin.left(), guest.program.session.purse.used(Goods::Memory));
    let data = guest.private_data(0x3000);
    for flags in [0, NEW_RESOURCE] {
        guest.standin.fail_next(Call::MapAddresses, Status::UNSUCCESSFUL);
        let refused = guest.ask(&create_allocations(device, 0, flags, &[&data]));
        assert_eq!(status_at(&refused, 0), Status::NO_MEMORY);
        assert_eq!(guest.standin.left(), left, "nothing is left of it");
        assert_eq!(guest.program.session.purse.used(Goods::Memory), counted);
    }
    assert_eq!(status_at(&guest.ask(&lock_message(device, known)), 0), Status::SUCCESS);
    guest.finish();
}

/// AMD's private data says it, so Windows is asked only for other cards.
#[test]
fn amds_cards_are_never_asked_how_long_an_allocation_is() {
    for (vendor, is_asked) in [(Vendor::Amd, false), (Vendor::Nvidia, true)] {
        let mut guest = Guest::new(vendor);
        let device = guest.device();
        let allocation = guest.allocation(device, 0x3000);
        let session = &guest.program.session;
        let of_ours = Arc::clone(lock(&session.objects).device(device).unwrap());
        let earlier = guest.standin.calls().len();
        assert_eq!(session.ask_size(&of_ours, allocation, 0x1000), is_asked.then_some(0x3000));
        assert_eq!(guest.standin.calls()[earlier..].contains(&Call::MapAddresses), is_asked);
        drop(of_ours);
        guest.finish();
    }
}

/// Then one of them states more than it has, whatever Windows' answer was.
#[test]
fn allocations_that_would_lie_in_each_other_are_refused() {
    let mut guest = Guest::new(Vendor::Amd);
    guest.standin.lay_end_to_end(0x2000);
    let device = guest.device();
    let (fits, does_not) = (guest.private_data(0x2000), guest.private_data(0x3000));
    let refused = guest.ask(&create_allocations(device, 0, 0, &[&does_not, &fits]));
    assert_eq!(status_at(&refused, 0), Status::INVALID_PARAMETER);
    assert_eq!(guest.standin.left(), ["device"], "nothing is left of them");
    let made = guest.ask(&create_allocations(device, 0, 0, &[&fits, &fits]));
    assert_eq!(status_at(&made, 0), Status::SUCCESS);
    guest.finish();
}

#[test]
fn a_resource_goes_as_one_and_its_allocations_may_be_named_after_that() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let data = guest.private_data(0x1000);
    let answer = guest.ask(&create_allocations(device, 0, NEW_RESOURCE, &[&data, &data]));
    let resource = u32_at(&answer, 4).unwrap();
    let handles = [entry(&answer, 0).handle, entry(&answer, 1).handle];
    assert_eq!(guest.status(&lock_message(device, handles[1])), Status::SUCCESS);
    // More of it, added later.
    let more = guest.ask(&create_allocations(device, resource, 0, &[&data]));
    assert_eq!((status_at(&more, 0), u32_at(&more, 4)), (Status::SUCCESS, Ok(resource)));
    assert_eq!(guest.status(&destroy_allocations(device, resource, &[])), Status::SUCCESS);
    assert_eq!(guest.status(&destroy_allocations(device, 0, &handles)), Status::SUCCESS);
    assert_eq!(guest.standin.left(), ["device"]);
    guest.finish();
}

#[test]
fn an_allocation_that_the_picture_holds_outlives_the_guests() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let data = guest.private_data(0x2000);
    let answer = guest.ask(&create_allocations(device, 0, NEW_RESOURCE, &[&data]));
    let handle = entry(&answer, 0).handle;
    let session = Arc::clone(&guest.program.session);
    let held = session.hold(handle).unwrap();
    assert_eq!((held.bytes, &*held.private_data), (0x2000, &*data));
    assert_eq!(session.allocations(), [handle]);
    let resource = u32_at(&answer, 4).unwrap();
    let Backing::Host { resource: its, allocation } = held.backing else { panic!("it's on the card") };
    assert_eq!((its, allocation), (resource, handle));
    guest.status(&destroy_allocations(device, resource, &[]));
    assert!(session.hold(handle).is_none(), "the guest has it no more");
    assert_eq!(session.read_start(&held, &mut [1; 64]), 64, "but it's still there");
    drop(held);
    assert_eq!(guest.standin.left(), ["device"]);
    drop(session);
    guest.finish();
}

pub fn paging_queue(guest: &mut Guest, device: u32) -> (u32, u32, u64) {
    let answer = guest.ask(&Message::new(Command::CreatePagingQueue).u32(0, device).u32(4, 0));
    let queue = (u32_at(&answer, 0).unwrap(), u32_at(&answer, 4).unwrap(), u64_at(&answer, 8).unwrap());
    assert_ne!(queue.0, 0);
    queue
}

pub fn make_resident(device: u32, queue: u32, allocations: &[u32]) -> Message {
    Message::new(Command::MakeResident)
        .u32(0, device)
        .u32(4, queue)
        .u32(8, 0)
        .u32(12, allocations.len() as u32)
        .then_u32(allocations)
}

/// All of these start a page, whatever was made before.
#[test]
fn paging_queues_fences_start_a_page() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let mut places = Vec::new();
    for _ in 0..5 {
        places.push(paging_queue(&mut guest, device).2);
    }
    assert!(places.iter().all(|at| at.is_multiple_of(PAGE)));
    assert!(lock(&guest.window.wrong).is_empty());
    let made = guest.standin.calls().iter().filter(|call| **call == Call::CreatePagingQueue).count();
    assert_eq!(made, 5, "each was right the first time");
    guest.finish();
}

#[test]
fn residency_is_told_by_the_queues_fence() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let allocation = guest.allocation(device, 0x1000);
    let (queue, fence, at) = paging_queue(&mut guest, device);
    let answer = guest.ask(&make_resident(device, queue, &[allocation]));
    assert_eq!((u64_at(&answer, 0), status_at(&answer, 16)), (Ok(1), PENDING), "a fence says when");
    assert_eq!(guest.status(&wait_on_cpu(device, &[fence], &[1], 0xE0)).0 as i32 >> 31, 0);
    assert_eq!(guest.heard(), Notice::WakeEvent { event: 0xE0, release: 1 });
    assert_eq!(guest.read(at), 1);
    let evict = Message::new(Command::Evict).u32(0, device).u32(4, 0).u32(8, 1).then_u32(&[allocation]);
    assert_eq!(u64_at(&guest.ask(&evict), 0), Ok(0x77));
    guest.finish();
}

/// The mapping that a guest's Windows asks for as it starts the card: no queue, no number of pages, and the device
/// after the rest.
pub fn map_whole(device: u32, allocation: u32) -> Message {
    Map { queue: 0, base: 0, allocation, first_page: 0, pages: 0, protection: 1 }.message().u32(0x68, device)
}

/// Flags as a guest's Windows has them there.
fn make_resident_at_once(device: u32, allocation: u32) -> Message {
    make_resident(device, 0, &[allocation]).u32(8, 3)
}

#[test]
fn what_a_kernel_asks_for_without_a_queue_is_done_when_it_hears_of_it() {
    // Only with this does it keep in mind what is where.
    let limits = Limits { hold_work: true };
    let mut guest = Guest::made(Vendor::Amd, 0x40, None, limits);
    let device = guest.device();
    let allocation = guest.allocation(device, 0x1_2000);
    for _ in 0..2 {
        let answer = guest.ask(&make_resident_at_once(device, allocation));
        assert_eq!(
            (u64_at(&answer, 0), status_at(&answer, 16)),
            (Ok(0), Status::SUCCESS),
            "no fence to look at"
        );
    }
    let answer = guest.ask(&map_whole(device, allocation));
    assert_eq!((u64_at(&answer, 8), status_at(&answer, 16)), (Ok(0), Status::SUCCESS));
    let address = u64_at(&answer, 0).unwrap();
    assert_ne!(address, 0);
    let mapped = lock(&guest.program.session.objects).mapped[&address];
    assert_eq!(mapped.bytes, 0x1_2000, "all of it");
    let made = guest.standin.calls().iter().filter(|call| **call == Call::CreatePagingQueue).count();
    assert_eq!(made, 1, "one queue does for all");

    // The queue is ours, so the guest can't name it.
    let session = Arc::clone(&guest.program.session);
    let own = lock(&lock(&session.objects).devices[&device].own_queue).unwrap();
    drop(session);
    let destroy = Message::new(Command::DestroyPagingQueue).u32(0, own.handle);
    assert_eq!(guest.status(&destroy), Status::INVALID_PARAMETER);
    assert_eq!(guest.status(&wait_on_cpu(device, &[own.sync_object], &[1], 1)), Status::INVALID_PARAMETER);
    guest.finish();
}

#[test]
fn without_a_queue_the_device_and_the_memory_have_to_be_the_programs_own() {
    let mut guest = Guest::new(Vendor::Amd);
    let (one, two) = (guest.device(), guest.device());
    let allocation = guest.allocation(one, 0x2000);
    let refused = [
        make_resident_at_once(0, allocation),
        make_resident_at_once(two, allocation),
        make_resident_at_once(allocation, allocation),
        make_resident_at_once(one, one),
        map_whole(0, allocation),
        map_whole(two, allocation),
        map_whole(one, one),
        // Nothing of nothing, and past the end.
        map_whole(one, 0),
        map_whole(one, allocation).u64(40, 2),
        map_whole(one, allocation).u64(40, u64::MAX),
        // Without the device at its end, as Windows has the block alone.
        map_whole(one, allocation).cut(4),
    ];
    for (which, message) in refused.iter().enumerate() {
        assert_eq!(status_at(&guest.ask(message), 16), Status::INVALID_PARAMETER, "number {which}");
    }
    let calls = guest.standin.calls();
    assert!(!calls.iter().any(|call| matches!(call, Call::MakeResident | Call::MapAddresses)), "{calls:?}");
    guest.finish();
}

/// It takes the whole time limit, which is shorter in tests.
#[test]
fn a_kernel_hears_that_the_card_was_too_late_and_others_dont_wait_for_it() {
    let mut guest = Guest::new(Vendor::Amd);
    let (one, two) = (guest.device(), guest.device());
    let messages = [one, two].map(|device| {
        let allocation = guest.allocation(device, 0x1000);
        make_resident_at_once(device, allocation).to(guest.process)
    });
    guest.standin.hold_work(true);
    let answers = messages.map(|message| {
        let (give, got) = mpsc::channel();
        let asked = Asked { message: &message, linux: false, number: 0, given: None };
        guest.program.answer(&asked, move |answered| give.send(answered).unwrap());
        got
    });
    // Others are answered meanwhile. One of them ends a device, and the queue with it.
    assert_eq!(guest.status(&Message::new(Command::DestroyDevice).u32(0, two)), Status::SUCCESS);
    for got in &answers {
        assert!(got.try_recv().is_err(), "it isn't done yet");
    }
    for got in answers {
        let answer = got.recv_timeout(Duration::from_secs(20)).unwrap().bytes;
        assert_eq!(status_at(&answer, 16), Status(0xC000_00B5));
    }
    guest.standin.hold_work(false);
    guest.finish();
}

#[test]
fn memory_that_the_guest_sees_isnt_moved_off_the_card() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let (seen, unseen) = (guest.allocation(device, 0x1000), guest.allocation(device, 0x1000));
    assert_eq!(guest.status(&lock_message(device, seen)), Status::SUCCESS);
    let evict = |named: &[u32]| {
        let message = Message::new(Command::Evict).u32(0, device).u32(4, 0).u32(8, named.len() as u32);
        message.then_u32(named)
    };
    assert_eq!(u64_at(&guest.ask(&evict(&[unseen, seen])), 0), Ok(0));
    assert!(!guest.standin.calls().contains(&Call::Evict), "the driver didn't hear of it");
    assert_eq!(u64_at(&guest.ask(&evict(&[unseen])), 0), Ok(0x77));
    guest.finish();
}

pub fn reserve(base: u64, bytes: u64) -> Message {
    Message::new(Command::ReserveGpuAddresses).u64(8, base).u64(32, bytes).u64(64, 0)
}

pub struct Map {
    pub queue: u32,
    pub base: u64,
    pub allocation: u32,
    pub first_page: u64,
    pub pages: u64,
    pub protection: u64,
}

impl Map {
    pub fn message(&self) -> Message {
        Message::new(Command::MapGpuAddresses)
            .u32(0, self.queue)
            .u64(8, self.base)
            .u32(32, self.allocation)
            .u64(40, self.first_page)
            .u64(48, self.pages)
            .u64(56, self.protection)
            .u64(96, 0)
    }
}

#[test]
fn addresses_are_set_aside_mapped_and_given_back_at_the_end() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let allocation = guest.allocation(device, 0x4000);
    let (queue, ..) = paging_queue(&mut guest, device);
    let base = u64_at(&guest.ask(&reserve(0, 0x10_0000)), 0).unwrap();
    assert_ne!(base, 0);
    let map = Map { queue, base, allocation, first_page: 1, pages: 3, protection: 1 };
    let answer = guest.ask(&map.message());
    assert_eq!((u64_at(&answer, 0), u64_at(&answer, 8)), (Ok(base), Ok(1)));
    assert_eq!(status_at(&answer, 16), PENDING);
    // A second time at the same address, which Windows refuses, like less than a unit and any kind but the first.
    let free = base + 0x100_0000;
    for wrong in [
        reserve(base, 0x1_0000),
        reserve(free, 0x1000),
        reserve(free + 0x1000, 0x1_0000),
        reserve(free, 0x1_0000).u64(40, 1),
    ] {
        assert_eq!(u64_at(&guest.ask(&wrong), 0), Ok(0));
    }
    // The log says of a refused one whether the program has any of that place itself. Without a wish for a place it hasn't.
    let mine = |base, bytes| is_set_aside(&lock(&guest.program.session.objects), base, bytes);
    assert!(mine(base, 0x1_0000) && mine(base + 0xF_0000, 0x10_0000) && mine(base - 0x1_0000, 0x2_0000));
    assert!(!mine(base - 0x1_0000, 0x1_0000) && !mine(base + 0x10_0000, 0x1_0000) && !mine(0, 1 << 47));
    assert_ne!(u64_at(&guest.ask(&reserve(free, 0x1_0000)), 0), Ok(0));
    assert!(guest.standin.left().contains(&"addresses"));
    guest.finish();
}

#[test]
fn the_log_has_the_first_reservations_with_an_nvidia_card() {
    for (vendor, first, most) in [(Vendor::Nvidia, 2, 8), (Vendor::Amd, 0, 0)] {
        let mut guest = Guest::new(vendor);
        let told = |guest: &Guest| lock(&guest.program.session.objects).reservations_told;
        let base = u64_at(&guest.ask(&reserve(0, 0x10_0000)), 0).unwrap();
        assert_ne!(base, 0);
        // One that Windows refuses counts too.
        assert_eq!(u64_at(&guest.ask(&reserve(base, 0x1_0000)), 0), Ok(0));
        assert_eq!(told(&guest), first, "{vendor:?}");
        (0..20).for_each(|_| drop(guest.ask(&reserve(base, 0x1_0000))));
        assert_eq!(told(&guest), most, "{vendor:?}");
        guest.finish();
    }
}

/// Direct3D takes a queue's fence back and then the queue, as it does with a fence of its own.
#[test]
fn a_queues_own_fence_goes_with_the_queue() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let (queue, fence, _) = paging_queue(&mut guest, device);
    let take_back = Message::new(Command::DestroySyncObject).u32(0, fence);
    assert_eq!(guest.status(&take_back), Status::SUCCESS);
    assert!(!guest.standin.calls().contains(&Call::DestroySyncObject), "Windows didn't hear of it");
    assert!(guest.standin.left().contains(&"paging queue"));
    // The queue still works, and with it the fence.
    let allocation = guest.allocation(device, 0x1000);
    let map = Map { queue, base: 0, allocation, first_page: 0, pages: 1, protection: 1 };
    assert_eq!(status_at(&guest.ask(&map.message()), 16), PENDING);
    assert_eq!(guest.status(&wait_on_cpu(device, &[fence], &[1], 1)), Status::SUCCESS);
    guest.heard();
    assert_eq!(guest.status(&Message::new(Command::DestroyPagingQueue).u32(0, queue)), Status::SUCCESS);
    assert_eq!(guest.status(&take_back), Status::INVALID_PARAMETER);
    guest.finish();
}

#[test]
fn a_mapping_ends_where_its_allocation_does() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let allocation = guest.allocation(device, 0x1_0000);
    let (queue, ..) = paging_queue(&mut guest, device);
    let good = Map { queue, base: 0, allocation, first_page: 0, pages: 16, protection: 1 };
    assert_eq!(status_at(&guest.ask(&good.message()), 16), PENDING);
    let wrong = [
        Map { pages: 17, ..good },
        Map { first_page: 1, ..good },
        Map { first_page: u64::MAX, ..good },
        Map { first_page: 1 << 52, ..good },
        Map { pages: 0, ..good },
        Map { pages: u64::MAX, ..good },
        Map { base: 0x123, ..good },
        Map { base: 1 << 48, ..good },
        Map { protection: 1 << 4, ..good },
        Map { allocation: 0x1234, ..good },
        Map { allocation: device, ..good },
        Map { queue: device, ..good },
    ];
    let before = guest.standin.calls().len();
    for map in wrong {
        let answer = guest.ask(&map.message());
        assert_eq!(status_at(&answer, 16), Status::INVALID_PARAMETER);
        assert_eq!(u64_at(&answer, 0), Ok(0));
    }
    assert_eq!(guest.standin.calls().len(), before, "none got to the driver");
    guest.finish();
}

pub fn update(device: u32, context: u32, fence: u32, operations: &[[u64; 8]]) -> Message {
    let message = Message::new(Command::UpdateGpuAddresses)
        .u64(0, 0)
        .u32(8, device)
        .u32(12, context)
        .u32(16, fence)
        .u32(20, operations.len() as u32)
        .u64(24, 0);
    operations.iter().fold(message, |message, operation| message.then_u64(operation))
}

#[test]
fn changes_of_addresses_are_checked_one_by_one() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let context = guest.context(device);
    let allocation = u64::from(guest.allocation(device, 0x1_0000));
    let fence = guest.fence(device);
    let map = |address, bytes, allocation, offset, part| [0, address, bytes, allocation, offset, part, 0, 0];
    let good = map(0x10_0000, 0x4000, allocation, 0x1000, 0);
    let unmap = [1, 0x10_0000, 0x4000, 0, 0, 0, 0, 0];
    assert_eq!(guest.status(&update(device, context, fence.handle, &[good, unmap])), Status::SUCCESS);
    assert_eq!(guest.status(&wait_on_cpu(device, &[fence.handle], &[1], 1)), Status::SUCCESS);
    guest.heard();
    let wrong = [
        map(0x10_0000, 0x4000, 0x99, 0, 0),
        map(0x10_0000, 0x4000, u64::from(device), 0, 0),
        map(0x10_0000, 0x2_0000, allocation, 0, 0),
        map(0x10_0000, 0x4000, allocation, 0xF000, 0),
        map(0x10_0000, 0x4000, allocation, u64::MAX, 0),
        map(0x10_0001, 0x4000, allocation, 0, 0),
        map(0x10_0000, 0, allocation, 0, 0),
        map(u64::MAX - 0xFFF, 0x4000, allocation, 0, 0),
        [9, 0x10_0000, 0x4000, 0, 0, 0, 0, 0],
    ];
    for operation in wrong {
        // The first is fine, but nothing of a list is done if any of it is wrong.
        assert_ne!(guest.status(&update(device, context, fence.handle, &[good, operation])), Status::SUCCESS);
    }
    let cut = update(device, context, fence.handle, &[good]).cut(8);
    assert_eq!(guest.status(&cut), Status::INVALID_PARAMETER);
    let done = guest.standin.calls().iter().filter(|call| **call == Call::UpdateAddresses).count();
    assert_eq!(done, 1);
    guest.finish();
}

/// A guest's driver need not clear what its kind of change doesn't have. The stand-in calls it wrong if it gets that.
#[test]
fn a_change_of_addresses_gets_to_the_driver_with_nothing_that_was_not_read() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let context = guest.context(device);
    let allocation = u64::from(guest.allocation(device, 0x1_0000));
    let fence = guest.fence(device).handle;
    let (map, unmap, copy, protected) = (0, 1, 2, 3);
    let rest = u64::MAX;
    let operations = [
        [map, 0x10_0000, 0x4000, allocation | 0xFFFF << 32, 0x1000, 0, rest, rest],
        [unmap, 0x10_0000, 0x4000, 0b100, rest, rest, rest, rest],
        [copy, 0x10_0000, 0x4000, 0x20_0000, rest, rest, rest, rest],
    ];
    assert_eq!(guest.status(&update(device, context, fence, &operations)), Status::SUCCESS);
    assert_eq!(guest.odd().len(), 3, "each kind is said once");
    let with = |protection, word| [protected, 0x10_0000, 0x4000, allocation, 0, 0, protection, word];
    assert_eq!(guest.status(&update(device, context, fence, &[with(0b11, 0)])), Status::SUCCESS);
    assert_eq!(guest.status(&update(device, context, fence, &[with(0b11, 0x300)])), Status::SUCCESS);
    let odd = guest.odd();
    assert!(odd.iter().any(|line| line.contains("0x300")) && odd.len() == 4, "{odd:?}");
    let done = guest.standin.calls().iter().filter(|call| **call == Call::UpdateAddresses).count();
    // The fifth bit is for the kernel alone, and after it come those that Windows keeps for itself.
    for protection in [1 << 4, 1 << 5, 1 << 63] {
        let unmap = [unmap, 0x10_0000, 0x4000, protection, 0, 0, 0, 0];
        for operation in [with(protection, 0), unmap] {
            let status = guest.status(&update(device, context, fence, &[operation]));
            assert_eq!(status, Status::INVALID_PARAMETER, "{protection:#x}");
        }
    }
    let now = guest.standin.calls().iter().filter(|call| **call == Call::UpdateAddresses).count();
    assert_eq!(now, done);
    guest.finish();
}

/// Two runs of memory with a gap.
pub fn guest_memory(bytes: u64) -> GuestMemory {
    // Any handle will do, as nothing here looks into it.
    let section = std::fs::File::open(std::env::current_exe().unwrap()).unwrap().into();
    let second = Span { guest: 0x1_0000_0000, offset: bytes, bytes };
    GuestMemory::new(section, vec![Span { guest: 0, offset: 0, bytes }, second])
}

pub fn set_pages(device: u32, allocation: u32, first: u32, pages: &[u64]) -> Message {
    Message::new(Command::SetGuestPages)
        .u32(0, device)
        .u32(4, allocation)
        .u32(8, pages.len() as u32)
        .u32(12, first)
        .then_u64(pages)
}

#[test]
fn a_surface_in_the_guests_memory_never_gets_to_the_driver() {
    const GUEST_BACKED: u32 = 0x20020;
    let mut guest = Guest::with_memory(Vendor::Amd, 0, Some(guest_memory(0x10_0000)));
    let device = guest.device();
    let data = guest.private_data(0x2800);
    let before = guest.standin.calls().len();
    let answer = guest.ask(&create_allocations(device, 0, NEW_RESOURCE | GUEST_BACKED, &[&data]));
    let Entry { handle, bytes, flags } = entry(&answer, 0);
    assert_eq!((bytes, flags), (0x2800, CACHED_FOR_CPU));
    let session = Arc::clone(&guest.program.session);
    let pages = |held: Option<crate::picture::Held>| match &held.unwrap().backing {
        Backing::Guest { pages } => pages.to_vec(),
        _ => panic!("it's in the guest"),
    };
    assert_eq!(guest.status(&set_pages(device, handle, 0, &[5, 0x10_0001])), Status::SUCCESS);
    assert!(pages(session.hold(handle)).is_empty(), "not all of them are known");
    for wrong in [
        set_pages(device, handle, 2, &[7, 8]),
        set_pages(device, handle, u32::MAX, &[7]),
        // Past the end of the memory, between its two parts, and far away.
        set_pages(device, handle, 2, &[0x10_0100]),
        set_pages(device, handle, 2, &[0x100]),
        set_pages(device, handle, 2, &[u64::MAX]),
        set_pages(device, handle, 2, &[7]).cut(4),
        set_pages(device, 0x99, 2, &[7]),
    ] {
        assert_eq!(guest.status(&wrong), Status::INVALID_PARAMETER);
    }
    assert_eq!(guest.status(&set_pages(device, handle, 2, &[7])), Status::SUCCESS);
    assert_eq!(pages(session.hold(handle)), [0x5000, 0x1_0000_1000, 0x7000]);
    assert_eq!(session.guest_offset(0x1_0000_1000, 0x1000), Some(0x10_1000));
    assert_eq!(session.guest_offset(0xF_F000, 0x1001), None);
    assert_eq!(guest.standin.calls().len(), before);
    // The driver can't be asked to use it either.
    assert_ne!(guest.status(&lock_message(device, handle)), Status::SUCCESS);
    drop(session);
    guest.finish();
}

/// The guest's Windows makes such a surface resident and maps it like any other, and gives the card up if it can't.
#[test]
fn a_surface_in_the_guests_memory_gets_an_address_with_nothing_behind_it() {
    let mut guest = Guest::with_memory(Vendor::Amd, 0, Some(guest_memory(0x10_0000)));
    let device = guest.device();
    let data = guest.private_data(0x2800);
    let made = guest.ask(&create_allocations(device, 0, NEW_RESOURCE | 0x20020, &[&data]));
    let surface = entry(&made, 0).handle;
    let answer = guest.ask(&make_resident_at_once(device, surface));
    assert_eq!(status_at(&answer, 16), Status::SUCCESS);
    let mut map = |message: &Message| {
        let answer = guest.ask(message);
        (u64_at(&answer, 0).unwrap(), status_at(&answer, 16))
    };
    let (address, status) = map(&map_whole(device, surface));
    assert_eq!(status, Status::SUCCESS);
    assert_ne!(address, 0);
    // A part is at its place in the same run. One past the end, or where the guest wants it, isn't there.
    assert_eq!(map(&map_whole(device, surface).u64(40, 2).u64(48, 1)), (address + 0x2000, Status::SUCCESS));
    assert_eq!(map(&map_whole(device, surface).u64(40, 2).u64(48, 2)).1, Status::INVALID_PARAMETER);
    assert_eq!(map(&map_whole(device, surface).u64(8, 0x10_0000)).1, Status::NOT_SUPPORTED);

    let free = |base: u64, bytes: u64| Message::new(Command::FreeGpuAddresses).u64(8, base).u64(16, bytes);
    assert_eq!(guest.status(&free(address, 0x3000)), Status::SUCCESS);
    assert_eq!(guest.status(&free(address - 0x1000, 0x2000)), Status::INVALID_PARAMETER);
    let runs = |guest: &Guest| guest.standin.left().iter().filter(|left| **left == "addresses").count();
    assert_eq!(runs(&guest), 1);
    // The driver hears of the run, where the card is to read zeroes, and never of the surface.
    assert_eq!(guest.standin.zeroes(), [(address, 0x1_0000)]);
    let calls = guest.standin.calls();
    assert_eq!(calls.iter().filter(|call| **call == Call::MapAddresses).count(), 1);
    assert!(!calls.contains(&Call::MakeResident), "{calls:?}");

    // The run stays set aside for surfaces like it, and goes with the program.
    assert_eq!(guest.status(&destroy_allocations(device, 0, &[surface])), Status::SUCCESS);
    assert_eq!(guest.status(&free(address, 0x3000)), Status::SUCCESS);
    assert_eq!(runs(&guest), 1);
    let next = |guest: &mut Guest, lowest: u64| {
        let made = guest.ask(&create_allocations(device, 0, NEW_RESOURCE | 0x20020, &[&data]));
        let answer = guest.ask(&map_whole(device, entry(&made, 0).handle).u64(16, lowest));
        assert_eq!(status_at(&answer, 16), Status::SUCCESS);
        u64_at(&answer, 0).unwrap()
    };
    assert!(
        next(&mut guest, address + 0x1000) > address,
        "the run that is left isn't where the guest wants it"
    );
    assert_eq!(runs(&guest), 2);
    assert_eq!(next(&mut guest, 0), address);
    // Without the zeroes it's an address all the same.
    guest.standin.fail_next(Call::MapAddresses, Status::INVALID_PARAMETER);
    assert_ne!(next(&mut guest, 0), address, "that one is in use");
    assert_eq!((runs(&guest), guest.standin.zeroes().len()), (3, 2));
    guest.finish();
}

#[test]
fn a_list_of_a_surfaces_pages_has_to_be_all_of_them() {
    const GUEST_BACKED: u32 = 0x20020;
    let mut guest = Guest::with_memory(Vendor::Amd, 0, Some(guest_memory(0x10_0000)));
    let device = guest.device();
    let data = guest.private_data(0x2800);
    let answer = guest.ask(&create_allocations(device, 0, NEW_RESOURCE | GUEST_BACKED, &[&data]));
    let handle = entry(&answer, 0).handle;
    let list =
        |pages: &[u64]| Message { command: Command::SetGuestPageList, ..set_pages(device, handle, 0, pages) };
    for wrong in [&[5, 6][..], &[5, 6, 7, 8], &[], &[5, 6, 0x100]] {
        assert_eq!(guest.status(&list(wrong)), Status::INVALID_PARAMETER, "{wrong:?}");
    }
    let session = Arc::clone(&guest.program.session);
    let pages = || match &session.hold(handle).unwrap().backing {
        Backing::Guest { pages } => pages.to_vec(),
        _ => panic!("it's in the guest"),
    };
    assert!(pages().is_empty());
    assert_eq!(guest.status(&list(&[5, 0x10_0001, 7])), Status::SUCCESS);
    assert_eq!(pages(), [0x5000, 0x1_0000_1000, 0x7000]);
    drop(session);
    guest.finish();
}

#[test]
fn a_programs_own_memory_is_refused() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    // One without a surface in it. What the guest's kernel makes for its screen may be in a program's name.
    let data = amd::allocation::sample::Builder { size: 0x1000, ..Default::default() }.build();
    let answer = guest.ask(&create_allocations(device, 0, 0x20020, &[&data]));
    assert_eq!(status_at(&answer, 0), Status::NOT_SUPPORTED);
    guest.finish();
}

#[test]
fn a_program_has_no_more_memory_than_it_may() {
    const MOST: u64 = 0x30_0000;
    let mut guest = Guest::new(Vendor::Amd);
    guest.window.left[Goods::Memory as usize].store(MOST, Ordering::Relaxed);
    let device = guest.device();
    // The guest's driver hears of that much, and not of all that the card has.
    let answer = guest.ask(&Message::new(Command::QueryVideoMemory).u32(4, 0).u32(8, 0));
    assert_eq!(u64_at(&answer, 0), Ok(MOST));
    let (large, small) = (guest.private_data(0x20_0000), guest.private_data(0x10_0000));
    let first = guest.ask(&create_allocations(device, 0, 0, &[&large]));
    assert_eq!(status_at(&first, 0), Status::SUCCESS);
    assert_eq!(status_at(&guest.ask(&create_allocations(device, 0, 0, &[&large])), 0), Status::NO_MEMORY);
    assert_eq!(status_at(&guest.ask(&create_allocations(device, 0, 0, &[&small])), 0), Status::SUCCESS);
    // What is given back can be had again.
    let given_back = destroy_allocations(device, 0, &[entry(&first, 0).handle]);
    assert_eq!(guest.status(&given_back), Status::SUCCESS);
    assert_eq!(status_at(&guest.ask(&create_allocations(device, 0, 0, &[&large])), 0), Status::SUCCESS);
    guest.finish();
}
