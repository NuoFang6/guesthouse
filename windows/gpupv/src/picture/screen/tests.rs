//! Pictures of a guest's kernel.

use std::thread;
use std::time::{Duration, Instant};

use super::super::Surface;
use super::super::copies::MOST_WAITING;
use super::super::direct3d::keeper::PATIENCE;
use super::super::log::MOST_NOTES;
use super::super::standin::*;
use super::*;
use crate::Vendor;

#[test]
fn a_picture_is_answered_once_the_card_is_through_and_it_is_copied() {
    let mut guest = Guest::new();
    let answer = guest.flip(1);
    assert!(answer.recv_timeout(A_MOMENT).is_err(), "answered before the card was through");
    guest.device.reach(1);
    assert_eq!(answer.recv_timeout(LIMIT), Ok(Some(Status::SUCCESS)));
}

#[test]
fn it_is_the_same_with_the_other_vendors_data() {
    let mut guest = Guest::with(Vendor::Nvidia);
    guest.whole(1);
}

/// Everything else is described as always.
#[test]
fn only_nvidias_shared_primary_is_kept_back_and_only_with_the_work() {
    let surface = |kind| StandardSurface {
        kind,
        width: 640,
        height: 480,
        format: 21,
        pitch: 2560,
        refresh: (60, 1),
        source: 0,
    };
    for vendor in [Vendor::Amd, Vendor::Nvidia] {
        for kind in 1..=4 {
            for may_work in [true, false] {
                let expected = (vendor, kind, may_work) == (Vendor::Nvidia, 1, false);
                assert_eq!(is_kept_back(vendor, &surface(kind), may_work), expected, "{vendor:?} {kind}");
            }
        }
    }
}

#[test]
fn a_surface_that_is_not_the_guests_own_is_refused() {
    let mut guest = Guest::new();
    let whole = copy_of(1, SCREEN);
    for copy in [
        CopyToStaging { source: 99, ..whole },
        CopyToStaging { target: 99, ..whole },
        CopyToStaging { context: 99, ..whole },
    ] {
        assert_eq!(refused(&guest.send(copy)), Status::INVALID_PARAMETER, "{copy:?}");
    }
}

#[test]
fn a_wrong_rectangle_is_refused() {
    let mut guest = Guest::new();
    let whole = copy_of(1, SCREEN);
    let small = staging(Vendor::Amd, (640, 480));
    for copy in [copy_of(1, (801, 600)), copy_of(1, (0, 0)), CopyToStaging { target_left: 1, ..whole }] {
        assert_eq!(refused(&guest.send(copy)), Status::INVALID_PARAMETER, "{copy:?}");
    }
    guest.device.put(STAGING, small);
    assert_eq!(refused(&guest.send(whole)), Status::INVALID_PARAMETER, "a target that is too small");
}

#[test]
fn a_surface_with_less_memory_than_its_picture_is_refused() {
    let mut guest = Guest::new();
    let bytes = u64::from(SCREEN.0) * u64::from(SCREEN.1) * 4;
    guest.device.put(1, Surface { bytes: bytes - 1, ..primary(Vendor::Amd, 1, SCREEN) });
    assert_eq!(refused(&guest.flip(1)), Status::INVALID_PARAMETER);
    assert!(guest.device.has_note("don't fit in"));
    assert_eq!(guest.device.card().shares, 0, "it was to be opened");
    guest.device.put(1, Surface { bytes, ..primary(Vendor::Amd, 1, SCREEN) });
    guest.whole(1);
}

#[test]
fn data_that_describes_no_surface_is_refused() {
    let mut guest = Guest::new();
    guest.device.put(1, Surface { private_data: Arc::new([0xFF; 700]), ..primary(Vendor::Amd, 1, SCREEN) });
    assert_eq!(refused(&guest.flip(1)), Status::INVALID_PARAMETER);
    assert!(guest.device.has_note("isn't described as a surface"));
}

#[test]
fn a_picture_that_never_ends_holds_up_no_other() {
    let mut guest = Guest::new();
    let began = Instant::now();
    let stuck = guest.flip(1);
    // The card has the wake of the first one still, and gets to the second one on another queue.
    let of_stuck = guest.device.card().work.wakes.remove(0);
    let answer = guest.flip(2);
    guest.device.reach(2);
    assert_eq!(answer.recv_timeout(LIMIT), Ok(Some(Status::SUCCESS)));
    assert_eq!(stuck.recv_timeout(LIMIT), Ok(Some(Status::UNSUCCESSFUL)));
    assert!(began.elapsed() >= PATIENCE);
    assert!(guest.device.has_note("doesn't get to the end"));
    // Far too late. Nobody waits for it any more.
    signal(&of_stuck.1);
    guest.whole(1);
}

#[test]
fn only_so_many_are_waited_for() {
    let mut guest = Guest::new();
    let answers: Vec<_> = (0..MOST_WAITING).map(|_| guest.flip(1)).collect();
    assert_eq!(refused(&guest.flip(1)), Status::UNSUCCESSFUL);
    guest.device.reach(u64::MAX);
    for answer in answers {
        assert_eq!(answer.recv_timeout(LIMIT), Ok(Some(Status::SUCCESS)));
    }
    guest.whole(2);
}

#[test]
fn what_the_driver_refuses_is_answered_and_noted() {
    let mut guest = Guest::new();
    guest.device.card().refuse_to_wake = true;
    assert_eq!(refused(&guest.flip(1)), Status::NO_MEMORY);
    guest.device.card().refuse_to_wake = false;
    guest.whole(1);
}

#[test]
fn the_end_answers_all_that_wait() {
    let mut guest = Guest::new();
    let (first, second) = (guest.flip(1), guest.flip(2));
    drop(guest.screen);
    assert_eq!((first.recv_timeout(LIMIT), second.recv_timeout(LIMIT)), (Ok(None), Ok(None)));
    // The thread of the copies goes by itself, as it might be in a call that doesn't return.
    let began = Instant::now();
    while Arc::strong_count(&guest.device) > 1 {
        assert!(began.elapsed() < LIMIT, "a thread is still there");
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn notes_come_once_each_and_not_without_end() {
    let mut guest = Guest::new();
    for width in (0..200).flat_map(|width| [width, width]) {
        let kind = 3;
        let surface =
            StandardSurface { kind, width, height: 1, format: 21, pitch: 256, refresh: (60, 1), source: 0 };
        assert_eq!(guest.screen.describe(&surface).is_some(), width > 0);
    }
    assert_eq!(guest.device.notes.lock().unwrap().len(), MOST_NOTES);
}
