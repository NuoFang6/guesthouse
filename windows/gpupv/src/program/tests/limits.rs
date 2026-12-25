//! What a program may have only so much of is counted as it is made and as it goes.

use super::memory::{Map, guest_memory, map_whole, paging_queue, reserve, update};
use super::*;

use super::work::{queue, submit_to_queue};
use crate::kernel::Call;
use crate::objects::Changer;
use crate::picture::Gpu;

/// How many of these the program may take now, beside those that its process has put by.
fn leave(guest: &Guest, goods: Goods, count: u64) {
    guest.window.left[goods as usize].store(count, Ordering::Relaxed);
}

fn used(guest: &Guest, goods: Goods) -> u64 {
    guest.program.session.purse.used(goods)
}

/// Makes as many as it can, says how many that were, and what made the last one fail.
fn make_all(guest: &mut Guest, mut make: impl FnMut(&mut Guest) -> Status) -> (u32, Status) {
    for count in 0..100 {
        let status = make(guest);
        if status != Status::SUCCESS {
            return (count, status);
        }
    }
    panic!("there is no limit");
}

const ONLY_THREE: (u32, Status) = (3, Status::NO_MEMORY);

#[test]
fn devices_queues_and_fences_have_a_limit() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    leave(&guest, Goods::Devices, 3);
    // The answer has no room for a status.
    let create = Message::new(Command::CreateDevice).u32(0, 0);
    let made: Vec<u32> = (0..4).map(|_| u32_at(&guest.ask(&create), 0).unwrap()).collect();
    assert!(made[..3].iter().all(|&device| device != 0) && made[3] == 0);

    // A context is one, and so is a paging queue, whose page takes as many fences as fit there.
    leave(&guest, Goods::Queues, 3);
    let context = guest.context(device);
    paging_queue(&mut guest, device);
    assert_eq!(used(&guest, Goods::Fences), 64);
    guest.context(device);
    let refused = guest.ask(&create_context(device, &context_data()));
    assert_eq!(u32_at(&refused, HEADER_SIZE), Ok(0));
    assert_eq!(used(&guest, Goods::Queues), 3);
    let destroy = Message::new(Command::DestroyContext).u32(0, context);
    assert_eq!(guest.status(&destroy), Status::SUCCESS);
    // A queue that gets no page of its own takes nothing.
    leave(&guest, Goods::Fences, 63);
    let create = Message::new(Command::CreatePagingQueue).u32(0, device).u32(4, 0);
    assert_eq!(u32_at(&guest.ask(&create), 0), Ok(0));
    assert_eq!((used(&guest, Goods::Fences), used(&guest, Goods::Queues)), (64, 2));
    guest.context(device);
    guest.finish();

    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    leave(&guest, Goods::Fences, 3);
    let one = |guest: &mut Guest| {
        let handle = u32_at(&guest.ask(&create_fence(device, 0, 0)), 0).unwrap();
        if handle == 0 { Status::NO_MEMORY } else { Status::SUCCESS }
    };
    assert_eq!(make_all(&mut guest, one), ONLY_THREE);
    guest.finish();
}

/// Those that others have made too: each program that opens them has a handle of its own.
#[test]
fn what_is_opened_counts_like_what_is_made() {
    let (mut one, mut two) = (Guest::numbered(Vendor::Amd, 0x40), Guest::numbered(Vendor::Amd, 0x80));
    let (first, second) = (one.device(), two.device());
    let made = one.send(&create_fence(first, 3, 0).to(0x40), None);
    let number = one.next_number;
    let fence = offered(made);
    leave(&two, Goods::Fences, 3);
    let open = Message::new(Command::OpenSyncObject).u32(0, second).u32(4, number).u32(8, 0).u32(12, 3);
    let opened = make_all(&mut two, |two| status_at(&two.send(&open.to(0x80), Some(&fence)).bytes, 4));
    assert_eq!(opened, ONLY_THREE);

    let data = one.private_data(0x1000);
    let made = one.send(&create_allocations(first, 0, 0x3, &[&data, &data]).to(0x40), None);
    let number = one.next_number;
    let memory = offered(made);
    leave(&two, Goods::Allocations, 7);
    let open = Message::new(Command::OpenResource).u32(0, second).u32(4, 0).u32(8, number).u32(12, 2);
    let open = open.u64(16, 0);
    let opened = make_all(&mut two, |two| status_at(&two.send(&open.to(0x80), Some(&memory)).bytes, 4));
    // The guest hears the same of each resource that can't be opened.
    assert_eq!(opened, (3, Status::INVALID_PARAMETER));
    assert_eq!(used(&two, Goods::Allocations), 6);
    two.finish();
    one.finish();
}

#[test]
fn allocations_have_a_limit() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let data = guest.private_data(0x1000);
    leave(&guest, Goods::Allocations, 7);
    let (alone, together) = (
        create_allocations(device, 0, 0, &[&data, &data]),
        create_allocations(device, 0, 1, &[&data, &data]),
    );
    let first = guest.ask(&alone);
    let whole = guest.ask(&together);
    assert_eq!((status_at(&first, 0), status_at(&whole, 0)), (Status::SUCCESS, Status::SUCCESS));
    assert_eq!(make_all(&mut guest, |guest| status_at(&guest.ask(&alone), 0)), (1, Status::NO_MEMORY));
    assert_eq!(used(&guest, Goods::Allocations), 6, "none of two that don't both fit");
    guest.status(&destroy_allocations(device, 0, &[entry(&first, 0).handle]));
    assert_eq!(used(&guest, Goods::Allocations), 5);
    guest.status(&destroy_allocations(device, u32_at(&whole, 4).unwrap(), &[]));
    assert_eq!(make_all(&mut guest, |guest| status_at(&guest.ask(&together), 0)), (2, Status::NO_MEMORY));
    guest.finish();
}

/// Windows and this process keep what a program says about its allocations, up to 128 KiB with each.
#[test]
fn what_describes_allocations_counts() {
    let (mut one, mut two) = (Guest::numbered(Vendor::Amd, 0x40), Guest::numbered(Vendor::Amd, 0x80));
    let (first, second) = (one.device(), two.device());
    let data = one.private_data(0x1000);
    let (each, of_all) = (data.len() as u64, 1000);
    let create = |flags| {
        let mut message = create_allocations(first, 0, flags, &[&data, &data]).u32(8, of_all as u32);
        let after_table = message.bytes.len() - 2 * data.len();
        message.bytes.splice(after_table..after_table, vec![7; of_all as usize]);
        message
    };
    let described = |guest: &Guest| used(guest, Goods::Descriptions);

    let resource = one.send(&create(0x3).to(0x40), None);
    let handle = u32_at(&resource.bytes, 4).unwrap();
    let number = one.next_number;
    let shared = offered(resource);
    assert_eq!(described(&one), of_all + 2 * each, "a resource has it once");
    let alone = one.ask(&create(0));
    assert_eq!(status_at(&alone, 0), Status::SUCCESS);
    assert_eq!(described(&one), 3 * of_all + 4 * each, "each of these has it for itself");
    let handles = [entry(&alone, 0).handle, entry(&alone, 1).handle];
    assert_eq!(one.status(&destroy_allocations(first, 0, &handles)), Status::SUCCESS);

    // Whoever opens it has all of it once more.
    let open = Message::new(Command::OpenResource).u32(0, second).u32(8, number).u32(12, 2).u64(16, 0);
    leave(&two, Goods::Descriptions, of_all + 2 * each - 1);
    let refused = two.send(&open.to(0x80), Some(&shared));
    assert_ne!(status_at(&refused.bytes, 4), Status::SUCCESS);
    assert_eq!((described(&two), used(&two, Goods::Allocations)), (0, 0));
    leave(&two, Goods::Descriptions, of_all + 2 * each);
    assert_eq!(status_at(&two.send(&open.to(0x80), Some(&shared)).bytes, 4), Status::SUCCESS);
    assert_eq!(described(&two), of_all + 2 * each);
    two.finish();

    assert_eq!(one.status(&destroy_allocations(first, handle, &[])), Status::SUCCESS);
    assert_eq!(described(&one), 0);
    let put_by = one.program.session.purse.reach(Goods::Descriptions)
        - one.window.left[Goods::Descriptions as usize].load(Ordering::Relaxed);
    leave(&one, Goods::Descriptions, 0);
    let room_for = put_by / (of_all + 2 * each);
    let made = make_all(&mut one, |one| status_at(&one.ask(&create(1)), 0));
    assert_eq!((u64::from(made.0), made.1), (room_for, Status::NO_MEMORY));
    one.finish();
}

/// Fills up a context or a queue behind a fence that nobody raises, with each of these messages, and raises it
/// then.
fn fill_up(guest: &mut Guest, device: u32, name: &str, message: &Message, never: u32) {
    let (count, status) = make_all(guest, |guest| guest.status(message));
    assert!((5..20).contains(&count) && status == Status::NO_MEMORY, "{name}: {count}, {status:?}");
    // It has waited for that once, and doesn't again. Windows hears nothing of these.
    let (start, calls) = (Instant::now(), guest.standin.calls().len());
    for _ in 0..8 {
        assert_eq!(guest.status(message), Status::NO_MEMORY, "{name}");
    }
    assert!(start.elapsed() < Duration::from_secs(3), "{name}");
    assert_eq!(guest.standin.calls().len(), calls, "{name}");
    // The processor can still raise a fence, and then there is room.
    assert_eq!(guest.status(&signal(device, &[], &[never], &[1])), Status::SUCCESS);
    assert_eq!(guest.status(message), Status::SUCCESS, "{name}");
}

/// Windows keeps all of it until the card gets there.
#[test]
fn what_waits_in_a_context_for_ever_has_a_limit() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let other = guest.fence(device).handle;
    let unmap = [1, 0x10_0000, 0x4000, 0, 0, 0, 0, 0];
    leave(&guest, Goods::Queued, 0x5000);
    for kind in 0..7 {
        let (context, never) = (guest.context(device), guest.fence(device).handle);
        assert_eq!(guest.status(&wait_on_gpu(context, &[never], &[1])), Status::SUCCESS);
        let (name, message) = match kind {
            0 => ("work", submit(context, &empty_work())),
            1 => ("a signal", signal(0, &[context], &[other], &[1])),
            2 => ("a wait", wait_on_gpu(context, &[never], &[1])),
            3 => ("a change of addresses", update(device, context, other, &[unmap])),
            4 => ("a frame", Message::new(Command::PresentToken).u32(0, context).u64(24, 0)),
            5 => {
                let event = Message::new(Command::SignalSyncObject).u32(4, 2).u32(8, 1).u64(24, 0xEE);
                ("an event", event.then_u32(&[context]))
            }
            _ => {
                let signal = Message::new(Command::SignalSharedFence).u32(0, other).u32(4, context);
                ("a signal of a shared fence", signal.u64(8, 1))
            }
        };
        fill_up(&mut guest, device, name, &message, never);
        assert_eq!(guest.status(&Message::new(Command::DestroyContext).u32(0, context)), Status::SUCCESS);
        assert_eq!(used(&guest, Goods::Queued), 0);
    }
    guest.finish();
}

#[test]
fn what_waits_in_a_hardware_queue_for_ever_has_a_limit() {
    let mut guest = Guest::new(Vendor::Nvidia);
    let device = guest.device();
    let context = guest.context(device);
    let allocation = guest.allocation(device, 0x1000);
    let other = guest.fence(device).handle;
    leave(&guest, Goods::Queued, 0x5000);
    for kind in 0..4 {
        let (queue, never) = (queue(&mut guest, context, allocation).handle, guest.fence(device).handle);
        assert_eq!(guest.status(&wait_on_gpu(queue, &[never], &[1])), Status::SUCCESS);
        let (name, message) = match kind {
            0 => ("work", submit_to_queue(queue, 1, 0x1000, b"abcd")),
            1 => ("a signal", signal(0, &[queue], &[other], &[1])),
            2 => ("a wait", wait_on_gpu(queue, &[never], &[1])),
            _ => ("a frame", Message::new(Command::PresentToken).u32(0, queue).u64(24, 0)),
        };
        fill_up(&mut guest, device, name, &message, never);
        assert_eq!(guest.status(&Message::new(Command::DestroyHardwareQueue).u32(0, queue)), Status::SUCCESS);
        assert_eq!(used(&guest, Goods::Queued), 0);
    }
    guest.finish();
}

/// A card that is only slow gets a little time, and meanwhile others get at the program's objects.
#[test]
fn a_program_waits_a_little_for_a_slow_card() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let context = guest.context(device);
    let work = submit(context, &empty_work());
    let (health, standin) = (guest.program.health(), Arc::clone(&guest.standin));
    leave(&guest, Goods::Queued, 0x5000);
    guest.standin.hold_work(true);
    let window = Arc::clone(&guest.window);
    let slow = std::thread::spawn(move || {
        // Until there is no room for more.
        let until = Instant::now() + Duration::from_secs(10);
        while window.left[Goods::Queued as usize].load(Ordering::Relaxed) > 0x800 {
            assert!(Instant::now() < until, "there is always room");
            std::thread::sleep(Duration::from_millis(1));
        }
        std::thread::sleep(Duration::from_millis(50));
        assert!(health.look());
        standin.hold_work(false);
    });
    for _ in 0..60 {
        assert_eq!(guest.status(&work), Status::SUCCESS);
    }
    slow.join().unwrap();
    assert_eq!(guest.standin.submitted().len(), 60);
    guest.finish();
}

/// Windows raises this fence for the context, and the limit on queued work counts by it.
#[test]
fn a_contexts_work_can_not_reach_the_fence_that_says_how_far_it_is() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let context = guest.context(device);
    let point = guest.program.session.point_after(context).unwrap();
    assert!(!guest.standin.is_in_reach(point.fence));
    // Its own fences are as it asked for them.
    let own = guest.fence(device).handle;
    assert!(guest.standin.is_in_reach(own));

    // Where Windows refuses this kind of fence, an ordinary one is used.
    let other = guest.context(device);
    guest.standin.fail_next(Call::CreateSyncObject, Status::INVALID_PARAMETER);
    let point = guest.program.session.point_after(other).unwrap();
    assert!(guest.standin.is_in_reach(point.fence));
    guest.finish();
}

#[test]
fn work_that_gets_done_makes_room_for_more() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let context = guest.context(device);
    leave(&guest, Goods::Queued, 0x4_0000);
    for _ in 0..2000 {
        assert_eq!(guest.status(&submit(context, &empty_work())), Status::SUCCESS);
    }
    let calls = guest.standin.calls();
    let points = calls.iter().filter(|call| **call == Call::SignalFromGpu).count();
    assert_eq!(points, 2000 / 64, "it needs few points for that");

    // What several contexts get counts until the last is through with it.
    let (other, fence) = (guest.context(device), guest.fence(device).handle);
    guest.program.session.look_at_queues();
    assert_eq!(used(&guest, Goods::Queued), 0);
    assert_eq!(guest.status(&wait_on_gpu(other, &[fence], &[1])), Status::SUCCESS);
    let wait = used(&guest, Goods::Queued);
    let both = submit(context, &empty_work()).u32(24, 2).u32(32, other);
    assert_eq!(guest.status(&both), Status::SUCCESS);
    guest.program.session.look_at_queues();
    assert_eq!(used(&guest, Goods::Queued) - wait, 2 * (1024 + both.bytes.len() as u64));
    assert_eq!(guest.status(&signal(device, &[], &[fence], &[1])), Status::SUCCESS);
    guest.program.session.look_at_queues();
    assert_eq!(used(&guest, Goods::Queued), 0);
    let many = signal(0, &[context; 65], &[fence], &[2]);
    assert_eq!(guest.status(&many), Status::INVALID_PARAMETER);
    guest.finish();
}

/// One allocation can be mapped at any number of addresses, and each costs something.
#[test]
fn runs_of_addresses_have_a_limit() {
    const RUN: u64 = 0x10_0000;
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let (one, other) = (guest.allocation(device, 0x1000), guest.allocation(device, 0x1000));
    let queue = paging_queue(&mut guest, device).0;
    let used = |guest: &Guest| used(guest, Goods::Addresses);
    let map = |base, allocation| Map {
        queue,
        base,
        allocation,
        first_page: 0,
        pages: u64::from(allocation != 0),
        protection: 1,
    };
    let free = |base, bytes| Message::new(Command::FreeGpuAddresses).u64(8, base).u64(16, bytes);
    let is_mapped = |guest: &mut Guest, map: &Map| status_at(&guest.ask(&map.message()), 16).0 as i32 >= 0;

    let base = u64_at(&guest.ask(&reserve(0, RUN)), 0).unwrap();
    assert_ne!(base, 0);
    for at in [base, base + PAGE, base + 2 * PAGE] {
        assert!(is_mapped(&mut guest, &map(at, one)));
    }
    assert_eq!(used(&guest), 4);
    // Another in its place is one, and what goes takes only its own along.
    assert!(is_mapped(&mut guest, &map(base + PAGE, other)));
    assert_eq!(used(&guest), 4);
    assert_eq!(guest.status(&destroy_allocations(device, 0, &[one])), Status::SUCCESS);
    assert_eq!(used(&guest), 2);
    assert_eq!(guest.status(&free(base, RUN)), Status::SUCCESS);
    assert_eq!(used(&guest), 0);

    leave(&guest, Goods::Addresses, 0);
    let kept = (0..100).take_while(|_| is_mapped(&mut guest, &map(0, other))).count();
    // It has six: the four, one that took another's place before that went, and a spare one in case it cuts a run.
    assert_eq!((kept, used(&guest)), (5, 5), "only those that the process has put by");
    // Nothing is cut here, so the sixth will do.
    assert_ne!(u64_at(&guest.ask(&reserve(0, RUN)), 0), Ok(0));
    assert_eq!(u64_at(&guest.ask(&reserve(0, RUN)), 0), Ok(0));
    guest.finish();
}

/// A list of changes maps memory too, any number of times.
#[test]
fn changes_of_addresses_count_like_mappings() {
    const AT: u64 = 0x10_0000;
    const SIZE: u64 = 4 * PAGE;
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let context = guest.context(device);
    let allocation = guest.allocation(device, 0x1_0000);
    let fence = guest.fence(device).handle;
    let map = |at, bytes| [0, at, bytes, u64::from(allocation), 0, 0, 0, 0];
    let unmap = |at, bytes| [1, at, bytes, 0, 0, 0, 0, 0];
    let copy = |from, bytes, to| [2, from, bytes, to, 0, 0, 0, 0];
    let change = |guest: &mut Guest, changes: &[[u64; 8]]| {
        let status = guest.status(&update(device, context, fence, changes));
        // What was there counts until the card is through with this.
        guest.program.session.look_at_queues();
        (status, used(guest, Goods::Addresses))
    };
    let done = |runs| (Status::SUCCESS, runs);
    assert_eq!(change(&mut guest, &[map(AT, SIZE), map(AT + SIZE, SIZE)]), done(2));
    assert_eq!(change(&mut guest, &[map(AT, SIZE)]), done(2), "it's there once");
    // Of the first one the rest is still there.
    assert_eq!(change(&mut guest, &[map(AT, PAGE)]), done(3));
    assert_eq!(change(&mut guest, &[unmap(AT, PAGE)]), done(2));
    assert_eq!(change(&mut guest, &[copy(AT, 2 * SIZE, 2 * AT)]), done(3));
    assert_eq!(change(&mut guest, &[map(AT, 2 * SIZE)]), done(2), "it took the place of both");
    assert_eq!(change(&mut guest, &[unmap(2 * AT, 2 * SIZE)]), done(1));

    // What was mapped as a whole may go in pieces, from the middle too.
    assert_eq!(change(&mut guest, &[map(AT, 4 * PAGE), unmap(AT + SIZE, SIZE)]), done(1));
    assert_eq!(change(&mut guest, &[unmap(AT + PAGE, PAGE)]), done(2));
    assert_eq!(change(&mut guest, &[unmap(AT + 3 * PAGE, PAGE)]), done(2));
    assert_eq!(change(&mut guest, &[unmap(AT, PAGE)]), done(1));
    assert_eq!(change(&mut guest, &[unmap(AT + 2 * PAGE, PAGE)]), done(0));
    assert_eq!(change(&mut guest, &[map(AT, SIZE)]), done(1));

    // Nothing of a list is done if there isn't room for all of it.
    let put_by = guest.program.session.purse.reach(Goods::Addresses)
        - guest.window.left[Goods::Addresses as usize].load(Ordering::Relaxed);
    leave(&guest, Goods::Addresses, 0);
    let many: Vec<_> = (0..=put_by).map(|run| map(8 * AT + run * SIZE, SIZE)).collect();
    let calls =
        |guest: &Guest| guest.standin.calls().iter().filter(|call| **call == Call::UpdateAddresses).count();
    let before = calls(&guest);
    assert_eq!(change(&mut guest, &many), (Status::NO_MEMORY, 1));
    assert_eq!(calls(&guest), before);
    assert_eq!(guest.status(&destroy_allocations(device, 0, &[allocation])), Status::SUCCESS);
    assert_eq!(used(&guest, Goods::Addresses), 0);
    guest.finish();
}

/// Until the card gets there, all that is to be unmapped is still mapped.
#[test]
fn what_is_to_be_unmapped_counts_until_it_is() {
    const AT: u64 = 0x10_0000;
    const SIZE: u64 = 4 * PAGE;
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let allocation = guest.allocation(device, 0x1_0000);
    let (first, waits) = (guest.context(device), guest.context(device));
    let (fence, never) = (guest.fence(device).handle, guest.fence(device).handle);
    let map = |at| [0, at, SIZE, u64::from(allocation), 0, 0, 0, 0];
    let unmap = [1, AT, 2 * SIZE, 0, 0, 0, 0, 0];
    let counts = |guest: &Guest| {
        guest.program.session.look_at_queues();
        (used(guest, Goods::Addresses), used(guest, Goods::Memory))
    };
    let change = |guest: &mut Guest, context, changes: &[[u64; 8]]| {
        assert_eq!(guest.status(&update(device, context, fence, changes)), Status::SUCCESS);
    };
    let none = counts(&guest);
    change(&mut guest, first, &[map(AT), map(AT + SIZE)]);
    let two = counts(&guest);
    assert_eq!(two.0, 2);
    assert_eq!(guest.status(&wait_on_gpu(waits, &[never], &[1])), Status::SUCCESS);
    change(&mut guest, waits, &[unmap]);
    assert_eq!(counts(&guest), two);
    // Nor does mapping something else there take them away before the card gets to that.
    change(&mut guest, first, &[map(AT)]);
    change(&mut guest, waits, &[map(AT)]);
    assert_eq!(counts(&guest).0, 4);
    assert_eq!(guest.status(&signal(device, &[], &[never], &[1])), Status::SUCCESS);
    assert_eq!(counts(&guest).0, 1);
    change(&mut guest, waits, &[unmap]);
    assert_eq!(counts(&guest), none);

    // A context that is destroyed first may never do it.
    let destroy = |context| Message::new(Command::DestroyContext).u32(0, context);
    change(&mut guest, first, &[map(AT), unmap]);
    assert_eq!(guest.status(&destroy(first)), Status::SUCCESS);
    assert_eq!(counts(&guest), none, "it had only to do it");
    let never = guest.fence(device).handle;
    change(&mut guest, waits, &[map(AT), map(AT + SIZE)]);
    assert_eq!(guest.status(&wait_on_gpu(waits, &[never], &[1])), Status::SUCCESS);
    change(&mut guest, waits, &[unmap]);
    assert_eq!(guest.status(&destroy(waits)), Status::SUCCESS);
    assert_eq!(counts(&guest), two);
    let destroy = Message::new(Command::DestroyDevice).u32(0, device);
    assert_eq!(guest.status(&destroy), Status::SUCCESS);
    assert_eq!(used(&guest, Goods::Addresses), 2);
    guest.finish();
}

/// Contexts don't wait for each other. What one is still to map isn't there yet for another to unmap, and nor does it
/// go when its addresses are freed or something else is mapped there.
#[test]
fn what_is_still_to_be_mapped_goes_only_after_that() {
    const SIZE: u64 = 0x1_0000;
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let allocation = guest.allocation(device, SIZE);
    let (first, waits) = (guest.context(device), guest.context(device));
    let queue = paging_queue(&mut guest, device).0;
    let (fence, never) = (guest.fence(device).handle, guest.fence(device).handle);
    let at = u64_at(&guest.ask(&reserve(0, SIZE)), 0).unwrap();
    let map = [0, at, SIZE, u64::from(allocation), 0, 0, 0, 0];
    let unmap = [1, at, SIZE, 0, 0, 0, 0, 0];
    // Without the one that is set aside.
    let runs = |guest: &Guest| {
        guest.program.session.look_at_queues();
        used(guest, Goods::Addresses) - lock(&guest.program.session.objects).reserved.len() as u64
    };
    let change = |guest: &mut Guest, context, change| {
        assert_eq!(guest.status(&update(device, context, fence, &[change])), Status::SUCCESS);
    };
    let wait = |guest: &mut Guest, value| {
        assert_eq!(guest.status(&wait_on_gpu(waits, &[never], &[value])), Status::SUCCESS);
    };
    let go_on = |guest: &mut Guest, value| {
        assert_eq!(guest.status(&signal(device, &[], &[never], &[value])), Status::SUCCESS);
        runs(guest)
    };

    wait(&mut guest, 1);
    change(&mut guest, waits, map);
    change(&mut guest, first, unmap);
    assert_eq!(runs(&guest), 1, "it isn't there yet");
    assert_eq!(go_on(&mut guest, 1), 1, "it's there now");
    change(&mut guest, first, unmap);
    assert_eq!(runs(&guest), 0);

    wait(&mut guest, 2);
    change(&mut guest, waits, map);
    let by_the_queue = Map { queue, base: at, allocation, first_page: 0, pages: SIZE / PAGE, protection: 1 };
    assert_eq!(status_at(&guest.ask(&by_the_queue.message()), 16), Status(0x103));
    assert_eq!((runs(&guest), go_on(&mut guest, 2)), (2, 2), "nobody knows which is there");
    change(&mut guest, first, map);
    assert_eq!(runs(&guest), 1, "both were done before this was given");
    wait(&mut guest, 3);
    change(&mut guest, waits, map);
    // Nobody looks after this before the queue is given something.
    assert_eq!(guest.status(&signal(device, &[], &[never], &[3])), Status::SUCCESS);
    guest.ask(&by_the_queue.message());
    assert_eq!(runs(&guest), 1);

    // A context does its own in their order.
    wait(&mut guest, 4);
    [map, unmap, map, unmap].into_iter().for_each(|one| change(&mut guest, waits, one));
    assert_eq!(go_on(&mut guest, 4), 0);

    wait(&mut guest, 5);
    change(&mut guest, waits, map);
    let free = Message::new(Command::FreeGpuAddresses).u64(8, at).u64(16, SIZE);
    assert_eq!(guest.status(&free), Status::SUCCESS);
    assert_eq!((runs(&guest), go_on(&mut guest, 5)), (1, 1));
    change(&mut guest, first, unmap);
    assert_eq!(runs(&guest), 0);

    // The same for what a paging queue is still to map.
    guest.standin.hold_work(true);
    guest.ask(&by_the_queue.message());
    change(&mut guest, first, unmap);
    assert_eq!(runs(&guest), 1);
    guest.standin.hold_work(false);
    let is_through = |guest: &Guest| {
        let changers = lock(&guest.program.session.objects).changers();
        changers.iter().for_each(Changer::settle);
        changers.iter().all(|changer| lock(changer.backlog()).changes().next().is_none())
    };
    let until = Instant::now() + Duration::from_secs(20);
    while !is_through(&guest) {
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(runs(&guest), 1);
    change(&mut guest, first, unmap);
    assert_eq!(runs(&guest), 0);
    guest.finish();
}

/// Whoever frees addresses only once the card is through with them never has anything stay.
#[test]
fn what_is_freed_after_it_was_mapped_goes_at_once() {
    const SIZE: u64 = 0x1_0000;
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let allocation = guest.allocation(device, SIZE);
    let (context, fence) = (guest.context(device), guest.fence(device).handle);
    let ready = guest.fence(device).handle;
    let none = used(&guest, Goods::Addresses);
    for round in 1..20 {
        let at = u64_at(&guest.ask(&reserve(0, SIZE)), 0).unwrap();
        let map = [0, at, SIZE, u64::from(allocation), 0, 0, 0, 0];
        assert_eq!(guest.status(&wait_on_gpu(context, &[ready], &[round])), Status::SUCCESS);
        assert_eq!(guest.status(&update(device, context, fence, &[map])), Status::SUCCESS);
        // Nobody has seen yet that the context gets on now.
        assert_eq!(guest.status(&signal(device, &[], &[ready], &[round])), Status::SUCCESS);
        let free = Message::new(Command::FreeGpuAddresses).u64(8, at).u64(16, SIZE);
        assert_eq!(guest.status(&free), Status::SUCCESS);
        assert_eq!(used(&guest, Goods::Addresses), none);
    }
    guest.finish();
}

/// It says what is mapped.
#[test]
fn a_paging_queues_fence_is_only_for_that_to_raise() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let context = guest.context(device);
    let fence = paging_queue(&mut guest, device).1;
    let raises = [
        signal(device, &[], &[fence], &[100]),
        signal(device, &[context], &[fence], &[100]),
        // This raises it too, once the addresses are changed.
        update(device, context, fence, &[[1, 0x10_0000, PAGE, 0, 0, 0, 0, 0]]),
    ];
    for one in raises {
        assert_eq!(guest.status(&one), Status::INVALID_PARAMETER);
    }
    // Shared, it would have one more number to raise it by.
    let shared = guest.ask(&Message::new(Command::CreateSharedObject).u32(0, fence));
    assert_eq!(u32_at(&shared, 0), Ok(0));
    assert_eq!(guest.standin.calls().iter().filter(|call| **call == Call::ShareObjects).count(), 0);
    guest.finish();
}

/// The card's tables have a place for each page, whether there's memory behind it or not.
#[test]
fn long_runs_count_for_their_length() {
    const TIB: u64 = 1 << 40;
    const ZERO: u64 = 1 << 2;
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let queue = paging_queue(&mut guest, device).0;
    let before = used(&guest, Goods::Memory);
    let zeroes = |base, bytes| Map {
        queue,
        base,
        allocation: 0,
        first_page: 0,
        pages: bytes / PAGE,
        protection: ZERO,
    };
    let map = |guest: &mut Guest, map: Map| {
        let status = status_at(&guest.ask(&map.message()), 16);
        (status.0 as i32 >= 0, used(guest, Goods::Memory) - before)
    };
    assert_eq!(map(&mut guest, zeroes(TIB, TIB)), (true, 2 << 30));
    // One page of it is mapped anew, and all the others are still there.
    assert_eq!(map(&mut guest, zeroes(TIB + PAGE, PAGE)), (true, 2 << 30));
    assert_eq!(used(&guest, Goods::Addresses), 3);
    leave(&guest, Goods::Memory, 1 << 30);
    assert_eq!(map(&mut guest, zeroes(4 * TIB, TIB)), (false, 2 << 30));
    let free = Message::new(Command::FreeGpuAddresses).u64(8, TIB).u64(16, TIB);
    assert_eq!(guest.status(&free), Status::SUCCESS);
    assert_eq!(used(&guest, Goods::Memory), before);

    leave(&guest, Goods::SetAside, 3 * TIB);
    assert_ne!(u64_at(&guest.ask(&reserve(0, 2 * TIB)), 0), Ok(0));
    assert_eq!(u64_at(&guest.ask(&reserve(0, 2 * TIB)), 0), Ok(0));
    assert_eq!(used(&guest, Goods::SetAside), 2 * TIB);
    guest.finish();
}

/// What a surface in the guest's own pages leaves behind stays until the program ends, and counts until then.
#[test]
fn runs_with_nothing_behind_them_count_too() {
    let mut guest = Guest::with_memory(Vendor::Amd, 0, Some(guest_memory(0x10_0000)));
    let device = guest.device();
    let data = guest.private_data(0x2800);
    leave(&guest, Goods::Addresses, 3);
    let surface = |guest: &mut Guest| {
        let made = guest.ask(&create_allocations(device, 0, 0x20021, &[&data]));
        let handle = entry(&made, 0).handle;
        (handle, status_at(&guest.ask(&map_whole(device, handle)), 16))
    };
    let (first, status) = surface(&mut guest);
    assert_eq!(status, Status::SUCCESS);
    // Its list of three pages counts with what describes it.
    let counts = |guest: &Guest| (used(guest, Goods::Allocations), used(guest, Goods::Descriptions));
    let of_one = data.len() as u64 + 3 * 24;
    assert_eq!(counts(&guest), (1, of_one));
    assert_eq!(make_all(&mut guest, |guest| surface(guest).1), (2, Status::NO_MEMORY));
    assert_eq!(guest.status(&destroy_allocations(device, 0, &[first])), Status::SUCCESS);
    assert_eq!(used(&guest, Goods::Addresses), 3);
    // The one that couldn't be mapped is there too.
    assert_eq!(counts(&guest), (3, 3 * of_one));
    // It's there for the next one.
    assert_eq!(surface(&mut guest).1, Status::SUCCESS);
    assert_eq!(used(&guest, Goods::Addresses), 3);
    guest.finish();
}

/// Each size once, and not so many that nothing else has room.
#[test]
fn the_log_has_the_sizes_that_were_found() {
    use crate::program::sizes::MOST_SIZES;
    let mut guest = Guest::new(Vendor::Nvidia);
    let device = guest.device();
    for _ in 0..2 {
        guest.allocation(device, 0x3000);
        assert_eq!(*lock(&guest.program.session.sizes), [(Some(0x3000), 0x3000)].into());
    }
    for pages in 4..MOST_SIZES as u64 + 10 {
        guest.allocation(device, pages * 0x1000);
    }
    assert_eq!(lock(&guest.program.session.sizes).len(), MOST_SIZES);
    let said = guest.program.session.lines.load(Ordering::Relaxed) as usize;
    assert!((MOST_SIZES..MOST_SIZES + 10).contains(&said), "{said}");
    guest.finish();
}
