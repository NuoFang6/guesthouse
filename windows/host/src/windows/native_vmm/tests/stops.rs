//! What happens to a wish to stop, and to a guest that never stops restarting.

use super::*;
use std::io::ErrorKind;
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

#[test]
fn a_stop_asked_for_while_the_vmm_starts_is_kept_until_the_vmm_takes_it() {
    let (watched, control) = (Watched::default(), Late::default());
    let listed = watched.running.begin("guesthouse-test").unwrap();
    let cmd = PathBuf::from(std::env::var_os("ComSpec").unwrap());
    let (child, _errors) = start_in(&listed.vmm, &cmd, &["/d", "/c", WAITS]).unwrap();
    watched.stop.store(true, Ordering::SeqCst);
    thread::scope(|scope| {
        let sink: &dyn Sink = watched.kept.as_ref();
        let vmm = &listed.vmm;
        let ran = scope.spawn(|| watch(&child, vmm, &control, sink, &watched.stop, Duration::from_secs(60)));
        // Ended here too when one of these fails.
        let _ended = Ends(vmm);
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

struct Ends<'a>(&'a Vmm);

impl Drop for Ends<'_> {
    fn drop(&mut self) {
        let _ = self.0.end();
    }
}

impl Watched {
    fn states(&self) -> Vec<State> {
        let said = self.kept.0.lock().unwrap().clone();
        said.into_iter()
            .filter_map(|event| if let Event::State(state) = event { Some(state) } else { None })
            .collect()
    }

    fn has_a_problem(&self) -> bool {
        self.kept.0.lock().unwrap().iter().any(|event| matches!(event, Event::Problem(_)))
    }

    /// Runs it with `meanwhile` beside it, and ends it if that takes too long.
    fn run_beside(&self, ready: &Ready, meanwhile: impl FnOnce()) -> Result<(), String> {
        thread::scope(|scope| {
            let ran = scope.spawn(|| self.run(ready));
            meanwhile();
            let started = Instant::now();
            while !ran.is_finished() && started.elapsed() < Duration::from_secs(20) {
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
