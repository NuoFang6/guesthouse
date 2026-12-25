use super::*;
use crate::kernel::Call;
use crate::picture::Gpu;
use crate::standin::ITS_WORK_HANGS;
use crate::waits::Event;
use std::os::windows::io::{AsHandle, AsRawHandle};
use windows_sys::Win32::System::Threading::WaitForSingleObject;

/// A guest's Windows has numbers of its own for allocations, which no message has.
const GUESTS: u32 = 0x4000_07C0;

/// The private data for a hardware queue, as long as NVIDIA's, with a ring of so many bytes at an address, and the
/// guest's number of the allocation that has it.
fn queue_data(address: u64, bytes: u32, named: u32) -> Vec<u8> {
    let mut data = vec![0; 180];
    data[..4].copy_from_slice(b"ADVN");
    set_u32(&mut data, 4, 0x10000);
    set_u32(&mut data, 8, 180);
    data[0x18..0x20].copy_from_slice(&address.to_le_bytes());
    set_u32(&mut data, 0x20, bytes);
    set_u32(&mut data, 0x24, named);
    data
}

fn mapped(guest: &mut Guest, device: u32, allocation: u32) -> u64 {
    let address = u64_at(&guest.ask(&super::memory::map_whole(device, allocation)), 0).unwrap();
    assert_ne!(address, 0);
    address
}

/// With a ring at the start of this allocation.
fn data_with_ring(guest: &mut Guest, context: u32, allocation: u32) -> Vec<u8> {
    let device = lock(&guest.program.session.objects).contexts[&context].device.handle;
    queue_data(mapped(guest, device, allocation), 0x1000, GUESTS)
}

fn create_queue(context: u32, private: &[u8]) -> Message {
    let size = private.len() as u32;
    Message::new(Command::CreateHardwareQueue).u32(32, context).u32(36, 0).u32(40, size).then(private)
}

pub struct Queue {
    pub handle: u32,
    fence: u32,
    at: u64,
}

pub fn queue(guest: &mut Guest, context: u32, allocation: u32) -> Queue {
    let data = data_with_ring(guest, context, allocation);
    let answer = guest.ask(&create_queue(context, &data));
    assert_eq!(status_at(&answer, 0x18), Status::SUCCESS);
    assert_eq!(u32_at(&answer, 0x48), Ok(0x600D), "the driver's own answer comes along");
    assert_eq!(guest.standin.queue_named(), allocation, "the host's own number");
    assert_eq!(u32_at(&answer, 0x68), Ok(GUESTS), "the guest doesn't see that");
    let number = |at| u32_at(&answer, at).unwrap();
    Queue { handle: number(0x1C), fence: number(0x20), at: u64_at(&answer, 0x28).unwrap() }
}

pub fn submit_to_queue(queue: u32, fence_value: u64, commands: u64, private: &[u8]) -> Message {
    Message::new(Command::SubmitToHardwareQueue)
        .u32(0, queue)
        .u64(8, fence_value)
        .u64(16, commands)
        .u32(24, 0x100)
        .u32(28, private.len() as u32)
        .u64(48, 0)
        .then(private)
}

#[test]
fn work_runs_and_its_fence_tells() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let context = guest.context(device);
    let fence = guest.fence(device);
    assert_eq!(guest.read(fence.at), 0);
    guest.standin.hold_work(true);
    assert_eq!(guest.status(&submit(context, &empty_work())), Status::SUCCESS);
    assert_eq!(guest.status(&signal(0, &[context], &[fence.handle], &[7])), Status::SUCCESS);
    assert_eq!(guest.status(&wait_on_cpu(device, &[fence.handle], &[7], 0xAB)), Status::SUCCESS);
    assert_eq!(guest.read(fence.at), 0);
    assert!(guest.notices.recv_timeout(Duration::from_millis(50)).is_err(), "it isn't done");
    guest.standin.hold_work(false);
    assert_eq!(guest.heard(), Notice::WakeEvent { event: 0xAB, release: 1 });
    assert_eq!(guest.read(fence.at), 7);
    let submitted = guest.standin.submitted();
    assert_eq!((submitted.len(), submitted[0].queue), (1, context));
    assert_eq!(submitted[0].private_data, empty_work());
    guest.finish();
}

#[test]
fn a_context_waits_for_a_fence_that_the_processor_raises() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let context = guest.context(device);
    let (first, second) = (guest.fence(device), guest.fence(device));
    assert_eq!(guest.status(&wait_on_gpu(context, &[first.handle], &[3])), Status::SUCCESS);
    assert_eq!(guest.status(&signal(0, &[context], &[second.handle], &[1])), Status::SUCCESS);
    assert_eq!(guest.read(second.at), 0);
    assert_eq!(guest.status(&signal(device, &[], &[first.handle], &[3])), Status::SUCCESS);
    assert_eq!(guest.status(&wait_on_cpu(device, &[second.handle], &[1], 5)), Status::SUCCESS);
    guest.heard();
    assert_eq!((guest.read(first.at), guest.read(second.at)), (3, 1));
    guest.finish();
}

/// The older kinds have one value for all where a fence has a list, so the two can't be mixed in one
/// message.
#[test]
fn the_older_kinds_have_no_values_of_their_own() {
    const SEMAPHORE: u32 = 2;
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let context = guest.context(device);
    let answer = guest.ask(&create_sync_object(device, SEMAPHORE, 0, 5));
    let semaphore = u32_at(&answer, 0).unwrap();
    let fence = guest.fence(device);
    assert_eq!(guest.status(&wait_on_gpu(context, &[semaphore], &[0xDEAD])), Status::SUCCESS);
    assert_eq!(guest.status(&signal(0, &[context], &[fence.handle], &[1])), Status::SUCCESS);
    assert_eq!(guest.read(fence.at), 0, "nobody passed the semaphore on");
    let other = guest.context(device);
    assert_eq!(guest.status(&signal(0, &[other], &[semaphore], &[])), Status::SUCCESS);
    guest.status(&wait_on_cpu(device, &[fence.handle], &[1], 5));
    guest.heard();
    for mixed in [
        signal(0, &[context], &[semaphore, fence.handle], &[1, 1]),
        wait_on_gpu(context, &[semaphore, fence.handle], &[1, 1]),
        wait_on_cpu(device, &[semaphore], &[1], 1),
    ] {
        assert_eq!(guest.status(&mixed), Status::INVALID_PARAMETER);
    }
    // A fence without its value.
    assert_eq!(guest.status(&signal(0, &[context], &[fence.handle], &[])), Status::INVALID_PARAMETER);
    guest.finish();
}

/// Such an object wakes an event of the guest's, which isn't passed on to Windows.
#[test]
fn an_object_that_wakes_an_event_does_so_each_time() {
    const NOTIFICATION: u32 = 4;
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let context = guest.context(device);
    let answer = guest.ask(&create_sync_object(device, NOTIFICATION, 0, 0xFFFF_8000_DEAD_BEEF));
    let object = u32_at(&answer, 0).unwrap();
    assert_ne!(object, 0);
    let rung = |guest: &Guest| guest.rung.recv_timeout(Duration::from_secs(20));
    assert_eq!((u64_at(&answer, 8), u64_at(&answer, 16)), (Ok(0), Ok(0)), "it has no value to look at");
    // Not before the work is done, and with or without a value.
    guest.standin.hold_work(true);
    guest.status(&submit(context, &empty_work()));
    assert_eq!(guest.status(&signal(0, &[context], &[object], &[])), Status::SUCCESS);
    assert!(guest.rung.recv_timeout(Duration::from_millis(50)).is_err());
    guest.standin.hold_work(false);
    assert_eq!(rung(&guest), Ok(object));
    for _ in 0..20 {
        assert_eq!(guest.status(&signal(0, &[context], &[object], &[7])), Status::SUCCESS);
        assert_eq!(rung(&guest), Ok(object));
    }
    // Windows refuses these too: the processor's signal, a wait, and one with flags, so also a shared one.
    for message in [
        signal(device, &[], &[object], &[1]),
        wait_on_gpu(context, &[object], &[1]),
        wait_on_cpu(device, &[object], &[1], 1),
    ] {
        assert_eq!(guest.status(&message), Status::INVALID_PARAMETER);
    }
    for flags in [0x1, 0x3, 0x80] {
        let answer = guest.ask(&create_sync_object(device, NOTIFICATION, flags, 1));
        assert_eq!(u32_at(&answer, 0), Ok(0), "{flags:#x}");
    }
    // What it was signaled for is heard before the answer that it's gone, and nothing after.
    guest.status(&signal(0, &[context], &[object], &[]));
    let destroy = Message::new(Command::DestroySyncObject).u32(0, object);
    assert_eq!(guest.status(&destroy), Status::SUCCESS);
    assert_eq!(guest.rung.try_recv(), Ok(object));
    assert_eq!(guest.status(&signal(0, &[context], &[object], &[])), Status::INVALID_PARAMETER);
    assert!(guest.rung.recv_timeout(Duration::from_millis(50)).is_err());
    guest.finish();
}

/// Once the guest was told that the object is gone, its event isn't set any more.
#[test]
fn an_object_that_windows_does_not_destroy_wakes_nobody_any_more() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let context = guest.context(device);
    let object = u32_at(&guest.ask(&create_sync_object(device, 4, 0, 1)), 0).unwrap();
    // This signal comes while the object is there for the guest, and Windows gets to it only after that.
    guest.standin.hold_work(true);
    guest.status(&submit(context, &empty_work()));
    assert_eq!(guest.status(&signal(0, &[context], &[object], &[])), Status::SUCCESS);
    guest.standin.fail_next(Call::DestroySyncObject, Status::INVALID_PARAMETER);
    let destroy = Message::new(Command::DestroySyncObject).u32(0, object);
    assert_eq!(guest.status(&destroy), Status::SUCCESS);
    let used = |guest: &Guest| guest.program.session.purse.used(Goods::Fences);
    assert_ne!(used(&guest), 0, "it's still there, so it counts");
    guest.standin.hold_work(false);
    // The context gets to this one after the other.
    let wakes = guest.fence(device);
    guest.status(&signal(0, &[context], &[wakes.handle], &[1]));
    guest.status(&wait_on_cpu(device, &[wakes.handle], &[1], 9));
    assert_eq!(guest.heard(), Notice::WakeEvent { event: 9, release: 1 });
    assert!(guest.rung.recv_timeout(Duration::from_millis(50)).is_err());
    assert_eq!(guest.status(&Message::new(Command::DestroyDevice).u32(0, device)), Status::SUCCESS);
    assert_eq!(used(&guest), 0);
    guest.finish();
}

/// Not with the stand-in but with Windows itself, on its renderer in software: what the stand-in goes by.
#[test]
fn windows_sets_the_event_of_such_an_object_each_time() {
    use crate::driver::{NewContext, Until};
    use crate::waits::{Bell, Waits};
    let (driver, adapter) = crate::driver::software::software();
    let device = driver.create_device(adapter, 0).unwrap();
    let new = NewContext { device, node: 0, engines: 0, flags: 0, client: 0, private_data: Vec::new() };
    let (context, _) = driver.create_context(new).unwrap();
    let (told, heard) = mpsc::channel();
    let told = Mutex::new(told);
    let bell = Bell::new(&Waits::default(), move || lock(&told).send(()).unwrap()).unwrap();
    let object =
        driver.create_notification(device, std::os::windows::io::AsHandle::as_handle(&bell)).unwrap();
    for _ in 0..20 {
        driver.signal_from_gpu(&[context], &[object], Until::All(0), 0).unwrap();
        assert_eq!(heard.recv_timeout(Duration::from_secs(20)), Ok(()));
    }
    assert_eq!(driver.signal_from_cpu(device, &[object], &[1], 0), Err(Status::INVALID_PARAMETER));
    assert_eq!(driver.wait_on_gpu(context, &[object], Until::All(0)), Err(Status::INVALID_PARAMETER));
    for flags in [0x1, 0x3, 0x80] {
        assert!(driver.create_sync_object(device, 4, flags, 0).is_err(), "{flags:#x}");
    }
    driver.destroy_sync_object(object).unwrap();
    assert!(heard.try_recv().is_err());
    driver.destroy_context(context).unwrap();
    driver.destroy_device(device).unwrap();
    driver.close_adapter(adapter);
}

/// As the guest's kernel makes one for its screen. NVIDIA's driver doesn't make it as it was asked for.
#[test]
fn a_context_without_data_signals_and_waits() {
    for vendor in [Vendor::Amd, Vendor::Nvidia] {
        let mut guest = Guest::new(vendor);
        let device = guest.device();
        const FOR_A_SCREEN: u32 = 2;
        let context = guest.ask(&create_context(device, &[]).u32(20, FOR_A_SCREEN));
        let context = u32_at(&context, 24).unwrap();
        assert_ne!(context, 0, "{vendor:?}");
        let fence = guest.fence(device);
        assert_eq!(guest.status(&signal(0, &[context], &[fence.handle], &[1])), Status::SUCCESS);
        assert_eq!(guest.status(&wait_on_cpu(device, &[fence.handle], &[1], 3)), Status::SUCCESS);
        assert_eq!(guest.heard(), Notice::WakeEvent { event: 3, release: 1 });
        guest.finish();
    }
}

#[test]
fn a_frame_and_an_event_are_told_when_the_context_gets_there() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let context = guest.context(device);
    guest.standin.hold_work(true);
    guest.status(&submit(context, &empty_work()));
    let token = Message::new(Command::PresentToken).u32(0, context).u64(8, 1).u64(16, 2).u64(24, 3);
    assert_eq!(guest.status(&token), Status::SUCCESS);
    let event =
        Message::new(Command::SignalSyncObject).u32(4, 2).u32(8, 1).u64(24, 0xEE).then_u32(&[context]);
    assert_eq!(guest.status(&event), Status::SUCCESS);
    assert!(guest.notices.recv_timeout(Duration::from_millis(50)).is_err());
    guest.standin.hold_work(false);
    let mut heard = [guest.heard(), guest.heard()];
    // Two waits may end in either order.
    heard.sort_by_key(|notice| matches!(notice, Notice::WakeEvent { .. }));
    let expected = [Notice::PresentDone { token: [1, 2, 3] }, Notice::WakeEvent { event: 0xEE, release: 0 }];
    assert_eq!(heard, expected);
    guest.finish();
}

#[test]
fn the_picture_learns_when_a_queue_is_through() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let context = guest.context(device);
    let session = Arc::clone(&guest.program.session);
    guest.standin.hold_work(true);
    guest.status(&submit(context, &empty_work()));
    let first = session.point_after(context).unwrap();
    let second = session.point_after(context).unwrap();
    assert_eq!((first.fence, first.value, second.value), (second.fence, 1, 2));
    let event = Event::new().unwrap();
    session.wake_at(&second, event.as_handle()).unwrap();
    // SAFETY: an open event.
    let is_set = |time| unsafe { WaitForSingleObject(event.as_handle().as_raw_handle(), time) == 0 };
    assert!(!is_set(50));
    guest.standin.hold_work(false);
    assert!(is_set(20_000));
    assert!(session.point_after(device).is_err());
    let gone = Message::new(Command::DestroyContext).u32(0, context);
    assert_eq!(guest.status(&gone), Status::SUCCESS);
    assert!(session.wake_at(&second, event.as_handle()).is_err());
    drop(session);
    guest.finish();
}

/// Queues are made and destroyed many times, and some stay.
#[test]
fn what_fills_up_a_page_for_a_queue_goes_with_it() {
    let mut guest = Guest::new(Vendor::Nvidia);
    let device = guest.device();
    let context = guest.context(device);
    let allocation = guest.allocation(device, 0x1000);
    // The allocation took a paging queue of ours, to ask how long it is.
    let earlier = guest.standin.calls().len();
    let before = guest.standin.left().len();
    let (mut paging, mut hardware) = (Vec::new(), Vec::new());
    let mut most = 0;
    for round in 0..60 {
        let make = Message::new(Command::CreatePagingQueue).u32(0, device).u32(4, 0);
        paging.push(u32_at(&guest.ask(&make), 0).unwrap());
        hardware.push(queue(&mut guest, context, allocation).handle);
        assert_ne!(paging.last(), Some(&0));
        most = most.max(guest.standin.left().len());
        // Two of each kind stay, and it's another one that goes each time.
        for (queues, command) in
            [(&mut paging, Command::DestroyPagingQueue), (&mut hardware, Command::DestroyHardwareQueue)]
        {
            if queues.len() > 2 {
                let gone = queues.remove(round * 7 % 3);
                assert_eq!(guest.status(&Message::new(command).u32(0, gone)), Status::SUCCESS);
            }
        }
    }
    assert!(most < before + 6 * 140, "there were {most} objects");
    for (queues, command) in
        [(paging, Command::DestroyPagingQueue), (hardware, Command::DestroyHardwareQueue)]
    {
        for gone in queues {
            assert_eq!(guest.status(&Message::new(command).u32(0, gone)), Status::SUCCESS);
        }
    }
    assert_eq!(guest.standin.left().len(), before, "nothing of them stays with the device");
    let calls = guest.standin.calls();
    let tries = calls[earlier..]
        .iter()
        .filter(|call| matches!(call, Call::CreatePagingQueue | Call::CreateHardwareQueue));
    assert_eq!(tries.count(), 120, "each was right the first time");
    guest.finish();
}

#[test]
fn a_hardware_queue_has_a_fence_at_the_start_of_a_page() {
    let mut guest = Guest::new(Vendor::Nvidia);
    let device = guest.device();
    let context = guest.context(device);
    let allocation = guest.allocation(device, 0x1000);
    let queues: Vec<Queue> = (0..6).map(|_| queue(&mut guest, context, allocation)).collect();
    let tries = guest.standin.calls().iter().filter(|call| **call == Call::CreateHardwareQueue).count();
    assert_eq!(tries, 6, "each was right the first time");
    let one = &queues[2];
    assert_eq!(guest.status(&submit_to_queue(one.handle, 4, 0x1000, b"abcd")), Status::SUCCESS);
    assert_eq!(guest.status(&wait_on_cpu(device, &[one.fence], &[4], 9)), Status::SUCCESS);
    guest.heard();
    assert_eq!(guest.read(one.at), 4);
    let submitted = guest.standin.submitted();
    assert_eq!((submitted[0].queue, submitted[0].commands, submitted[0].length), (one.handle, 0x1000, 0x100));

    let fence = guest.fence(device);
    assert_eq!(guest.status(&wait_on_gpu(one.handle, &[fence.handle], &[1])), Status::SUCCESS);
    assert_eq!(guest.status(&signal(0, &[queues[0].handle], &[fence.handle], &[1])), Status::SUCCESS);
    assert_eq!(guest.status(&submit_to_queue(one.handle, 5, 0x1000, &[])), Status::SUCCESS);
    let gone = Message::new(Command::DestroyHardwareQueue).u32(0, queues[1].handle);
    assert_eq!(guest.status(&gone), Status::SUCCESS);
    // The others are still there when their context goes.
    assert_eq!(guest.status(&Message::new(Command::DestroyContext).u32(0, context)), Status::SUCCESS);
    guest.finish();
}

/// The time limit stays on.
/// A guest's Windows names the screen's surfaces that work writes. On the host they are none, so Windows isn't told.
#[test]
fn a_queues_work_may_name_surfaces_of_a_screen() {
    let mut guest = Guest::new(Vendor::Nvidia);
    let (device, other) = (guest.device(), guest.device());
    let context = guest.context(device);
    let ring = guest.allocation(device, 0x10000);
    let queue = queue(&mut guest, context, ring);
    let (surface, anothers) = (guest.allocation(device, 0x10000), guest.allocation(other, 0x10000));
    let naming = |surfaces: &[u32]| {
        let work = Message::new(Command::SubmitToHardwareQueue).u32(0, queue.handle).u64(8, 1);
        let work = work.u64(16, 0x1000).u32(24, 0x100).u32(28, 4).u32(40, surfaces.len() as u32).u64(48, 0);
        work.then_u32(surfaces).then(b"abcd")
    };
    for (surfaces, status) in [
        (&[anothers][..], Status::INVALID_PARAMETER),
        (&[surface, 0x1234], Status::INVALID_PARAMETER),
        (&[surface; 17], Status::INVALID_PARAMETER),
    ] {
        assert_eq!(guest.status(&naming(surfaces)), status, "{surfaces:x?}");
    }
    assert_eq!(guest.standin.submitted().len(), 0);
    assert_eq!(guest.status(&naming(&[surface; 16])), Status::SUCCESS);
    assert_eq!(guest.standin.submitted()[0].private_data, b"abcd");
    guest.finish();
}

#[test]
fn the_driver_hears_which_signals_leave_a_hardware_queue_out() {
    const FLAGS: usize = 0x24;
    let mut guest = Guest::new(Vendor::Nvidia);
    let device = guest.device();
    let context = guest.context(device);
    let allocation = guest.allocation(device, 0x1000);
    let data = data_with_ring(&mut guest, context, allocation);
    let mut make = |flags| {
        let answer = guest.ask(&create_queue(context, &data).u32(FLAGS, flags));
        (status_at(&answer, 0x18), guest.standin.queue_flags())
    };
    for (asked, told) in [(0x6, 0x6), (0, 0), (0x7, 0x6), (0x1, 0), (0x2, 0x2), (0x4, 0x4)] {
        assert_eq!(make(asked), (Status::SUCCESS, told), "{asked:#x}");
    }
    for flags in [0x8, 0x10, 0x20, 0x40, 0x80, 1 << 31, 0xE] {
        assert_eq!(make(flags), (Status::NOT_SUPPORTED, 0x4), "{flags:#x}");
    }
    guest.finish();
}

#[test]
fn a_hardware_queue_is_refused_on_amd_and_without_its_ring() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let context = guest.context(device);
    let allocation = guest.allocation(device, 0x1000);
    let data = data_with_ring(&mut guest, context, allocation);
    let answer = guest.ask(&create_queue(context, &data));
    assert_eq!((status_at(&answer, 0x18), u32_at(&answer, 0x1C)), (Status::NOT_SUPPORTED, Ok(0)));
    assert!(!guest.standin.calls().contains(&Call::CreateHardwareQueue));
    guest.finish();

    let mut guest = Guest::new(Vendor::Nvidia);
    let device = guest.device();
    let context = guest.context(device);
    let (allocation, others) = (guest.allocation(device, 0x2000), guest.device());
    let others = guest.allocation(others, 0x2000);
    let at = mapped(&mut guest, device, allocation);
    let elsewhere = {
        let device = lock(&guest.program.session.objects).allocations[&others].device;
        mapped(&mut guest, device, others)
    };
    let refused = |guest: &mut Guest, data: &[u8]| {
        let answer = guest.ask(&create_queue(context, data));
        assert_eq!(status_at(&answer, 0x18), Status::NOT_SUPPORTED);
        assert!(!guest.standin.calls().contains(&Call::CreateHardwareQueue));
    };
    // It's the address that counts, and never the guest's number, even if that is one of ours.
    refused(&mut guest, &queue_data(0, 0x1000, allocation));
    refused(&mut guest, &queue_data(at, 0, allocation));
    refused(&mut guest, &queue_data(at, 0x1000, 0));
    refused(&mut guest, &queue_data(at + 0x100_0000, 0x1000, allocation));
    refused(&mut guest, &queue_data(u64::MAX, 0x1000, allocation));
    refused(&mut guest, &queue_data(elsewhere, 0x1000, allocation));
    // All of the ring has to be in there.
    refused(&mut guest, &queue_data(at + 0x1000, 0x1001, GUESTS));
    // Where data of another length names it isn't known.
    refused(&mut guest, &[0x99, 0, 0, 0, 0, 0, 0, 0]);
    // The end of it will do.
    let answer = guest.ask(&create_queue(context, &queue_data(at + 0x1000, 0x1000, others)));
    assert_eq!(status_at(&answer, 0x18), Status::SUCCESS);
    assert_eq!((guest.standin.queue_named(), u32_at(&answer, 0x68)), (allocation, Ok(others)));
    guest.finish();
}

/// A ring is found by where its allocation is now, in what is left of a run too.
#[test]
fn a_ring_is_found_after_something_else_was_mapped_beside_it() {
    let mut guest = Guest::new(Vendor::Nvidia);
    let device = guest.device();
    let context = guest.context(device);
    let (first, second) = (guest.allocation(device, 0x3000), guest.allocation(device, 0x1000));
    let at = mapped(&mut guest, device, first);
    let over = super::memory::Map {
        queue: 0,
        base: at + 0x1000,
        allocation: second,
        first_page: 0,
        pages: 1,
        protection: 1,
    };
    assert_eq!(u64_at(&guest.ask(&over.message().u32(0x68, device)), 0), Ok(at + 0x1000));
    for (address, its) in [(at, first), (at + 0x1000, second), (at + 0x2000, first)] {
        let answer = guest.ask(&create_queue(context, &queue_data(address, 0x1000, GUESTS)));
        assert_eq!((status_at(&answer, 0x18), guest.standin.queue_named()), (Status::SUCCESS, its));
    }
    let answer = guest.ask(&create_queue(context, &queue_data(at, 0x2000, GUESTS)));
    assert_eq!(status_at(&answer, 0x18), Status::NOT_SUPPORTED, "it's in two allocations");
    guest.finish();
}

#[test]
fn a_hardware_queue_is_refused_once_the_memory_of_its_ring_is_gone() {
    let mut guest = Guest::new(Vendor::Nvidia);
    let device = guest.device();
    let context = guest.context(device);
    let allocation = guest.allocation(device, 0x1000);
    let data = data_with_ring(&mut guest, context, allocation);
    assert_eq!(guest.status(&destroy_allocations(device, 0, &[allocation])), Status::SUCCESS);
    let answer = guest.ask(&create_queue(context, &data));
    assert_eq!(status_at(&answer, 0x18), Status::NOT_SUPPORTED);
    guest.finish();
}

/// Its number is one of ours.
#[test]
fn a_hardware_queue_is_refused_with_an_allocation_in_the_guests_memory() {
    use guesthouse_messages::standard::StandardSurface;
    const GUEST_BACKED: u32 = 0x20020;
    let mut guest = Guest::with_memory(Vendor::Nvidia, 0, Some(super::memory::guest_memory(0x10_0000)));
    let device = guest.device();
    let context = guest.context(device);
    let surface =
        StandardSurface { kind: 3, width: 64, height: 64, format: 0, pitch: 256, refresh: (0, 0), source: 0 };
    let data = surface.record_data();
    let answer =
        guest.ask(&create_allocations(device, 0, super::picture::NEW_RESOURCE | GUEST_BACKED, &[&data]));
    let Entry { handle, .. } = entry(&answer, 0);
    assert_ne!(handle, 0);
    let data = data_with_ring(&mut guest, context, handle);
    let answer = guest.ask(&create_queue(context, &data));
    assert_eq!(status_at(&answer, 0x18), Status::NOT_SUPPORTED);
    assert!(!guest.standin.calls().contains(&Call::CreateHardwareQueue));
    guest.finish();
}

/// The first runs on a card only look at what the guest's driver would have there.
#[test]
fn while_work_is_held_back_nvidias_driver_gets_no_queue_and_no_shared_primary() {
    let mut guest = Guest::made(Vendor::Nvidia, 0x40, None, Limits { hold_work: true });
    let device = guest.device();
    let context = guest.context(device);
    let allocation = guest.allocation(device, 0x1000);
    let data = data_with_ring(&mut guest, context, allocation);
    let answer = guest.ask(&create_queue(context, &data));
    assert_eq!((status_at(&answer, 0x18), u32_at(&answer, 0x1C)), (Status::NOT_SUPPORTED, Ok(0)));
    assert!(!guest.standin.calls().contains(&Call::CreateHardwareQueue));
    let said = lock(&guest.program.session.odd).clone();
    for line in [
        "the allocation of a hardware queue's ring has another number in the guest",
        "a hardware queue was refused, as work is held back",
    ] {
        assert!(said.contains(line), "{said:?}");
    }
    let ask = |kind: u32| {
        let ask = Message::new(Command::DescribeStandardAllocation).u32(0, kind).u32(4, 1024).u32(8, 0);
        ask.u32(16, 640).u32(20, 480).u32(24, 21).u32(28, 60).u32(32, 1).u32(36, 0)
    };
    assert_ne!(guest.status(&ask(1)), Status::SUCCESS);
    assert_eq!(guest.status(&ask(3)), Status::SUCCESS, "the driver never sees that one");
    guest.finish();
}

#[test]
fn the_time_limit_of_the_card_stays_on() {
    let mut guest = Guest::new(Vendor::Amd);
    let answer = guest.ask(&Message::new(Command::CreateDevice).u32(0, 0b111));
    let device = u32_at(&answer, 0).unwrap();
    // The stand-in calls it wrong if it gets either of them.
    assert_ne!(u32_at(&guest.ask(&create_context(device, &context_data()).u32(16, 0x4)), 24), Ok(0));
    guest.finish();
}

#[test]
fn a_devices_state_and_failure_are_told() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let state = Message::new(Command::Unknown(28)).u32(0, device).u32(4, 1).u64(48, 0);
    let answer = guest.ask(&state);
    assert_eq!((answer.len(), u64_at(&answer, 56), u32_at(&answer, 8)), (64, Ok(0), Ok(1)));
    let wrong = guest.ask(&state.clone().u32(4, 99));
    assert_eq!((wrong.len(), status_at(&wrong, 56)), (64, Status::INVALID_PARAMETER));
    let failed = Message::new(Command::MarkDeviceFailed).u32(0, device).u32(4, 1);
    assert_eq!(guest.status(&failed), Status::SUCCESS);
    guest.finish();
}

#[test]
fn the_vmm_hears_once_of_each_device_whose_work_failed() {
    let mut guest = Guest::new(Vendor::Amd);
    let health = guest.program.health();
    let heard = |guest: &Guest| guest.window.failures.load(Ordering::Relaxed);
    let [good, one, other, last] = [0; 4].map(|_| guest.device());
    let hang = |device| Message::new(Command::MarkDeviceFailed).u32(0, device).u32(4, ITS_WORK_HANGS);

    assert!(health.look());
    assert_eq!(heard(&guest), 0);
    assert_eq!(guest.status(&hang(one)), Status::SUCCESS);
    // The others lost their work to the reset too, and aren't to blame.
    (0..3).for_each(|_| assert!(health.look()));
    assert_eq!(heard(&guest), 1);
    // It counts too when the device is destroyed at once, or when the program ends.
    assert_eq!(guest.status(&hang(other)), Status::SUCCESS);
    let destroy = |device| Message::new(Command::DestroyDevice).u32(0, device);
    assert_eq!(guest.status(&destroy(other)), Status::SUCCESS);
    assert_eq!(heard(&guest), 2);
    assert_eq!(guest.status(&destroy(good)), Status::SUCCESS);
    assert_eq!(guest.status(&hang(last)), Status::SUCCESS);
    assert_eq!(guest.status(&Message::new(Command::DestroyProcess)), Status::SUCCESS);
    assert_eq!(heard(&guest), 3);
    guest.finish();
    assert!(!health.look(), "the program is over");
}

/// Work that fails while its context goes counts too.
#[test]
fn the_vmm_hears_of_work_that_hangs_while_its_device_goes() {
    let mut guest = Guest::new(Vendor::Amd);
    let heard = |guest: &Guest| guest.window.failures.load(Ordering::Relaxed);
    let busy = |guest: &mut Guest| {
        let device = guest.device();
        let context = guest.context(device);
        assert_eq!(guest.status(&submit(context, &empty_work())), Status::SUCCESS);
        device
    };
    guest.standin.hold_work(true);
    guest.standin.hang_at_the_end();

    let one = busy(&mut guest);
    assert_eq!(guest.status(&Message::new(Command::DestroyDevice).u32(0, one)), Status::SUCCESS);
    assert_eq!(heard(&guest), 1);
    (0..2).for_each(|_| _ = busy(&mut guest));
    assert_eq!(guest.status(&Message::new(Command::DestroyProcess)), Status::SUCCESS);
    assert_eq!(heard(&guest), 3);
    busy(&mut guest);
    guest.program.end();
    assert_eq!(heard(&guest), 4);
    guest.finish();
}

#[test]
fn work_that_is_held_back_is_written_down_and_never_gets_to_the_card() {
    let mut guest = Guest::made(Vendor::Amd, 0x40, None, Limits { hold_work: true });
    let device = guest.device();
    let context = guest.context(device);
    let allocation = guest.allocation(device, 0x1_0000);
    let paging = guest.ask(&Message::new(Command::CreatePagingQueue).u32(0, device).u32(4, 0));
    let paging = u32_at(&paging, 0).unwrap();
    let map = Message::new(Command::MapGpuAddresses).u32(0, paging).u32(32, allocation).u64(40, 1);
    let at = u64_at(&guest.ask(&map.u64(48, 2).u64(56, 1).u64(64, 0).u64(96, 0)), 0).unwrap();
    // The guest writes its commands.
    let lock_message = Message::new(Command::LockForCpu).u32(0, device).u32(4, allocation);
    let shown = u64_at(&guest.ask(&lock_message), 8).unwrap();
    let (address, ..) = lock(&guest.window.shown)[&shown];
    // SAFETY: shown memory, long enough for this, that nothing else uses now.
    unsafe {
        std::ptr::with_exposed_provenance_mut::<[u8; 8]>(address + 0x1010).write(*b"commands");
    }
    let work = submit(context, &empty_work()).u64(0, at + 0x10).u32(8, 8);
    assert_eq!(guest.status(&work), Status::SUCCESS);
    let far = submit(context, &empty_work()).u64(0, at + 0x1FFC).u32(8, 8);
    assert_eq!(guest.status(&far), Status::SUCCESS);
    // Its fences are raised as always.
    let fence = guest.fence(device);
    assert_eq!(guest.status(&signal(0, &[context], &[fence.handle], &[1])), Status::SUCCESS);
    assert_eq!(guest.status(&wait_on_cpu(device, &[fence.handle], &[1], 1)), Status::SUCCESS);
    guest.heard();
    assert_eq!(guest.standin.submitted().len(), 0);
    let held = lock(&guest.window.held).clone();
    assert_eq!(held.len(), 2);
    assert!(held[0].starts_with(b"work 1 of program 0x40 for "));
    assert!(held[0].ends_with(b"of 8 bytes: follow\ncommands"));
    assert!(held[1].ends_with(b"of 8 bytes: at no known address\n"));
    guest.finish();
}
