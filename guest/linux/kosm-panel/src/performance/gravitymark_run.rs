//! Running GravityMark on a dedicated thread: owns the `Run` handle, shared outcome slot, exit
//! shutdown registry, and worker loop enforcing run limits and bounded reaps so `Run::poll`,
//! `Run::stop` and `Drop` never wait for a child. Process and log helpers live in
//! `gravitymark_proc.rs`.

#[path = "gravitymark_proc.rs"]
mod proc;

use super::{Install, Measured, api_flag, apis, gave_up_reason, parse_output, stderr_canceled};
use crate::monitor::model::Api;
use crate::performance::model::{Guest, Preset};
use proc::{
    JobGuard, RunPaths, exit_of, read_capped_log, read_times, spawn_child, timeout_message, wait_for_exit,
};
use std::fs;
#[cfg(test)]
use std::path::PathBuf;
use std::process::Child;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// A run finishes on its own in roughly 170 s plus loading; anything past this is stuck.
const DEFAULT_LIMIT: Duration = Duration::from_secs(420);
/// GravityMark can cancel its benchmark after a driver's error and then stay open with nothing left
/// to measure. One that someone closed ends well within this.
const CANCELLED_GRACE: Duration = Duration::from_secs(5);
/// Longest time a run thread waits for a killed child to exit before giving the page its answer.
const REAP_LIMIT: Duration = Duration::from_secs(5);
/// Bounded wait when the program exits so a normal close leaves no child or temp folder behind.
const EXIT_SHUTDOWN_LIMIT: Duration = Duration::from_secs(1);
const RUN_POLL_INTERVAL: Duration = Duration::from_millis(50);
const CANCEL_CHECK_INTERVAL: Duration = Duration::from_millis(250);
/// Largest stdout or stderr log read back from a run (1 MiB: first and last 512 KiB when longer).
const MAX_LOG_BYTES: usize = 1024 * 1024;

/// Handle to a GravityMark run owned by a dedicated thread. `poll`, `stop` and `Drop` never block
/// beyond a brief lock.
pub struct Run {
    shared: Arc<RunShared>,
    delivered: bool,
}

struct RunState {
    stop_requested: bool,
    #[cfg(test)]
    force_timeout: bool,
    outcome: Option<Result<Measured, String>>,
    finished: bool,
    #[cfg(test)]
    temp_dir: Option<PathBuf>,
}

pub(super) struct RunShared {
    state: Mutex<RunState>,
    wake: Condvar,
}

impl RunShared {
    fn new() -> Self {
        Self {
            state: Mutex::new(RunState {
                stop_requested: false,
                #[cfg(test)]
                force_timeout: false,
                outcome: None,
                finished: false,
                #[cfg(test)]
                temp_dir: None,
            }),
            wake: Condvar::new(),
        }
    }

    fn request_stop(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.stop_requested = true;
        self.wake.notify_all();
    }

    pub(super) fn is_stopped(&self) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).stop_requested
    }

    fn is_forced_timeout(&self) -> bool {
        #[cfg(test)]
        {
            self.state.lock().unwrap_or_else(|e| e.into_inner()).force_timeout
        }
        #[cfg(not(test))]
        {
            false
        }
    }

    pub(super) fn wait_timeout(&self, duration: Duration) {
        if duration.is_zero() {
            return;
        }
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let _ = self.wake.wait_timeout_while(guard, duration, |s| {
            #[cfg(test)]
            let wake_now = s.stop_requested || s.force_timeout;
            #[cfg(not(test))]
            let wake_now = s.stop_requested;
            !wake_now
        });
    }

    fn finish(&self, outcome: Result<Measured, String>) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if guard.outcome.is_none() {
            guard.outcome = Some(outcome);
        }
        guard.finished = true;
        self.wake.notify_all();
    }

    fn wait_finished_until(&self, deadline: Instant) -> bool {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while !guard.finished {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            let (next, _) = self.wake.wait_timeout(guard, remaining).unwrap_or_else(|e| e.into_inner());
            guard = next;
        }
        true
    }
}

#[derive(Default)]
struct RunRegistry {
    live: Mutex<Vec<Arc<RunShared>>>,
}

impl RunRegistry {
    fn register(&self, shared: Arc<RunShared>) {
        self.live.lock().unwrap_or_else(|e| e.into_inner()).push(shared);
    }

    fn unregister(&self, shared: &Arc<RunShared>) {
        self.live.lock().unwrap_or_else(|e| e.into_inner()).retain(|entry| !Arc::ptr_eq(entry, shared));
    }

    fn stop_all_and_wait(&self, limit: Duration) {
        let active: Vec<Arc<RunShared>> = self.live.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if active.is_empty() {
            return;
        }
        for run in &active {
            run.request_stop();
        }
        let deadline = Instant::now() + limit;
        for run in &active {
            if !run.wait_finished_until(deadline) {
                break;
            }
        }
    }
}

fn global_registry() -> &'static Arc<RunRegistry> {
    static REGISTRY: OnceLock<Arc<RunRegistry>> = OnceLock::new();
    REGISTRY.get_or_init(|| Arc::new(RunRegistry::default()))
}

/// Signals any live GravityMark runs to stop and gives their threads at most 1 second total to
/// kill and clean up before the program exits.
pub fn shutdown_runs() {
    global_registry().stop_all_and_wait(EXIT_SHUTDOWN_LIMIT);
}

struct RegistryGuard {
    registry: Arc<RunRegistry>,
    shared: Arc<RunShared>,
}

impl Drop for RegistryGuard {
    fn drop(&mut self) {
        self.shared.finish(Err("GravityMark was stopped.".to_owned()));
        self.registry.unregister(&self.shared);
    }
}

struct WorkerSpec {
    install: Install,
    api: Api,
    preset: Preset,
    limit: Duration,
    registry: Arc<RunRegistry>,
    #[cfg(test)]
    before_spawn: Option<Box<dyn FnOnce() + Send>>,
}

impl Run {
    /// Starts GravityMark on a thread of its own with the default 420-second limit and returns at once.
    pub fn start(install: &Install, api: Api, preset: Preset) -> Result<Run, String> {
        Self::start_with_limit(install, api, preset, DEFAULT_LIMIT)
    }

    /// Starts GravityMark on a thread of its own with `limit` and returns at once.
    pub fn start_with_limit(
        install: &Install,
        api: Api,
        preset: Preset,
        limit: Duration,
    ) -> Result<Run, String> {
        Self::spawn_worker(WorkerSpec {
            install: install.clone(),
            api,
            preset,
            limit,
            registry: global_registry().clone(),
            #[cfg(test)]
            before_spawn: None,
        })
    }

    fn spawn_worker(spec: WorkerSpec) -> Result<Run, String> {
        if !apis().contains(&spec.api) || api_flag(spec.api).is_none() {
            return Err(format!(
                "GravityMark does not support {} on {}",
                spec.api.label(),
                Guest::HERE.label()
            ));
        }
        let shared = Arc::new(RunShared::new());
        spec.registry.register(shared.clone());
        let thread_shared = shared.clone();
        let registry = spec.registry.clone();
        let spawned = std::thread::Builder::new()
            .name("kosm-gravitymark".to_owned())
            .spawn(move || run_worker(spec, thread_shared));
        if let Err(why) = spawned {
            registry.unregister(&shared);
            return Err(format!("could not start benchmark thread: {why}"));
        }
        Ok(Run { shared, delivered: false })
    }

    /// Checks whether the run has finished without blocking beyond a short lock.
    pub fn poll(&mut self) -> Option<Result<Measured, String>> {
        if self.delivered {
            return Some(Err("the benchmark run has already ended".to_owned()));
        }
        let outcome = self.shared.state.lock().unwrap_or_else(|e| e.into_inner()).outcome.take();
        if outcome.is_some() {
            self.delivered = true;
        }
        outcome
    }

    /// Asks the run's thread to stop the benchmark and returns at once.
    pub fn stop(&mut self) {
        self.shared.request_stop();
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run_worker(spec: WorkerSpec, shared: Arc<RunShared>) {
    let WorkerSpec {
        install,
        api,
        preset,
        limit,
        registry,
        #[cfg(test)]
        before_spawn,
    } = spec;
    let guard = RegistryGuard { registry, shared: shared.clone() };
    if shared.is_stopped() {
        return;
    }
    let paths = match RunPaths::create() {
        Ok(paths) => paths,
        Err(why) => {
            shared.finish(Err(why));
            return;
        }
    };
    #[cfg(test)]
    {
        shared.state.lock().unwrap_or_else(|e| e.into_inner()).temp_dir = Some(paths.dir.clone());
    }

    #[cfg(test)]
    if let Some(hook) = before_spawn {
        hook();
    }
    if shared.is_stopped() {
        let _ = fs::remove_dir_all(&paths.dir);
        return;
    }

    // Held by this thread for the full life of the child; failure to create one does not block running.
    let job = JobGuard::new_kill_on_close();
    let mut child = match spawn_child(&install, api, preset, &paths, &shared) {
        Ok(Some(child)) => child,
        Ok(None) => {
            let _ = fs::remove_dir_all(&paths.dir);
            return;
        }
        Err(why) => {
            let _ = fs::remove_dir_all(&paths.dir);
            shared.finish(Err(why));
            return;
        }
    };
    if let Some(job) = &job {
        job.assign(&child);
    }

    if shared.is_stopped() {
        finish_killed(child, &job, &paths, api, KillMode::Stopped, &shared, guard);
        return;
    }

    let started = Instant::now();
    let mut cancelled: Option<Instant> = None;
    let mut next_cancel_check = Instant::now();
    let mut last_stderr_len: u64 = 0;

    loop {
        if shared.is_stopped() {
            finish_killed(child, &job, &paths, api, KillMode::Stopped, &shared, guard);
            return;
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                // Drop child before reading and deleting files (Windows keeps open handles locked).
                drop(child);
                let stdout = read_capped_log(&paths.stdout, MAX_LOG_BYTES);
                let stderr = read_capped_log(&paths.stderr, MAX_LOG_BYTES);
                let times = read_times(&paths.times);
                let _ = fs::remove_dir_all(&paths.dir);
                shared.finish(parse_output(&stdout, &stderr, api, times, Some(exit_of(status))));
                return;
            }
            Err(why) => {
                let mode = KillMode::WaitError(format!("could not check GravityMark: {why}"));
                finish_killed(child, &job, &paths, api, mode, &shared, guard);
                return;
            }
            Ok(None) => {
                let elapsed = started.elapsed();
                if elapsed >= limit || shared.is_forced_timeout() {
                    let mode = KillMode::TimedOut(limit);
                    finish_killed(child, &job, &paths, api, mode, &shared, guard);
                    return;
                }
                if cancelled.is_none() && Instant::now() >= next_cancel_check {
                    let stderr_len = fs::metadata(&paths.stderr).map(|m| m.len()).unwrap_or(0);
                    if stderr_len != last_stderr_len {
                        last_stderr_len = stderr_len;
                        let stderr = read_capped_log(&paths.stderr, MAX_LOG_BYTES);
                        if stderr_canceled(&stderr) {
                            cancelled = Some(Instant::now());
                        }
                    }
                    next_cancel_check = Instant::now() + CANCEL_CHECK_INTERVAL;
                }
                if let Some(since) = cancelled
                    && since.elapsed() >= CANCELLED_GRACE
                {
                    let mode = KillMode::GaveUp(preset);
                    finish_killed(child, &job, &paths, api, mode, &shared, guard);
                    return;
                }
                let mut wait_for = RUN_POLL_INTERVAL.min(limit.saturating_sub(elapsed));
                if let Some(since) = cancelled {
                    wait_for = wait_for.min(CANCELLED_GRACE.saturating_sub(since.elapsed()));
                }
                shared.wait_timeout(wait_for);
            }
        }
    }
}

enum KillMode {
    Stopped,
    WaitError(String),
    TimedOut(Duration),
    GaveUp(Preset),
}

fn finish_killed(
    mut child: Child,
    job: &Option<JobGuard>,
    paths: &RunPaths,
    api: Api,
    mode: KillMode,
    shared: &Arc<RunShared>,
    guard: RegistryGuard,
) {
    if let Some(job) = job {
        job.terminate();
    }
    let _ = child.kill();
    let reaped = wait_for_exit(&mut child, REAP_LIMIT);
    let mut stuck = if reaped {
        drop(child);
        None
    } else {
        Some(child)
    };

    let outcome = match mode {
        KillMode::Stopped => Err("GravityMark was stopped.".to_owned()),
        KillMode::WaitError(why) => Err(why),
        KillMode::TimedOut(limit) => {
            let stdout = read_capped_log(&paths.stdout, MAX_LOG_BYTES);
            let stderr = read_capped_log(&paths.stderr, MAX_LOG_BYTES);
            let times = read_times(&paths.times);
            match parse_output(&stdout, &stderr, api, times, None) {
                Ok(measured) => Ok(measured),
                Err(_) => Err(timeout_message(limit)),
            }
        }
        KillMode::GaveUp(preset) => {
            let stdout = read_capped_log(&paths.stdout, MAX_LOG_BYTES);
            let stderr = read_capped_log(&paths.stderr, MAX_LOG_BYTES);
            let times = read_times(&paths.times);
            match parse_output(&stdout, &stderr, api, times, None) {
                Ok(measured) => Ok(measured),
                Err(_) => Err(gave_up_reason(&stdout, &stderr, api, preset)),
            }
        }
    };

    if reaped {
        let _ = fs::remove_dir_all(&paths.dir);
    }
    shared.finish(outcome);
    drop(guard);

    // A killed child that did not exit within 5 s stays on this thread so the page gets its
    // answer now while the child is still reaped and cleaned up if it later exits.
    if let Some(ref mut stubborn) = stuck {
        let _ = stubborn.wait();
        let _ = fs::remove_dir_all(&paths.dir);
    }
}

#[cfg(all(test, unix))]
#[path = "gravitymark_run_tests.rs"]
mod tests;
