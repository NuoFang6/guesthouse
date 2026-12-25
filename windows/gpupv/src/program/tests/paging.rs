//! Work that comes while a paging queue still has something to do.

use super::memory::{Map, guest_memory, make_resident, paging_queue};
use super::work::{queue, submit_to_queue};
use super::*;
use crate::kernel::Call;

const PENDING: Status = Status(0x103);
const SIZE: u64 = 0x1_0000;

/// Has a paging queue map an allocation, and gives the value to wait for.
pub fn map(guest: &mut Guest, queue: u32, allocation: u32) -> u64 {
    let map = Map { queue, base: 0, allocation, first_page: 0, pages: SIZE / PAGE, protection: 1 };
    let answer = guest.ask(&map.message());
    assert_eq!(status_at(&answer, 16), PENDING);
    u64_at(&answer, 8).unwrap()
}

fn waits(guest: &Guest) -> usize {
    let is_wait = |call: &&Call| matches!(call, Call::WaitOnGpu | Call::WaitInHardwareQueue);
    guest.standin.calls().iter().filter(is_wait).count()
}

pub fn said(guest: &Guest) -> [u64; 4] {
    super::super::paging::told(&guest.program.session)
}

/// Whoever keeps only the last value still waits for all that came before.
#[test]
fn what_is_done_at_once_names_the_value_of_what_isnt() {
    const GUEST_BACKED: u32 = 0x20020;
    const NEW_RESOURCE: u32 = 0x1;
    let mut guest = Guest::with_memory(Vendor::Amd, 0, Some(guest_memory(0x10_0000)));
    let device = guest.device();
    let allocation = guest.allocation(device, SIZE);
    let data = guest.private_data(0x2800);
    let made = guest.ask(&create_allocations(device, 0, NEW_RESOURCE | GUEST_BACKED, &[&data]));
    let in_guest = entry(&made, 0).handle;
    let (queue, _, at) = paging_queue(&mut guest, device);
    let other = paging_queue(&mut guest, device).0;
    let reclaim = |queue| {
        Message::new(Command::ReclaimAllocations)
            .u32(0, device)
            .u32(4, queue)
            .u32(8, 1)
            .u32(12, 0)
            .u32(16, allocation)
    };
    assert_eq!(u64_at(&guest.ask(&reclaim(queue)), 0), Ok(0), "nothing was there to wait for");
    guest.standin.hold_paging(true);
    assert_eq!(map(&mut guest, queue, allocation), 1);
    let resident = guest.ask(&make_resident(device, queue, &[allocation]));
    assert_eq!((u64_at(&resident, 0), status_at(&resident, 16)), (Ok(2), PENDING));

    let again = guest.ask(&reclaim(queue));
    assert_eq!((u64_at(&again, 0), status_at(&again, 8)), (Ok(2), Status::SUCCESS));
    let wish = Message::new(Command::UpdateAllocationProperty).u32(0, queue).u32(4, allocation).u32(32, 0);
    let wish = guest.ask(&wish);
    assert_eq!((u64_at(&wish, 0), status_at(&wish, 8)), (Ok(2), Status::SUCCESS));
    let nothing = guest.ask(&make_resident(device, queue, &[in_guest]));
    assert_eq!((u64_at(&nothing, 0), status_at(&nothing, 16)), (Ok(2), Status::SUCCESS));
    let place = Map { queue, base: 0, allocation: in_guest, first_page: 0, pages: 1, protection: 1 };
    assert_eq!(u64_at(&guest.ask(&place.message()), 8), Ok(3), "Windows maps zeroes there");
    let second = guest.ask(&place.message());
    assert_eq!((u64_at(&second, 8), status_at(&second, 16)), (Ok(3), Status::SUCCESS));
    assert_eq!(u64_at(&guest.ask(&reclaim(other)), 0), Ok(0), "each queue has values of its own");
    assert_eq!(guest.read(at), 0);
    assert_eq!(said(&guest)[2], 4);
    guest.standin.hold_paging(false);
    guest.finish();
}

/// What a device was promised is there before its work begins, whatever its program waits for.
#[test]
fn work_waits_for_what_is_still_pending() {
    for vendor in [Vendor::Amd, Vendor::Nvidia] {
        let mut guest = Guest::new(vendor);
        let device = guest.device();
        let allocation = guest.allocation(device, SIZE);
        let context = guest.context(device);
        let (engine, work) = match vendor {
            Vendor::Amd => (context, submit(context, &empty_work())),
            Vendor::Nvidia => {
                let its = guest.allocation(device, PAGE);
                let its = queue(&mut guest, context, its).handle;
                (its, submit_to_queue(its, 1, 0x10_0000, &[]))
            }
        };
        let queues = [(); 2].map(|()| paging_queue(&mut guest, device));
        assert_eq!(guest.status(&work), Status::SUCCESS);
        assert!(guest.standin.is_through(engine));
        assert_eq!(waits(&guest), 0, "there was nothing to wait for");

        guest.standin.hold_paging(true);
        for (paging, ..) in queues {
            map(&mut guest, paging, allocation);
        }
        assert_eq!(guest.status(&work), Status::SUCCESS);
        assert_eq!(guest.status(&work), Status::SUCCESS);
        assert!(!guest.standin.is_through(engine), "{vendor:?}: it began before its memory was there");
        assert_eq!(waits(&guest), 1, "once for both queues, and not again for the same");
        assert_eq!(said(&guest)[..2], [3, 1]);
        guest.standin.hold_paging(false);
        assert!(guest.standin.is_through(engine));
        assert!(queues.iter().all(|&(.., at)| guest.read(at) == 1));
        guest.finish();
    }
}

/// A program that asks for the wait itself gets no second one, and other devices' changes hold nobody up.
#[test]
fn nobody_waits_twice_or_for_others() {
    let mut guest = Guest::new(Vendor::Amd);
    let (device, other) = (guest.device(), guest.device());
    let (context, others) = (guest.context(device), guest.context(other));
    let allocation = guest.allocation(device, SIZE);
    let (paging, fence, _) = paging_queue(&mut guest, device);
    guest.standin.hold_paging(true);
    let value = map(&mut guest, paging, allocation);
    assert_eq!(guest.status(&submit(others, &empty_work())), Status::SUCCESS);
    assert!(guest.standin.is_through(others));
    assert_eq!(guest.status(&wait_on_gpu(context, &[fence], &[value])), Status::SUCCESS);
    assert_eq!(guest.status(&submit(context, &empty_work())), Status::SUCCESS);
    assert_eq!((waits(&guest), said(&guest)[1]), (1, 0), "only its own");
    // One more change, and a wait for the first alone.
    map(&mut guest, paging, allocation);
    assert_eq!(guest.status(&wait_on_gpu(context, &[fence], &[value])), Status::SUCCESS);
    assert_eq!(guest.status(&submit(context, &empty_work())), Status::SUCCESS);
    assert_eq!((waits(&guest), said(&guest)[1]), (3, 1));
    guest.standin.hold_paging(false);
    assert!(guest.standin.is_through(context));
    // If Windows refuses the wait, the work is passed on now.
    guest.standin.hold_paging(true);
    map(&mut guest, paging, allocation);
    guest.standin.fail_next(Call::WaitOnGpu, Status::INVALID_PARAMETER);
    assert_eq!(guest.status(&submit(context, &empty_work())), Status::SUCCESS);
    guest.standin.hold_paging(false);
    guest.finish();
}

/// A mapping's value counts, whatever the status says. One that is done has the value 0, or one that is reached.
#[test]
fn a_mapping_is_waited_for_also_if_windows_says_done() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let context = guest.context(device);
    let allocation = guest.allocation(device, SIZE);
    let paging = paging_queue(&mut guest, device).0;
    guest.standin.say_mapped();
    guest.standin.hold_paging(true);
    let ask = Map { queue: paging, base: 0, allocation, first_page: 0, pages: 1, protection: 1 };
    let answer = guest.ask(&ask.message());
    assert_eq!((u64_at(&answer, 8), status_at(&answer, 16)), (Ok(1), Status::SUCCESS), "as Windows said it");
    {
        let objects = lock(&guest.program.session.objects);
        let queue = &objects.paging_queues[&paging];
        assert!(!queue.is_through());
        assert_eq!(lock(&queue.backlog).changes().count(), 1, "its memory isn't there yet");
    }
    assert_eq!(guest.status(&submit(context, &empty_work())), Status::SUCCESS);
    assert_eq!((waits(&guest), said(&guest)[1]), (1, 1));
    assert!(!guest.standin.is_through(context));
    guest.standin.hold_paging(false);
    assert!(guest.standin.is_through(context));
    guest.finish();
}

/// The next work gets the wait once there is room.
#[test]
fn work_is_passed_on_if_there_is_no_room_for_our_wait() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let context = guest.context(device);
    let allocation = guest.allocation(device, SIZE);
    let paging = paging_queue(&mut guest, device).0;
    guest.standin.hold_paging(true);
    map(&mut guest, paging, allocation);
    let work = submit(context, &empty_work());
    let room = 1024 + work.bytes.len() as u64;
    guest.window.left[Goods::Queued as usize].store(room, Ordering::Relaxed);
    assert_eq!(guest.status(&work), Status::SUCCESS);
    assert_eq!((waits(&guest), said(&guest)[1]), (0, 1));
    assert_eq!(guest.standin.submitted().len(), 1);
    guest.window.left[Goods::Queued as usize].store(1 << 20, Ordering::Relaxed);
    assert_eq!(guest.status(&work), Status::SUCCESS);
    assert_eq!((waits(&guest), said(&guest)[1]), (1, 2), "it isn't taken for waited for");
    guest.standin.hold_paging(false);
    guest.finish();
}

/// If a wait of ours is what hangs, the log says so, once.
#[test]
fn a_wait_of_ours_that_does_not_end_is_told() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let context = guest.context(device);
    let allocation = guest.allocation(device, SIZE);
    let paging = paging_queue(&mut guest, device).0;
    let is_told = |guest: &Guest| {
        for _ in 0..2 {
            assert!(guest.program.health().look());
            std::thread::sleep(Duration::from_millis(30));
        }
        assert!(guest.program.health().look());
        lock(&lock(&guest.program.session.objects).paging_queues[&paging].told).is_slow()
    };
    guest.standin.hold_paging(true);
    map(&mut guest, paging, allocation);
    assert!(!is_told(&guest), "nobody waits for it");
    assert_eq!(guest.status(&submit(context, &empty_work())), Status::SUCCESS);
    assert!(is_told(&guest));
    guest.standin.hold_paging(false);
    guest.finish();
}

/// The queue goes while work waits for it, and a device with all that is on it.
#[test]
fn a_paging_queue_may_go_while_work_waits_for_it() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let context = guest.context(device);
    let allocation = guest.allocation(device, SIZE);
    let first = paging_queue(&mut guest, device).0;
    guest.standin.hold_paging(true);
    map(&mut guest, first, allocation);
    assert_eq!(guest.status(&submit(context, &empty_work())), Status::SUCCESS);
    let standin = Arc::clone(&guest.standin);
    let later = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(20));
        standin.hold_paging(false);
    });
    assert_eq!(guest.status(&Message::new(Command::DestroyPagingQueue).u32(0, first)), Status::SUCCESS);
    later.join().unwrap();
    assert!(guest.standin.is_through(context), "it had its moment");
    // Nothing is left of the first, so its values mean nothing for the next.
    let next = paging_queue(&mut guest, device).0;
    guest.standin.hold_paging(true);
    assert_eq!(map(&mut guest, next, allocation), 1);
    assert_eq!(guest.status(&submit(context, &empty_work())), Status::SUCCESS);
    assert!(!guest.standin.is_through(context));
    assert_eq!(guest.status(&Message::new(Command::DestroyDevice).u32(0, device)), Status::SUCCESS);
    guest.standin.hold_paging(false);
    guest.finish();
}

/// One that never gets done holds nobody up for long. The work that waits for it is lost, and only that context's.
#[test]
fn a_paging_queue_that_never_gets_done_can_be_destroyed() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let (waiting, idle) = (guest.context(device), guest.context(device));
    let allocation = guest.allocation(device, SIZE);
    let stuck = paging_queue(&mut guest, device).0;
    guest.standin.hold_paging(true);
    map(&mut guest, stuck, allocation);
    assert_eq!(guest.status(&submit(waiting, &empty_work())), Status::SUCCESS);
    let begun = Instant::now();
    assert_eq!(guest.status(&Message::new(Command::DestroyPagingQueue).u32(0, stuck)), Status::SUCCESS);
    assert!(begun.elapsed() < Duration::from_secs(5), "it isn't waited for any longer");
    assert_eq!(waits(&guest), 1);
    // Nothing is left of it that later work could wait for.
    for context in [idle, waiting] {
        assert_eq!(guest.status(&submit(context, &empty_work())), Status::SUCCESS);
    }
    assert_eq!(waits(&guest), 1);
    assert!(guest.standin.is_through(idle) && !guest.standin.is_through(waiting));
    for context in [waiting, idle] {
        assert_eq!(guest.status(&Message::new(Command::DestroyContext).u32(0, context)), Status::SUCCESS);
    }
    guest.finish();
}
