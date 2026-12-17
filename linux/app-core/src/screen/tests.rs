use super::app_request::AppRequest;
use super::keys::{SHORTCUTS, shortcuts_on_focus};
use super::open_mark::{self, ask_to_close_with, close_screen_for_app_windows_with, mark_file};
use super::*;
use crate::testing::{Scratch, scratch_context};
use serde_json::json;
use std::cell::RefCell;
use std::fs;
use std::io;
use std::sync::mpsc;

fn words(text: &str) -> Vec<String> {
    text.split(' ').filter(|word| !word.is_empty()).map(str::to_owned).collect()
}

#[test]
fn the_object_path_is_the_application_id_as_a_path() {
    assert_eq!(OBJECT_PATH, format!("/{}", WINDOW_APP_ID.replace('.', "/")));
}

#[test]
fn each_machine_has_a_bus_name_of_its_own_that_the_bus_takes() {
    assert_eq!(bus_name("win11"), "io.github.xnixy.Guesthouse.Screen.m_win11");
    assert_eq!(bus_name("windows-11-2"), "io.github.xnixy.Guesthouse.Screen.m_windows_11_2");
    assert_ne!(bus_name("a-b"), bus_name("ab"));
    // An element may not start with a digit, and an object path takes no dash.
    for id in ["7up", "a-b", "x"] {
        let made = bus_name(id);
        let last = made.rsplit('.').next().unwrap();
        assert!(!last.starts_with(|letter: char| letter.is_ascii_digit()), "{made}");
        assert!(last.chars().all(|letter| letter.is_ascii_alphanumeric() || letter == '_'), "{made}");
        assert!(made.starts_with(WINDOW_APP_ID));
    }
}

#[test]
fn the_hdr_answer_goes_across_a_line_whole() {
    for answer in [
        ScreenHdr::Shows,
        ScreenHdr::ShowsDirect,
        ScreenHdr::Cannot,
        ScreenHdr::CantTell,
        ScreenHdr::ToolkitCant,
    ] {
        assert_eq!(read_hdr_line(&format!("{}\n", hdr_line(answer))), Some(answer));
    }
    for odd in ["", "shows", "{}", "{\"screen_hdr\":7}", "{\"screen_hdr\":\"maybe\"}"] {
        assert_eq!(read_hdr_line(odd), None, "{odd}");
    }
}

#[test]
fn a_screen_is_asked_to_fill_a_monitor_by_its_arguments() {
    let filling = Showing { fullscreen: true, output: Some("DP-1".into()) };
    assert_eq!(filling.arguments(), ["--fullscreen", "--output", "DP-1"]);
    assert_eq!(Showing::from_arguments(&filling.arguments()), Ok(filling));
    assert_eq!(Showing::from_arguments(&[]), Ok(Showing::default()));
    assert!(Showing::default().arguments().is_empty());
    for odd in ["--output DP-1", "--fullscreen --output", "--fullscreen --output --fullscreen", "--big"] {
        assert!(Showing::from_arguments(&words(odd)).is_err(), "{odd}");
    }

    let scratch = Scratch::new();
    let context = scratch_context(&scratch);
    let said = scratch.path("said");
    let script = format!("#!/bin/sh\necho \"$@\" > {}\n", said.display());
    scratch.program(&format!("program/{PROGRAM}"), &script);
    start_showing(&context, "win", None, &Showing { fullscreen: true, output: None }).unwrap();
    let until = std::time::Instant::now() + Duration::from_secs(5);
    while fs::read_to_string(&said).unwrap_or_default().is_empty() {
        assert!(std::time::Instant::now() < until, "the screen never started");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(fs::read_to_string(&said).unwrap(), "win --fullscreen\n");
}

#[test]
fn the_probe_reads_what_the_screen_prints_and_does_not_wait_for_one_that_hangs() {
    let scratch = Scratch::new();
    let answers = scratch.program(
        "answers",
        "#!/bin/sh\n[ \"$1\" = --probe-hdr ] && echo '{\"screen_hdr\":\"shows-direct\"}'\n",
    );
    assert_eq!(probe_hdr_with(&answers, PROBE_WAIT), Some(ScreenHdr::ShowsDirect));
    let hangs = scratch.program("hangs", "#!/bin/sh\nexec sleep 30\n");
    let started = Instant::now();
    assert_eq!(probe_hdr_with(&hangs, Duration::from_millis(200)), None);
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(probe_hdr_with(&scratch.path("missing"), PROBE_WAIT), None);
}

#[test]
fn a_probe_with_no_screen_program_cannot_tell() {
    let scratch = Scratch::new();
    assert_eq!(probe_hdr(&scratch_context(&scratch)), ScreenHdr::CantTell);
}

#[test]
fn the_screen_is_started_with_the_machine_and_the_desktops_token() {
    let scratch = Scratch::new();
    let context = scratch_context(&scratch);
    let seen = scratch.path("seen");
    let text = format!(
        "#!/bin/sh\necho \"$1 $XDG_ACTIVATION_TOKEN $DESKTOP_STARTUP_ID\" > '{}.new' && mv '{0}.new' '{0}'\n",
        seen.display()
    );
    scratch.program(&format!("program/{PROGRAM}"), &text);
    start(&context, "win11", Some("token-7")).unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    while !seen.exists() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(fs::read_to_string(&seen).unwrap(), "win11 token-7 token-7\n");
}

#[test]
fn a_screen_that_cannot_start_says_so() {
    let scratch = Scratch::new();
    let failure = start(&scratch_context(&scratch), "win11", None).unwrap_err();
    assert!(failure.0.starts_with("The screen could not be started"), "{}", failure.0);
}

#[test]
fn the_thumbnail_is_the_machines_own_file() {
    let scratch = Scratch::new();
    let context = scratch_context(&scratch);
    let machine = Machine::new("win11", "Win 11", "/disk", "");
    assert_eq!(thumbnail_file(&context, &machine), machine.thumbnail(&context));
    assert!(thumbnail_file(&context, &machine).starts_with(machine.folder(&context)));
}

#[test]
fn the_mark_says_the_screen_is_open_while_it_is_held_and_names_its_process() {
    let scratch = Scratch::new();
    let context = scratch_context(&scratch);
    assert!(!is_open(&context, "win11"));
    let mark = open_mark::take(&context, "win11").unwrap().unwrap();
    assert!(is_open(&context, "win11"));
    assert!(!is_open(&context, "other"));
    assert_eq!(fs::read_to_string(mark_file(&context, "win11")).unwrap(), std::process::id().to_string());
    // A second screen of the same machine, from a thread here: the lock is the file's, not the thread's.
    let (sender, receiver) = mpsc::channel();
    let asking = context.clone();
    std::thread::spawn(move || sender.send(open_mark::take(&asking, "win11").unwrap().is_none()).unwrap());
    assert!(receiver.recv().unwrap(), "a second mark is refused");
    drop(mark);
    let_go(|| is_open(&context, "win11"));
    assert!(!is_open(&context, "win11"));
}

/// Waits up to 5 s for a lock that was let go to read as free. A lock is its open file's, and a
/// process another test starts holds a copy of every open file until it runs its program, so a
/// dropped lock can read as held that long (more under load: issue 867).
fn let_go(held: impl Fn() -> bool) {
    let until = Instant::now() + Duration::from_secs(5);
    while held() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A screen's process as the system's /proc in the scratch folder shows it.
fn pretend_process(scratch: &Scratch, pid: u32, program: &str) {
    scratch.write(&format!("proc/{pid}/cmdline"), format!("{program}\0win11\0"));
}

#[test]
fn closing_signals_only_a_screen_process_the_mark_names() {
    let scratch = Scratch::new();
    let context = scratch_context(&scratch);
    let asked = RefCell::new(Vec::new());
    let terminate = |pid: u32| -> io::Result<()> {
        asked.borrow_mut().push(pid);
        Ok(())
    };
    let wait = Duration::from_millis(200);
    assert!(!ask_to_close_with(&context, "win11", &terminate, wait).unwrap(), "none is open");
    let _mark = open_mark::take(&context, "win11").unwrap().unwrap();
    let pid = std::process::id();
    pretend_process(&scratch, pid, "/usr/bin/bash");
    let failure = ask_to_close_with(&context, "win11", &terminate, wait).unwrap_err();
    assert_eq!(failure.0, "The machine's screen did not close.");
    assert!(asked.borrow().is_empty(), "a process that isn't a screen is left alone");
    pretend_process(&scratch, pid, &format!("/opt/guesthouse/{PROGRAM}-no-hdr"));
    assert!(ask_to_close_with(&context, "win11", &terminate, wait).is_err());
    assert_eq!(*asked.borrow(), [pid]);
}

/// What the Apps tab's Open closes, in each case: the app windows viewer open (it holds its lock),
/// the screen open (its mark, held by the screen's program with the machine as its word), neither.
#[test]
fn opening_a_program_closes_the_screen_and_never_the_app_windows_viewer() {
    let scratch = Scratch::new();
    let context = scratch_context(&scratch);
    let slot = crate::slots::first();
    let asked = RefCell::new(Vec::new());
    let terminate = |pid: u32| -> io::Result<()> {
        asked.borrow_mut().push(pid);
        Ok(())
    };
    let wait = Duration::from_millis(200);
    let pid = std::process::id();
    let close = || close_screen_for_app_windows_with(&context, "win11", Some(slot), &terminate, wait);

    // Nothing open: nothing to close, and the viewer starts after.
    assert!(!close().unwrap());

    // The app windows viewer shows the machine: nothing is closed, whatever else holds a mark.
    let viewer = crate::app_windows::viewer_lock::take(&context, slot).unwrap().unwrap();
    let mark = open_mark::take(&context, "win11").unwrap().unwrap();
    pretend_process(&scratch, pid, PROGRAM);
    assert!(!close().unwrap());
    assert!(asked.borrow().is_empty(), "the viewer's machine has no screen to close");
    drop(viewer);
    let_go(|| crate::app_windows::viewer_lock::held(&context, slot).unwrap());

    // A mark held by the screen's program as app windows is not a screen either.
    scratch.write(&format!("proc/{pid}/cmdline"), format!("{PROGRAM}\0--app-windows\0win11\0"));
    assert!(!close().unwrap());
    scratch.write(&format!("proc/{pid}/cmdline"), format!("{PROGRAM}\0--app\0win11\0C:\\a.exe\0"));
    assert!(!close().unwrap());
    assert!(asked.borrow().is_empty(), "app windows are never asked to close");

    // The machine's screen: asked to close, and waited for.
    pretend_process(&scratch, pid, PROGRAM);
    assert!(close().is_err(), "this stand-in never lets go");
    assert_eq!(*asked.borrow(), [pid]);
    drop(mark);
}

#[test]
fn a_screen_that_closes_when_asked_is_waited_for() {
    let scratch = Scratch::new();
    let context = scratch_context(&scratch);
    let mark = RefCell::new(open_mark::take(&context, "win11").unwrap());
    pretend_process(&scratch, std::process::id(), PROGRAM);
    let terminate = |_: u32| -> io::Result<()> {
        mark.borrow_mut().take();
        Ok(())
    };
    assert!(ask_to_close_with(&context, "win11", &terminate, Duration::from_secs(2)).unwrap());
    assert!(!is_open(&context, "win11"));
}

#[test]
fn the_apps_requests_go_across_its_arguments_whole() {
    for request in [AppRequest::Window, AppRequest::Settings("win11".into()), AppRequest::Report] {
        let arguments = request.arguments();
        match AppRequest::from_arguments(&arguments) {
            Some(Ok(read)) => assert_eq!(read, request),
            None => assert_eq!(request, AppRequest::Window),
            Some(Err(text)) => panic!("{text}"),
        }
    }
    assert_eq!(AppRequest::from_arguments(&words("--app-windows win11")), None);
    assert_eq!(AppRequest::from_arguments(&words("--at-login")), None);
    for wrong in ["--settings", "--settings a b", "--settings --report", "--report a"] {
        assert!(matches!(AppRequest::from_arguments(&words(wrong)), Some(Err(_))), "{wrong}");
    }
}

#[test]
fn the_desktops_shortcuts_go_to_the_guest_unless_the_preferences_say_not() {
    let fields = |value: serde_json::Value| value.as_object().unwrap().clone();
    assert!(shortcuts_on_focus(&fields(json!({}))));
    assert!(shortcuts_on_focus(&fields(json!({ keys::SHORTCUTS_ON_FOCUS: true }))));
    assert!(!shortcuts_on_focus(&fields(json!({ keys::SHORTCUTS_ON_FOCUS: false }))));
    assert!(SHORTCUTS.iter().any(|shortcut| shortcut.accelerator == "<Control><Alt>Return"));
}

/// The app's own children that ended and were not waited for, by their name.
fn zombies_named(name: &str) -> Vec<u32> {
    let me = std::process::id().to_string();
    fs::read_dir("/proc")
        .unwrap()
        .flatten()
        .filter_map(|entry| {
            let pid: u32 = entry.file_name().to_str()?.parse().ok()?;
            let stat = fs::read_to_string(entry.path().join("stat")).ok()?;
            let (head, rest) = stat.rsplit_once(") ")?;
            let comm = head.split_once(" (")?.1;
            let mut fields = rest.split(' ');
            let (state, parent) = (fields.next()?, fields.next()?);
            (state == "Z" && parent == me && name.starts_with(comm)).then_some(pid)
        })
        .collect()
}

/// A screen the app starts and that then ends, by itself or asked to, is reaped: it does not stay a
/// zombie of the app.
#[test]
fn a_screen_that_ends_is_not_left_a_zombie() {
    let scratch = Scratch::new();
    let context = scratch_context(&scratch);
    scratch.program(&format!("program/{PROGRAM}"), "#!/bin/sh\nexit 0\n");
    start(&context, "win11", None).unwrap();
    let until = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        std::thread::sleep(Duration::from_millis(200));
        let left = zombies_named(PROGRAM);
        if left.is_empty() {
            break;
        }
        assert!(std::time::Instant::now() < until, "screens left as zombies: {left:?}");
    }
}
