//! What Windows wouldn't destroy is still there, so it still counts.

use super::sharing::{behind, share, shared_resource};
use super::work::queue;
use super::*;
use crate::kernel::Call;

fn all_used(guest: &Guest) -> [u64; Goods::COUNT] {
    Goods::ALL.map(|goods| guest.program.session.purse.used(goods))
}

fn destroy(command: Command, handle: u32) -> Message {
    Message::new(command).u32(0, handle)
}

/// Makes something, has Windows refuse to destroy it, and says whether it counts until its device is gone.
fn is_kept(vendor: Vendor, call: Call, make: impl Fn(&mut Guest, u32) -> Message) {
    let mut guest = Guest::new(vendor);
    let device = guest.device();
    let (with_one, before) = {
        let before = all_used(&guest);
        let goes = make(&mut guest, device);
        let with_one = all_used(&guest);
        guest.standin.fail_next(call, Status::INVALID_PARAMETER);
        assert_eq!(guest.status(&goes), Status::SUCCESS, "the guest has it no more, {call:?}");
        (with_one, before)
    };
    let kept = all_used(&guest);
    assert_ne!(kept, before, "{call:?}");
    if call != Call::DestroySyncObject {
        assert!(kept.iter().zip(with_one).all(|(kept, one)| *kept <= one), "{call:?}");
    }
    // The next goes as always.
    let goes = make(&mut guest, device);
    assert_eq!(guest.status(&goes), Status::SUCCESS);
    assert_eq!(all_used(&guest), kept, "{call:?}");
    assert_eq!(guest.status(&destroy(Command::DestroyDevice, device)), Status::SUCCESS);
    assert_eq!(all_used(&guest), [0; Goods::COUNT], "{call:?}");
    guest.finish();
}

#[test]
fn what_windows_does_not_destroy_counts_until_its_device_is_gone() {
    is_kept(Vendor::Amd, Call::DestroyContext, |guest, device| {
        destroy(Command::DestroyContext, guest.context(device))
    });
    is_kept(Vendor::Amd, Call::DestroySyncObject, |guest, device| {
        destroy(Command::DestroySyncObject, guest.fence(device).handle)
    });
    is_kept(Vendor::Amd, Call::DestroyAllocation, |guest, device| {
        destroy_allocations(device, 0, &[guest.allocation(device, 0x1_0000)])
    });
    let paging_queue = |guest: &mut Guest, device| {
        destroy(Command::DestroyPagingQueue, super::memory::paging_queue(guest, device).0)
    };
    is_kept(Vendor::Amd, Call::DestroyPagingQueue, paging_queue);
    // One of those that fill up the page.
    is_kept(Vendor::Amd, Call::DestroySyncObject, paging_queue);
    is_kept(Vendor::Nvidia, Call::DestroyHardwareQueue, |guest, device| {
        let (context, allocation) = (guest.context(device), guest.allocation(device, 0x1000));
        queue(guest, context, allocation);
        assert_eq!(guest.status(&destroy_allocations(device, 0, &[allocation])), Status::SUCCESS);
        // The queue goes with it, and before it.
        destroy(Command::DestroyContext, context)
    });
}

/// Others may still open it, and all of it is on this program's account.
#[test]
fn shared_memory_that_is_not_destroyed_is_not_said_to_be_gone() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let (made, private) = shared_resource(&mut guest, device, 0x43);
    let resource = u32_at(&made.bytes, 4).unwrap();
    let added = entry(&guest.ask(&create_allocations(device, resource, 0, &[&private])), 0).handle;
    // A part that is still in there is shared with the rest.
    guest.standin.fail_next(Call::DestroyAllocation, Status::INVALID_PARAMETER);
    assert_eq!(guest.status(&destroy_allocations(device, 0, &[added])), Status::SUCCESS);
    let shared = behind(&share(&mut guest, resource));
    assert_eq!(shared.bytes, 3 * 0x2000);
    let used = |guest: &Guest| guest.program.session.purse.used(Goods::Memory);
    assert_eq!(used(&guest), shared.bytes);

    guest.standin.fail_next(Call::DestroyAllocation, Status::INVALID_PARAMETER);
    assert_eq!(guest.status(&destroy_allocations(device, resource, &[])), Status::SUCCESS);
    assert_eq!((used(&guest), lock(&guest.window.unmade).len()), (shared.bytes, 0));
    assert_eq!(guest.status(&destroy(Command::DestroyDevice, device)), Status::SUCCESS);
    assert_eq!((used(&guest), &**lock(&guest.window.unmade)), (0, &[shared.resource][..]));
    guest.finish();
}

/// Then nothing frees it but the end of the process.
#[test]
fn a_device_that_is_not_destroyed_counts_with_all_that_is_left_on_it() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let context = guest.context(device);
    guest.fence(device);
    guest.standin.fail_next(Call::DestroyContext, Status::INVALID_PARAMETER);
    assert_eq!(guest.status(&destroy(Command::DestroyContext, context)), Status::SUCCESS);
    guest.standin.fail_next(Call::DestroyDevice, Status::INVALID_PARAMETER);
    assert_eq!(guest.status(&destroy(Command::DestroyDevice, device)), Status::SUCCESS);
    let used = |goods| guest.program.session.purse.used(goods);
    assert_eq!([Goods::Devices, Goods::Queues, Goods::Fences].map(used), [1, 1, 0], "the fence is gone");
}
