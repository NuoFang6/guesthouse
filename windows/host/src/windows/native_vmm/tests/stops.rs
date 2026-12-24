//! What happens to a wish to stop, and to a guest that never stops restarting.

use super::super::stopping::{BY_SERVICE_AFTER, SETS_UP_WITHIN};
use super::*;
use crate::native_vmm::GuestNetwork;
use crate::windows::native_vmm::restarts::{MOST_QUICK_RESTARTS, QUICK_RESTART};
use guesthouse_hcs::control::Stop;
use std::io::ErrorKind;
use std::sync::OnceLock;
use std::sync::atomic::AtomicUsize;

/// A VMM's control pipe that isn't there until it's said to be.
#[derive(Default)]
struct Late {
    there: AtomicBool,
    pressed: AtomicUsize,
}

impl Late {
    fn answer<T>(&self, answer: T) -> std::io::Result<T> {
        if self.there.load(Ordering::SeqCst) { Ok(answer) } else { Err(ErrorKind::NotFound.into()) }
    }
}

impl VmmControl for Late {
    fn is_running(&self) -> std::io::Result<Option<bool>> {
        self.answer(Some(true))
    }

    fn powerdown(&self) -> std::io::Result<()> {
        self.answer(())?;
        self.pressed.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

/// For a guest that may be silent and keeps its network.
pub(super) fn waits<'a>(patience: Duration, second_press_after: Duration) -> Waits<'a> {
    Waits { patience, second_press_after, silence: None, network_is_gone: &|| false }
}

#[test]
fn a_stop_asked_for_while_the_vmm_starts_is_kept_until_the_vmm_takes_it() {
    let (watched, control) = (Watched::default(), Late::default());
    let listed = watched.running.begin("guesthouse-test").unwrap();
    let cmd = PathBuf::from(std::env::var_os("ComSpec").unwrap());
    let (child, _errors) = start_in(&listed.vmm, &cmd, &["/d", "/c", WAITS]).unwrap();
    let child = Child::Free(child);
    watched.stop.store(true, Ordering::SeqCst);
    thread::scope(|scope| {
        let sink: &dyn Sink = watched.kept.as_ref();
        let vmm = &listed.vmm;
        let ran = scope.spawn(|| watch(&child, vmm, &control, sink, &watched.stop, waits(LIMIT * 2, LIMIT)));
        // Ended here too when one of these fails.
        let _ended = EndsVmm(vmm);
        until("the wish isn't noticed", || !watched.stop.load(Ordering::SeqCst));
        thread::sleep(POLL * 3);
        assert_eq!(watched.states(), [], "nothing has happened yet");
        control.there.store(true, Ordering::SeqCst);
        until("the guest is never asked", || control.pressed.load(Ordering::SeqCst) > 0);
        thread::sleep(POLL * 3);
        assert_eq!(control.pressed.load(Ordering::SeqCst), 1, "it's asked once");
        assert_eq!(watched.states(), [State::Running, State::Stopping]);
        watched.stop.store(true, Ordering::SeqCst);
        assert!(ran.join().unwrap().unwrap().1, "it was asked");
    });
    assert!(!watched.has_a_problem());
}

/// The power button of a guest that shuts down at the press of the number `goes_at`. The VMM takes the press
/// `unanswered` too, but doesn't answer.
struct Sleeper<'a> {
    vmm: &'a Vmm,
    goes_at: usize,
    unanswered: usize,
    pressed: AtomicUsize,
}

impl VmmControl for Sleeper<'_> {
    fn is_running(&self) -> std::io::Result<Option<bool>> {
        Ok(Some(true))
    }

    fn powerdown(&self) -> std::io::Result<()> {
        let press = self.pressed.fetch_add(1, Ordering::SeqCst) + 1;
        if press == self.goes_at {
            self.vmm.end().unwrap();
        }
        if press == self.unanswered { Err(ErrorKind::TimedOut.into()) } else { Ok(()) }
    }
}

/// How often a guest that goes at the press `goes_at` is pressed when it's asked to stop. `meanwhile` gets its
/// button and the wish to stop.
fn presses(
    goes_at: usize,
    second_press_after: Duration,
    meanwhile: impl FnOnce(&Sleeper, &AtomicBool),
) -> usize {
    stop_of(goes_at, usize::MAX, second_press_after, meanwhile).0
}

/// How often such a guest is pressed, and all that is said meanwhile.
fn stop_of(
    goes_at: usize,
    unanswered: usize,
    second_press_after: Duration,
    meanwhile: impl FnOnce(&Sleeper, &AtomicBool),
) -> (usize, Vec<Event>) {
    let watched = Watched::default();
    let listed = watched.running.begin("guesthouse-test").unwrap();
    let cmd = PathBuf::from(std::env::var_os("ComSpec").unwrap());
    let (child, _errors) = start_in(&listed.vmm, &cmd, &["/d", "/c", WAITS]).unwrap();
    let (child, vmm) = (Child::Free(child), &listed.vmm);
    let button = Sleeper { vmm, goes_at, unanswered, pressed: AtomicUsize::new(0) };
    watched.stop.store(true, Ordering::SeqCst);
    thread::scope(|scope| {
        let sink: &dyn Sink = watched.kept.as_ref();
        let ran = scope
            .spawn(|| watch(&child, vmm, &button, sink, &watched.stop, waits(LIMIT, second_press_after)));
        // Ended here too when one of these fails.
        let _ended = EndsVmm(vmm);
        meanwhile(&button, &watched.stop);
        until("the guest never goes", || ran.is_finished());
        assert!(ran.join().unwrap().unwrap().1, "it was asked");
    });
    assert!(!watched.has_a_problem());
    (button.pressed.into_inner(), watched.log())
}

#[test]
fn a_guest_that_only_wakes_at_the_first_press_is_pressed_once_more() {
    assert_eq!(presses(2, POLL * 2, |_, _| ()), 2);
}

#[test]
fn a_guest_that_goes_at_the_first_press_gets_no_second() {
    assert_eq!(presses(1, POLL * 5, |_, _| ()), 1);
}

#[test]
fn a_guest_that_stays_is_pressed_twice_and_no_more_and_the_next_stop_ends_it() {
    let pressed = presses(usize::MAX, POLL, |button, stop| {
        until("there's no second press", || button.pressed.load(Ordering::SeqCst) > 1);
        thread::sleep(POLL * 5);
        stop.store(true, Ordering::SeqCst);
    });
    assert_eq!(pressed, 2);
}

#[test]
fn a_second_press_without_an_answer_is_said_and_not_tried_again() {
    let (pressed, said) = stop_of(usize::MAX, 2, POLL, |button, stop| {
        until("there's no second press", || button.pressed.load(Ordering::SeqCst) > 1);
        thread::sleep(POLL * 5);
        stop.store(true, Ordering::SeqCst);
    });
    assert_eq!(pressed, 2);
    let is_it = |event: &&Event| matches!(event, Event::Note(text) if text.contains("a second time"));
    assert_eq!(said.iter().filter(is_it).count(), 1, "{said:?}");
}

#[test]
fn the_next_stop_ends_a_guest_without_waiting_for_the_second_press() {
    let pressed = presses(2, LIMIT * 2, |button, stop| {
        until("the guest is never asked", || button.pressed.load(Ordering::SeqCst) > 0);
        stop.store(true, Ordering::SeqCst);
    });
    assert_eq!(pressed, 1);
}

/// A VMM that is asked to end at once, and answers so.
struct Quits(Option<ErrorKind>);

impl VmmControl for Quits {
    fn is_running(&self) -> std::io::Result<Option<bool>> {
        Ok(Some(true))
    }

    fn powerdown(&self) -> std::io::Result<()> {
        panic!("it's to end at once")
    }

    fn quit(&self) -> std::io::Result<()> {
        self.0.map_or(Ok(()), |kind| Err(kind.into()))
    }
}

/// Without the answer it may have heard it all the same, as when the PC sleeps before that comes.
#[test]
fn a_sleep_of_this_pc_does_not_keep_the_vmm_from_writing_the_last_of_its_disks() {
    for answer in [None, Some(ErrorKind::TimedOut)] {
        let running = Running::default();
        let listed = running.begin("guesthouse-test").unwrap();
        let cmd = PathBuf::from(std::env::var_os("ComSpec").unwrap());
        // It takes two seconds to end.
        let line = ["/d", "/c", "ping -n 3 127.0.0.1 >nul& exit 7"];
        let (child, _errors) = start_in(&listed.vmm, &cmd, &line).unwrap();
        let child = Child::Free(child);
        let looks = std::cell::Cell::new(0);
        let clock = || {
            looks.set(looks.get() + 1);
            // The PC sleeps for an hour after the second look.
            Instant::now() + if looks.get() > 2 { SECOND * 3600 } else { Duration::ZERO }
        };
        stop_at_once(&child, &listed.vmm, &Quits(answer), clock).unwrap();
        assert!(looks.get() > 2, "it slept");
        assert_eq!(child.try_wait().unwrap(), Some(7), "it ended by itself, {answer:?}");
    }
}

/// It would be ended in the middle of its last writes otherwise.
#[test]
fn a_vmm_that_is_to_end_has_the_time_it_gives_its_disks_and_also_if_it_does_not_answer() {
    assert!(LAST_WRITES > guesthouse_vmm::storage::last_saves::LIMIT + SECOND);
    for answer in [None, Some(ErrorKind::TimedOut)] {
        let running = Running::default();
        let listed = running.begin("guesthouse-test").unwrap();
        let cmd = PathBuf::from(std::env::var_os("ComSpec").unwrap());
        // It takes eight seconds to end.
        let line = ["/d", "/c", "ping -n 9 127.0.0.1 >nul& exit 7"];
        let (child, _errors) = start_in(&listed.vmm, &cmd, &line).unwrap();
        let child = Child::Free(child);
        stop_at_once(&child, &listed.vmm, &Quits(answer), Instant::now).unwrap();
        assert_eq!(child.try_wait().unwrap(), Some(7), "it ended by itself, {answer:?}");
    }
}

/// A paused VMM that doesn't answer when its guest is to go on. Just then somebody asks for its end at once.
struct Stuck<'a> {
    vmm: &'a Vmm,
    stop: &'a AtomicBool,
    asked: Mutex<Vec<&'static str>>,
}

impl VmmControl for Stuck<'_> {
    fn is_running(&self) -> std::io::Result<Option<bool>> {
        self.asked.lock().unwrap().push("status");
        Ok(Some(true))
    }

    fn stop(&self) -> std::io::Result<Stop> {
        Ok(Stop::Held)
    }

    fn cont(&self) -> std::io::Result<()> {
        self.asked.lock().unwrap().push("cont");
        self.stop.store(true, Ordering::SeqCst);
        Err(ErrorKind::TimedOut.into())
    }

    fn powerdown(&self) -> std::io::Result<()> {
        self.asked.lock().unwrap().push("powerdown");
        Ok(())
    }

    fn quit(&self) -> std::io::Result<()> {
        self.asked.lock().unwrap().push("quit");
        self.vmm.end().map_err(std::io::Error::other)
    }
}

/// Each question can take two seconds, and the service has reckoned with one before the end.
#[test]
fn a_machine_that_is_to_end_at_once_is_asked_nothing_else_first() {
    let watched = Watched::default();
    let listed = watched.running.begin("guesthouse-test").unwrap();
    let cmd = PathBuf::from(std::env::var_os("ComSpec").unwrap());
    let (child, _errors) = start_in(&listed.vmm, &cmd, &["/d", "/c", WAITS]).unwrap();
    let (child, vmm) = (Child::Free(child), &listed.vmm);
    let control = Stuck { vmm, stop: &watched.stop, asked: Mutex::default() };
    thread::scope(|scope| {
        let sink: &dyn Sink = watched.kept.as_ref();
        let ran = scope.spawn(|| watch(&child, vmm, &control, sink, &watched.stop, waits(LIMIT, LIMIT)));
        // Ended here too when one of these fails.
        let _ended = EndsVmm(vmm);
        until("it never runs", || watched.states() == [State::Running]);
        vmm.hold.pause(&control, sink).unwrap();
        vmm.hurries.store(true, Ordering::SeqCst);
        watched.stop.store(true, Ordering::SeqCst);
        until("the VMM never goes", || ran.is_finished());
        assert!(ran.join().unwrap().unwrap().1, "it was asked");
    });
    assert_eq!(*control.asked.lock().unwrap(), ["status", "cont", "quit"]);
    assert!(!watched.has_a_problem(), "{:?}", watched.log());
}

pub(super) struct EndsVmm<'a>(pub(super) &'a Vmm);

impl Drop for EndsVmm<'_> {
    fn drop(&mut self) {
        let _ = self.0.end();
    }
}

impl Watched {
    pub(super) fn states(&self) -> Vec<State> {
        self.log()
            .into_iter()
            .filter_map(|event| if let Event::State(state) = event { Some(state) } else { None })
            .collect()
    }

    fn has_a_problem(&self) -> bool {
        self.log().iter().any(|event| matches!(event, Event::Problem(_)))
    }

    /// Runs it with `meanwhile` beside it, and ends it if that takes too long.
    fn run_beside(&self, ready: &Ready, meanwhile: impl FnOnce()) -> Result<(), String> {
        thread::scope(|scope| {
            let ran = scope.spawn(|| self.run(ready));
            meanwhile();
            let started = Instant::now();
            while !ran.is_finished() && started.elapsed() < LIMIT {
                thread::sleep(Duration::from_millis(5));
            }
            let late = !ran.is_finished();
            while !ran.is_finished() {
                self.running.end(&ready.name);
                thread::sleep(POLL);
            }
            assert!(!late, "it went on");
            ran.join().unwrap()
        })
    }
}

#[test]
fn a_stop_asked_for_between_two_starts_of_the_vmm_is_not_lost() {
    let folder = Folder::new("between");
    let watched = Watched::default();
    let mark = folder.path("mark").display().to_string();
    let script = format!("if exist {mark} ({WAITS}) else (echo x>{mark}& exit {RESTARTS})");
    // Nobody waits for the next start once a stop is asked for.
    let long = Duration::from_secs(600);
    let ready = Ready { restart_pause: long, patience: long, ..folder.stand_in(&script) };
    let ran = watched.run_beside(&ready, || {
        watched.wait_for(&Event::Note("The guest restarts.".into()));
        watched.stop.store(true, Ordering::SeqCst);
    });
    assert_eq!(ran, Ok(()));
    assert!(watched.said(&Event::Note("The machine stopped.".into())));
    assert!(!watched.has_a_problem());
}

/// A VMM whose guest's system has said something or not, and where somebody last typed at a time from now.
struct Quiet {
    system_said: Option<bool>,
    typed: Result<Option<Instant>, ErrorKind>,
}

impl VmmControl for Quiet {
    fn is_running(&self) -> std::io::Result<Option<bool>> {
        Ok(Some(true))
    }

    fn powerdown(&self) -> std::io::Result<()> {
        Ok(())
    }

    fn last_key(&self) -> std::io::Result<Option<Duration>> {
        Ok(self.typed?.map(|typed| typed.elapsed()))
    }

    fn system_said(&self) -> std::io::Result<Option<bool>> {
        Ok(self.system_said)
    }

    fn stop(&self) -> std::io::Result<Stop> {
        Ok(Stop::Held)
    }

    fn cont(&self) -> std::io::Result<()> {
        Ok(())
    }
}

const QUIET: Duration = Duration::from_millis(600);

/// Whether `control`'s guest is stopped for its silence, and not left to run until somebody ends it.
fn is_stopped(control: &Quiet) -> bool {
    is_stopped_after(control, |_, _| {})
}

/// The same once `first` was done to it.
fn is_stopped_after(control: &Quiet, first: impl FnOnce(&Vmm, &dyn Sink)) -> bool {
    let watched = Watched::default();
    let listed = watched.running.begin("guesthouse-test").unwrap();
    let cmd = PathBuf::from(std::env::var_os("ComSpec").unwrap());
    let (child, _errors) = start_in(&listed.vmm, &cmd, &["/d", "/c", WAITS]).unwrap();
    let child = Child::Free(child);
    let sink = watched.kept.as_ref() as &dyn Sink;
    let asked = thread::scope(|scope| {
        let ran = scope.spawn(|| {
            let limits = Waits { silence: Some(QUIET), ..waits(LIMIT, LIMIT) };
            watch(&child, &listed.vmm, control, sink, &watched.stop, limits)
        });
        first(&listed.vmm, sink);
        let started = Instant::now();
        while !ran.is_finished() && started.elapsed() < QUIET * 8 {
            thread::sleep(POLL);
        }
        listed.vmm.end().unwrap();
        ran.join().unwrap().unwrap().1
    });
    let said = watched.log();
    let problems = said.iter().filter(|event| matches!(event, Event::Problem(_))).count();
    assert_eq!(problems, usize::from(asked), "{said:?}");
    asked
}

#[test]
fn an_installer_that_says_nothing_is_stopped_and_one_that_speaks_is_not() {
    // Of a VMM that can't tell, nothing is known.
    for (system_said, is_quiet) in [(Some(false), true), (Some(true), false), (None, false)] {
        assert_eq!(is_stopped(&Quiet { system_said, typed: Ok(None) }), is_quiet, "{system_said:?}");
    }
}

#[test]
fn an_installer_that_says_nothing_has_its_time_again_from_the_last_key() {
    let last = Instant::now() + QUIET * 3;
    assert!(is_stopped(&Quiet { system_said: Some(false), typed: Ok(Some(last)) }));
    assert!(last.elapsed() >= QUIET);
    // Somebody may be typing when the VMM doesn't say.
    assert!(!is_stopped(&Quiet { system_said: Some(false), typed: Err(ErrorKind::TimedOut) }));
}

#[test]
fn a_paused_installer_is_not_stopped_for_its_silence() {
    let control = Quiet { system_said: Some(false), typed: Ok(None) };
    let pause = |vmm: &Vmm, sink: &dyn Sink| {
        until("it can't be paused", || vmm.hold.pause(&control, sink).is_ok());
    };
    assert!(!is_stopped_after(&control, pause));
    let and_go_on = |vmm: &Vmm, sink: &dyn Sink| {
        pause(vmm, sink);
        vmm.hold.go_on(&control, sink).unwrap();
    };
    assert!(is_stopped_after(&control, and_go_on), "it has its time again, and no more");
}

#[test]
fn an_installer_has_its_time_again_after_the_pc_slept() {
    let watched = Watched::default();
    let listed = watched.running.begin("guesthouse-test").unwrap();
    let cmd = PathBuf::from(std::env::var_os("ComSpec").unwrap());
    let (child, _errors) = start_in(&listed.vmm, &cmd, &["/d", "/c", WAITS]).unwrap();
    let child = Child::Free(child);
    let _ended = EndsVmm(&listed.vmm);
    // What is asked at each look holds one up for longer than the time there is, as a sleep does.
    let woke = OnceLock::new();
    let sleeps = || {
        woke.get_or_init(|| {
            thread::sleep(Duration::from_secs(11));
            Instant::now()
        });
        false
    };
    let limits = Waits { silence: Some(QUIET), network_is_gone: &sleeps, ..waits(LIMIT, LIMIT) };
    let control = Quiet { system_said: Some(false), typed: Ok(None) };
    let sink = watched.kept.as_ref() as &dyn Sink;
    let ran = watch(&child, &listed.vmm, &control, sink, &watched.stop, limits);
    assert!(ran.unwrap().1, "it's stopped once it was silent for the whole time");
    let awake = woke.get().unwrap().elapsed();
    assert!(awake >= QUIET, "after {awake:?}");
}

/// Keeps what is said of the ports that lead to the guest.
#[derive(Default)]
struct Ports(Mutex<Vec<Vec<Forward>>>);

impl Sink for Ports {
    fn event(&self, _event: Event) {}

    fn forwards(&self, made: &[Forward]) {
        self.0.lock().unwrap().push(made.to_vec());
    }
}

#[test]
fn a_forward_is_told_for_as_long_as_the_vmm_that_has_it_runs() {
    let folder = Folder::new("ports");
    let mark = folder.path("mark").display().to_string();
    let script = format!("if exist {mark} (exit 0) else (echo x>{mark}& exit {RESTARTS})");
    let told = |program: Option<PathBuf>| {
        let stand_in = folder.stand_in(&script);
        let network = GuestNetwork {
            mac: [2, 0, 0, 0, 0, 1],
            bridge: None,
            forwards: vec![(13389, 3389)],
            for_others: Vec::new(),
            listens_at: Ipv4Addr::LOCALHOST,
        };
        let program = program.unwrap_or_else(|| stand_in.program.clone());
        let ready = Ready { network: Some(network), program, ..stand_in };
        let ports = Arc::new(Ports::default());
        let sink: Arc<dyn Sink> = Arc::<Ports>::clone(&ports);
        let ran = run(&ready, &sink, &AtomicBool::new(false), &GuestCtl::new(), &Running::default());
        let told = ports.0.lock().unwrap().clone();
        (ran.is_ok(), told)
    };
    assert_eq!(told(Some(folder.path("no.exe"))), (false, vec![]));
    let one = vec![Forward { host_port: 13389, guest_port: 3389 }];
    assert_eq!(told(None), (true, vec![one.clone(), vec![], one, vec![]]), "none while it restarts");
}

#[test]
fn no_forward_is_left_once_the_network_has_ended_before_the_vmm() {
    let watched = Watched::default();
    let listed = watched.running.begin("guesthouse-test").unwrap();
    let cmd = PathBuf::from(std::env::var_os("ComSpec").unwrap());
    let (child, _errors) = start_in(&listed.vmm, &cmd, &["/d", "/c", WAITS]).unwrap();
    let (child, vmm, ports) = (Child::Free(child), &listed.vmm, Ports::default());
    let gone = AtomicBool::new(false);
    thread::scope(|scope| {
        let ran = scope.spawn(|| {
            let waits = Waits { network_is_gone: &|| gone.load(Ordering::SeqCst), ..waits(LIMIT, LIMIT) };
            watch(&child, vmm, &Quiet { system_said: None, typed: Ok(None) }, &ports, &watched.stop, waits)
        });
        let _ended = EndsVmm(vmm);
        thread::sleep(POLL * 3);
        assert!(ports.0.lock().unwrap().is_empty(), "it is there");
        gone.store(true, Ordering::SeqCst);
        until("the ports are still told", || !ports.0.lock().unwrap().is_empty());
        thread::sleep(POLL * 3);
        assert_eq!(*ports.0.lock().unwrap(), [vec![]], "told once");
        assert!(!ran.is_finished(), "the guest goes on");
    });
}

#[test]
fn a_guest_that_does_nothing_but_restart_is_not_started_forever() {
    let folder = Folder::new("forever");
    let watched = Watched::default();
    let refused = watched.run_beside(&folder.stand_in(&format!("exit {RESTARTS}")), || ()).unwrap_err();
    assert!(refused.contains("restarted"), "{refused}");
}

#[test]
fn only_restarts_right_after_one_another_are_counted() {
    let (quick, slow) = (QUICK_RESTART / 2, QUICK_RESTART * 2);
    let mut restarts = Restarts::default();
    for _ in 0..3 {
        for _ in 0..MOST_QUICK_RESTARTS {
            restarts.again_after(quick).unwrap();
        }
        // As one that installs something does.
        restarts.again_after(slow).unwrap();
    }
    for _ in 0..MOST_QUICK_RESTARTS {
        restarts.again_after(quick).unwrap();
    }
    assert!(restarts.again_after(quick).unwrap_err().contains("restarted"));
}

/// How often a guest was asked, and how often by force.
#[derive(Default)]
struct Asked {
    softly: AtomicUsize,
    by_force: AtomicUsize,
}

impl Asked {
    fn so_far(&self) -> (usize, usize) {
        (self.softly.load(Ordering::SeqCst), self.by_force.load(Ordering::SeqCst))
    }
}

impl VmmControl for Asked {
    fn is_running(&self) -> std::io::Result<Option<bool>> {
        Ok(Some(true))
    }

    fn powerdown(&self) -> std::io::Result<()> {
        self.softly.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn powerdown_by_force(&self) -> std::io::Result<()> {
        self.by_force.fetch_add(1, Ordering::SeqCst);
        Err(ErrorKind::TimedOut.into())
    }
}

pub(super) const SECOND: Duration = Duration::from_secs(1);

/// Looks after `stopping` every second, as the VMM's run does more often, from `from` to `to` seconds after `started`.
pub(super) fn go_on_through(
    stopping: &mut Stopping,
    (started, from, to): (Instant, u32, u32),
    vmm: &Vmm,
    control: &dyn VmmControl,
    sink: &dyn Sink,
) {
    for after in from..=to {
        stopping.go_on(started + SECOND * after, vmm, control, sink);
    }
}

/// A stop whose second ask comes after 5 seconds, and which is late after 60.
fn a_stop(watched: &Watched, vmm: &Vmm) -> Stopping {
    vmm.hold.is_up(&Kept::default());
    let mut stopping = Stopping::new(SECOND * 5, SECOND * 60);
    let control = Asked::default();
    stopping.go_on(Instant::now(), vmm, &control, watched.kept.as_ref());
    assert_eq!((control.so_far(), watched.log().len()), ((0, 0), 0), "nobody has asked for it");
    stopping.wish(true, vmm, watched.kept.as_ref());
    stopping
}

#[test]
fn a_guest_that_takes_long_is_asked_twice_and_the_person_is_told_once() {
    let (watched, vmm, control) = (Watched::default(), Vmm::new().unwrap(), Asked::default());
    let sink: &dyn Sink = watched.kept.as_ref();
    let mut stopping = a_stop(&watched, &vmm);
    let started = Instant::now();
    let mut from = 0;
    for (after, asked, states) in [(0, 1, 1), (4, 1, 1), (5, 2, 1), (59, 2, 1), (60, 2, 2), (600, 2, 2)] {
        go_on_through(&mut stopping, (started, from, after), &vmm, &control, sink);
        from = after + 1;
        assert_eq!(control.so_far(), (asked, 0), "after {after} s");
        assert_eq!(watched.states().len(), states, "after {after} s");
    }
    assert_eq!(watched.states(), [State::Stopping, State::StoppingStalled]);
    let late = |event: &&Event| matches!(event, Event::Note(text) if text.contains("save their work"));
    assert_eq!(watched.log().iter().filter(late).count(), 1);
    assert!(!watched.has_a_problem());
}

#[test]
fn a_guest_without_time_is_asked_by_force_once() {
    let (watched, vmm, control) = (Watched::default(), Vmm::new().unwrap(), Asked::default());
    let sink: &dyn Sink = watched.kept.as_ref();
    let mut stopping = a_stop(&watched, &vmm);
    let started = Instant::now();
    stopping.go_on(started, &vmm, &control, sink);
    vmm.hurries.store(true, Ordering::SeqCst);
    for after in [1, 2, 10] {
        stopping.go_on(started + SECOND * after, &vmm, &control, sink);
        assert_eq!(control.so_far(), (1, 1), "it isn't asked for less after that");
    }
}

#[test]
fn a_guest_that_hears_its_button_first_is_asked_by_force_in_the_end() {
    let (watched, vmm, control) = (Watched::default(), Vmm::new().unwrap(), Asked::default());
    let sink: &dyn Sink = watched.kept.as_ref();
    vmm.button_first.store(true, Ordering::SeqCst);
    let mut stopping = a_stop(&watched, &vmm);
    let started = Instant::now();
    let its_time = 120;
    assert_eq!(LATE_AFTER + BY_SERVICE_AFTER, SECOND * its_time);
    let mut from = 0;
    for (after, asked) in [
        (0, (1, 0)),
        (5, (2, 0)),
        (60, (2, 0)),
        (its_time - 1, (2, 0)),
        (its_time, (2, 1)),
        (its_time * 5, (2, 1)),
    ] {
        go_on_through(&mut stopping, (started, from, after), &vmm, &control, sink);
        from = after + 1;
        assert_eq!(control.so_far(), asked, "after {after} s");
    }
    for words in ["In another minute", "is still there, so"] {
        let is_it = |event: &&Event| matches!(event, Event::Note(text) if text.contains(words));
        assert_eq!(watched.log().iter().filter(is_it).count(), 1, "{words}");
    }
    // This PC may still shut down after that.
    vmm.hurries.store(true, Ordering::SeqCst);
    stopping.go_on(started + SECOND * its_time * 6, &vmm, &control, sink);
    assert_eq!(control.so_far(), (2, 2));
}

/// The guest stands still while this PC sleeps, and Windows' clock goes on.
#[test]
fn a_sleep_of_this_pc_takes_no_time_from_the_guest() {
    let (watched, vmm, control) = (Watched::default(), Vmm::new().unwrap(), Asked::default());
    let sink: &dyn Sink = watched.kept.as_ref();
    let said = |words: &str| {
        let is_it = |event: &Event| matches!(event, Event::Note(text) if text.contains(words));
        watched.log().iter().any(is_it)
    };
    vmm.button_first.store(true, Ordering::SeqCst);
    let mut stopping = a_stop(&watched, &vmm);
    let started = Instant::now();
    go_on_through(&mut stopping, (started, 0, 3), &vmm, &control, sink);
    // Each sleep takes an hour, and counts as one second.
    let woken = started + SECOND * 3600;
    go_on_through(&mut stopping, (woken, 0, 0), &vmm, &control, sink);
    assert_eq!((control.so_far(), said("still shutting down")), ((1, 0), false), "after 4 s of its own");
    go_on_through(&mut stopping, (woken, 1, 55), &vmm, &control, sink);
    assert_eq!((control.so_far(), said("In another minute")), ((2, 0), false), "after 59 s of its own");
    go_on_through(&mut stopping, (woken, 56, 56), &vmm, &control, sink);
    assert!(said("In another minute"));
    let woken = woken + SECOND * 3600;
    go_on_through(&mut stopping, (woken, 0, 58), &vmm, &control, sink);
    assert_eq!(control.so_far(), (2, 0), "59 s after it was said");
    go_on_through(&mut stopping, (woken, 59, 59), &vmm, &control, sink);
    assert_eq!(control.so_far(), (2, 1), "a minute after it was said");
}

/// A VMM that refuses what it's asked by force, until it takes it.
#[derive(Default)]
struct Refuses {
    takes: AtomicBool,
    asked: Asked,
}

impl VmmControl for Refuses {
    fn is_running(&self) -> std::io::Result<Option<bool>> {
        Ok(Some(true))
    }

    fn powerdown(&self) -> std::io::Result<()> {
        self.asked.powerdown()
    }

    fn powerdown_by_force(&self) -> std::io::Result<()> {
        if !self.takes.load(Ordering::SeqCst) {
            return Err(ErrorKind::ConnectionRefused.into());
        }
        self.asked.by_force.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

#[test]
fn a_wish_to_hurry_is_kept_until_the_vmm_takes_it() {
    let (watched, vmm, control) = (Watched::default(), Vmm::new().unwrap(), Refuses::default());
    let sink: &dyn Sink = watched.kept.as_ref();
    let mut stopping = a_stop(&watched, &vmm);
    let started = Instant::now();
    vmm.hurries.store(true, Ordering::SeqCst);
    for after in [0, 1, 2] {
        stopping.go_on(started + SECOND * after, &vmm, &control, sink);
        assert_eq!(control.asked.so_far(), (1, 0), "it's asked as usual meanwhile");
    }
    control.takes.store(true, Ordering::SeqCst);
    for after in [3, 4, 10] {
        stopping.go_on(started + SECOND * after, &vmm, &control, sink);
        assert_eq!(control.asked.so_far(), (1, 1));
    }
    for words in ["no more time", "to hurry"] {
        let is_it = |event: &&Event| matches!(event, Event::Note(text) if text.contains(words));
        assert_eq!(watched.log().iter().filter(is_it).count(), 1, "{words}");
    }
}

#[test]
fn a_windows_that_never_says_that_it_is_set_up_is_asked_in_the_end() {
    let (watched, vmm, control) = (Watched::default(), Vmm::new().unwrap(), Asked::default());
    let sink: &dyn Sink = watched.kept.as_ref();
    vmm.sets_windows_up.store(true, Ordering::SeqCst);
    let mut stopping = a_stop(&watched, &vmm);
    let started = Instant::now();
    let its_time = SETS_UP_WITHIN.as_secs() as u32;
    go_on_through(&mut stopping, (started, 0, its_time - 1), &vmm, &control, sink);
    assert_eq!(control.so_far(), (0, 0));
    go_on_through(&mut stopping, (started, its_time, its_time), &vmm, &control, sink);
    assert_eq!(control.so_far(), (1, 0));
}

#[test]
fn a_windows_that_sets_itself_up_is_asked_once_that_is_done() {
    let (watched, vmm, control) = (Watched::default(), Vmm::new().unwrap(), Asked::default());
    let sink: &dyn Sink = watched.kept.as_ref();
    vmm.sets_windows_up.store(true, Ordering::SeqCst);
    let mut stopping = a_stop(&watched, &vmm);
    let started = Instant::now();
    go_on_through(&mut stopping, (started, 0, 600), &vmm, &control, sink);
    assert_eq!(control.so_far(), (0, 0));
    let waits = |event: &&Event| matches!(event, Event::Note(text) if text.contains("being set up"));
    assert_eq!(watched.log().iter().filter(waits).count(), 1);
    vmm.sets_windows_up.store(false, Ordering::SeqCst);
    stopping.go_on(started + SECOND * 601, &vmm, &control, sink);
    assert_eq!(control.so_far(), (1, 0));
    assert_eq!(watched.states(), [State::Stopping], "its time starts only then");

    // When this PC shuts down it would be cut off otherwise.
    vmm.sets_windows_up.store(true, Ordering::SeqCst);
    vmm.hurries.store(true, Ordering::SeqCst);
    let mut stopping = a_stop(&Watched::default(), &vmm);
    stopping.go_on(started, &vmm, &control, sink);
    assert_eq!(control.so_far(), (1, 1));
}

#[test]
fn only_a_machine_that_runs_can_be_hurried() {
    let running = Running::default();
    running.hurry("guesthouse-test");
    let listed = running.begin("guesthouse-test").unwrap();
    assert!(!listed.vmm.hurries.load(Ordering::SeqCst));
    running.hurry("guesthouse-other");
    assert!(!listed.vmm.hurries.load(Ordering::SeqCst));
    running.hurry("guesthouse-test");
    assert!(listed.vmm.hurries.load(Ordering::SeqCst));
}

#[test]
fn a_guest_that_restarts_often_waits_longer_each_time_until_it_has_run_for_a_while() {
    let mut restarts = Restarts::default();
    let mut pauses =
        |ran, count| -> Vec<u32> { (0..count).map(|_| restarts.again_after(ran).unwrap()).collect() };
    let quick = QUICK_RESTART / 2;
    let first = [1, 1, 1, 1, 1, 2, 4, 8, 16, 16, 16];
    assert_eq!(pauses(quick, first.len()), first);
    assert_eq!(pauses(QUICK_RESTART, 1), [1]);
    assert_eq!(pauses(quick, first.len()), first);
}

/// As an installer or a big update does.
#[test]
fn a_guest_that_restarts_often_and_then_goes_on_is_not_ended() {
    let folder = Folder::new("often");
    let watched = Watched::default();
    let mark = folder.path("start").display().to_string();
    // Each of the first eight starts leaves a mark and restarts, and the ninth is the last.
    let script = format!(
        "for %%i in (1 2 3 4 5 6 7 8) do if not exist {mark}%%i (echo x>{mark}%%i& exit {RESTARTS})\r\nexit 0"
    );
    assert_eq!(watched.run_beside(&folder.stand_in(&script), || ()), Ok(()));
    let said = |text: &str| {
        watched.log().iter().filter(|event| matches!(event, Event::Note(note) if note.contains(text))).count()
    };
    assert_eq!((said("The guest restarts."), said("each pause is longer")), (8, 1));
    assert!(watched.said(&Event::Note("The machine stopped.".into())));
}

/// A window on it waits for the next VMM, and closes when none will come.
#[test]
fn a_machine_whose_guest_restarts_is_known_to_get_another_vmm() {
    let folder = Folder::new("now");
    let watched = Watched::default();
    let mark = folder.path("mark").display().to_string();
    let script = format!("if exist {mark} ({WAITS}) else (echo x>{mark}& exit {RESTARTS})");
    let ready = Ready { restart_pause: Duration::from_secs(3), ..folder.stand_in(&script) };
    assert!(watched.running.run(&ready.name).is_none());
    let mut seen = None;
    let ran = watched.run_beside(&ready, || {
        watched.wait_for(&Event::Note("The guest restarts.".into()));
        let run = watched.running.run(&ready.name).unwrap();
        assert!(matches!(watched.running.now(&run), Now::Waits));
        until("it never runs again", || matches!(watched.running.now(&run), Now::Runs(_)));
        watched.running.end(&ready.name);
        seen = Some(run);
    });
    assert_eq!(ran, Ok(()));
    assert!(matches!(watched.running.now(&seen.unwrap()), Now::Gone));
}

#[test]
fn a_run_that_is_over_is_gone_while_the_next_one_of_its_name_runs() {
    let running = Running::default();
    let first = running.begin("guesthouse-test").unwrap();
    let run = running.run("guesthouse-test").unwrap();
    assert!(matches!(running.now(&run), Now::Waits));
    drop(first);
    assert!(matches!(running.now(&run), Now::Gone));
    let _next = running.begin("guesthouse-test").unwrap();
    assert!(matches!(running.now(&run), Now::Gone));
    assert!(matches!(running.now(&running.run("guesthouse-test").unwrap()), Now::Waits));
}
