use super::windows_tests::{Rig, rig, rig_with, start_process};

use super::*;
use crate::app_windows::modes::mark_screen;
use crate::app_windows::open_windows::{self, OpenProgram};
use crate::app_windows::opening::{Stage, Stopped, Why};
use crate::app_windows::rest;
use crate::app_windows::viewer_lock::{self, ViewerLock};
use crate::testing::{ActingQemu, Scratch};
use std::cell::RefCell;
use std::fs;
use std::time::Duration;

thread_local! {
    /// The locks of the viewers a test started, which are other processes in life and so outlive the call.
    static HELD: RefCell<Vec<ViewerLock>> = const { RefCell::new(Vec::new()) };
}

/// A pretend viewer that holds the machine's lock, as the real one does while it lives.
struct Holding;

impl ViewerProcess for Holding {
    fn ended(&mut self) -> Option<String> {
        None
    }
}

/// A viewer that is gone as soon as it is started, with what the system would say.
struct Gone(&'static str);

impl ViewerProcess for Gone {
    fn ended(&mut self) -> Option<String> {
        Some(self.0.to_owned())
    }
}

fn opening<'a>(program: &'a str, start_menu: bool) -> Opening<'a> {
    Opening { machine: "work", program, start_menu }
}

/// Opens a program with a viewer that holds the lock, and counts how many viewers were started.
fn open_counting(
    rig: &Rig,
    program: &str,
    start_menu: bool,
    started: &RefCell<u32>,
) -> (String, std::result::Result<(), Failure>) {
    let context = rig.context.clone();
    let mut start = |_: &Machine| -> Result<Box<dyn ViewerProcess>> {
        *started.borrow_mut() += 1;
        let lock = viewer_lock::take(&context, crate::slots::first()).unwrap().expect("no viewer yet");
        HELD.with(|held| held.borrow_mut().push(lock));
        Ok(Box::new(Holding))
    };
    let mut out = Vec::new();
    let result = open_program(&rig.context, &opening(program, start_menu), &mut start, &mut out);
    (String::from_utf8(out).unwrap(), result)
}

fn open_with(rig: &Rig, start: StartViewer) -> (String, std::result::Result<(), Failure>) {
    let mut out = Vec::new();
    let result = open_program(&rig.context, &opening(r"C:\Windows\notepad.exe", false), start, &mut out);
    (String::from_utf8(out).unwrap(), result)
}

#[test]
fn a_running_machine_gets_the_program_and_one_viewer_that_a_second_launch_reuses() {
    let scratch = Scratch::new();
    let rig = rig(&scratch, Kind::Windows, true, &[]);
    let started = RefCell::new(0);
    let (out, result) = open_counting(&rig, r"C:\Windows\notepad.exe", false, &started);
    assert_eq!(result, Ok(()));
    assert_eq!(
        out,
        "Opened the app windows viewer for Office PC.\nC:\\Windows\\notepad.exe was started in Office PC.\n"
    );
    // The viewer is still alive, so the lock is held, and nothing opens a second one.
    let (out, result) = open_counting(&rig, r"C:\Windows\calc.exe", false, &started);
    assert_eq!(result, Ok(()));
    assert_eq!(
        out,
        "Office PC's app windows are already shown by the viewer that is open.\n\
         C:\\Windows\\calc.exe was started in Office PC.\n"
    );
    assert_eq!(*started.borrow(), 1);
    let paths: Vec<String> =
        rig.helper.requests().iter().map(|request| request["path"].as_str().unwrap().to_owned()).collect();
    assert_eq!(paths, [r"C:\Windows\notepad.exe", r"C:\Windows\calc.exe"]);
    assert!(rig.agent.requests.lock().unwrap().is_empty());
}

#[test]
fn a_start_menu_program_is_launched_by_its_id() {
    let scratch = Scratch::new();
    let rig = rig(&scratch, Kind::Windows, true, &[]);
    let started = RefCell::new(0);
    let (_, result) = open_counting(&rig, "Accessories/Paint", true, &started);
    assert_eq!(result, Ok(()));
    let seen = rig.helper.requests();
    assert_eq!((seen[0]["t"].as_str(), seen[0]["app"].as_str()), (Some("launch"), Some("Accessories/Paint")));
    assert!(seen[0]["path"].is_null());
}

/// A pretend `guesthouse-task` that writes what it was asked to the file `asked`, and a thread that is
/// its work: once it was asked, the machine is there.
fn starts_when_asked(scratch: &Scratch, rig: &Rig) -> std::thread::JoinHandle<Option<ActingQemu>> {
    let (asked, go) = (scratch.path("asked"), scratch.path("go"));
    scratch.program(
        "program/guesthouse-task",
        &format!(
            "#!/bin/sh\necho \"$@\" > '{}'\nwhile [ ! -f '{}' ]; do sleep 0.05; done\n",
            asked.display(),
            go.display()
        ),
    );
    let (context, machine, port) = (rig.context.clone(), rig.machine.clone(), rig.port);
    std::thread::spawn(move || {
        for _ in 0..200 {
            if asked.exists() {
                let qemu = start_process(&context, &machine, port);
                fs::write(&go, "").unwrap();
                return Some(qemu);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        None
    })
}

#[test]
fn a_machine_that_is_off_is_started_and_then_waited_for() {
    let scratch = Scratch::new();
    let rig = rig_with(&scratch, Kind::Windows, true, &[], true, false);
    let asked = scratch.path("asked");
    let worker = starts_when_asked(&scratch, &rig);
    let started = RefCell::new(0);
    let (out, result) = open_counting(&rig, r"C:\Windows\notepad.exe", false, &started);
    let _qemu = worker.join().unwrap();
    assert_eq!(result, Ok(()), "{out}");
    assert_eq!(fs::read_to_string(&asked).unwrap().trim(), "start work", "the same task `start` runs");
    assert!(out.contains("Office PC is running."), "{out}");
    assert_eq!(rig.helper.requests().len(), 1, "then the program was started");
    assert_eq!(*started.borrow(), 1);
}

/// Opens a program as the window does: the stages as they began, and what the opening came to.
fn open_staged_in(rig: &Rig, program: &str) -> (Vec<Stage>, std::result::Result<Opened, Stopped>) {
    let context = rig.context.clone();
    let mut start = |_: &Machine| -> Result<Box<dyn ViewerProcess>> {
        let lock = viewer_lock::take(&context, crate::slots::first()).unwrap().expect("no viewer yet");
        HELD.with(|held| held.borrow_mut().push(lock));
        Ok(Box::new(Holding))
    };
    let mut stages = Vec::new();
    let result =
        open_staged(&rig.context, &opening(program, false), &mut start, &mut Vec::new(), &mut |stage| {
            stages.push(stage);
        });
    (stages, result)
}

#[test]
fn the_stages_are_told_as_they_begin() {
    let scratch = Scratch::new();
    let running = rig(&scratch, Kind::Windows, true, &[]);
    let (stages, result) = open_staged_in(&running, r"C:\Windows\notepad.exe");
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(stages, [Stage::Reaching, Stage::Asking], "nothing was started, so no stage says so");
    let first = crate::slots::first();
    assert!(!rest::noted(&running.context, &running.machine, first), "it ran before the program was opened");

    let other = Scratch::new();
    let off = rig_with(&other, Kind::Windows, true, &[], true, false);
    let worker = starts_when_asked(&other, &off);
    let (stages, result) = open_staged_in(&off, r"C:\Windows\notepad.exe");
    let _qemu = worker.join().unwrap();
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(stages, [Stage::Starting, Stage::Reaching, Stage::Asking]);
    assert!(rest::noted(&off.context, &off.machine, first), "it runs for the program");
}

/// A machine that is paused, and a pretend `guesthouse-task` that writes what it was asked to the file
/// `asked` and lets it go on, as far as anyone can see from outside.
fn paused(scratch: &Scratch) -> Rig {
    let rig = rig(scratch, Kind::Windows, true, &[]);
    crate::pause::write_note(&rig.context, &rig.machine).unwrap();
    let note = rig.context.notes_folder(None).join(crate::pause::NOTE_FILE);
    scratch.program(
        "program/guesthouse-task",
        &format!("#!/bin/sh\necho \"$@\" > '{}'\nrm '{}'\n", scratch.path("asked").display(), note.display()),
    );
    rig
}

#[test]
fn a_paused_machine_goes_on_for_the_program() {
    let scratch = Scratch::new();
    let rig = paused(&scratch);
    let (stages, result) = open_staged_in(&rig, r"C:\Windows\notepad.exe");
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(stages, [Stage::Continuing, Stage::Reaching, Stage::Asking]);
    assert_eq!(fs::read_to_string(scratch.path("asked")).unwrap().trim(), "continue work");
    assert_eq!(rig.helper.requests().len(), 1, "then the program was started");
    assert!(rest::noted(&rig.context, &rig.machine, crate::slots::first()), "it is paused again after");
}

#[test]
fn a_pause_that_is_being_made_is_waited_for_and_then_undone() {
    let scratch = Scratch::new();
    let rig = paused(&scratch);
    let slot = crate::slots::first();
    crate::pause::remove_note(&rig.context).unwrap();
    let resting = rest::hold_for_rest(&rig.context, slot).unwrap();
    let pausing = {
        let (context, machine) = (rig.context.clone(), rig.machine.clone());
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            crate::pause::write_note(&context, &machine).unwrap();
            drop(resting);
        })
    };
    let (stages, result) = open_staged_in(&rig, r"C:\Windows\notepad.exe");
    pausing.join().unwrap();
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(stages[0], Stage::Continuing, "it was seen running and is paused by now");
}

#[test]
fn an_opening_that_stops_says_why() {
    let scratch = Scratch::new();
    let off = rig_with(&scratch, Kind::Windows, false, &[], true, false);
    let (stages, result) = open_staged_in(&off, "x");
    assert_eq!((result.unwrap_err().why, stages), (Why::Off, vec![]));

    let other = Scratch::new();
    let plain = rig_with(&other, Kind::Plain, true, &[], true, false);
    assert_eq!(open_staged_in(&plain, "x").1.unwrap_err().why, Why::NotWindows);

    // A start that comes to nothing: the task ends and the machine is as off as it was.
    let third = Scratch::new();
    let dead = rig_with(&third, Kind::Windows, true, &[], true, false);
    third.program("program/guesthouse-task", "#!/bin/sh\nexit 0\n");
    let (stages, result) = open_staged_in(&dead, "x");
    assert_eq!((result.unwrap_err().why, stages), (Why::NotStarted, vec![Stage::Starting]));

    let fourth = Scratch::new();
    let shown = rig(&fourth, Kind::Windows, true, &[]);
    let _mark = mark_screen(&shown.context, crate::slots::first()).unwrap().expect("no screen open yet");
    let (stages, result) = open_staged_in(&shown, "x");
    let stopped = result.unwrap_err();
    assert_eq!((stopped.why, stages), (Why::ScreenOpen, vec![]), "the helper was not reached for");
    assert_eq!(shown.helper.connections(), 0);
    assert!(wait_screen_closed(&shown.context, "work", Duration::from_millis(30)).is_err());
}

#[test]
fn a_window_more_than_before_ends_the_wait_for_it() {
    let scratch = Scratch::new();
    let rig = rig(&scratch, Kind::Windows, true, &[]);
    let opened = open_staged_in(&rig, r"C:\Windows\notepad.exe").1.unwrap();
    assert!(!opened.wait_shown(&rig.context, Duration::from_millis(30)), "no window came");
    // What the viewer writes when the program's window is there. Its lock is held, so it counts.
    let program = OpenProgram { key: "notepad.exe".into(), name: "Notepad".into(), windows: 1, icon: None };
    open_windows::write_to(&rig.context.run_folder(Some(crate::slots::first())), &[program]).unwrap();
    assert!(opened.wait_shown(&rig.context, Duration::from_secs(5)));
}

#[test]
fn turning_it_on_leaves_a_machine_that_is_off_alone() {
    let scratch = Scratch::new();
    let rig = rig_with(&scratch, Kind::Windows, false, &[], true, false);
    let asked = scratch.path("asked");
    scratch.program("program/guesthouse-task", &format!("#!/bin/sh\necho \"$@\" > '{}'\n", asked.display()));
    assert!(!runs(&rig.context, "work"));
    assert_eq!(turn_on(&rig.context, "work", &mut Vec::new()), Ok(()));
    assert!(crate::app_windows::is_on(&rig.context, &rig.machine));
    assert!(!asked.exists(), "nothing was stopped or started");
    assert!(wait_screen_closed(&rig.context, "work", Duration::ZERO).is_ok(), "no screen without a machine");
}

#[test]
fn a_machine_that_cannot_do_this_is_not_started_for_it() {
    let scratch = Scratch::new();
    let rig = rig_with(&scratch, Kind::Windows, false, &["started\r\n"], true, false);
    let asked = scratch.path("asked");
    scratch.program("program/guesthouse-task", &format!("#!/bin/sh\necho \"$@\" > '{}'\n", asked.display()));
    let started = RefCell::new(0);
    let (_, result) = open_counting(&rig, r"C:\Windows\notepad.exe", false, &started);
    assert_eq!(
        result.unwrap_err().0,
        "App windows is off for Office PC. guesthouse-vm set work app-windows on turns it on, and the machine \
         gets what it needs at its next start."
    );
    assert!(!asked.exists(), "no start was asked");
    assert_eq!((*started.borrow(), rig.helper.connections()), (0, 0));
    assert!(rig.agent.requests.lock().unwrap().is_empty());

    let other = Scratch::new();
    let plain = rig_with(&other, Kind::Plain, true, &[], true, false);
    let (_, result) = open_counting(&plain, "x", false, &started);
    assert_eq!(
        result.unwrap_err().0,
        "Office PC is not a Windows machine, and only Windows has a helper for this."
    );
    assert_eq!(*started.borrow(), 0);
}

#[test]
fn a_machine_that_is_stopping_is_not_started_over() {
    let scratch = Scratch::new();
    let rig = rig(&scratch, Kind::Windows, true, &[]);
    let record = crate::tasks::TaskRecord {
        action: "stop".into(),
        machine: "work".into(),
        pid: std::process::id(),
        ..Default::default()
    };
    crate::tasks::write_task(&rig.context, None, &record).unwrap();
    let fake = crate::processes::stand_in::fake_process;
    fake(
        &rig.context,
        std::process::id(),
        &[&rig.context.paths.binary("guesthouse-task").display().to_string()],
        &[],
        "",
    );
    let started = RefCell::new(0);
    let (_, result) = open_counting(&rig, "x", false, &started);
    assert_eq!(result.unwrap_err().0, "Office PC is stopping, so wait for it to be running.");
    assert_eq!(*started.borrow(), 0);
}

#[test]
fn a_viewer_that_ends_at_once_is_reported_with_its_reason() {
    let scratch = Scratch::new();
    let rig = rig(&scratch, Kind::Windows, true, &[]);
    let mut start = |_: &Machine| -> Result<Box<dyn ViewerProcess>> { Ok(Box::new(Gone("exit status: 1"))) };
    let (_, result) = open_with(&rig, &mut start);
    assert_eq!(
        result.unwrap_err().0,
        "The app windows viewer for Office PC ended before it showed anything: exit status: 1. \
         guesthouse --app-windows work says why on its own."
    );
    assert!(rig.helper.requests().is_empty(), "and the program, which nothing would show, is not started");
}

#[test]
fn a_viewer_that_loses_a_race_for_the_lock_is_not_a_failure() {
    let scratch = Scratch::new();
    let rig = rig(&scratch, Kind::Windows, true, &[]);
    // Another launch's viewer got in between: this one's ended at once, and the lock is theirs.
    let rival = RefCell::new(None);
    let context = rig.context.clone();
    let mut start = |_: &Machine| -> Result<Box<dyn ViewerProcess>> {
        *rival.borrow_mut() = viewer_lock::take(&context, crate::slots::first()).unwrap();
        Ok(Box::new(Gone("exit status: 0")))
    };
    let (out, result) = open_with(&rig, &mut start);
    assert_eq!(result, Ok(()));
    assert!(out.starts_with("Opened the app windows viewer for Office PC.\n"), "{out}");
    assert_eq!(rig.helper.requests().len(), 1, "and the program is started for the viewer that won");
}

#[test]
fn a_program_that_cannot_be_started_ends_the_viewer_opened_for_it() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    /// A viewer that holds the lock and notes that it was asked to end.
    struct Asked(Arc<AtomicBool>);
    impl ViewerProcess for Asked {
        fn ended(&mut self) -> Option<String> {
            None
        }
        fn end(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    let scratch = Scratch::new();
    let rig = rig(&scratch, Kind::Windows, true, &[]);
    rig.helper.respond_with(|request, _| {
        vec![crate::app_windows::answer_line(request["n"].as_u64().unwrap(), false, "no such file")]
    });
    let asked = Arc::new(AtomicBool::new(false));
    let (context, flag) = (rig.context.clone(), asked.clone());
    let mut start = |_: &Machine| -> Result<Box<dyn ViewerProcess>> {
        let lock = viewer_lock::take(&context, crate::slots::first()).unwrap().expect("no viewer yet");
        HELD.with(|held| held.borrow_mut().push(lock));
        Ok(Box::new(Asked(flag.clone())))
    };
    let (_, result) = open_with(&rig, &mut start);
    assert_eq!(result.unwrap_err().0, "Office PC could not start C:\\Windows\\notepad.exe: no such file.");
    assert!(asked.load(Ordering::SeqCst), "it has nothing to show");

    // A viewer that was open before is another program's too, and stays.
    let before = Arc::new(AtomicBool::new(false));
    let flag = before.clone();
    let mut again = |_: &Machine| -> Result<Box<dyn ViewerProcess>> { Ok(Box::new(Asked(flag.clone()))) };
    let (out, result) = open_with(&rig, &mut again);
    assert!(result.is_err());
    assert!(out.contains("already shown"), "{out}");
    assert!(!before.load(Ordering::SeqCst));
}

#[test]
fn a_viewer_that_never_takes_the_lock_is_reported() {
    struct Idle;
    impl ViewerProcess for Idle {
        fn ended(&mut self) -> Option<String> {
            None
        }
    }
    let scratch = Scratch::new();
    let rig = rig(&scratch, Kind::Windows, true, &[]);
    let mut start = |_: &Machine| -> Result<Box<dyn ViewerProcess>> { Ok(Box::new(Idle)) };
    let (_, result) = open_with(&rig, &mut start);
    assert_eq!(result.unwrap_err().0, "The app windows viewer for Office PC did not start.");
}

#[test]
fn a_helper_that_never_answers_is_said_and_no_viewer_is_started() {
    let scratch = Scratch::new();
    let rig = super::windows_tests::rig_listening(&scratch, Kind::Windows, true, &["started\r\n"], false);
    let started = RefCell::new(0);
    let (_, result) = open_counting(&rig, "x", false, &started);
    assert!(result.is_err());
    assert_eq!(*started.borrow(), 0);
}

#[test]
fn a_guest_with_nobody_logged_in_yet_is_waited_for_until_the_patience_is_up() {
    let scratch = Scratch::new();
    let answers = ["nobody is logged in"; 40];
    let rig = super::windows_tests::rig_listening(&scratch, Kind::Windows, true, &answers, false);
    let started = RefCell::new(0);
    let (_, result) = open_counting(&rig, "x", false, &started);
    assert_eq!(result.unwrap_err().0, "Nobody is signed in to Office PC; app windows helper cannot start.");
    assert!(rig.agent.requests.lock().unwrap().len() >= 2, "it asked again while it waited");
    assert_eq!(*started.borrow(), 0);
}

#[test]
fn the_viewer_lock_is_one_per_machine_and_goes_with_its_holder() {
    let scratch = Scratch::new();
    let rig = rig(&scratch, Kind::Windows, true, &[]);
    let slot = crate::slots::first();
    assert!(!viewer_lock::held(&rig.context, slot).unwrap());
    let first = viewer_lock::take(&rig.context, slot).unwrap();
    assert!(first.is_some());
    assert!(viewer_lock::take(&rig.context, slot).unwrap().is_none(), "a second viewer is turned away");
    assert!(viewer_lock::held(&rig.context, slot).unwrap());
    drop(first);
    // Another test's child, forked while the lock was held, keeps its copy of the lock until it has
    // become its own program, so the lock is looked at until it is free.
    let free = (0..200).any(|_| {
        let held = viewer_lock::held(&rig.context, slot).unwrap();
        if held {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        !held
    });
    assert!(free);
}

#[test]
fn the_words_after_apps_and_launcher_are_checked() {
    assert!(usage_of("apps").contains("apps needs a machine."));
    assert!(usage_of("apps a b").contains("apps takes only a machine."));
    assert!(usage_of("launcher a").contains("launcher needs a machine and list, add or remove."));
    assert!(usage_of("launcher a add").contains("launcher add needs a program."));
    assert!(usage_of("launcher a list x").contains("launcher list takes no program."));
    assert!(usage_of("launcher a frob x").contains("launcher has no action frob."));
    assert!(usage_of("app a b --start-menu c").contains("app takes only a machine and a program."));
    assert!(
        USAGE.contains("apps MACHINE") && USAGE.contains("launcher MACHINE list|add PROGRAM|remove PROGRAM")
    );
}
