//! What happens to a wish to stop, and to a guest that never stops restarting.

use super::*;
use crate::native_vmm::GuestNetwork;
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
fn waits<'a>(patience: Duration, second_press_after: Duration) -> Waits<'a> {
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

struct EndsVmm<'a>(&'a Vmm);

impl Drop for EndsVmm<'_> {
    fn drop(&mut self) {
        let _ = self.0.end();
    }
}

impl Watched {
    fn states(&self) -> Vec<State> {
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
}

const QUIET: Duration = Duration::from_millis(600);

/// Whether `control`'s guest is stopped for its silence, and not left to run until somebody ends it.
fn is_stopped(control: &Quiet) -> bool {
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
        let network = GuestNetwork { mac: [2, 0, 0, 0, 0, 1], forwards: vec![(13389, 3389)] };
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
