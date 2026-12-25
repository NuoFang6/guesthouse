//! Copies for a guest program, with a stand-in for the card and for the driver under it.

use std::sync::mpsc::RecvTimeoutError;

use guesthouse_messages::queue::CopyToStaging;
use guesthouse_messages::standard::StandardSurface;

use super::super::describe::LONGEST_SIDE;
use super::super::log::MOST_STANDS;
use super::super::standin::*;
use super::super::{Backing, Surface};
use super::*;
use crate::Vendor;

/// A window's picture, and the kernel's surface for it.
const WINDOW: u32 = 10;
const FOR_WINDOW: u32 = 11;
/// What a program that duplicates the screen has it copied to.
const DUPLICATE: u32 = 12;
const SIZE: (u32, u32) = (640, 400);

fn done(answer: &Answer) {
    assert_eq!(answer.recv_timeout(LIMIT), Ok(Some(Status::SUCCESS)));
}

fn failed(answer: &Answer) {
    assert_eq!(answer.recv_timeout(LIMIT), Ok(Some(Status::UNSUCCESSFUL)));
}

fn nothing_yet(answer: &Answer) {
    assert_eq!(answer.recv_timeout(A_MOMENT), Err(RecvTimeoutError::Timeout));
}

/// On the card, and no screen's.
fn plain(number: u32, size: (u32, u32)) -> Surface {
    Surface { primary: false, ..primary(Vendor::Amd, number, size) }
}

fn kernels(number: u32, size: (u32, u32)) -> Surface {
    Surface { backing: plain(number, size).backing, ..staging(Vendor::Amd, size) }
}

/// As an app's present asks for it, with data of its driver's.
fn of_window() -> CopyToStaging {
    CopyToStaging { target: FOR_WINDOW, private_size: 64, ..copy_of(WINDOW, SIZE) }
}

fn duplicate() -> CopyToStaging {
    CopyToStaging { target: DUPLICATE, ..copy_of(1, SCREEN) }
}

/// A guest with a window and a program that duplicates the screen.
fn guest() -> Guest {
    let guest = Guest::new();
    guest.device.put(WINDOW, plain(WINDOW, SIZE));
    guest.device.put(FOR_WINDOW, kernels(FOR_WINDOW, SIZE));
    guest.device.put(DUPLICATE, Surface { runtime_data: [1; 8].into(), ..plain(DUPLICATE, SCREEN) });
    guest
}

/// One whose graphics driver copies.
fn guest_with_copies() -> Guest {
    let guest = guest();
    guest.device.card().can_copy = true;
    guest
}

/// What the log says of the stand-in's context, as a copy for it doesn't come.
fn stands() -> String {
    format!("a copy stands still: context {CONTEXT}, fence {:?}", Some(FENCE))
}

/// Until the driver was asked for so many copies.
fn wait_for_copies(guest: &Guest, count: usize) {
    let began = Instant::now();
    while guest.device.card().asked_for.len() < count {
        assert!(began.elapsed() < LIMIT, "the driver isn't asked");
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn a_windows_picture_is_copied_once_the_card_is_through_with_it() {
    let mut guest = guest_with_copies();
    let mut ask = of_window();
    ask.source_rectangle.left = 40;
    ask.source_rectangle.bottom = 300;
    (ask.target_left, ask.target_top) = (3, 100);
    let answer = guest.send(ask);
    nothing_yet(&answer);
    assert_eq!(guest.device.card().asked_for, [], "copied before the picture was finished");
    guest.device.reach(1);
    wait_for_copies(&guest, 1);
    let asked = ([0x2000 + WINDOW, 0x2000 + FOR_WINDOW], [40, 0, 640, 300, 3, 100]);
    assert_eq!(guest.device.card().asked_for, [asked]);
    nothing_yet(&answer);
    guest.device.end_copies(1);
    done(&answer);
    assert!(guest.device.has_note("a window's picture (640x400"));
}

#[test]
fn the_screen_is_copied_for_a_program_and_shown_too() {
    let mut guest = guest_with_copies();
    let copied = guest.send(duplicate());
    guest.device.end_copies(u64::MAX);
    guest.whole(1);
    done(&copied);
    assert_eq!(guest.device.card().asked_for, [([0x2001, 0x2000 + DUPLICATE], [0, 0, 800, 600, 0, 0])]);
    assert!(guest.device.has_note("the screen's picture for a program"));
}

#[test]
fn with_no_way_to_copy_the_guest_hears_so_and_the_log_says_why() {
    let mut guest = guest();
    guest.device.reach(u64::MAX);
    for ask in [of_window(), of_window(), duplicate()] {
        let answer = guest.send(ask);
        assert_eq!(answer.recv_timeout(LIMIT), Ok(Some(Status::NOT_SUPPORTED)));
    }
    let notes = guest.device.notes.lock().unwrap().clone();
    assert_eq!(notes.len(), 4, "{notes:?}");
    let why =
        "The graphics driver: it isn't asked, as that isn't written yet. Direct3D: it didn't make the target";
    assert!(notes[0].ends_with(why), "{}", notes[0]);
    let source = "a window's picture that isn't copied is not locked, not made to be shared, 640x400, rows ";
    assert!(notes[1].starts_with(source), "{}", notes[1]);
    // The last words of it are there too.
    assert!(notes[1].contains(" bytes at multiples of "), "{}", notes[1]);
    // The stand-in's card is none of this PC's.
    assert!(notes[2].contains("it doesn't start in this process"), "{}", notes[2]);
    assert!(notes[3].starts_with("the screen's picture for a program that isn't copied is "), "{}", notes[3]);
}

#[test]
fn what_is_wrong_is_refused_at_once_and_the_card_does_nothing() {
    let mut guest = guest_with_copies();
    guest.device.put(20, kernels(20, (639, 400)));
    guest.device.put(21, Surface { bytes: 640 * 400 * 4 - 1, ..kernels(21, SIZE) });
    guest.device.put(22, Surface { bytes: 640 * 400 * 4 - 1, ..plain(22, SIZE) });
    // Opened a second time, so that it has two numbers.
    guest.device.put(23, plain(WINDOW, SIZE));
    guest.device.put(24, Surface { private_data: [0xFF; 700].into(), ..plain(24, SIZE) });
    // Larger than any that would be made for the guest.
    let (width, pitch) = (LONGEST_SIDE + 1, 4 * (LONGEST_SIDE + 1));
    let wide = StandardSurface { kind: 1, width, height: 1, format: 21, pitch, refresh: (60, 1), source: 0 };
    guest.device.put(25, Surface { private_data: wide.record_data().into(), ..plain(25, SIZE) });
    let whole = of_window();
    let with = |change: fn(&mut CopyToStaging)| {
        let mut ask = whole;
        change(&mut ask);
        ask
    };
    for ask in [
        with(|it| it.source = 99),
        with(|it| it.target = 99),
        with(|it| it.context = 99),
        with(|it| it.target = 20),
        with(|it| it.target = 21),
        with(|it| it.source = 22),
        with(|it| it.target = WINDOW),
        with(|it| it.target = 23),
        with(|it| it.source = 24),
        with(|it| it.target = 24),
        with(|it| (it.source, it.source_rectangle.bottom) = (25, 1)),
        with(|it| it.source_rectangle.right = 641),
        with(|it| it.source_rectangle.left = -1),
        with(|it| it.source_rectangle.bottom = 0),
        with(|it| it.target_left = 1),
        with(|it| it.target_top = -1),
        with(|it| it.target_top = i32::MAX),
    ] {
        assert_eq!(refused(&guest.send(ask)), Status::INVALID_PARAMETER, "{ask:?}");
    }
    let card = guest.device.card();
    assert_eq!((card.work.asked, card.asked_for.len()), (0, 0));
}

#[test]
fn the_guests_own_pages_are_out_of_the_cards_reach() {
    let mut guest = guest_with_copies();
    guest.device.put(20, staging(Vendor::Amd, SIZE));
    guest.device.put(21, Surface { primary: true, ..staging(Vendor::Amd, SCREEN) });
    let not_supported = Status::NOT_SUPPORTED;
    assert_eq!(refused(&guest.send(CopyToStaging { target: 20, ..of_window() })), not_supported);
    assert_eq!(refused(&guest.send(CopyToStaging { source: 20, ..of_window() })), not_supported);
    // A screen's, but an app's present, or already there.
    assert_eq!(refused(&guest.send(CopyToStaging { private_size: 8, ..copy_of(1, SCREEN) })), not_supported);
    assert_eq!(refused(&guest.flip(21)), not_supported);
    assert!(guest.device.has_note("doesn't reach the guest's own pages"));
    assert_eq!(guest.device.card().work.asked, 0);
}

#[test]
fn what_the_card_refuses_is_answered() {
    let mut guest = guest_with_copies();
    guest.device.card().refuse_to_wake = true;
    assert_eq!(refused(&guest.send(of_window())), Status::NO_MEMORY);
    guest.device.card().refuse_to_wake = false;
    let answer = guest.send(of_window());
    guest.device.end_copies(u64::MAX);
    guest.device.reach(u64::MAX);
    done(&answer);
}

#[test]
fn a_picture_that_is_never_finished_holds_up_no_other_copy() {
    let mut guest = guest_with_copies();
    guest.device.end_copies(u64::MAX);
    let began = Instant::now();
    let never = guest.send(of_window());
    let of_never = guest.device.card().work.wakes.remove(0);
    let other = guest.send(duplicate());
    guest.device.reach(2);
    done(&other);
    assert!(began.elapsed() < PATIENCE);
    failed(&never);
    assert!(began.elapsed() >= PATIENCE);
    assert!(guest.device.has_note("doesn't get to the end of a picture that is to be copied"));
    // Far too late. Nobody waits for it any more, so it isn't made.
    signal(&of_never.1);
    guest.device.reach(u64::MAX);
    done(&guest.send(duplicate()));
    assert_eq!(guest.device.card().asked_for.len(), 2);
}

/// The guest may use its pages for something else once it was told of an error.
#[test]
fn a_copy_that_is_being_written_is_not_answered_before_that_is_over() {
    let owed = |number| Owed { number, until: Instant::now(), reply: Reply::new(|_| {}) };
    let mut state = State { owed: vec![owed(1), owed(2)], is_written: Some(1), ..Default::default() };
    let numbers = |taken: Vec<Owed>| taken.iter().map(|it| it.number).collect::<Vec<_>>();
    assert_eq!(numbers(state.take_owed(|_| true)), [2]);
    state.is_written = None;
    assert_eq!(numbers(state.take_owed(|_| true)), [1]);
}

#[test]
fn a_copy_that_does_not_end_holds_up_no_picture_of_the_screens() {
    let mut guest = guest_with_copies();
    let alive = [WINDOW, FOR_WINDOW].map(|number| guest.device.put(number, kernels(number, SIZE)));
    let endless = guest.send(of_window());
    guest.device.reach(1);
    wait_for_copies(&guest, 1);
    let behind = guest.send(of_window());
    guest.device.reach(u64::MAX);
    guest.whole(1);
    failed(&endless);
    failed(&behind);
    assert!(guest.device.has_note("a copy doesn't end"));
    guest.device.waits_for_note(&stands());
    assert_eq!(refused(&guest.send(of_window())), Status::UNSUCCESSFUL, "there are no others meanwhile");
    guest.whole(2);
    // The guest destroys both, and the card may still be at them.
    guest.device.card().allocations.retain(|number, _| ![WINDOW, FOR_WINDOW].contains(number));
    assert!(alive.iter().all(|it| Arc::strong_count(it) > 1));
    assert_eq!(guest.device.card().asked_for.len(), 1);

    assert!(!guest.device.has_note("a copy was only late"), "it may still be a fault");
    guest.device.end_copies(u64::MAX);
    let began = Instant::now();
    while alive.iter().any(|it| Arc::strong_count(it) > 1) {
        assert!(began.elapsed() < LIMIT, "they are held for good");
        thread::sleep(Duration::from_millis(1));
    }
    // It isn't quite over when it lets go of them.
    while guest.send(duplicate()).recv_timeout(LIMIT) != Ok(Some(Status::SUCCESS)) {
        assert!(began.elapsed() < LIMIT, "there are no more copies");
        thread::sleep(Duration::from_millis(1));
    }
    assert!(guest.device.has_note("a copy was only late"));
}

/// Each time, but not again and again.
#[test]
fn the_log_says_how_a_context_stands_that_doesnt_get_to_a_picture() {
    let mut guest = guest_with_copies();
    let count =
        |guest: &Guest| guest.device.notes.lock().unwrap().iter().filter(|&note| *note == stands()).count();
    for wanted in (1..=MOST_STANDS as usize).chain([MOST_STANDS as usize]) {
        failed(&guest.send(of_window()));
        let began = Instant::now();
        while count(&guest) < wanted {
            assert!(began.elapsed() < LIMIT, "it's said {} times", count(&guest));
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(count(&guest), wanted);
    }
}

#[test]
fn a_call_that_does_not_return_stops_nobody() {
    let mut guest = guest_with_copies();
    let gate = Arc::new(Event::new().unwrap());
    guest.device.card().gate = Some(Arc::clone(&gate));
    guest.device.end_copies(u64::MAX);
    guest.device.reach(u64::MAX);
    let stuck = guest.send(of_window());
    guest.whole(1);
    failed(&stuck);
    assert_eq!(refused(&guest.send(of_window())), Status::UNSUCCESSFUL);
    guest.whole(2);

    // The program ends, and its process with it.
    let Guest { device, screen, .. } = guest;
    let began = Instant::now();
    drop(screen);
    assert!(began.elapsed() < PATIENCE);
    gate.signal();
    while Arc::strong_count(&device) > 1 {
        assert!(began.elapsed() < LIMIT, "the thread stays");
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn only_so_many_copies_are_waited_for() {
    let mut guest = guest_with_copies();
    let answers: Vec<_> = (0..MOST_WAITING).map(|_| guest.send(of_window())).collect();
    assert_eq!(refused(&guest.send(of_window())), Status::UNSUCCESSFUL);
    guest.device.end_copies(u64::MAX);
    guest.device.reach(u64::MAX);
    answers.iter().for_each(done);
    done(&guest.send(of_window()));
}

#[test]
fn the_end_answers_all_that_wait_for_a_copy() {
    let mut guest = guest_with_copies();
    let under_way = guest.send(of_window());
    guest.device.reach(1);
    wait_for_copies(&guest, 1);
    let waiting = guest.send(duplicate());
    let Guest { device, screen, .. } = guest;
    let began = Instant::now();
    drop(screen);
    assert_eq!((under_way.recv_timeout(LIMIT), waiting.recv_timeout(LIMIT)), (Ok(None), Ok(None)));
    assert!(began.elapsed() < PATIENCE);
    while Arc::strong_count(&device) > 1 {
        assert!(began.elapsed() < LIMIT, "a thread stays");
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn it_is_the_same_with_the_other_vendors_data() {
    let mut guest = Guest::with(Vendor::Nvidia);
    guest.device.card().can_copy = true;
    let surface = Surface { primary: false, ..primary(Vendor::Nvidia, WINDOW, SIZE) };
    let backing = Backing::Host { resource: 0x1000 + FOR_WINDOW, allocation: 0x2000 + FOR_WINDOW };
    guest.device.put(WINDOW, surface);
    guest.device.put(FOR_WINDOW, Surface { backing, ..staging(Vendor::Nvidia, SIZE) });
    guest.device.end_copies(u64::MAX);
    guest.device.reach(u64::MAX);
    done(&guest.send(of_window()));
}
