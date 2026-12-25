//! OS process and temporary-file helpers for GravityMark runs: private run folder, Windows job
//! object (`KILL_ON_JOB_CLOSE`), Linux `PR_SET_PDEATHSIG` `SIGKILL` via `pre_exec`, bounded reap,
//! head+tail log reading, and `-times` reading.

#[cfg(windows)]
use super::super::needs_fullscreen;
use super::super::{Exit, Install, arguments};
use super::RunShared;
use crate::monitor::model::Api;
use crate::performance::model::Preset;
use crate::performance::times::{MAX_TIMES_BYTES, TimesStats, parse_times_capped};
use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const REAP_POLL_INTERVAL: Duration = Duration::from_millis(20);
/// Brief retry window on `ExecutableFileBusy` when another thread forks while a script was written.
const SPAWN_BUSY_RETRY: Duration = Duration::from_secs(2);
const SPAWN_BUSY_STEP: Duration = Duration::from_millis(10);
const TEMP_DIR_ATTEMPTS: u32 = 64;

/// Files created inside one run's private temporary folder.
pub(super) struct RunPaths {
    pub dir: PathBuf,
    pub stdout: PathBuf,
    pub stderr: PathBuf,
    pub times: PathBuf,
}

impl RunPaths {
    pub(super) fn create() -> Result<Self, String> {
        let dir = make_private_dir()?;
        let stdout = dir.join("stdout.log");
        let stderr = dir.join("stderr.log");
        let times = dir.join("gravitymark.times");
        let made = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&stdout)
            .map_err(|why| format!("could not create GravityMark log file: {why}"))
            .and_then(|_| {
                OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&stderr)
                    .map_err(|why| format!("could not create GravityMark error log: {why}"))
            });
        if let Err(why) = made {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(why);
        }
        Ok(Self { dir, stdout, stderr, times })
    }
}

/// Whether this run has to take the whole screen to get the preset's size.
#[cfg(windows)]
fn fullscreen(api: Api, preset: Preset) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};
    // SAFETY: Plain queries of the primary screen's size, 0 where there is none.
    let (width, height) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
    needs_fullscreen(api, preset, width.max(0) as u32, height.max(0) as u32)
}

/// A Wayland or X11 desktop gives the window the size it asks for.
#[cfg(not(windows))]
fn fullscreen(_api: Api, _preset: Preset) -> bool {
    false
}

/// Windows job object configured with `KILL_ON_JOB_CLOSE` and held by the run's thread so the
/// benchmark ends whenever the thread or panel process ends.
#[cfg(windows)]
pub(super) struct JobGuard(windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl JobGuard {
    pub(super) fn new_kill_on_close() -> Option<Self> {
        use std::ptr::null;
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::JobObjects::{
            CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JobObjectExtendedLimitInformation, SetInformationJobObject,
        };
        // SAFETY: Unnamed job object with default security; handle is owned by `JobGuard`.
        let job = unsafe { CreateJobObjectW(null(), null()) };
        if job.is_null() {
            return None;
        }
        // SAFETY: All-zero limit struct is valid; only `LimitFlags` is set.
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `job` is an open job object and `limits` matches `JobObjectExtendedLimitInformation`.
        let ok = unsafe {
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if ok == 0 {
            // SAFETY: `job` is a valid handle returned by `CreateJobObjectW`.
            unsafe { CloseHandle(job) };
            return None;
        }
        Some(Self(job))
    }

    pub(super) fn assign(&self, child: &Child) {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
        // SAFETY: `self.0` is an open job handle and `child` owns a valid process handle.
        unsafe {
            AssignProcessToJobObject(self.0, child.as_raw_handle());
        }
    }

    pub(super) fn terminate(&self) {
        use windows_sys::Win32::System::JobObjects::TerminateJobObject;
        // SAFETY: `self.0` is an open job handle owned by this thread.
        unsafe {
            TerminateJobObject(self.0, 1);
        }
    }
}

#[cfg(windows)]
impl Drop for JobGuard {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::CloseHandle;
        // SAFETY: Owned job handle created in `new_kill_on_close`, closed once when the run thread ends.
        unsafe { CloseHandle(self.0) };
    }
}

#[cfg(not(windows))]
pub(super) struct JobGuard;

#[cfg(not(windows))]
impl JobGuard {
    pub(super) fn new_kill_on_close() -> Option<Self> {
        None
    }

    pub(super) fn assign(&self, _child: &Child) {}

    pub(super) fn terminate(&self) {}
}

pub(super) fn spawn_child(
    install: &Install,
    api: Api,
    preset: Preset,
    paths: &RunPaths,
    shared: &RunShared,
) -> Result<Option<Child>, String> {
    let work_dir = match install.program.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let args = arguments(api, preset, fullscreen(api, preset), &paths.times);
    let retry_deadline = Instant::now() + SPAWN_BUSY_RETRY;
    loop {
        if shared.is_stopped() {
            return Ok(None);
        }
        let stdout_file = OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&paths.stdout)
            .map_err(|why| format!("could not open GravityMark log file: {why}"))?;
        let stderr_file = OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&paths.stderr)
            .map_err(|why| format!("could not open GravityMark error log: {why}"))?;
        let mut cmd = Command::new(&install.program);
        cmd.args(&args)
            .current_dir(work_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::from(stdout_file))
            .stderr(Stdio::from(stderr_file));

        #[cfg(target_os = "linux")]
        {
            use std::os::unix::process::CommandExt;
            let parent_pid = std::process::id() as libc::pid_t;
            // SAFETY: `pre_exec` runs between `fork` and `exec`; only async-signal-safe syscalls
            // (`prctl`, `getppid`, `_exit`) are called here.
            unsafe {
                cmd.pre_exec(move || {
                    if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) != 0 {
                        return Err(io::Error::last_os_error());
                    }
                    if libc::getppid() != parent_pid {
                        libc::_exit(1);
                    }
                    Ok(())
                });
            }
        }

        match cmd.spawn() {
            Ok(child) => return Ok(Some(child)),
            Err(why)
                if why.kind() == io::ErrorKind::ExecutableFileBusy && Instant::now() < retry_deadline =>
            {
                shared.wait_timeout(SPAWN_BUSY_STEP);
            }
            Err(why) => return Err(format!("could not start GravityMark: {why}")),
        }
    }
}

pub(super) fn wait_for_exit(child: &mut Child, limit: Duration) -> bool {
    let deadline = Instant::now() + limit;
    loop {
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => return true,
            Ok(None) => {
                let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                    return false;
                };
                std::thread::sleep(REAP_POLL_INTERVAL.min(remaining));
            }
        }
    }
}

pub(super) fn read_times(path: &Path) -> Option<TimesStats> {
    File::open(path).ok().and_then(|file| parse_times_capped(file, MAX_TIMES_BYTES).ok())
}

pub(super) fn timeout_message(limit: Duration) -> String {
    let secs = limit.as_secs();
    if secs > 0 {
        format!("GravityMark did not finish within {secs} seconds and was stopped")
    } else {
        "GravityMark did not finish in time and was stopped".to_owned()
    }
}

pub(super) fn exit_of(status: ExitStatus) -> Exit {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal() {
            return Exit::Signal(sig);
        }
    }
    status.code().map_or(Exit::Unknown, Exit::Code)
}

/// Reads a log up to `limit` bytes. When longer than `limit`, keeps the first and last halves
/// (`limit / 2` each), cut at line ends so both startup lines and the final summary stay intact.
pub(super) fn read_capped_log(path: &Path, limit: usize) -> String {
    let Ok(mut file) = File::open(path) else { return String::new() };
    let len = match file.seek(SeekFrom::End(0)) {
        Ok(len) => len,
        Err(_) => {
            let mut bytes = Vec::new();
            let _ = file.take(limit as u64).read_to_end(&mut bytes);
            return String::from_utf8_lossy(&bytes).into_owned();
        }
    };
    if len <= limit as u64 {
        if file.seek(SeekFrom::Start(0)).is_err() {
            return String::new();
        }
        let mut bytes = Vec::new();
        let _ = file.take(limit as u64).read_to_end(&mut bytes);
        return String::from_utf8_lossy(&bytes).into_owned();
    }
    let half = limit / 2;
    if half == 0 {
        return String::new();
    }
    let mut head = Vec::with_capacity(half);
    if file.seek(SeekFrom::Start(0)).is_ok() {
        let _ = (&file).take(half as u64).read_to_end(&mut head);
    }
    let head_slice = match head.iter().rposition(|&b| b == b'\n') {
        Some(pos) => &head[..=pos],
        None => &[],
    };

    // Start one byte before the tail window so a line beginning right at `len - half` is kept.
    let tail_start = len.saturating_sub(half as u64);
    let probe_start = tail_start.saturating_sub(1);
    let mut tail = Vec::with_capacity(half + 1);
    if file.seek(SeekFrom::Start(probe_start)).is_ok() {
        let _ = (&file).take((half + 1) as u64).read_to_end(&mut tail);
    }
    let tail_slice = match tail.iter().position(|&b| b == b'\n') {
        Some(pos) => &tail[pos + 1..],
        None => &[],
    };

    let mut combined = Vec::with_capacity(head_slice.len() + tail_slice.len());
    combined.extend_from_slice(head_slice);
    combined.extend_from_slice(tail_slice);
    String::from_utf8_lossy(&combined).into_owned()
}

fn make_private_dir() -> Result<PathBuf, String> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let base = std::env::temp_dir();
    let pid = std::process::id();
    for _ in 0..TEMP_DIR_ATTEMPTS {
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = base.join(format!("kosmodrom-gm-{pid}-{seq}"));
        #[cfg(unix)]
        let created = {
            use std::os::unix::fs::DirBuilderExt;
            DirBuilder::new().mode(0o700).create(&path)
        };
        #[cfg(not(unix))]
        let created = DirBuilder::new().create(&path);
        match created {
            Ok(()) => return Ok(path),
            Err(why) if why.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(why) => return Err(format!("could not create temporary folder: {why}")),
        }
    }
    Err("could not create a unique temporary folder".to_owned())
}
