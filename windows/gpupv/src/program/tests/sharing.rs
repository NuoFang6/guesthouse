use guesthouse_messages::allocation::PRIMARY;

use super::memory::map_whole;
use super::picture::{SHARED_PRIMARY, description, surface};
use super::*;
use crate::driver::SharedKind;
use crate::kernel::Call;
use crate::link::Behind;

const SHARED: u32 = 0x1;
pub const BY_HANDLE: u32 = 0x3;

pub fn open_fence(device: u32, number: u32, flags: u32) -> Message {
    Message::new(Command::OpenSyncObject).u32(0, device).u32(4, number).u32(8, 0).u32(12, flags)
}

fn open_resource(device: u32, number: u32, count: u32) -> Message {
    Message::new(Command::OpenResource).u32(0, device).u32(4, 0).u32(8, number).u32(12, count).u64(16, 0)
}

#[test]
fn a_shared_fence_raised_by_one_program_wakes_another() {
    let (mut one, mut two) = (Guest::numbered(Vendor::Amd, 0x40), Guest::numbered(Vendor::Amd, 0x80));
    let (first, second) = (one.device(), two.device());
    let made = one.send(&create_fence(first, BY_HANDLE, 0).to(0x40), None);
    let (handle, number) = (u32_at(&made.bytes, 0).unwrap(), u32_at(&made.bytes, 4).unwrap());
    assert_eq!(number, one.next_number, "it's opened by the number that came along");
    let share = offered(made);
    let opened = two.send(&open_fence(second, number, BY_HANDLE).to(0x80), Some(&share));
    assert!(matches!(opened.sharing, Sharing::Opened));
    let (theirs, status) = (u32_at(&opened.bytes, 0).unwrap(), status_at(&opened.bytes, 4));
    assert_eq!(status, Status::SUCCESS);
    let at = u64_at(&opened.bytes, 16).unwrap();
    assert_eq!(two.status(&wait_on_cpu(second, &[theirs], &[9], 0x22)), Status::SUCCESS);
    // In its own program the number is as good as the handle.
    assert_eq!(one.status(&signal(first, &[], &[number], &[9])), Status::SUCCESS);
    assert_eq!(two.heard(), Notice::WakeEvent { event: 0x22, release: 1 });
    assert_eq!(two.read(at), 9);
    // The maker goes first, and the fence stays with the other.
    assert_eq!(one.status(&Message::new(Command::DestroySyncObject).u32(0, handle)), Status::SUCCESS);
    assert_eq!(one.finish(), [number]);
    assert_eq!(two.status(&signal(second, &[], &[theirs], &[10])), Status::SUCCESS);
    assert_eq!(two.read(at), 10);
    assert_eq!(two.finish(), [number]);
}

/// As Direct3D asks for the fences of a window: 11 on its first card, and both on a card named by its number. The
/// stand-in calls it wrong if it hears that a fence is for two cards, or of the flag that is reserved.
#[test]
fn a_windows_fence_goes_from_one_program_to_another() {
    for flags in [0x8000_0083, 0x487, 0x87, 0x8000_0087] {
        let (mut one, mut two) = (Guest::numbered(Vendor::Amd, 0x40), Guest::numbered(Vendor::Amd, 0x80));
        let mut kernel = Guest::numbered(Vendor::Amd, 0);
        let (first, second) = (one.device(), two.device());
        let made = one.send(&create_fence(first, flags, 4).to(0x40), None);
        let (handle, number) = (u32_at(&made.bytes, 0).unwrap(), u32_at(&made.bytes, 4).unwrap());
        assert_ne!(handle, 0, "{flags:#x}");
        assert_eq!(number, one.next_number);
        let ours = u64_at(&made.bytes, 16).unwrap();
        assert_eq!(one.read(ours), 4);
        let share = offered(made);
        assert_eq!(share.kind, SharedKind::MonitoredFence);
        let opened = two.send(&open_fence(second, number, flags).to(0x80), Some(&share));
        assert_eq!(status_at(&opened.bytes, 4), Status::SUCCESS, "{flags:#x}");
        let theirs = u32_at(&opened.bytes, 0).unwrap();
        let at = u64_at(&opened.bytes, 16).unwrap();
        assert_eq!(two.status(&wait_on_cpu(second, &[theirs], &[5], 0x22)), Status::SUCCESS);
        assert_eq!(one.status(&signal(first, &[], &[handle], &[5])), Status::SUCCESS);
        assert_eq!(two.heard(), Notice::WakeEvent { event: 0x22, release: 1 });
        assert_eq!((one.read(ours), two.read(at)), (5, 5));
        // The guest's kernel has only the number, and doesn't say the flags.
        let raise = Message::new(Command::SignalFence).u32(0, number).u64(8, 6).to(0);
        // Whoever opens it needn't say again that it's shared by handle.
        let short = two.send(&open_fence(second, number, flags & !BY_HANDLE).to(0x80), Some(&share));
        assert_eq!(status_at(&short.bytes, 4), Status::SUCCESS, "{flags:#x}");
        assert_eq!(status_at(&kernel.send(&raise, Some(&share)).bytes, 0), Status::SUCCESS, "{flags:#x}");
        assert_eq!((one.read(ours), two.read(at)), (6, 6));
        one.finish();
        assert_eq!(two.finish(), [number, number]);
        assert_eq!(kernel.finish(), [number]);
    }
}

/// The flags of a window's fence are for a fence that is shared by handle, and for nothing else.
#[test]
fn a_windows_flags_are_refused_on_other_sync_objects() {
    const OLDER_FENCE: u32 = 3;
    let (mut one, mut two) = (Guest::numbered(Vendor::Amd, 0x40), Guest::numbered(Vendor::Amd, 0x80));
    let (first, second) = (one.device(), two.device());
    for flag in [0x4, 0x8000_0000] {
        for (kind, flags) in [(5, 0), (5, SHARED), (5, 0x80), (OLDER_FENCE, 0), (OLDER_FENCE, BY_HANDLE)] {
            let left = one.standin.left().len();
            let made = one.send(&create_sync_object(first, kind, flags | flag, 0).to(0x40), None);
            assert_eq!(u32_at(&made.bytes, 0), Ok(0), "{kind}, {flags:#x} and {flag:#x}");
            assert!(matches!(made.sharing, Sharing::None));
            assert_eq!(one.standin.left().len(), left);
        }
    }
    for flags in [BY_HANDLE | 0x800, BY_HANDLE | 0x4000_0000] {
        let made = one.send(&create_fence(first, flags, 0).to(0x40), None);
        assert_eq!(u32_at(&made.bytes, 0), Ok(0), "{flags:#x}");
    }
    // Nor does one of the older kinds become a window's by being opened as one.
    let made = one.send(&create_sync_object(first, OLDER_FENCE, BY_HANDLE, 0).to(0x40), None);
    let number = u32_at(&made.bytes, 4).unwrap();
    let share = offered(made);
    for flags in [0x4, BY_HANDLE | 0x4, 0x8000_0000] {
        let opened = two.send(&open_fence(second, number, flags).to(0x80), Some(&share));
        assert_eq!(status_at(&opened.bytes, 4), Status::NOT_SUPPORTED, "{flags:#x}");
        assert!(matches!(opened.sharing, Sharing::None));
    }
    one.finish();
    two.finish();
}

#[test]
fn the_guests_kernel_raises_a_programs_fence_by_its_number() {
    let (mut program, mut kernel) = (Guest::numbered(Vendor::Amd, 0x40), Guest::numbered(Vendor::Amd, 0));
    let device = program.device();
    // Made in a way that the message to raise it doesn't tell.
    let made = program.send(&create_fence(device, BY_HANDLE | 0x80, 0).to(0x40), None);
    let (number, at) = (u32_at(&made.bytes, 4).unwrap(), u64_at(&made.bytes, 16).unwrap());
    let share = offered(made);
    let raise = |value| Message::new(Command::SignalFence).u32(0, number).u64(8, value).to(0);
    let first = kernel.send(&raise(1), Some(&share));
    assert!(matches!(first.sharing, Sharing::Opened));
    assert_eq!((status_at(&first.bytes, 0), program.read(at)), (Status::SUCCESS, 1));
    let second = kernel.send(&raise(2), Some(&share));
    assert!(matches!(second.sharing, Sharing::None), "it's open already");
    assert_eq!(program.read(at), 2);

    let theirs = kernel.device();
    let context = kernel.context(theirs);
    let from_card = Message::new(Command::SignalSharedFence).u32(0, number).u32(4, context).u64(8, 3).to(0);
    let third = kernel.send(&from_card, Some(&share));
    assert!(matches!(third.sharing, Sharing::Opened), "once more, for that device");
    assert_eq!((status_at(&third.bytes, 0), program.read(at)), (Status::SUCCESS, 3));
    assert_eq!(kernel.finish(), [number, number]);
    program.finish();
}

pub fn shared_resource(guest: &mut Guest, device: u32, flags: u32) -> (Answered, Vec<u8>) {
    let private = guest.private_data(0x2000);
    let size = private.len() as u32;
    let message = Message::new(Command::CreateAllocation)
        .u32(0, device)
        .u32(8, 5)
        .u32(12, 3)
        .u32(16, 2)
        .u32(20, flags)
        .u64(32, 0)
        .then_u32(&[0, size, 0, 0, size, 0])
        .then(b"startend")
        .then(&private)
        .then(&private);
    let process = guest.process;
    (guest.send(&message.to(process), None), private)
}

pub fn share(guest: &mut Guest, resource: u32) -> Answered {
    let process = guest.process;
    guest.send(&Message::new(Command::CreateSharedObject).u32(0, resource).to(process), None)
}

pub fn behind(answered: &Answered) -> Behind {
    let Sharing::Offered(_, behind) = answered.sharing else { panic!("it isn't shared") };
    behind
}

/// The VMM has to know, as others may keep it when this program has given it back.
#[test]
fn how_much_is_shared_is_said_and_stays_so() {
    for by_handle in [true, false] {
        let mut guest = Guest::new(Vendor::Amd);
        let device = guest.device();
        let (made, private) = shared_resource(&mut guest, device, if by_handle { 0x43 } else { 0x3 });
        let resource = u32_at(&made.bytes, 4).unwrap();
        let add = create_allocations(device, resource, 0, &[&private]);
        let shared = if by_handle {
            // It's nobody else's until now, and can still grow.
            assert_eq!(status_at(&guest.ask(&add), 0), Status::SUCCESS);
            share(&mut guest, resource)
        } else {
            made
        };
        let behind = behind(&shared);
        assert_eq!(behind.bytes, if by_handle { 3 } else { 2 } * 0x2000);
        assert_eq!(status_at(&guest.ask(&add), 0), Status::NOT_SUPPORTED);
        assert!(lock(&guest.window.unmade).is_empty());
        assert_eq!(guest.status(&destroy_allocations(device, resource, &[])), Status::SUCCESS);
        assert_eq!(*lock(&guest.window.unmade), [behind.resource]);
        guest.finish();
    }
}

/// A guest can give back parts of a resource by their own numbers. Windows keeps those that were made with it until all
/// of it goes, and whoever opens it has them.
#[test]
fn what_the_guest_has_forgotten_of_a_resource_counts_too() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let used = |guest: &Guest| guest.program.session.purse.used(Goods::Memory);
    let (made, private) = shared_resource(&mut guest, device, 0x43);
    let resource = u32_at(&made.bytes, 4).unwrap();
    let add = create_allocations(device, resource, 0, &[&private]);
    let [added, one_more] = [0; 2].map(|_| entry(&guest.ask(&add), 0).handle);
    assert_eq!(used(&guest), 4 * 0x2000);
    // What was added goes by itself, as long as nobody else can have it.
    assert_eq!(guest.status(&destroy_allocations(device, 0, &[one_more])), Status::SUCCESS);
    assert_eq!(used(&guest), 3 * 0x2000);
    // All that the resource was made with, so what was added is the only one left that the guest knows.
    let [first, second] = [0, 1].map(|index| entry(&made.bytes, index).handle);
    assert_eq!(guest.status(&destroy_allocations(device, 0, &[first, second])), Status::SUCCESS);
    let shared = behind(&share(&mut guest, resource));
    assert_eq!((shared.bytes, used(&guest)), (3 * 0x2000, 3 * 0x2000));
    // However many numbers it has, it's there once.
    assert_eq!(behind(&share(&mut guest, resource)), shared);

    assert!(lock(&guest.window.unmade).is_empty());
    assert_eq!(guest.status(&destroy_allocations(device, 0, &[added])), Status::SUCCESS);
    assert_eq!((&**lock(&guest.window.unmade), used(&guest)), (&[shared.resource][..], 0));
    // Nothing is left of it, and its number may be another object's now.
    let before = guest.standin.calls().len();
    assert_eq!(share(&mut guest, resource).bytes[..4], [0; 4]);
    assert_eq!(guest.standin.calls().len(), before, "Windows isn't asked");
    guest.finish();
}

/// Whoever else has the resource has all of it.
#[test]
fn a_part_of_shared_memory_counts_until_all_of_it_is_gone() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let used = |guest: &Guest| guest.program.session.purse.used(Goods::Memory);
    let (made, private) = shared_resource(&mut guest, device, 0x43);
    let resource = u32_at(&made.bytes, 4).unwrap();
    let added = entry(&guest.ask(&create_allocations(device, resource, 0, &[&private])), 0).handle;
    assert_eq!(behind(&share(&mut guest, resource)).bytes, 3 * 0x2000);
    assert_eq!(guest.status(&destroy_allocations(device, 0, &[added])), Status::SUCCESS);
    assert_eq!(used(&guest), 3 * 0x2000);
    assert_eq!(guest.status(&destroy_allocations(device, resource, &[])), Status::SUCCESS);
    assert_eq!(used(&guest), 0);
    guest.finish();
}

/// Once a program shares on what it opened, that is on its own account too, so there has to be room for it.
#[test]
fn what_was_opened_counts_here_once_it_is_shared_on() {
    let (mut one, mut two) = (Guest::numbered(Vendor::Amd, 0x40), Guest::numbered(Vendor::Amd, 0x80));
    let (first, second) = (one.device(), two.device());
    let (made, _) = shared_resource(&mut one, first, 0x43);
    let shared = share(&mut one, u32_at(&made.bytes, 4).unwrap());
    let number = one.next_number;
    let opened = two.send(&open_resource(second, number, 2).to(0x80), Some(&offered(shared)));
    let theirs = u32_at(&opened.bytes, 0).unwrap();
    let used = |guest: &Guest| guest.program.session.purse.used(Goods::Memory);
    assert_eq!((status_at(&opened.bytes, 4), used(&two)), (Status::SUCCESS, 0));

    let left = &two.window.left[Goods::Memory as usize];
    left.store(0x3FFF, Ordering::Relaxed);
    assert!(matches!(share(&mut two, theirs).sharing, Sharing::None));
    two.window.left[Goods::Memory as usize].store(PLENTY, Ordering::Relaxed);
    let again = behind(&share(&mut two, theirs));
    assert_eq!((again.bytes, used(&two)), (0x4000, 0x4000));
    assert_eq!((behind(&share(&mut two, theirs)), used(&two)), (again, 0x4000));
    one.finish();
    two.finish();
}

/// The stand-in calls it wrong if it hears that a resource is restricted or for two cards.
#[test]
fn a_resource_is_opened_by_another_program_with_the_same_memory() {
    const RESTRICTED: u32 = 0x10;
    // As Direct3D asks for the pictures of a window that is drawn on the guest's one entry of the card and shown by the
    // other.
    const FOR_A_WINDOW: u32 = 0xC57;
    // By a handle that is asked for later, and by a number at once.
    for flags in [0x43 | RESTRICTED, FOR_A_WINDOW, 0x3] {
        let by_handle = flags & 0x40 != 0;
        let (mut one, mut two) = (Guest::numbered(Vendor::Amd, 0x40), Guest::numbered(Vendor::Amd, 0x80));
        one.standin.lay_end_to_end(usize::MAX);
        two.standin.lay_end_to_end(usize::MAX);
        let (first, second) = (one.device(), two.device());
        let (made, private) = shared_resource(&mut one, first, flags);
        assert_eq!(status_at(&made.bytes, 0), Status::SUCCESS);
        let (resource, allocation) = (u32_at(&made.bytes, 4).unwrap(), entry(&made.bytes, 1).handle);
        let (share, number) = if by_handle {
            assert!(matches!(made.sharing, Sharing::None));
            let ask = Message::new(Command::CreateSharedObject).u32(0, resource).to(0x40);
            let shared = one.send(&ask, None);
            let number = u32_at(&shared.bytes, 0).unwrap();
            (offered(shared), number)
        } else {
            let number = u32_at(&made.bytes, 8).unwrap();
            (offered(made), number)
        };
        assert_eq!(number, one.next_number);
        let opened = two.send(&open_resource(second, number, 2).to(0x80), Some(&share));
        assert_eq!(status_at(&opened.bytes, 4), Status::SUCCESS);
        for at in [8, 12] {
            let handle = u32_at(&opened.bytes, at).unwrap();
            let held = crate::picture::Gpu::hold(&*two.program.session, handle).unwrap();
            assert_eq!(held.bytes, 0x2000, "and nothing of the next one");
        }
        let theirs = u32_at(&opened.bytes, 12).unwrap();
        let session = Arc::clone(&two.program.session);
        let held = crate::picture::Gpu::hold(&*session, theirs).unwrap();
        assert_eq!((&*held.runtime_data, &*held.resource_data), (&b"start"[..], &b"end"[..]));
        assert_eq!((&*held.private_data, held.bytes), (&*private, 0x2000));

        let lock_message =
            |device, handle| Message::new(Command::LockForCpu).u32(0, device).u32(4, handle).u64(8, 0);
        let ours = u64_at(&one.ask(&lock_message(first, allocation)), 8).unwrap();
        let theirs = u64_at(&two.ask(&lock_message(second, theirs)), 8).unwrap();
        let (place, ..) = lock(&one.window.shown)[&ours];
        // SAFETY: shown, and so at least a page of memory, which the stand-in only reads now.
        unsafe { std::ptr::with_exposed_provenance_mut::<u64>(place).write_volatile(0x1234_5678) };
        assert_eq!(two.read(theirs), 0x1234_5678);
        drop((held, session));
        one.finish();
        assert_eq!(two.read(theirs), 0x1234_5678, "the maker is gone, and it's still there");
        assert_eq!(two.finish(), [number]);
    }
}

/// So that the log tells whether two programs work with the same data, without the data. A second handle to a surface is
/// mapped by itself, so its place is noted too.
#[test]
fn the_log_compares_what_is_opened_with_what_was_made() {
    let (mut one, mut two) = (Guest::numbered(Vendor::Amd, 0x40), Guest::numbered(Vendor::Amd, 0x80));
    let (first, second) = (one.device(), two.device());
    let private = description(&mut one, SHARED_PRIMARY);
    let made = one.ask(&surface(first, 0x43, PRIMARY, &private));
    assert_eq!(status_at(&made, 0), Status::SUCCESS);
    let ask = Message::new(Command::CreateSharedObject).u32(0, u32_at(&made, 4).unwrap()).to(0x40);
    let shared = one.send(&ask, None);
    let number = u32_at(&shared.bytes, 0).unwrap();
    let share = offered(shared);
    // The line that begins so, from where the marks are.
    let marks = |guest: &Guest, begin: &str| {
        let said = lock(&guest.program.session.pen.said).clone();
        let line = said.iter().find(|line| line.contains(begin)).unwrap_or_else(|| panic!("{said:?}"));
        let marks = line.split(". ").find(|part| part.starts_with("Its data is "));
        marks.unwrap_or_else(|| panic!("{line}")).to_owned()
    };
    let has = |guest: &Guest, part: &str| {
        lock(&guest.program.session.pen.said).iter().any(|line| line.contains(part))
    };

    let opened = two.send(&open_resource(second, number, 1).to(0x80), Some(&share));
    assert_eq!(status_at(&opened.bytes, 4), Status::SUCCESS);
    let opened_as = marks(&two, "shared, opened here: 1280x800, ");
    assert_eq!(opened_as, marks(&one, "a screen's, made here: 1280x800, "));
    assert!(!has(&two, "Beside the nearest"));
    two.ask(&map_whole(second, u32_at(&opened.bytes, 8).unwrap()));
    assert!(has(&two, "surface 1: mapped, time 1, 0x"));

    // The same program once more, which has its own to compare with.
    let again = one.send(&open_resource(first, number, 1).to(0x40), Some(&share));
    assert_eq!(status_at(&again.bytes, 4), Status::SUCCESS);
    assert!(has(&one, "Beside the nearest that this program made it's the same"));
    drop(share);
    two.finish();
    one.finish();
}

/// It's asked again as it's opened, and Windows may not answer then.
#[test]
fn memory_that_was_shared_is_not_opened_if_nobody_knows_how_long_it_is() {
    let (mut one, mut two) = (Guest::numbered(Vendor::Nvidia, 0x40), Guest::numbered(Vendor::Nvidia, 0x80));
    let (first, second) = (one.device(), two.device());
    let (made, _) = shared_resource(&mut one, first, 0x3);
    assert_eq!(status_at(&made.bytes, 0), Status::SUCCESS);
    let number = u32_at(&made.bytes, 8).unwrap();
    let share = offered(made);
    let open = open_resource(second, number, 2).to(0x80);
    let used = |guest: &Guest| {
        [Goods::Allocations, Goods::Descriptions, Goods::Memory]
            .map(|goods| guest.program.session.purse.used(goods))
    };
    // What it asks with stays for the next time.
    let known = two.allocation(second, 0x1000);
    let (left, counted) = (two.standin.left(), used(&two));
    two.standin.fail_next(Call::MapAddresses, Status::UNSUCCESSFUL);
    let refused = two.send(&open, Some(&share));
    // The guest hears the same of each that can't be opened, and the log says why.
    assert_eq!((u32_at(&refused.bytes, 0), status_at(&refused.bytes, 4)), (Ok(0), Status::INVALID_PARAMETER));
    assert!(matches!(refused.sharing, Sharing::None));
    assert_eq!((two.standin.left(), used(&two)), (left, counted), "nothing is left of it");
    // Windows answers again.
    let opened = two.send(&open, Some(&share));
    assert_eq!(status_at(&opened.bytes, 4), Status::SUCCESS);
    let handle = u32_at(&opened.bytes, 8).unwrap();
    assert_eq!(crate::picture::Gpu::hold(&*two.program.session, handle).unwrap().bytes, 0x2000);
    assert_eq!(two.status(&destroy_allocations(second, 0, &[known])), Status::SUCCESS);
    one.finish();
    two.finish();
}

#[test]
fn opening_says_what_it_expects_and_is_refused_if_that_is_wrong() {
    let (mut one, mut two) = (Guest::numbered(Vendor::Amd, 0x40), Guest::numbered(Vendor::Amd, 0x80));
    let (first, second) = (one.device(), two.device());
    let (made, _) = shared_resource(&mut one, first, 0x3);
    let number = u32_at(&made.bytes, 8).unwrap();
    let share = offered(made);
    let fence = offered(one.send(&create_fence(first, BY_HANDLE, 0).to(0x40), None));
    let attempts = [
        (open_resource(second, number, 1), Some(&share)),
        (open_resource(second, number, 3), Some(&share)),
        (open_resource(second, number, 2), Some(&fence)),
        (open_resource(second, number, 2), None),
        (open_resource(0x99, number, 2), Some(&share)),
        (open_resource(second, number, u32::MAX), Some(&share)),
        (open_fence(second, number, BY_HANDLE), None),
        (open_fence(second, number, 0x800), Some(&fence)),
        (open_fence(second, number, BY_HANDLE | 0x4000_0000), Some(&fence)),
        (open_fence(0x99, number, BY_HANDLE), Some(&fence)),
    ];
    for (message, given) in attempts {
        let answered = two.send(&message.to(0x80), given);
        assert_ne!(status_at(&answered.bytes, 4), Status::SUCCESS);
        assert_eq!(u32_at(&answered.bytes, 0), Ok(0), "no handle");
        assert!(matches!(answered.sharing, Sharing::None));
    }
    let calls = two.standin.calls();
    assert!(!calls.contains(&Call::OpenResourceByHandle));
    one.finish();
    assert_eq!(two.finish(), [0; 0]);
}

/// Monitored fences and the older kinds take their values in different forms, so the kind has to match.
#[test]
fn what_is_opened_has_to_be_of_the_kind_that_was_shared() {
    const SEMAPHORE: u32 = 2;
    let (mut one, mut two) = (Guest::numbered(Vendor::Amd, 0x40), Guest::numbered(Vendor::Amd, 0x80));
    let (first, second) = (one.device(), two.device());
    let mut share = |kind| offered(one.send(&create_sync_object(first, kind, BY_HANDLE, 5).to(0x40), None));
    let (fence, semaphore) = (share(5), share(SEMAPHORE));
    let context = two.context(second);
    let open = |two: &mut Guest, share: &Share| {
        let opened = two.send(&open_fence(second, 0x77, BY_HANDLE).to(0x80), Some(share)).bytes;
        (status_at(&opened, 4), u32_at(&opened, 0).unwrap(), u64_at(&opened, 16).unwrap())
    };
    let (status, theirs, at) = open(&mut two, &fence);
    assert_eq!((status, two.read(at)), (Status::SUCCESS, 5));
    let (status, count, at) = open(&mut two, &semaphore);
    assert_eq!((status, at), (Status::SUCCESS, 0));
    assert_eq!(two.status(&wait_on_gpu(context, &[count], &[0xDEAD])), Status::SUCCESS);
    assert_eq!(two.status(&wait_on_gpu(context, &[theirs, count], &[1, 1])), Status::INVALID_PARAMETER);

    two.standin.mix_up_kinds();
    for share in [&fence, &semaphore] {
        let (status, handle, _) = open(&mut two, share);
        assert_eq!((status, handle), (Status::INVALID_PARAMETER, 0));
    }
    one.finish();
    assert_eq!(two.finish(), [0x77, 0x77]);
}

/// The kind that is stated for something shared has to be the object's own.
#[test]
fn what_is_shared_as_something_else_is_not_opened() {
    use SharedKind::*;
    let (mut one, mut two) = (Guest::numbered(Vendor::Amd, 0x40), Guest::numbered(Vendor::Amd, 0));
    let (first, second) = (one.device(), two.device());
    let as_other = |share: Share, kind| (Share { handle: share.handle, kind }, share.kind);
    let sync = |one: &mut Guest, kind, flags| {
        offered(one.send(&create_sync_object(first, kind, flags, 0).to(0x40), None))
    };
    for (sync_kind, flags, is) in
        [(5, BY_HANDLE, MonitoredFence), (3, BY_HANDLE, OlderSync), (3, SHARED, OlderSync)]
    {
        for said in [MonitoredFence, OlderSync, Resource] {
            let (share, was) = as_other(sync(&mut one, sync_kind, flags), said);
            assert_eq!(was, is);
            let raise = Message::new(Command::SignalFence).u32(0, 0x99).u64(8, 1);
            let ask = [open_fence(second, 0x77, flags), raise, open_resource(second, 0x77, 1)];
            let went = ask.map(|ask| !matches!(two.send(&ask.to(0), Some(&share)).sharing, Sharing::None));
            let is_so = is == said;
            assert_eq!(went, [is_so, is_so && is == MonitoredFence, false], "{is:?} as {said:?}, {flags}");
        }
    }
    for flags in [0x43, 0x3] {
        for said in [MonitoredFence, OlderSync, Resource] {
            let (mut made, _) = shared_resource(&mut one, first, flags);
            if flags == 0x43 {
                let resource = u32_at(&made.bytes, 4).unwrap();
                made = one.send(&Message::new(Command::CreateSharedObject).u32(0, resource).to(0x40), None);
            }
            let (share, was) = as_other(offered(made), said);
            assert_eq!(was, Resource);
            let ask = [open_fence(second, 0x77, BY_HANDLE), open_resource(second, 0x77, 2)];
            let went = ask.map(|ask| !matches!(two.send(&ask.to(0), Some(&share)).sharing, Sharing::None));
            assert_eq!(went, [false, said == Resource], "{flags:#x} as {said:?}");
        }
    }
    one.finish();
    two.finish();
}

#[test]
fn a_share_that_fails_takes_no_number() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    guest.standin.fail_next(Call::ShareObjects, Status::NO_MEMORY);
    let answered = guest.send(&create_fence(device, SHARED, 0).to(0x40), None);
    assert!(matches!(answered.sharing, Sharing::None));
    assert_eq!(u32_at(&answered.bytes, 0), Ok(0), "no handle");
    let unknown = Message::new(Command::CreateSharedObject).u32(0, device);
    assert_eq!(u32_at(&guest.ask(&unknown), 0), Ok(0), "a device can't be shared");
    // What isn't made to be shared can't be.
    let fence = guest.fence(device).handle;
    let ask = Message::new(Command::CreateSharedObject).u32(0, fence);
    assert_ne!(u32_at(&guest.ask(&ask), 0), Ok(0), "but a fence can");
    assert_eq!(guest.finish(), [0; 0]);
}
