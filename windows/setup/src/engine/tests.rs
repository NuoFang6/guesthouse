//! The steps, run against a folder standing in for the install folder.

use super::*;

/// The tests that set log.rs's global (the install folder's setup.log) one at a time.
static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// A new, empty folder for a test, standing in for the install folder.
fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("gh-engine-test-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Not a dry run: what only a real install runs, in a folder of the test's own.
fn real_in(dir: &Path, source: PathBuf) -> Ctx {
    Ctx {
        mode: Mode::Install,
        dry_run: false,
        fail_at: None,
        source,
        real_dir: dir.to_path_buf(),
        dir: dir.to_path_buf(),
        delete_machines: false,
    }
}

fn facts() -> Facts {
    Facts { version: "9.9.9".into(), has_app: true, has_screen: true, installed: None, app_installed: false }
}

fn run_in<'a>(ctx: &'a Ctx, facts: &'a Facts, emit: &'a mut dyn FnMut(Event)) -> Run<'a> {
    Run { ctx, facts, emit, at_restart: 0, restart_needed: false, setup_log: true, stops_service: false }
}

/// setup.ps1 as the installer runs it (hidden PowerShell, -ExecutionPolicy Bypass, in the
/// folder), with a stand-in that writes to setup.log as the real one does, prints a warning
/// and some output, and fails: the reason is its FAILED line, though this program writes to
/// setup.log too; its lines are shown as they come; exit 0 is done.
#[test]
fn setup_ps1_is_run_and_its_reason_read() {
    let _serial = SERIAL.lock().unwrap();
    let dir = folder("setup");
    std::fs::write(
        dir.join("setup.ps1"),
        "param([string]$Verb, [switch]$DeleteMachines)\r\n\
         $log = Join-Path $PSScriptRoot 'setup.log'\r\n\
         function Say([string]$l) { Add-Content -Path $log -Value \"$(Get-Date -Format s) $l\" }\r\n\
         Say \"$Verb from $PSScriptRoot\"\r\n\
         Say 'service registered'\r\n\
         Write-Warning 'a warning, as Stop-Service gives one'\r\n\
         Write-Output 'some output'\r\n\
         if ($Verb -eq 'install') { Say 'FAILED: the service did not start'; exit 1 }\r\n\
         Say \"uninstalled, delete machines: $DeleteMachines\"; exit 0\r\n",
    )
    .unwrap();
    log::also(Some(dir.join("setup.log")));
    let (mut ctx, facts) = (real_in(&dir, PathBuf::new()), facts());
    ctx.delete_machines = true;
    let mut events = Vec::new();
    let mut emit = |e: Event| events.push(e);
    let mut run = run_in(&ctx, &facts, &mut emit);
    let failed = run.setup("install", StepId::Setup);
    let removed = run.setup("uninstall", StepId::Unsetup);
    log::also(None);
    assert_eq!(failed, Err("the service did not start".to_string()));
    assert_eq!(removed, Ok(("Removed".to_string(), None)));
    let lines: Vec<&str> = events
        .iter()
        .filter_map(|e| if let Event::Detail(_, l) = e { Some(l.as_str()) } else { None })
        .collect();
    assert!(lines.contains(&"service registered"), "{lines:?}");
    // Only an uninstall that was asked to delete the machines says so to setup.ps1.
    assert!(lines.contains(&"uninstalled, delete machines: True"), "{lines:?}");
    // This program's own lines in setup.log (the warning PowerShell printed) are not shown
    // as setup.ps1's.
    assert!(!lines.iter().any(|l| l.contains("PowerShell said")), "{lines:?}");
    let text = std::fs::read_to_string(dir.join("setup.log")).unwrap();
    assert!(text.contains("setup.exe:   PowerShell said:"), "{text}");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Exit 3010 is done, with a restart wanted before machines can run.
#[test]
fn setup_ps1_can_ask_for_a_restart() {
    let _serial = SERIAL.lock().unwrap();
    let dir = folder("setup-restart");
    std::fs::write(dir.join("setup.ps1"), "param([string]$Verb)\r\nexit 3010\r\n").unwrap();
    let (ctx, facts) = (real_in(&dir, PathBuf::new()), facts());
    let mut emit = |_: Event| {};
    let mut run = run_in(&ctx, &facts, &mut emit);
    let done = run.setup("install", StepId::Setup).unwrap();
    assert_eq!(done.0, "Installed");
    assert!(run.restart_needed);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A setup.ps1 PowerShell can't run (here: not valid), in a folder whose setup.log ends with
/// an earlier install's failure: the reason is what PowerShell said, not that old line.
#[test]
fn setup_ps1_that_cannot_run() {
    let _serial = SERIAL.lock().unwrap();
    let dir = folder("setup-broken");
    std::fs::write(dir.join("setup.ps1"), "param([string]$Verb)\r\nif ( {\r\n").unwrap();
    std::fs::write(dir.join("setup.log"), "2026-11-18T10:00:00 FAILED: an earlier install's reason\r\n")
        .unwrap();
    log::also(Some(dir.join("setup.log")));
    let (ctx, facts) = (real_in(&dir, PathBuf::new()), facts());
    let mut emit = |_: Event| {};
    let mut run = run_in(&ctx, &facts, &mut emit);
    let failed = run.setup("install", StepId::Setup);
    log::also(None);
    let reason = failed.unwrap_err();
    assert!(reason.starts_with("PowerShell couldn't run setup.ps1: "), "{reason}");
    assert!(!reason.contains("earlier install"), "{reason}");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Installing over an install: the files are replaced, and what an earlier app had and this
/// one doesn't is deleted.
#[test]
// The PC's folders (app, viewer, screen, firmware, licences), which only the host product keeps to itself.
#[cfg(not(any(feature = "guest", feature = "tools")))]
fn files_go_over_an_install() {
    let _serial = SERIAL.lock().unwrap();
    let dir = folder("files");
    let build = folder("files-build");
    let write = |root: &Path, rel: &str, bytes: &[u8]| {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, bytes).unwrap();
    };
    write(&build, r"runtime\a.dll", b"runtime dll");
    write(&build, r"payload\setup.ps1", b"param()");
    write(&build, r"payload\guesthouse-service.exe", b"new service");
    write(&build, r"payload\app\a.dll", b"runtime dll");
    write(&build, r"payload\app\guesthouse-app.exe", b"new app");
    write(&build, r"payload\screen\remoteman-host-setup.exe", b"new host setup");
    write(&build, r"payload\viewer\remoteman.exe", b"new viewer");
    write(&build, r"payload\viewer\a.dll", b"runtime dll");
    write(&build, r"payload\firmware\OVMF_CODE.fd", b"new firmware");
    write(&build, r"payload\licences\EDK2.txt", b"its licence");
    write(&build, r"payload\guesthouse-tpm.exe", b"new TPM");
    write(&build, "stub.exe", b"MZ stub");
    let source = build.join("setup.exe");
    crate::archive::pack(
        &build.join("stub.exe"),
        Some(&build.join("runtime")),
        &build.join("payload"),
        "9.9.9",
        &source,
    )
    .unwrap();
    assert!(Archive::open(&source).unwrap().has_screen());
    write(&dir, "guesthouse-service.exe", b"old service");
    write(&dir, r"app\old.dll", b"an earlier runtime's");
    write(&dir, r"app\guesthouse-app.exe", b"old app");
    write(&dir, r"screen\remoteman-host-setup.exe", b"old host setup");
    // An earlier layout's host files, which the new install doesn't have.
    write(&dir, r"screen\remoteman-host\vcam\old_vcam.dll", b"an earlier host's");
    write(&dir, r"viewer\old.dll", b"an earlier viewer's");
    write(&dir, r"firmware\OVMF_CODE.fd", b"old firmware");
    write(&dir, "guesthouse-tpm.exe", b"old TPM");
    write(&dir, "guesthouse-vmm.exe", b"one that this version comes without");
    write(&dir, "installed.txt", b"1.2.3");
    // Beside the install's own folders, what isn't theirs is left.
    write(&dir, r"other\kept.txt", b"not the installer's to delete");

    let (ctx, facts) = (real_in(&dir, source), facts());
    // While the files change, nothing says that they are all of one version.
    let whole = dir.join(product::WHOLE.unwrap());
    let mut were_whole = Vec::new();
    let mut emit = |_: Event| were_whole.push(whole.exists());
    let mut run = run_in(&ctx, &facts, &mut emit);
    let done = run.files();
    assert!(done.is_ok(), "{done:?}");
    assert!(!were_whole.is_empty() && !were_whole.contains(&true), "{were_whole:?}");
    assert_eq!(std::fs::read(&whole).unwrap(), b"9.9.9");
    assert_eq!(std::fs::read(dir.join("guesthouse-service.exe")).unwrap(), b"new service");
    assert_eq!(std::fs::read(dir.join(r"app\guesthouse-app.exe")).unwrap(), b"new app");
    assert_eq!(std::fs::read(dir.join(r"app\a.dll")).unwrap(), b"runtime dll");
    assert!(!dir.join(r"app\old.dll").exists());
    assert_eq!(std::fs::read(dir.join(product::SCREEN_HOST_SETUP)).unwrap(), b"new host setup");
    assert_eq!(std::fs::read(dir.join(product::VIEWER_EXE)).unwrap(), b"new viewer");
    assert_eq!(std::fs::read(dir.join(r"viewer\a.dll")).unwrap(), b"runtime dll");
    assert!(!dir.join(r"viewer\old.dll").exists());
    assert_eq!(std::fs::read(dir.join(r"firmware\OVMF_CODE.fd")).unwrap(), b"new firmware");
    assert_eq!(std::fs::read(dir.join(r"licences\EDK2.txt")).unwrap(), b"its licence");
    assert_eq!(std::fs::read(dir.join("guesthouse-tpm.exe")).unwrap(), b"new TPM");
    assert!(!dir.join("guesthouse-vmm.exe").exists());
    assert!(!dir.join(r"screen\remoteman-host").exists());
    assert!(dir.join(r"other\kept.txt").exists());

    // An install without the screen over one with it leaves no remoteman behind, so the
    // service has no old host to give a guest, and nothing of the viewer is left to start. The same goes
    // for the firmware, without which Guesthouse's own VMM isn't all there.
    std::fs::remove_dir_all(build.join(r"payload\screen")).unwrap();
    std::fs::remove_dir_all(build.join(r"payload\viewer")).unwrap();
    std::fs::remove_dir_all(build.join(r"payload\firmware")).unwrap();
    std::fs::remove_dir_all(build.join(r"payload\licences")).unwrap();
    std::fs::remove_file(build.join(r"payload\guesthouse-tpm.exe")).unwrap();
    let plain = build.join("plain.exe");
    crate::archive::pack(
        &build.join("stub.exe"),
        Some(&build.join("runtime")),
        &build.join("payload"),
        "9.9.9",
        &plain,
    )
    .unwrap();
    assert!(!Archive::open(&plain).unwrap().has_screen());
    // Its program still runs, for which a copy of Windows' own `cmd.exe` stands in.
    let program = dir.join("guesthouse-tpm.exe");
    std::fs::copy(system::windows_dir().join(r"System32\cmd.exe"), &program).unwrap();
    let mut runs = std::process::Command::new(&program)
        .args(["/d", "/q", "/k"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let ctx = real_in(&dir, plain);
    let mut emit = |_: Event| {};
    let mut run = run_in(&ctx, &facts, &mut emit);
    let done = run.files();
    let ran_on = runs.try_wait().unwrap().is_none();
    let _ = runs.kill();
    runs.wait().unwrap();
    assert!(done.is_ok() && ran_on, "{done:?}");
    assert!(!dir.join("screen").exists());
    assert!(!dir.join("viewer").exists());
    assert!(!dir.join("firmware").exists() && !dir.join("licences").exists());
    assert!(!dir.join("guesthouse-tpm.exe").exists());
    assert_eq!(std::fs::read(dir.join("guesthouse-service.exe")).unwrap(), b"new service");
    assert_eq!(std::fs::read(dir.join(r"app\guesthouse-app.exe")).unwrap(), b"new app");
    assert!(dir.join(r"other\kept.txt").exists());

    // One that can't write a file stops there, and leaves no word that all is of one version.
    std::fs::remove_file(dir.join("setup.ps1")).unwrap();
    write(&dir, r"setup.ps1\in-the-way", b"a folder where a file goes");
    let mut emit = |_: Event| {};
    let mut run = run_in(&ctx, &facts, &mut emit);
    let failed = run.files();
    assert!(failed.is_err(), "{failed:?}");
    assert!(!whole.exists());
    std::fs::remove_dir_all(&dir).unwrap();
    std::fs::remove_dir_all(&build).unwrap();
}

/// Windows' own `cmd.exe`, copied, stands in for a VMM that hasn't ended yet. It runs until its input closes.
#[test]
fn a_program_that_still_runs_is_waited_for_and_named() {
    let dir = folder("still-running");
    let program = dir.join("guesthouse-vmm.exe");
    std::fs::copy(system::windows_dir().join(r"System32\cmd.exe"), &program).unwrap();
    let programs = ["guesthouse-vmm.exe", "guesthouse-tpm.exe"];
    let now = Duration::ZERO;
    assert!(still_running(&dir, &programs, now).is_empty());
    let mut runs = std::process::Command::new(&program)
        .args(["/d", "/q", "/k"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let left = still_running(&dir, &programs, now);
    let pid = runs.id();
    let input = runs.stdin.take();
    let ends = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(600));
        drop(input);
        runs.wait().unwrap();
    });
    let later = still_running(&dir, &programs, Duration::from_secs(60));
    ends.join().unwrap();
    assert_eq!(left, [("guesthouse-vmm.exe", pid)]);
    assert!(later.is_empty(), "{later:?}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn only_a_program_of_the_install_folder_is_ended_when_it_does_not_end_by_itself() {
    let (dir, elsewhere) = (folder("ended"), folder("not-ended"));
    let start = |dir: &Path| {
        let program = dir.join("guesthouse-vmm.exe");
        std::fs::copy(system::windows_dir().join(r"System32\cmd.exe"), &program).unwrap();
        std::process::Command::new(&program)
            .args(["/d", "/q", "/k"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap()
    };
    let (mut ours, mut other) = (start(&dir), start(&elsewhere));
    // Its number is another program's by then.
    system::end_process(other.id(), &dir.join("guesthouse-vmm.exe")).unwrap();
    let left = end_left(&dir, &["guesthouse-vmm.exe"], Duration::ZERO);
    let (ours_ended, other_ended) = (ours.try_wait().unwrap(), other.try_wait().unwrap());
    for child in [&mut ours, &mut other] {
        let _ = child.kill();
        child.wait().unwrap();
    }
    assert!(left.is_empty(), "{left:?}");
    assert!(ours_ended.is_some() && other_ended.is_none(), "{ours_ended:?}, {other_ended:?}");
    std::fs::remove_dir_all(&dir).unwrap();
    std::fs::remove_dir_all(&elsewhere).unwrap();
}

#[test]
fn a_program_that_is_started_again_and_again_holds_up_no_install() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let dir = folder("again");
    let program = dir.join("guesthouse-vmm.exe");
    std::fs::copy(system::windows_dir().join(r"System32\cmd.exe"), &program).unwrap();
    let (over, starts) = (AtomicBool::new(false), AtomicUsize::new(0));
    let left = std::thread::scope(|scope| {
        scope.spawn(|| {
            while !over.load(Ordering::SeqCst) {
                let started = std::process::Command::new(&program)
                    .args(["/d", "/q", "/k"])
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::null())
                    .spawn();
                let mut runs = match started {
                    Ok(runs) => runs,
                    // The start fails with this if the program is ended while Windows still creates it. That can't
                    // happen to the first, as nothing is ended before that one runs.
                    Err(error)
                        if error.kind() == std::io::ErrorKind::PermissionDenied
                            && starts.load(Ordering::SeqCst) > 0 =>
                    {
                        continue;
                    }
                    Err(error) => panic!("{error}"),
                };
                starts.fetch_add(1, Ordering::SeqCst);
                while runs.try_wait().unwrap().is_none() {
                    if over.load(Ordering::SeqCst) {
                        let _ = runs.kill();
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        });
        while starts.load(Ordering::SeqCst) == 0 {
            std::thread::sleep(Duration::from_millis(1));
        }
        let left = end_left(&dir, &["guesthouse-vmm.exe"], Duration::ZERO);
        over.store(true, Ordering::SeqCst);
        left
    });
    assert!(left.is_empty(), "{left:?}");
    // The program has only just ended, and Windows may have its file for a moment more.
    archive::retry(|| std::fs::remove_dir_all(&dir), &dir).unwrap();
}

/// With stand-ins for the service.
#[test]
fn a_service_that_was_stopped_is_started_again_once_it_has_stopped() {
    use ServiceState::{Missing, Other, Running, Stopped};
    use std::cell::{Cell, RefCell};
    let after = |states: [ServiceState; 2], patience| {
        let (states, starts) = (RefCell::new(states.into_iter()), Cell::new(0));
        let state = || states.borrow_mut().next().unwrap();
        let start = || {
            starts.set(starts.get() + 1);
            Ok(())
        };
        (start_again(state, start, patience), starts.get())
    };
    let long = Duration::from_secs(60);
    assert_eq!(after([Stopped, Stopped], long), (Some(Ok(())), 1));
    assert_eq!(after([Other, Stopped], long), (Some(Ok(())), 1));
    assert_eq!(after([Other, Missing], long), (None, 0));
    assert_eq!(after([Running, Running], long), (None, 0));
    let (still, starts) = after([Other, Other], Duration::ZERO);
    assert!(still.unwrap().unwrap_err().contains("still stopping") && starts == 0);
}

/// The Start menu's shortcut, written into a folder of the test's own.
#[test]
fn shortcuts_are_written() {
    let dir = folder("shortcut");
    let link = dir.join("Guesthouse.lnk");
    let target = system::windows_dir().join(r"System32\notepad.exe");
    system::make_shortcut(&link, &target, "a test").unwrap();
    assert!(std::fs::metadata(&link).unwrap().len() > 100);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn stamps_come_off() {
    assert_eq!(strip_stamp("2026-11-19T18:35:02 FAILED: no service"), "FAILED: no service");
    assert_eq!(strip_stamp("2026-11-19T18:35:02 setup.exe: step: Files"), "step: Files");
    assert_eq!(strip_stamp("no stamp here"), "no stamp here");
}

#[test]
fn reasons_are_the_last_line() {
    let dir = std::env::temp_dir().join(format!("gh-setup-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let log = dir.join("setup.log");
    std::fs::write(&log, "2026-11-19T18:35:01 install from C:\\x\r\n2026-11-19T18:35:02 FAILED: the service did not start\r\n\r\n").unwrap();
    assert_eq!(last_reason(&log, 0).unwrap(), "the service did not start");
    // Only this run's part counts.
    let len = std::fs::metadata(&log).unwrap().len();
    assert_eq!(last_reason(&log, len), None);
    assert_eq!(
        powershell_reason(
            "At C:\\x\\setup.ps1:2 char:7\n+  if ( {\n+       ~\nMissing closing ')' after expression.\n    + CategoryInfo : ParserError"
        ),
        "Missing closing ')' after expression."
    );
    let mut from = 0;
    assert_eq!(new_lines(&log, &mut from).len(), 2);
    assert!(new_lines(&log, &mut from).is_empty());
    std::fs::remove_dir_all(&dir).unwrap();
}
