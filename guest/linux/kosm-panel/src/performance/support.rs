//! Which graphics APIs work here, asked of the installed drivers. Each API is asked in a process of
//! its own (`--probe-api WORD`): a driver that crashes or hangs then costs one answer, not the
//! window, and never holds up the other rows.

use super::model::{APIS, ApiSupport, Support};
use crate::monitor::model::Api;
use std::io::{Read, Write};
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::process::{Child, Command, ExitCode, ExitStatus, Stdio};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
#[path = "support_linux.rs"]
mod linux;
#[path = "support_vulkan.rs"]
mod vulkan;
#[cfg(windows)]
#[path = "support_wgl.rs"]
mod wgl;
#[cfg(windows)]
#[path = "support_windows.rs"]
mod windows;
#[path = "support_wire.rs"]
mod wire;

use wire::{api_from_word, api_word, from_json, to_json};

const PROBE_FLAG: &str = "--probe-api";
/// Time limit for one API probe child before it is killed.
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
/// Longest extra wait for a killed probe child to exit before leaving it to a detached thread.
const KILL_WAIT_LIMIT: Duration = Duration::from_secs(2);
/// Self-termination limit inside a `--probe-api` child so a stuck probe never outlives the window.
const CHILD_WATCHDOG_TIMEOUT: Duration = Duration::from_secs(12);
const POLL_INTERVAL: Duration = Duration::from_millis(10);
const READER_GRACE: Duration = Duration::from_millis(200);
/// Cap on a probe child's stdout so untrusted output cannot grow without bound.
const MAX_OUTPUT: usize = 4096;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Turns a non-zero child exit status into a plain reason.
pub(crate) fn exit_failure(status: ExitStatus) -> Support {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return Support::Failed(format!("the graphics probe crashed (signal {signal})"));
        }
        if let Some(code) = status.code() {
            return Support::Failed(format!("the graphics probe exited with code {code}"));
        }
        Support::Failed("the graphics probe ended abnormally".to_owned())
    }
    #[cfg(windows)]
    {
        if let Some(code) = status.code() {
            let raw = code as u32;
            // Windows reports unhandled exceptions (such as access violations) as NTSTATUS values.
            if raw >= 0x8000_0000 {
                return Support::Failed(format!("the graphics probe crashed (0x{raw:08x})"));
            }
            return Support::Failed(format!("the graphics probe exited with code {code}"));
        }
        Support::Failed("the graphics probe ended abnormally".to_owned())
    }
}

/// Waits at most `wait_limit` for `child` to exit; if it still has not exited, hands it to a
/// detached thread so this probe returns instead of hanging. Returns `true` if reaped in time.
fn reap_bounded(mut child: Child, wait_limit: Duration) -> bool {
    let deadline = Instant::now() + wait_limit;
    loop {
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => return true,
            Ok(None) => {
                let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                    break;
                };
                std::thread::sleep(POLL_INTERVAL.min(remaining));
            }
        }
    }
    let _ = std::thread::Builder::new().name("kosm-probe-reap".to_owned()).spawn(move || {
        let _ = child.wait();
    });
    false
}

fn kill_and_reap(mut child: Child, wait_limit: Duration) -> bool {
    let _ = child.kill();
    reap_bounded(child, wait_limit)
}

/// Runs one probe command with null stdin/stderr, piped capped stdout, and a hard timeout.
/// On timeout the child is killed and waited for at most 2 s before being left to a detached thread.
pub(crate) fn run_probe(command: Command, timeout: Duration) -> Support {
    run_probe_with_kill_wait(command, timeout, KILL_WAIT_LIMIT)
}

fn run_probe_with_kill_wait(mut command: Command, timeout: Duration, kill_wait: Duration) -> Support {
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);

    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(why) => return Support::Failed(format!("could not start graphics probe: {why}")),
    };
    let Some(stdout) = child.stdout.take() else {
        kill_and_reap(child, kill_wait);
        return Support::Failed("could not read graphics probe output".to_owned());
    };

    let (tx, rx) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let read = stdout.take((MAX_OUTPUT + 1) as u64).read_to_end(&mut buf);
        let _ = tx.send(read.map(|_| buf));
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    break None;
                }
                std::thread::sleep(POLL_INTERVAL.min(deadline.saturating_duration_since(now)));
            }
            Err(why) => {
                if kill_and_reap(child, kill_wait) {
                    let _ = rx.recv_timeout(READER_GRACE);
                }
                return Support::Failed(format!("could not wait for graphics probe: {why}"));
            }
        }
    };

    let Some(status) = status else {
        if kill_and_reap(child, kill_wait) && rx.recv_timeout(READER_GRACE).is_ok() {
            let _ = reader.join();
        }
        return Support::Failed("the graphics probe timed out".to_owned());
    };

    if !status.success() {
        if rx.recv_timeout(READER_GRACE).is_ok() {
            let _ = reader.join();
        }
        return exit_failure(status);
    }

    let wait_output = deadline.saturating_duration_since(Instant::now()).max(READER_GRACE);
    let output = match rx.recv_timeout(wait_output) {
        Ok(Ok(buf)) => {
            let _ = reader.join();
            buf
        }
        Ok(Err(why)) => {
            let _ = reader.join();
            return Support::Failed(format!("could not read graphics probe output: {why}"));
        }
        Err(_) => return Support::Failed("the graphics probe did not close its output".to_owned()),
    };

    if output.len() > MAX_OUTPUT {
        return Support::Failed("the graphics probe wrote more output than allowed".to_owned());
    }
    let text = match std::str::from_utf8(&output) {
        Ok(text) => text,
        Err(_) => return Support::Failed("the graphics probe output was not UTF-8".to_owned()),
    };
    match from_json(text) {
        Ok(support) => support,
        Err(why) => Support::Failed(why),
    }
}

/// Answer that needs no child process on this guest system.
fn direct_answer(api: Api) -> Option<Support> {
    #[cfg(not(windows))]
    if matches!(api, Api::Direct3D12 | Api::Direct3D11) {
        return Some(Support::Translated { by: "Proton".to_owned(), into: Api::Vulkan });
    }
    let _ = api;
    None
}

/// Runs the actual driver probe for one API inside the `--probe-api` child process.
fn probe_api(api: Api) -> Support {
    if let Some(answer) = direct_answer(api) {
        return answer;
    }
    match api {
        Api::Vulkan => {
            #[cfg(any(target_os = "linux", windows))]
            {
                vulkan::probe()
            }
            #[cfg(not(any(target_os = "linux", windows)))]
            {
                Support::Missing("Vulkan probe is not supported on this host".to_owned())
            }
        }
        Api::OpenGl => {
            #[cfg(target_os = "linux")]
            {
                linux::probe_opengl()
            }
            #[cfg(windows)]
            {
                wgl::probe_opengl()
            }
            #[cfg(not(any(target_os = "linux", windows)))]
            {
                Support::Missing("OpenGL probe is not supported on this host".to_owned())
            }
        }
        Api::Direct3D12 => {
            #[cfg(windows)]
            {
                windows::probe_d3d12()
            }
            #[cfg(not(windows))]
            {
                Support::Translated { by: "Proton".to_owned(), into: Api::Vulkan }
            }
        }
        Api::Direct3D11 => {
            #[cfg(windows)]
            {
                windows::probe_d3d11()
            }
            #[cfg(not(windows))]
            {
                Support::Translated { by: "Proton".to_owned(), into: Api::Vulkan }
            }
        }
        Api::Direct3D9 => Support::Missing("Direct3D 9 is not probed".to_owned()),
    }
}

fn spawn_watchdog(timeout: Duration) {
    let _ = std::thread::Builder::new().name("kosm-probe-watchdog".to_owned()).spawn(move || {
        std::thread::sleep(timeout);
        exit_immediately();
    });
}

fn exit_immediately() -> ! {
    #[cfg(unix)]
    {
        unsafe extern "C" {
            fn _exit(status: i32) -> !;
        }
        // SAFETY: Ends this probe child without running C atexit or driver detach handlers that
        // could deadlock on a hung driver thread.
        unsafe { _exit(1) }
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
        // SAFETY: Terminates this probe child without acquiring the loader lock on a hung driver.
        unsafe {
            TerminateProcess(GetCurrentProcess(), 1);
        }
        std::process::abort()
    }
    #[cfg(not(any(unix, windows)))]
    {
        std::process::exit(1)
    }
}

/// The answers of a `--probe-api` process, when this is one. Runs before anything of GPUI.
pub fn child(args: &[String]) -> Option<ExitCode> {
    let at = args.iter().position(|arg| arg == PROBE_FLAG)?;
    spawn_watchdog(CHILD_WATCHDOG_TIMEOUT);
    let word = args.get(at + 1).map(String::as_str);
    let support = match word.and_then(api_from_word) {
        Some(api) => match catch_unwind(AssertUnwindSafe(|| probe_api(api))) {
            Ok(support) => support,
            Err(_) => Support::Failed("the graphics driver probe panicked".to_owned()),
        },
        None => Support::Failed("unknown graphics API requested".to_owned()),
    };
    let line = to_json(&support);
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
    Some(ExitCode::SUCCESS)
}

/// Starts probing every API in parallel on dedicated threads and yields each `ApiSupport` on
/// the returned channel as soon as its probe finishes, so a stuck API never holds up other rows.
pub fn start_look() -> mpsc::Receiver<ApiSupport> {
    let exe = std::env::current_exe().map_err(|why| why.to_string());
    start_look_with(move |api| {
        let path = match &exe {
            Ok(path) => path.clone(),
            Err(why) => {
                return Support::Failed(format!("could not locate this program to probe drivers: {why}"));
            }
        };
        let mut cmd = Command::new(path);
        cmd.args([PROBE_FLAG, api_word(api)]);
        run_probe(cmd, PROBE_TIMEOUT)
    })
}

fn start_look_with<F>(probe: F) -> mpsc::Receiver<ApiSupport>
where
    F: Fn(Api) -> Support + Send + Sync + 'static,
{
    let (tx, rx) = mpsc::channel();
    let probe = Arc::new(probe);
    for api in APIS {
        if let Some(support) = direct_answer(api) {
            let _ = tx.send(ApiSupport { api, support });
            continue;
        }
        let worker_tx = tx.clone();
        let probe = probe.clone();
        let spawned =
            std::thread::Builder::new().name(format!("kosm-probe-{}", api_word(api))).spawn(move || {
                let support = match catch_unwind(AssertUnwindSafe(|| probe(api))) {
                    Ok(support) => support,
                    Err(_) => Support::Failed("the probe worker thread panicked".to_owned()),
                };
                let _ = worker_tx.send(ApiSupport { api, support });
            });
        if let Err(why) = spawned {
            let _ = tx.send(ApiSupport {
                api,
                support: Support::Failed(format!("could not start probe thread: {why}")),
            });
        }
    }
    rx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn child_ignores_ordinary_arguments() {
        assert_eq!(child(&[]), None);
        assert_eq!(child(&["--page".to_owned(), "monitor".to_owned()]), None);
    }

    #[cfg(unix)]
    #[test]
    fn child_timeout_crash_and_output_are_handled() {
        use std::os::unix::process::ExitStatusExt;

        // Time-out: a process that ignores SIGTERM is still killed promptly and reported timed out.
        let mut hung = Command::new("/bin/sh");
        hung.args(["-c", "trap '' TERM; exec /bin/sleep 10"]);
        let timed = run_probe(hung, Duration::from_millis(120));
        assert!(matches!(&timed, Support::Failed(why) if why.contains("timed out")), "got {timed:?}");

        // Non-zero exit stand-in.
        let false_bin =
            if std::path::Path::new("/usr/bin/false").exists() { "/usr/bin/false" } else { "/bin/false" };
        let failed = run_probe(Command::new(false_bin), Duration::from_secs(2));
        assert!(matches!(&failed, Support::Failed(why) if why.contains("code")), "got {failed:?}");

        // Crash by signal (SIGSEGV = 11) turns into a plain failure message.
        let crashed = exit_failure(ExitStatus::from_raw(11));
        assert!(matches!(&crashed, Support::Failed(why) if why.contains("signal 11")), "got {crashed:?}");

        // Nonsense stdout is rejected strictly.
        let mut nonsense = Command::new("/bin/echo");
        nonsense.arg("not json at all");
        assert!(matches!(run_probe(nonsense, Duration::from_secs(2)), Support::Failed(_)));

        // Output past the 4 KiB cap is rejected.
        let mut huge = Command::new("/bin/echo");
        huge.arg("x".repeat(MAX_OUTPUT + 64));
        let capped = run_probe(huge, Duration::from_secs(2));
        assert!(matches!(&capped, Support::Failed(why) if why.contains("more output")), "got {capped:?}");

        // Valid single-line JSON answer round-trips through the child pipe.
        let expected = Support::Works { version: "1.4".to_owned(), device: "Apple M5".to_owned() };
        let mut good = Command::new("/bin/echo");
        good.arg(to_json(&expected));
        assert_eq!(run_probe(good, Duration::from_secs(2)), expected);

        // Missing executable fails cleanly without panicking.
        let missing = run_probe(Command::new("/nonexistent-kosm-probe-bin"), Duration::from_secs(2));
        assert!(matches!(missing, Support::Failed(_)));
    }

    #[cfg(unix)]
    #[test]
    fn stubborn_child_is_handed_to_detached_reaper_after_wait_limit() {
        let child = Command::new("/bin/sleep")
            .arg("60")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        // Without killing it, the bounded wait must time out and hand it to a detached thread.
        assert!(!reap_bounded(child, Duration::from_millis(40)));
        // Clean up the stand-in process so the detached thread finishes and nothing leaks.
        let _ = Command::new("/bin/kill").args(["-KILL", &pid.to_string()]).status();
    }

    #[test]
    fn stuck_probe_does_not_keep_other_rows_waiting() {
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let release_rx = std::sync::Mutex::new(release_rx);
        let rx = start_look_with(move |api| {
            if api == Api::OpenGl {
                let _ = release_rx.lock().unwrap().recv();
                return Support::Failed("the graphics probe timed out".to_owned());
            }
            Support::Works { version: "1.4".to_owned(), device: "Apple M5".to_owned() }
        });

        // Every non-OpenGL API must arrive before OpenGL is ever released.
        let mut received = Vec::new();
        while received.len() < APIS.len() - 1 {
            let entry = rx.recv_timeout(Duration::from_secs(5)).expect("other rows must not wait for OpenGL");
            assert_ne!(entry.api, Api::OpenGl);
            received.push(entry);
        }
        assert!(received.iter().any(|entry| entry.api == Api::Vulkan));

        let _ = release_tx.send(());
        let last = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(last.api, Api::OpenGl);
        assert!(matches!(last.support, Support::Failed(ref why) if why.contains("timed out")));
        assert!(rx.recv_timeout(Duration::from_secs(5)).is_err());
    }
}
