// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Cards that are lost, slow or not up to it, and guests that do too much, with the cards of [`super::stand_in`].

use super::stand_in::StandIn;
use super::*;
use crate::os::pipe_tests::{has_client, spoil};

/// Another size, so that the viewer gets a new ring.
const OTHER: RamFbConfig = mode(0x200_0000, 640, 480, 2560);

fn wait_until_copying(guest: &Guest<StandIn>) {
    wait_until("no copy is begun", || guest.sink.sink().studio.is_copying());
}

/// Show pictures until this one comes.
fn wait_for(viewer: &mut Viewer, wanted: &Seen) {
    let started = Instant::now();
    while viewer.show() != *wanted {
        assert!(started.elapsed() < LIMIT);
    }
}

#[test]
fn a_viewer_gets_its_picture_back_after_the_card_was_lost() {
    for during_a_copy in [false, true] {
        let cards = StandIn::for_software();
        let guest = Guest::with_cards(cards.clone());
        guest.draw(&ODD, 1);
        guest.set_mode(&ODD);
        let mut viewer = Viewer::connect(&guest.name);
        viewer.show();
        guest.settle(&mut viewer);
        if during_a_copy {
            cards.rules().slow = cards.names();
            guest.draw(&ODD, 2);
            wait_until_copying(&guest);
        }
        cards.lose_all();
        cards.rules().slow.clear();
        // Also if the guest draws nothing new, as the textures are lost too. The card can be opened again only
        // after all of the lost one is gone, as Windows wants it.
        wait_for(&mut viewer, &guest.draw(&ODD, if during_a_copy { 2 } else { 1 }));
        assert_eq!(cards.rules().opened.len(), 2);

        // If that happens again at once, it may be our doing, and the card is left alone for a while.
        guest.settle(&mut viewer);
        cards.lose_all();
        wait_until("it is not let go of", || !cards.in_use());
        thread::sleep(Duration::from_millis(1500));
        assert_eq!(cards.rules().opened.len(), 2);
        assert!(guest.sink.sink().viewer.is_some());
    }
}

#[test]
fn what_a_slow_card_still_uses_is_kept_until_it_is_done_and_then_freed() {
    let cards = StandIn::for_software();
    let guest = Guest::with_cards(cards.clone());
    guest.draw(&ODD, 1);
    guest.set_mode(&ODD);
    let mut viewer = Viewer::connect(&guest.name);
    viewer.show();
    guest.settle(&mut viewer);
    cards.rules().slow = cards.names();
    guest.draw(&ODD, 2);
    wait_until_copying(&guest);
    drop(viewer);
    wait_until("the viewer still counts", || guest.sink.sink().viewer.is_none());
    thread::sleep(Duration::from_millis(100));
    assert!(cards.in_use());

    // The next viewer waits for that, and is then served as always.
    let mut viewer = Viewer::connect(&guest.name);
    thread::sleep(Duration::from_millis(100));
    cards.speed_up();
    wait_for(&mut viewer, &guest.draw(&ODD, 3));
    drop(viewer);
    wait_until("something is kept", || !cards.in_use());

    // The same for a card that is lost then.
    let mut viewer = Viewer::connect(&guest.name);
    viewer.show();
    guest.settle(&mut viewer);
    cards.rules().slow = cards.names();
    guest.draw(&ODD, 4);
    wait_until_copying(&guest);
    drop(viewer);
    wait_until("the viewer still counts", || guest.sink.sink().viewer.is_none());
    cards.lose_all();
    wait_until("something is kept", || !cards.in_use());
}

#[test]
fn a_viewer_is_shown_the_picture_on_the_next_card_if_the_first_is_not_up_to_it() {
    let cards = StandIn::for_all();
    let names = cards.names();
    let [others @ .., last] = &names[..] else { panic!("Windows always has its own program") };
    cards.rules().refuse = others.to_vec();
    let guest = Guest::with_cards(cards.clone());
    let drawn = guest.draw(&ODD, 1);
    guest.set_mode(&ODD);
    let mut viewer = Viewer::connect(&guest.name);
    assert!(viewer.show() == drawn);
    assert_eq!(cards.rules().opened, names);
    // This one has its textures there now, and stays with that card whatever happens to it.
    guest.settle(&mut viewer);
    cards.rules().refuse = vec![last.clone()];
    guest.draw(&OTHER, 2);
    guest.set_mode(&OTHER);
    wait_until("it is not said", || guest.complaints() == names.len());
    assert!(cards.rules().opened[names.len()..].iter().all(|name| name == last));
    // None at all is no reason to send a viewer away either.
    cards.rules().refuse = names.clone();
    let mut viewer = Viewer::connect(&guest.name);
    wait_until("it is not said", || guest.complaints() == names.len());
    cards.rules().refuse.clear();
    let drawn = guest.draw(&OTHER, 3);
    wait_for(&mut viewer, &drawn);
}

#[test]
fn the_next_viewer_doesnt_wait_for_a_card_that_hangs() {
    let cards = StandIn::for_all();
    let names = cards.names();
    let guest = Guest::with_cards(cards.clone());
    guest.draw(&ODD, 1);
    guest.set_mode(&ODD);
    let mut viewer = Viewer::connect(&guest.name);
    viewer.show();
    guest.settle(&mut viewer);
    cards.rules().slow = names[..1].to_vec();
    guest.draw(&ODD, 2);
    wait_until_copying(&guest);
    if names.len() < 2 {
        println!("not all of it tested: this PC has no second card");
        return cards.speed_up();
    }
    let mut next = Viewer::connect(&guest.name);
    wait_for(&mut next, &guest.draw(&ODD, 3));
    assert!(cards.in_use(), "the first one still has a copy under way");
    cards.speed_up();
}

#[test]
fn a_guest_cannot_fill_the_log() {
    let cards = StandIn::for_software();
    let guest = Guest::with_cards(cards.clone());
    let red = Format { fourcc: DRM_FORMAT_XRGB8888, modifier: LINEAR };
    let mut viewer = Viewer::with_formats(&guest.name, &[red]);
    let unknown = [DRM_FORMAT_XBGR8888, DRM_FORMAT_ABGR8888].map(|fourcc| RamFbConfig { fourcc, ..ODD });
    // A picture that starts in the middle of a pixel is another that can't be shown.
    let odd = RamFbConfig { addr: ODD.addr + 1, ..ODD };
    wait_until("it doesn't say hello", || guest.sink.has_viewers());
    for _ in 0..2000 {
        for cfg in [unknown[0], odd, unknown[1]] {
            guest.set_mode(&cfg);
            guest.sink.publish_in_place(&guest.mem, &cfg);
        }
    }
    assert_eq!(guest.complaints(), 3);
    assert_eq!(guest.sink.sink().complaints.left, Complaints::MOST - 3);
    // None of it is a card's fault, which would be left alone for a while.
    assert!(cards.rules().opened.is_empty());
    // The viewer is still there for the next one.
    let drawn = guest.draw(&ODD, 1);
    guest.set_mode(&ODD);
    assert!(viewer.show() == drawn);

    // Not with ever new viewers either, or with other words.
    let mut complaints = Complaints::new();
    for n in 0..100 {
        complaints.say(format!("{n}"));
    }
    assert_eq!((complaints.said.len(), complaints.left), (Complaints::MOST as usize, 0));
    // One more after a while.
    complaints.grown -= Complaints::EVERY;
    complaints.say("late".to_string());
    complaints.say("later".to_string());
    assert!(complaints.said.contains("late") && !complaints.said.contains("later"));
}

#[test]
fn a_guest_that_changes_its_mode_all_the_time_costs_little_and_its_last_mode_is_shown() {
    let cards = StandIn::for_software();
    let guest = Guest::with_cards(cards.clone());
    let started = Instant::now();
    let done = AtomicU32::new(0);
    thread::scope(|scope| {
        // It gives all textures back at once, which is the most that a viewer can do for the guest.
        scope.spawn(|| {
            let mut viewer = Viewer::connect(&guest.name);
            while done.load(Ordering::SeqCst) == 0 {
                let _ = viewer.show_within(Duration::from_millis(10));
            }
            wait_for(&mut viewer, &guest.draw(&OTHER, 1));
        });
        for change in 0.. {
            guest.set_mode(if change % 2 == 0 { &ODD } else { &OTHER });
            thread::sleep(Duration::from_millis(1));
            if started.elapsed() > Duration::from_millis(1500) {
                break;
            }
        }
        guest.set_mode(&OTHER);
        done.store(1, Ordering::SeqCst);
    });
    let most = |apart: Duration| (started.elapsed().as_millis() / apart.as_millis()) as usize + 2;
    let rules = cards.rules();
    assert!(rules.textures <= RING_SLOTS * most(RINGS_APART), "{}", rules.textures);
    assert!(rules.pictures <= most(MAPPINGS_APART), "{}", rules.pictures);
    drop(rules);

    // The same size at another place needs no new textures, but is mapped anew.
    let mut viewer = Viewer::connect(&guest.name);
    viewer.show();
    let (before, started) = (cards.rules().pictures, Instant::now());
    while started.elapsed() < Duration::from_millis(500) {
        for addr in [OTHER.addr, OTHER.addr + 4096] {
            guest.set_mode(&RamFbConfig { addr, ..OTHER });
            thread::sleep(Duration::from_millis(1));
        }
        let _ = viewer.show_within(Duration::from_millis(1));
    }
    let most = (started.elapsed().as_millis() / MAPPINGS_APART.as_millis()) as usize + 2;
    let pictures = cards.rules().pictures - before;
    assert!(pictures <= most, "{pictures} in {:?}", started.elapsed());
}

#[test]
fn no_half_drawn_picture_stays() {
    for paused in [false, true] {
        let cards = StandIn::for_software();
        let guest = Guest::with_cards(cards.clone());
        let drawn = guest.draw(&ODD, 1);
        // While it is copied the guest draws, and by the end of that it is back at what it had before.
        let half = Arc::clone(&guest.mem);
        cards.rules().before = Some(Box::new(move || drop(draw(&half, &ODD, 2))));
        let back = Arc::clone(&guest.mem);
        cards.rules().after = Some(Box::new(move || drop(draw(&back, &ODD, 1))));
        guest.set_mode(&ODD);
        guest.ramfb.set_paused(paused);
        let mut viewer = Viewer::connect(&guest.name);
        assert!(viewer.show() != drawn, "the stand-in had to show the other picture first");
        assert!(viewer.show() == drawn);
        guest.settle(&mut viewer);
        // What is drawn after a copy comes too, also if the guest is paused right then.
        guest.ramfb.set_paused(false);
        let (last, ramfb) = (Arc::clone(&guest.mem), Arc::clone(&guest.ramfb));
        cards.rules().after = Some(Box::new(move || {
            draw(&last, &ODD, 4);
            ramfb.set_paused(paused);
        }));
        guest.draw(&ODD, 3);
        wait_until("it isn't copied", || cards.rules().after.is_none());
        let wanted = guest.draw(&ODD, 4);
        wait_for(&mut viewer, &wanted);
    }
}

#[test]
fn a_place_that_is_lost_takes_nothing_else_with_it() {
    let guest = Guest::with_cards(StandIn::for_software());
    guest.set_mode(&ODD);
    let mut sink = guest.sink.sink();
    // Somebody comes, and before that is seen, their place breaks.
    let _nobody = Client::connect(&guest.name);
    let ends = &mut sink.ends;
    let taken = ends.iter().position(|end| has_client(end.as_ref().unwrap())).unwrap();
    spoil(ends[taken].as_mut().unwrap());
    drop(sink);
    wait_until("it is still there", || {
        guest.sink.service();
        guest.sink.sink().ends[taken].is_none()
    });
    // The other one still works, for one viewer after the other.
    for seed in 0..3 {
        wait_for(&mut Viewer::connect(&guest.name), &guest.draw(&ODD, seed));
    }
    guest.sink.service();
}

/// A guest whose publisher is in a call to the graphics driver that never returns.
fn with_a_hanging_driver() -> Guest<StandIn> {
    let cards = StandIn::for_software();
    let guest = Guest::with_cards(cards.clone());
    cards.rules().hang = true;
    guest.set_mode(&ODD);
    let _viewer = Viewer::connect(&guest.name);
    wait_until("it isn't asked for a copy", || cards.is_hanging());
    guest
}

/// For the tests of a whole machine, to have it in the place of its own.
pub(crate) fn hanging_publisher() -> RamFbPublisher {
    with_a_hanging_driver().publisher
}

#[test]
fn a_publisher_whose_card_never_returns_is_left_behind() {
    let mut guest = with_a_hanging_driver();
    // The guest notices nothing.
    guest.set_mode(&OTHER);
    guest.ramfb.set_paused(true);
    guest.ramfb.reset();
    assert!(!guest.publisher.stop_within(Some(Duration::from_millis(100))));
    // Nor does the drop of it wait.
}

#[test]
fn a_viewer_that_never_reads_is_left_with_no_handles() {
    let guest = Guest::with_cards(StandIn::for_software());
    guest.draw(&ODD, 1);
    guest.set_mode(&ODD);
    let mut viewer = OtherProcess::start(&guest.name);
    let mut handles = Vec::new();
    wait_until("it is given nothing", || {
        handles = guest.sink.sink().viewer.as_ref().map_or(Vec::new(), |viewer| viewer.untold());
        handles.len() == RING_SLOTS
    });
    let mut open = |handles: &[u64]| {
        handles.iter().filter(|handle| viewer.ask(&format!("open {handle}")) == "true").count()
    };
    assert_eq!(open(&handles), RING_SLOTS);
    let _next = Viewer::connect(&guest.name);
    wait_until("it is still there", || {
        guest.sink.sink().viewer.as_ref().is_some_and(|viewer| viewer.untold() != handles)
    });
    assert_eq!(open(&handles), 0);
}
