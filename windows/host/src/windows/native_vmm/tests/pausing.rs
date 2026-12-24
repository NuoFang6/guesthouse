//! Pause and Continue, and what a wish to stop does to a guest that is paused, or is about to be.

use super::super::stopping::{BY_SERVICE_AFTER, LATE_AFTER, Stopping};
use super::stops::{EndsVmm, SECOND, go_on_through, waits};
use super::*;
use guesthouse_hcs::control::Stop;
use std::io::{Error, ErrorKind};
use std::sync::atomic::AtomicUsize;

/// A VMM whose guest hears its power button only while it runs, and goes then if it's in `ends`.
#[derive(Default)]
struct Guest<'a> {
    held: AtomicBool,
    pauses: AtomicUsize,
    /// How often it was pressed while it ran, and while it was held.
    pressed: AtomicUsize,
    unheard: AtomicUsize,
    /// How often it was asked by force, which counts as a press too.
    forced: AtomicUsize,
    /// The VMM won't hold it, or won't let it go.
    keeps_running: AtomicBool,
    keeps_held: AtomicBool,
    /// It's held, or not, but the VMM's answer to `stop` doesn't come.
    silent: AtomicBool,
    /// The VMM takes its time over `stop` until this is taken away.
    slow: AtomicBool,
    ends: Option<&'a Vmm>,
}

impl VmmControl for Guest<'_> {
    fn is_running(&self) -> std::io::Result<Option<bool>> {
        Ok(Some(!self.held.load(Ordering::SeqCst)))
    }

    fn stop(&self) -> std::io::Result<Stop> {
        self.pauses.fetch_add(1, Ordering::SeqCst);
        until("it's never let go", || !self.slow.load(Ordering::SeqCst));
        let keeps_running = self.keeps_running.load(Ordering::SeqCst);
        self.held.store(!keeps_running, Ordering::SeqCst);
        match (self.silent.load(Ordering::SeqCst), keeps_running) {
            (true, _) => Ok(Stop::Unconfirmed(ErrorKind::TimedOut.into())),
            (false, true) => Err(Error::other("a processor is busy")),
            (false, false) => Ok(Stop::Held),
        }
    }

    fn cont(&self) -> std::io::Result<()> {
        if self.keeps_held.load(Ordering::SeqCst) {
            return Err(Error::other("time stands still"));
        }
        self.held.store(false, Ordering::SeqCst);
        Ok(())
    }

    fn powerdown(&self) -> std::io::Result<()> {
        if self.held.load(Ordering::SeqCst) {
            self.unheard.fetch_add(1, Ordering::SeqCst);
            return Ok(());
        }
        self.pressed.fetch_add(1, Ordering::SeqCst);
        self.ends.map_or(Ok(()), |vmm| vmm.end().map_err(Error::other))
    }

    fn powerdown_by_force(&self) -> std::io::Result<()> {
        self.forced.fetch_add(1, Ordering::SeqCst);
        self.powerdown()
    }
}

/// One whose VMM answers, and where it's told how it stands.
fn up() -> (Hold, Watched) {
    let (hold, watched) = (Hold::default(), Watched::default());
    hold.is_up(watched.kept.as_ref());
    (hold, watched)
}

#[test]
fn a_guest_is_paused_once_and_goes_on_once() {
    let ((hold, watched), guest) = (up(), Guest::default());
    let sink: &dyn Sink = watched.kept.as_ref();
    hold.go_on(&guest, sink).unwrap();
    hold.pause(&guest, sink).unwrap();
    hold.pause(&guest, sink).unwrap();
    assert!(guest.held.load(Ordering::SeqCst));
    assert_eq!(guest.pauses.load(Ordering::SeqCst), 1);
    hold.go_on(&guest, sink).unwrap();
    assert!(!guest.held.load(Ordering::SeqCst));
    assert_eq!(watched.states(), [State::Running, State::Paused, State::Running]);
}

#[test]
fn a_guest_is_not_paused_before_its_vmm_answers_nor_after_it_has_ended() {
    let ((hold, watched), guest) = ((Hold::default(), Watched::default()), Guest::default());
    let sink: &dyn Sink = watched.kept.as_ref();
    assert_eq!(hold.pause(&guest, sink).unwrap_err(), "is still starting.");
    hold.is_up(sink);
    hold.pause(&guest, sink).unwrap();
    hold.over();
    assert_eq!(hold.go_on(&guest, sink).unwrap_err(), "is still starting.");
    assert!(watched.running.pause("guesthouse-test", true, sink).is_err(), "none of that name runs");
    assert_eq!(watched.states(), [State::Running, State::Paused]);
}

#[test]
fn a_guest_that_cannot_be_held_runs_on_and_one_that_cannot_go_on_stays_paused() {
    let ((hold, watched), guest) = (up(), Guest::default());
    let sink: &dyn Sink = watched.kept.as_ref();
    guest.keeps_running.store(true, Ordering::SeqCst);
    for silent in [false, true] {
        guest.silent.store(silent, Ordering::SeqCst);
        let error = hold.pause(&guest, sink).unwrap_err();
        assert!(error.starts_with("couldn't be paused, so it runs on"), "{error}");
    }
    assert_eq!(watched.states(), [State::Running]);

    // Held, but the VMM doesn't say that all is written. That isn't kept from the person.
    guest.keeps_running.store(false, Ordering::SeqCst);
    let problems = || watched.log().iter().filter(|event| matches!(event, Event::Problem(_))).count();
    assert_eq!(problems(), 0);
    let error = hold.pause(&guest, sink).unwrap_err();
    assert!(error.starts_with("is paused, but not everything may be on its disks yet"), "{error}");
    assert!(watched.said(&Event::Problem(format!("It {error}"))));
    assert_eq!(problems(), 1);
    guest.keeps_held.store(true, Ordering::SeqCst);
    let error = hold.go_on(&guest, sink).unwrap_err();
    assert!(error.contains("still paused") && error.contains("time stands still"), "{error}");
    assert_eq!(watched.states(), [State::Running, State::Paused]);
    guest.keeps_held.store(false, Ordering::SeqCst);
    hold.go_on(&guest, sink).unwrap();
    assert_eq!(watched.states(), [State::Running, State::Paused, State::Running]);
}

/// Runs `meanwhile` beside the watch over a guest that goes once it hears its power button, and says how the
/// machine stood.
fn watched_beside(set: impl FnOnce(&Guest), meanwhile: impl FnOnce(&Guest, &Vmm, &Watched)) -> Vec<State> {
    let watched = Watched::default();
    let listed = watched.running.begin("guesthouse-test").unwrap();
    let cmd = PathBuf::from(std::env::var_os("ComSpec").unwrap());
    let (child, _errors) = start_in(&listed.vmm, &cmd, &["/d", "/c", WAITS]).unwrap();
    let (child, vmm) = (Child::Free(child), &*listed.vmm);
    let guest = Guest { ends: Some(vmm), ..Guest::default() };
    set(&guest);
    thread::scope(|scope| {
        let sink: &dyn Sink = watched.kept.as_ref();
        let ran = scope.spawn(|| watch(&child, vmm, &guest, sink, &watched.stop, waits(LIMIT, LIMIT)));
        // Ended here too when one of these fails.
        let _ended = EndsVmm(vmm);
        watched.wait_for(&Event::State(State::Running));
        meanwhile(&guest, vmm, &watched);
        until("the guest never goes", || ran.is_finished());
        assert!(ran.join().unwrap().unwrap().1, "it was asked");
    });
    assert_eq!(guest.pressed.load(Ordering::SeqCst), 1);
    assert_eq!(guest.unheard.load(Ordering::SeqCst), 0, "pressed while it couldn't hear");
    watched.states()
}

#[test]
fn a_paused_guest_goes_on_before_it_is_asked_to_shut_down() {
    let states = watched_beside(
        |_| (),
        |guest, vmm, watched| {
            vmm.hold.pause(guest, watched.kept.as_ref()).unwrap();
            watched.stop.store(true, Ordering::SeqCst);
        },
    );
    assert_eq!(states, [State::Running, State::Paused, State::Stopping]);
}

#[test]
fn a_guest_that_does_not_go_on_is_tried_again_until_it_does() {
    let states = watched_beside(
        |guest| guest.keeps_held.store(true, Ordering::SeqCst),
        |guest, vmm, watched| {
            vmm.hold.pause(guest, watched.kept.as_ref()).unwrap();
            watched.stop.store(true, Ordering::SeqCst);
            watched.wait_until(
                |event| matches!(event, Event::Problem(said) if said.contains("it wouldn't continue")),
            );
            guest.keeps_held.store(false, Ordering::SeqCst);
        },
    );
    assert_eq!(states, [State::Running, State::Paused, State::Stopping]);
}

/// As the service stops, there may be no more time by then. That wish is kept for when the guest hears it.
#[test]
fn a_paused_guest_without_time_is_asked_by_force_once_it_goes_on() {
    let states = watched_beside(
        |guest| guest.keeps_held.store(true, Ordering::SeqCst),
        |guest, vmm, watched| {
            vmm.hold.pause(guest, watched.kept.as_ref()).unwrap();
            vmm.hurries.store(true, Ordering::SeqCst);
            watched.stop.store(true, Ordering::SeqCst);
            watched.wait_until(|event| matches!(event, Event::Problem(_)));
            thread::sleep(POLL * 3);
            assert_eq!(guest.forced.load(Ordering::SeqCst), 0, "it can't hear that yet");
            assert!(vmm.hurries.load(Ordering::SeqCst));
            guest.keeps_held.store(false, Ordering::SeqCst);
            until("it's never asked by force", || guest.forced.load(Ordering::SeqCst) == 1);
        },
    );
    assert_eq!(states, [State::Running, State::Paused, State::Stopping]);
}

/// The disks can take the VMM a while. The wish to stop waits for them, and the pause isn't told any more.
#[test]
fn a_guest_asked_to_shut_down_while_it_is_being_paused_goes_on_and_is_asked() {
    let states = watched_beside(
        |guest| guest.slow.store(true, Ordering::SeqCst),
        |guest, vmm, watched| {
            let sink: &dyn Sink = watched.kept.as_ref();
            thread::scope(|scope| {
                let pausing = scope.spawn(|| vmm.hold.pause(guest, sink));
                until("it's never paused", || guest.pauses.load(Ordering::SeqCst) > 0);
                assert!(vmm.hold.pause(guest, sink).unwrap_err().contains("already"));
                watched.stop.store(true, Ordering::SeqCst);
                watched.wait_for(&Event::State(State::Stopping));
                assert_eq!(vmm.hold.pause(guest, sink).unwrap_err(), "is shutting down.");
                thread::sleep(POLL * 3);
                guest.slow.store(false, Ordering::SeqCst);
                pausing.join().unwrap().unwrap();
            });
        },
    );
    assert_eq!(states, [State::Running, State::Stopping]);
}

/// One that hears its button first has two minutes for it, and they begin once it can hear it.
#[test]
fn the_time_of_a_guest_that_is_asked_begins_when_it_goes_on() {
    let (watched, vmm, guest) = (Watched::default(), Vmm::new().unwrap(), Guest::default());
    let sink: &dyn Sink = watched.kept.as_ref();
    vmm.button_first.store(true, Ordering::SeqCst);
    vmm.hold.is_up(sink);
    vmm.hold.pause(&guest, sink).unwrap();
    guest.keeps_held.store(true, Ordering::SeqCst);
    let mut stopping = Stopping::new(SECOND * 5, LATE_AFTER);
    stopping.wish(true, &vmm, sink);
    let started = Instant::now();
    let mut asked = |from: u32, to: u32| {
        go_on_through(&mut stopping, (started, from, to), &vmm, &guest, sink);
        let [pressed, forced, unheard] =
            [&guest.pressed, &guest.forced, &guest.unheard].map(|count| count.load(Ordering::SeqCst));
        assert_eq!(unheard, 0);
        (pressed - forced, forced)
    };
    let its_time = (LATE_AFTER + BY_SERVICE_AFTER).as_secs() as u32;
    assert_eq!(asked(0, its_time * 2), (0, 0));
    guest.keeps_held.store(false, Ordering::SeqCst);
    let goes_on = its_time * 2 + 1;
    assert_eq!(asked(goes_on, goes_on), (1, 0));
    assert_eq!(asked(goes_on + 1, goes_on + 10), (2, 0));
    assert_eq!(asked(goes_on + 11, goes_on + its_time - 1), (2, 0));
    assert_eq!(asked(goes_on + its_time, goes_on + its_time), (2, 1));
}
