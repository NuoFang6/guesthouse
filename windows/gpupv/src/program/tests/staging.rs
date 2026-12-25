//! The surface that the guest's kernel reads the screen from, with a card whose driver doesn't get it.

use guesthouse_messages::allocation::{CACHED_FOR_CPU, PRIMARY};
use guesthouse_messages::standard::StandardRecord;

use super::memory::{lock_message, make_resident, map_whole};
use super::picture::{NEW_RESOURCE, SHARED_PRIMARY, SIDES, STAGING, copy, description, surface};
use super::rows::{Desktop, Heard, byte};
use super::*;
use crate::kernel::Call;
use crate::picture::Gpu;

const SHADOW: u32 = 2;
/// A row of such a picture, which needs no more than its pixels here.
const PITCH: usize = SIDES.0 as usize * 4;
const BYTES: u64 = PITCH as u64 * SIDES.1 as u64;

#[test]
fn only_processors_reach_the_kernels_staging_surface() {
    let mut guest = Guest::new(Vendor::Nvidia);
    let device = guest.device();
    let private = description(&mut guest, STAGING);
    let (calls, left) = (guest.standin.calls().len(), guest.standin.left());
    let used = guest.program.session.purse.used(Goods::Memory);
    let answer = guest.ask(&surface(device, NEW_RESOURCE, 0, &private));
    assert_eq!(status_at(&answer, 0), Status::SUCCESS);
    let Entry { handle, bytes, flags } = entry(&answer, 0);
    assert_eq!((bytes, flags), (BYTES, CACHED_FOR_CPU));
    assert_eq!(
        guest.program.session.purse.used(Goods::Memory),
        used + BYTES,
        "it's on the program's account"
    );

    // The guest's processor finds it at one place, however often it asks. What we write is there.
    let place = |guest: &mut Guest| {
        let answer = guest.ask(&lock_message(device, handle));
        assert_eq!(status_at(&answer, 0), Status::SUCCESS);
        lock(&guest.window.shown)
            .iter()
            .map(|(&at, &(_, bytes, writable))| (at, bytes, writable))
            .collect::<Vec<_>>()
    };
    let shown = place(&mut guest);
    let [(at, BYTES, true)] = shown[..] else { panic!("{shown:x?}") };
    assert_eq!(place(&mut guest), shown);
    assert_eq!(guest.read(at), 0, "nobody's old memory is in it");
    // The driver has heard of nothing until here.
    assert_eq!(guest.standin.calls().len(), calls);

    // The kernel may treat it like any other. It gets an address for the card with nothing behind it.
    let answer = guest.ask(&make_resident(device, 0, &[handle]).u32(8, 3));
    assert_eq!(status_at(&answer, 16), Status::SUCCESS);
    let answer = guest.ask(&map_whole(device, handle));
    assert_eq!(status_at(&answer, 16), Status::SUCCESS);
    assert_ne!(u64_at(&answer, 0), Ok(0));
    let since = guest.standin.calls().split_off(calls);
    assert!(
        !since.iter().any(|call| matches!(call, Call::MakeResident | Call::CreateAllocation | Call::Lock)),
        "{since:?}"
    );

    assert_eq!(guest.status(&destroy_allocations(device, 0, &[handle])), Status::SUCCESS);
    assert!(lock(&guest.window.shown).is_empty());
    // Its addresses stay for the next one, and with them the card's tables: eight bytes for each page, in whole units.
    let tables = BYTES.next_multiple_of(0x1_0000) / 0x1000 * 8;
    assert_eq!(guest.program.session.purse.used(Goods::Memory), used + tables);
    assert_eq!(
        guest.standin.left().iter().filter(|one| !left.contains(one)).collect::<Vec<_>>(),
        ["sync object", "paging queue", "addresses"].iter().collect::<Vec<_>>(),
        "and the device's own queue, by which they were mapped"
    );
    guest.finish();
}

#[test]
fn a_staging_surface_that_makes_no_sense_is_refused() {
    let mut guest = Guest::new(Vendor::Nvidia);
    let device = guest.device();
    let good = description(&mut guest, STAGING);
    let with = |at: usize, value: u32| {
        let mut other = good.clone();
        other[at..at + 4].copy_from_slice(&value.to_le_bytes());
        other
    };
    let record = StandardRecord::parse(&good).unwrap();
    // Its width, its height and the length of its rows are at these places.
    let places = [(8, record.width), (12, record.height), (20, record.pitch)];
    for (at, is) in places {
        assert_eq!(good[at..at + 4], is.to_le_bytes());
    }
    let calls = guest.standin.calls().len();
    let wrong = [
        (8, 0),
        (8, SIDES.0 + 1),
        (8, u32::MAX),
        (12, 0),
        (12, 16385),
        (20, 0),
        (20, PITCH as u32 + 2),
        (20, u32::MAX),
    ];
    for (at, value) in wrong {
        let answer = guest.ask(&surface(device, NEW_RESOURCE, 0, &with(at, value)));
        assert_eq!(status_at(&answer, 0), Status::INVALID_PARAMETER, "{value} at {at}");
    }
    // Nobody else can get to it, and it's no screen's surface.
    const SHARED: u32 = 0x2;
    const SHARED_BY_HANDLE: u32 = 0x40;
    for (flags, own) in [(NEW_RESOURCE | SHARED | SHARED_BY_HANDLE, 0), (NEW_RESOURCE, PRIMARY)] {
        let answer = guest.ask(&surface(device, flags, own, &good));
        assert_eq!(status_at(&answer, 0), Status::NOT_SUPPORTED);
    }
    // The card would have to see this one.
    let shadow = description(&mut guest, SHADOW);
    let answer = guest.ask(&surface(device, NEW_RESOURCE, 0, &shadow));
    assert_eq!(status_at(&answer, 0), Status::INVALID_PARAMETER);
    assert_eq!(guest.standin.calls().len(), calls);
    guest.finish();
}

#[test]
fn a_program_has_no_more_staging_surfaces_than_it_may_have_memory() {
    let mut guest = Guest::new(Vendor::Nvidia);
    guest.window.left[Goods::Memory as usize].store(BYTES * 3 / 2, Ordering::Relaxed);
    let device = guest.device();
    let private = description(&mut guest, STAGING);
    let first = guest.ask(&surface(device, NEW_RESOURCE, 0, &private));
    assert_eq!(status_at(&first, 0), Status::SUCCESS);
    let second = guest.ask(&surface(device, NEW_RESOURCE, 0, &private));
    assert_eq!(status_at(&second, 0), Status::NO_MEMORY);
    let given_back = destroy_allocations(device, 0, &[entry(&first, 0).handle]);
    assert_eq!(guest.status(&given_back), Status::SUCCESS);
    let third = guest.ask(&surface(device, NEW_RESOURCE, 0, &private));
    assert_eq!(status_at(&third, 0), Status::SUCCESS);
    guest.finish();
}

/// From the card to memory of the PC's, and from there to this one. The processor needs to see none of the card's.
#[test]
fn the_kernel_finds_the_screens_picture_there() {
    let mut desktop = Desktop::of(Guest::new(Vendor::Nvidia));
    let source = desktop.made(SHARED_PRIMARY, PRIMARY);
    let target = desktop.made(STAGING, 0);
    assert_eq!(desktop.copy(source, target), Status::SUCCESS);
    let there = desktop.reads(target, BYTES as usize);
    assert!(there.iter().enumerate().all(|(at, &is)| is == byte(at)));
    let copies = desktop.heard().into_iter().filter(|heard| matches!(heard, Heard::Copy(_))).count();
    assert_eq!(copies, 1);
    let session = Arc::clone(&desktop.guest.program.session);
    assert!(!session.is_locked(&session.hold(target).unwrap()));
    drop(session);

    // Whatever else the kernel does to the surface that it reads, one that is gone gets nothing.
    assert_eq!(desktop.guest.status(&destroy_allocations(desktop.device, 0, &[target])), Status::SUCCESS);
    assert_eq!(desktop.copy(source, target), Status::INVALID_PARAMETER);
    let target = desktop.made(STAGING, 0);

    // A window's would be the card's to copy, and it can't get there.
    let message = copy(desktop.device, desktop.context, source, target).u32(52, 8);
    assert_eq!(desktop.guest.status(&message), Status::NOT_SUPPORTED);
    desktop.finish();
}

#[test]
fn held_work_gives_it_no_picture() {
    let mut desktop = Desktop::of(Guest::made(Vendor::Nvidia, 0x40, None, Limits { hold_work: true }));
    let private = {
        let kept_back = Limits::default();
        let mut other = Guest::made(Vendor::Nvidia, 0x41, None, kept_back);
        let private = description(&mut other, SHARED_PRIMARY);
        other.finish();
        private
    };
    let made = desktop.guest.ask(&surface(desktop.device, NEW_RESOURCE, PRIMARY, &private));
    let source = entry(&made, 0).handle;
    let target = desktop.made(STAGING, 0);
    assert_eq!(desktop.copy(source, target), Status::NOT_SUPPORTED);
    assert!(desktop.reads(target, BYTES as usize).iter().all(|&byte| byte == 0));
    assert_eq!(desktop.heard(), []);
    desktop.finish();
}
