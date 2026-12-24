//! What the service does with its machines as it stops itself, or as this PC shuts down.

use super::*;
use crate::requests::stop_all::{GRACE, Stops, UNMAKE_WAIT};

/// How a pretend machine's run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ended {
    ByItsGuest,
    AtOnce,
}

/// Runs a machine as both VMMs do: asked once its guest shuts down, which takes a moment, and asked again it's
/// ended at once.
fn shuts_down(sink: &dyn Sink, stop: &AtomicBool) -> Ended {
    is_asked(stop);
    sink.state(State::Stopping);
    goes(stop)
}

/// Waits for the machine to be asked to stop, and takes the wish.
fn is_asked(stop: &AtomicBool) {
    wait_until("the machine being asked to stop", || "no wish", || stop.swap(false, Ordering::SeqCst));
}

/// The moment that a guest takes to shut down. It's longer than the service takes to ask all of them.
fn goes(stop: &AtomicBool) -> Ended {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(1) {
        if stop.swap(false, Ordering::SeqCst) {
            return Ended::AtOnce;
        }
        thread::sleep(Duration::from_millis(5));
    }
    Ended::ByItsGuest
}

/// A service with a machine called win that runs as `run` says, and how each run of it ended.
fn with_a_machine(
    test: &str,
    run: impl Fn(&dyn Sink, &AtomicBool) -> Ended + Send + Sync + 'static,
) -> (Setup, Arc<Mutex<Vec<Ended>>>) {
    let ended = Arc::<Mutex<Vec<_>>>::default();
    let kept = Arc::clone(&ended);
    let boots: Box<Boots> = Box::new(move |_, sink, stop, _| {
        let how = run(sink.as_ref(), &stop);
        kept.lock().unwrap().push(how);
        sink.state(State::Off);
        Ok(())
    });
    let setup = setup(test, Pretend { boots: Some(boots), ..Pretend::default() });
    // What the service ends as it starts is no part of this.
    setup.service.work.ended.lock().unwrap().clear();
    ask(&setup.service, Request::Create { machine: new_machine(&setup, "win") });
    assert_eq!(ask(&setup.service, Request::Start { name: "win".into() }), [Answer::Ok]);
    (setup, ended)
}

/// The service stops, and nothing of it ends the machine but its guest.
fn stops_with_its_guest(setup: &Setup, ended: &Mutex<Vec<Ended>>) {
    setup.service.stop_all(waits::LIMIT, Stops::Alone);
    assert_eq!(*ended.lock().unwrap(), [Ended::ByItsGuest]);
    assert!(setup.service.machines().lock()["win"].idle());
    assert!(setup.service.work.ended.lock().unwrap().is_empty());
    assert!(setup.service.work.hurried.lock().unwrap().is_empty(), "it had time left");
}

#[test]
fn a_running_machine_is_asked_and_waited_for() {
    let (setup, ended) = with_a_machine("all-running", |sink, stop| {
        sink.state(State::Running);
        shuts_down(sink, stop)
    });
    wait_for(&setup.service, "win", State::Running);
    stops_with_its_guest(&setup, &ended);
}

#[test]
fn a_machine_that_is_shutting_down_already_is_waited_for_and_not_asked_again() {
    let (setup, ended) = with_a_machine("all-stopping", |sink, stop| {
        sink.state(State::Running);
        shuts_down(sink, stop)
    });
    wait_for(&setup.service, "win", State::Running);
    assert_eq!(ask(&setup.service, Request::Stop { name: "win".into() }), [Answer::Ok]);
    wait_for(&setup.service, "win", State::Stopping);
    stops_with_its_guest(&setup, &ended);
}

/// Its VMM has it go on first, so that its guest hears it.
#[test]
fn a_paused_machine_is_asked_like_a_running_one() {
    let (setup, ended) = with_a_machine("all-paused", |sink, stop| {
        sink.state(State::Running);
        sink.state(State::Paused);
        shuts_down(sink, stop)
    });
    wait_for(&setup.service, "win", State::Paused);
    stops_with_its_guest(&setup, &ended);
}

/// Guesthouse's own VMM takes the wish before its guest can be asked, and says that it's stopping only then.
#[test]
fn a_machine_that_was_asked_while_it_started_is_not_asked_again() {
    let (setup, ended) = with_a_machine("all-starting", |sink, stop| {
        sink.state(State::Starting);
        is_asked(stop);
        sink.state(State::Installing);
        goes(stop)
    });
    wait_for(&setup.service, "win", State::Starting);
    assert_eq!(ask(&setup.service, Request::Stop { name: "win".into() }), [Answer::Ok]);
    // Its stand-in for the wish being taken.
    wait_for(&setup.service, "win", State::Installing);
    stops_with_its_guest(&setup, &ended);
}

/// On Hyper-V, a Windows that has just been set up is shut down for its card and started again, and nobody
/// asked for that.
#[test]
fn a_machine_that_restarts_for_its_card_is_asked_once_it_starts_again() {
    let (setup, ended) = with_a_machine("all-card", |sink, stop| {
        sink.state(State::Stopping);
        if goes(stop) == Ended::AtOnce {
            return Ended::AtOnce;
        }
        sink.state(State::Starting);
        shuts_down(sink, stop)
    });
    wait_for(&setup.service, "win", State::Stopping);
    stops_with_its_guest(&setup, &ended);
}

/// Guesthouse's own VMM finishes what it's writing when it's asked again, and not when its process is ended.
#[test]
fn a_guest_that_does_not_shut_down_in_its_time_is_stopped_by_asking_again() {
    let (setup, ended) = with_a_machine("all-again", |sink, stop| {
        sink.state(State::Running);
        is_asked(stop);
        sink.state(State::Stopping);
        is_asked(stop);
        Ended::AtOnce
    });
    wait_for(&setup.service, "win", State::Running);
    ask(&setup.service, Request::Stop { name: "win".into() });
    wait_for(&setup.service, "win", State::Stopping);
    setup.service.stop_all(Duration::from_secs(3), Stops::Alone);
    assert_eq!(*ended.lock().unwrap(), [Ended::AtOnce]);
    assert!(setup.service.machines().lock()["win"].idle());
    assert!(setup.service.work.ended.lock().unwrap().is_empty());
}

#[test]
fn no_machine_starts_once_the_service_stops() {
    let setup = setup("all-closing", Pretend::default());
    ask(&setup.service, Request::Create { machine: new_machine(&setup, "win") });
    setup.service.stop_all(Duration::ZERO, Stops::Alone);
    let answers = ask(&setup.service, Request::Start { name: "win".into() });
    let [Answer::Refused { reason }] = answers.as_slice() else { panic!("{answers:?}") };
    assert!(reason.contains("is stopping"), "{reason}");
    assert!(setup.service.machines().lock()["win"].idle());
}

#[test]
fn a_machine_that_was_asked_already_and_does_not_go_is_ended_after_the_same_time() {
    let ends = Arc::new(AtomicBool::new(false));
    let hangs = Arc::clone(&ends);
    let (setup, _) = with_a_machine("all-hangs", move |sink, stop| {
        sink.state(State::Running);
        is_asked(stop);
        sink.state(State::Stopping);
        wait_until("the test's end", || "a machine that hangs", || hangs.load(Ordering::SeqCst));
        Ended::AtOnce
    });
    wait_for(&setup.service, "win", State::Running);
    ask(&setup.service, Request::Stop { name: "win".into() });
    wait_for(&setup.service, "win", State::Stopping);
    let service = Arc::clone(&setup.service);
    let grace = Duration::from_millis(1500);
    let started = Instant::now();
    let stopping = thread::spawn(move || service.stop_all(grace, Stops::Alone));
    let state = || network::log(&setup.service, "win");
    let hurried = || !setup.service.work.hurried.lock().unwrap().is_empty();
    wait_until("the machine being asked by force", state, hurried);
    assert!(started.elapsed() >= grace / 3 * 2, "it had most of its time before that");
    wait_until("the machine being ended", state, || !setup.service.work.ended.lock().unwrap().is_empty());
    assert!(started.elapsed() >= grace, "it had its time");
    assert_eq!(*setup.service.work.ended.lock().unwrap(), ["guesthouse-win"]);
    assert_eq!(*setup.service.work.hurried.lock().unwrap(), ["guesthouse-win"], "and only once");
    ends.store(true, Ordering::SeqCst);
    stopping.join().unwrap();
}

/// This PC sleeps for an hour each time the service has looked at its machines, and they stand still then.
#[test]
fn a_sleep_of_this_pc_takes_no_time_from_the_guests() {
    let (setup, ended) = with_a_machine("all-sleeps", |sink, stop| {
        sink.state(State::Running);
        shuts_down(sink, stop)
    });
    wait_for(&setup.service, "win", State::Running);
    let (started, looks) = (Instant::now(), std::cell::Cell::new(0));
    setup.service.stop_all_by(waits::LIMIT, Stops::Alone, || {
        looks.set(looks.get() + 1);
        started + Duration::from_secs(3600) * looks.get()
    });
    assert!(looks.get() > 1, "it slept");
    assert_eq!(*ended.lock().unwrap(), [Ended::ByItsGuest]);
    assert!(setup.service.work.ended.lock().unwrap().is_empty());
    assert!(setup.service.work.hurried.lock().unwrap().is_empty(), "it had time left");
}

/// Windows ends the service by the clock as this PC shuts down, however seldom a busy one lets it look.
#[test]
fn a_stop_with_this_pc_goes_by_the_clock() {
    let ends = Arc::new(AtomicBool::new(false));
    let hangs = Arc::clone(&ends);
    let (setup, _) = with_a_machine("all-clock", move |sink, _| {
        sink.state(State::Running);
        wait_until("the test's end", || "a machine that hangs", || hangs.load(Ordering::SeqCst));
        Ended::AtOnce
    });
    wait_for(&setup.service, "win", State::Running);
    setup.service.work.ended.lock().unwrap().clear();
    let (started, looks) = (Instant::now(), std::cell::Cell::new(0));
    let gap = Duration::from_secs(9);
    setup.service.stop_all_by(GRACE, Stops::WithThisPc, || {
        looks.set(looks.get() + 1);
        started + gap * looks.get()
    });
    assert_eq!(*setup.service.work.hurried.lock().unwrap(), ["guesthouse-win"]);
    // It's ended on a thread of its own, which nobody waits for once the time is over.
    let ended = || !setup.service.work.ended.lock().unwrap().is_empty();
    wait_until("the machine being ended", || network::log(&setup.service, "win"), ended);
    assert_eq!(*setup.service.work.ended.lock().unwrap(), ["guesthouse-win"]);
    // The first look is at 0, and only the last one may be late.
    assert!(gap * (looks.get() - 1) < GRACE + UNMAKE_WAIT + gap, "{} looks", looks.get());
    ends.store(true, Ordering::SeqCst);
    wait_until(
        "the machine having gone",
        || network::log(&setup.service, "win"),
        || setup.service.machines().lock()["win"].idle(),
    );
}

#[test]
fn a_machine_that_cannot_be_ended_does_not_keep_the_others_from_being_ended() {
    let ends = Arc::new(AtomicBool::new(false));
    let hangs = Arc::clone(&ends);
    let (setup, _) = with_a_machine("all-end", move |sink, _| {
        sink.state(State::Running);
        wait_until("the test's end", || "a machine that hangs", || hangs.load(Ordering::SeqCst));
        Ended::AtOnce
    });
    ask(&setup.service, Request::Create { machine: new_machine(&setup, "two") });
    assert_eq!(ask(&setup.service, Request::Start { name: "two".into() }), [Answer::Ok]);
    wait_for(&setup.service, "win", State::Running);
    wait_for(&setup.service, "two", State::Running);
    setup.service.work.ended.lock().unwrap().clear();
    setup.service.work.ends_hang.store(true, Ordering::SeqCst);
    let service = Arc::clone(&setup.service);
    let stopping = thread::spawn(move || service.stop_all(Duration::ZERO, Stops::Alone));
    wait_until(
        "both being ended",
        || network::log(&setup.service, "win"),
        || setup.service.work.ended.lock().unwrap().len() == 2,
    );
    ends.store(true, Ordering::SeqCst);
    stopping.join().unwrap();
    setup.service.work.ends_hang.store(false, Ordering::SeqCst);
}

/// Windows ends the service once the time it was asked to wait is over, whatever its machines do then.
#[test]
fn the_whole_stop_fits_in_the_time_that_windows_waits() {
    use crate::requests::stop_all::{HURRY_AFTER, LAST_WRITES, ended_from};
    let setup = include_str!("../../../../installer/setup.ps1");
    let number = |name: &str| -> u64 {
        let line = setup.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix(" = "));
        line.expect("the installer sets it").trim().parse().unwrap()
    };
    let whole = GRACE + UNMAKE_WAIT;
    assert_eq!(whole, Duration::from_secs(85));
    // The service looks at its machines a few times a second, and says that it has stopped.
    let spare = Duration::from_secs(5);
    assert!(whole + spare <= Duration::from_millis(number("$preshutdownMs")));
    assert!(whole + spare <= Duration::from_secs(number("$stopWaitSeconds")));
    // One that is ended after its last writes has a moment to take its forwards away.
    assert_eq!(UNMAKE_WAIT - LAST_WRITES, Duration::from_secs(4));
    // Being late takes nothing from the last writes at first, and never makes the whole longer.
    let late = |seconds| ended_from(GRACE + Duration::from_secs(seconds), GRACE);
    assert_eq!([late(0), late(3), late(4)], [81, 84, 85].map(Duration::from_secs));
    assert_eq!(late(10), whole);
    // The VMM may take two seconds to answer, and two more for what it was asked before.
    #[cfg(windows)]
    assert!(
        LAST_WRITES >= guesthouse_host_windows::windows::native_vmm::LAST_WRITES + Duration::from_secs(4)
    );
    // A guest that is asked by force needs a while to shut down.
    assert_eq!(GRACE - HURRY_AFTER, Duration::from_secs(20));
}
