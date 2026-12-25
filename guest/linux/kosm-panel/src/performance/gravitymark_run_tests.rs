//! Unix stand-in tests for GravityMark's dedicated run thread (`gravitymark_run.rs`): normal runs,
//! stop before spawn, stop while running (including ignoring SIGTERM), drop, timeout, completed
//! output winning over a limit, bounded reap, shutdown wait, and head+tail log capping.

use super::proc::{read_capped_log, wait_for_exit};
use super::*;
use crate::performance::gravitymark::Exit;
use crate::performance::gravitymark::tests::LITERAL_LOG;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread;

fn make_standin(label: &str, body: &str) -> (PathBuf, Install) {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let seq = NEXT.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!("kosm-gm-run-{label}-{}-{seq}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("bin")).unwrap();
    fs::write(root.join("data.zip"), b"zip").unwrap();
    let bin = root.join("bin").join("GravityMark.arm64");
    fs::write(&bin, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
    let install = Install { program: bin };
    (root, install)
}

fn start_isolated(
    install: &Install,
    limit: Duration,
    registry: Arc<RunRegistry>,
    before_spawn: Option<Box<dyn FnOnce() + Send>>,
) -> Run {
    Run::spawn_worker(WorkerSpec {
        install: install.clone(),
        api: Api::Vulkan,
        preset: Preset::STANDARD,
        limit,
        registry,
        before_spawn,
    })
    .unwrap()
}

fn wait_result(run: &mut Run) -> Result<Measured, String> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(done) = run.poll() {
            return done;
        }
        assert!(Instant::now() < deadline, "stand-in script did not finish in time");
        thread::sleep(Duration::from_millis(10));
    }
}

fn wait_file_text(path: &Path) -> String {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(text) = fs::read_to_string(path)
            && !text.is_empty()
        {
            return text;
        }
        assert!(Instant::now() < deadline, "stand-in marker {} never appeared", path.display());
        thread::sleep(Duration::from_millis(10));
    }
}

fn pid_alive(pid: u32) -> bool {
    Command::new("/bin/kill")
        .args(["-0", &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[test]
fn standin_run_parses_log_and_times_and_cleans_temp_dir() {
    // Stand-in prints the literal log and writes made-up colon-indexed rows (zero + 50 ms).
    let body = format!(
        "times=''\nwhile [ $# -gt 0 ]; do\n  if [ \"$1\" = -times ]; then shift; times=\"$1\"; fi\n  shift\ndone\n[ -f ../data.zip ] || exit 2\nprintf '   0: 0.0 0.0 0\\n   1: 0.05 0.05 0\\n' > \"$times\"\ncat <<'EOF'\n{LITERAL_LOG}EOF"
    );
    let (root, install) = make_standin("ok", &body);
    let reg = Arc::new(RunRegistry::default());
    let mut run = start_isolated(&install, DEFAULT_LIMIT, reg, None);

    let measured = wait_result(&mut run).unwrap();
    let temp = run.shared.state.lock().unwrap().temp_dir.clone().unwrap();
    assert_eq!((measured.api, measured.preset, measured.score), (Api::Vulkan, Preset::STANDARD, Some(2084)));
    assert_eq!(measured.program_version, "1.89");
    assert!((measured.fps - 20.0).abs() < 0.01);
    assert!((measured.median_fps.unwrap() - 20.0).abs() < 0.01);
    assert!((measured.low_fps.unwrap() - 20.0).abs() < 0.01);
    assert!(!temp.exists());
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn standin_run_falls_back_when_times_file_is_broken() {
    let body = format!(
        "times=''\nwhile [ $# -gt 0 ]; do\n  if [ \"$1\" = -times ]; then shift; times=\"$1\"; fi\n  shift\ndone\nprintf 'not numbers\\n' > \"$times\"\ncat <<'EOF'\n{LITERAL_LOG}EOF"
    );
    let (root, install) = make_standin("badtimes", &body);
    let reg = Arc::new(RunRegistry::default());
    let mut run = start_isolated(&install, DEFAULT_LIMIT, reg, None);
    let measured = wait_result(&mut run).unwrap();
    assert_eq!(measured.fps, 12.5);
    assert_eq!(measured.median_fps, None);
    assert_eq!(measured.low_fps, None);
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn stop_before_child_starts_never_runs_program_and_cleans_up() {
    let (root, install) = make_standin("never", "touch ../started\nexec sleep 60");
    let reg = Arc::new(RunRegistry::default());
    let (ready_tx, ready_rx) = mpsc::channel();
    let (go_tx, go_rx) = mpsc::channel();

    let mut run = start_isolated(
        &install,
        DEFAULT_LIMIT,
        reg,
        Some(Box::new(move || {
            let _ = ready_tx.send(());
            let _ = go_rx.recv();
        })),
    );
    ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let temp = run.shared.state.lock().unwrap().temp_dir.clone().unwrap();
    assert_eq!(fs::metadata(&temp).unwrap().permissions().mode() & 0o777, 0o700);

    run.stop();
    let _ = go_tx.send(());
    assert!(run.shared.wait_finished_until(Instant::now() + Duration::from_secs(5)));
    assert!(!root.join("started").exists(), "child must never have been started");
    assert!(!temp.exists(), "temporary folder must be removed");
    assert!(run.poll().is_some_and(|r| r.is_err()));
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn stop_drop_and_limit_kill_child_even_when_sigterm_is_ignored() {
    // Ignores SIGTERM (and sends itself SIGTERM before writing the PID marker to prove it).
    let body = "trap '' TERM\nkill -TERM $$\nprintf '%s\\n' $$ > ../pid.tmp\nmv ../pid.tmp ../pid\nexec /bin/sleep 60";
    let (root, install) = make_standin("sigterm", body);
    let pid_file = root.join("pid");
    let reg = Arc::new(RunRegistry::default());

    // 1. Explicit stop while running.
    let mut stopped = start_isolated(&install, Duration::from_secs(30), reg.clone(), None);
    let pid: u32 = wait_file_text(&pid_file).trim().parse().unwrap();
    let temp_stop = stopped.shared.state.lock().unwrap().temp_dir.clone().unwrap();
    assert!(stopped.poll().is_none() && temp_stop.exists());
    stopped.stop();
    assert!(stopped.shared.wait_finished_until(Instant::now() + Duration::from_secs(5)));
    assert!(!temp_stop.exists());
    assert!(!pid_alive(pid), "stopped child still alive");
    let _ = fs::remove_file(&pid_file);

    // 2. Dropping the handle stops the child and cleans up.
    let dropped = start_isolated(&install, Duration::from_secs(30), reg.clone(), None);
    let shared_drop = dropped.shared.clone();
    let pid: u32 = wait_file_text(&pid_file).trim().parse().unwrap();
    let temp_drop = shared_drop.state.lock().unwrap().temp_dir.clone().unwrap();
    drop(dropped);
    assert!(shared_drop.wait_finished_until(Instant::now() + Duration::from_secs(5)));
    assert!(!temp_drop.exists());
    assert!(!pid_alive(pid), "dropped child still alive");
    let _ = fs::remove_file(&pid_file);

    // 3. Time limit kills the child and reports timeout.
    let mut timed = start_isolated(&install, Duration::from_millis(120), reg.clone(), None);
    let err = wait_result(&mut timed).unwrap_err();
    let temp_to = timed.shared.state.lock().unwrap().temp_dir.clone().unwrap();
    assert!(err.contains("stopped") && !temp_to.exists(), "{err}");
    let _ = fs::remove_file(&pid_file);

    // 4. Shutdown registry wait stops and cleans up within the 1-second exit bound.
    let _live = start_isolated(&install, Duration::from_secs(30), reg.clone(), None);
    let pid: u32 = wait_file_text(&pid_file).trim().parse().unwrap();
    let temp_live = _live.shared.state.lock().unwrap().temp_dir.clone().unwrap();
    reg.stop_all_and_wait(EXIT_SHUTDOWN_LIMIT);
    assert!(!temp_live.exists());
    assert!(!pid_alive(pid), "shutdown child still alive");

    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn a_run_that_cancelled_itself_is_not_waited_for() {
    // The two lines are literal, from a real run with a driver's error.
    let body = "echo 'E:   2.028 s: VK::error(): incomplete' >&2\necho 'E:   4.712 s: Benchmark Canceled' >&2\nexec sleep 60";
    let (root, install) = make_standin("cancelled", body);
    let reg = Arc::new(RunRegistry::default());
    let mut run = start_isolated(&install, DEFAULT_LIMIT, reg, None);
    let started = Instant::now();
    let why = loop {
        if let Some(done) = run.poll() {
            break done.unwrap_err();
        }
        assert!(started.elapsed() < CANCELLED_GRACE * 3, "still waiting");
        thread::sleep(Duration::from_millis(25));
    };
    let temp = run.shared.state.lock().unwrap().temp_dir.clone().unwrap();
    assert_eq!(why, "GravityMark gave up with Vulkan: VK::error(): incomplete");
    assert!(started.elapsed() >= CANCELLED_GRACE && !temp.exists());
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn completed_log_counts_as_finished_when_limit_ends_hung_exit() {
    // Prints complete literal log + times file, signals readiness, then hangs instead of exiting.
    let body = format!(
        "times=''\nwhile [ $# -gt 0 ]; do\n  if [ \"$1\" = -times ]; then shift; times=\"$1\"; fi\n  shift\ndone\nprintf '   0: 0.0 0.0 0\\n   1: 0.05 0.05 0\\n' > \"$times\"\ncat <<'EOF'\n{LITERAL_LOG}EOF\ntouch ../ready\nexec /bin/sleep 60"
    );
    let (root, install) = make_standin("finish-hang", &body);
    let reg = Arc::new(RunRegistry::default());
    let mut run = start_isolated(&install, Duration::from_secs(60), reg, None);

    // Wait deterministically until output is flushed, then trigger the run limit.
    let deadline = Instant::now() + Duration::from_secs(10);
    while !root.join("ready").exists() {
        assert!(Instant::now() < deadline, "stand-in never flushed its output");
        thread::sleep(Duration::from_millis(10));
    }
    {
        let mut guard = run.shared.state.lock().unwrap();
        guard.force_timeout = true;
        run.shared.wake.notify_all();
    }

    let measured = wait_result(&mut run).unwrap();
    let temp = run.shared.state.lock().unwrap().temp_dir.clone().unwrap();
    assert_eq!(measured.score, Some(2084));
    assert!((measured.fps - 20.0).abs() < 0.01);
    assert!(!temp.exists());
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn bounded_reap_returns_when_child_does_not_exit() {
    let mut child = Command::new("/bin/sleep")
        .arg("60")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let reaped = wait_for_exit(&mut child, Duration::from_millis(40));
    assert!(!reaped, "still-running child must time out the bounded wait");
    let _ = child.kill();
    assert!(wait_for_exit(&mut child, Duration::from_secs(5)));
}

#[test]
fn capped_log_keeps_first_and_last_halves_on_line_boundaries() {
    let path = std::env::temp_dir().join(format!("kosm-gm-logcap-{}.log", std::process::id()));
    let mut data = String::from("M:  13.50 ms: Build Version: 1.89\n");
    let filler = "M:   1.000 s: made-up driver message filler line 0123456789abcdef\n";
    while data.len() < MAX_LOG_BYTES + 200_000 {
        data.push_str(filler);
    }
    let summary = LITERAL_LOG.strip_prefix("M:  13.50 ms: Build Version: 1.89\n").unwrap();
    data.push_str(summary);
    fs::write(&path, &data).unwrap();

    let text = read_capped_log(&path, MAX_LOG_BYTES);
    assert!(text.len() <= MAX_LOG_BYTES, "len={}", text.len());
    assert!(text.starts_with("M:  13.50 ms: Build Version: 1.89\n"));
    assert!(text.ends_with("GravityMark 1.89 Done\n"));
    // Every line in the combined text must be intact (no mid-line slices at the seam).
    for line in text.lines() {
        assert!(line.starts_with("M: "), "corrupted line boundary: {line:?}");
    }
    let measured = parse_output(&text, "", Api::Vulkan, None, Some(Exit::Code(0))).unwrap();
    assert_eq!((measured.program_version.as_str(), measured.score, measured.fps), ("1.89", Some(2084), 12.5));

    // Exact line-boundary alignment on a small cap keeps both complete halves with zero partial lines.
    fs::write(&path, "line1\nline2\nline3\nline4\nline5\n").unwrap();
    assert_eq!(read_capped_log(&path, 24), "line1\nline2\nline4\nline5\n");
    assert_eq!(read_capped_log(&path, 20), "line1\nline5\n");

    let _ = fs::remove_file(&path);
}
