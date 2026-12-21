// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Unified `guesthouse-fsd` restart rate-limiter and timeout-capable `kqueue`
//! wrapper for `kosm-fs-io` (no detached respawn threads).

use crate::shm::set_cloexec;
use std::collections::VecDeque;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::time::{Duration, Instant};

pub(super) const RESTART_WINDOW: Duration = Duration::from_secs(10);
pub(super) const MAX_RESTARTS_PER_WINDOW: usize = 5;
pub(super) const RESPAWN_INITIAL_BACKOFF_MS: u64 = 50;
pub(super) const RESPAWN_MAX_BACKOFF_MS: u64 = 500;
pub(super) const HEALTHY_UPTIME_MS: u64 = 2_000;

/// Decision produced by [`RestartLimiter`] for any restart trigger
/// (child crash, guest `RESET_SVC` / device reset, or failed spawn retry).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RestartDecision {
    /// Allowed to respawn immediately (first clean reset with an empty window).
    Now,
    /// Allowed after exponential backoff delay.
    Backoff(Duration),
    /// Window cap reached (`MAX_RESTARTS_PER_WINDOW` in `RESTART_WINDOW`);
    /// circuit breaker holds respawn until the oldest timestamp expires.
    Throttled(Duration),
}

/// Single unified restart rate-limiter shared across every guest-triggerable
/// `guesthouse-fsd` restart path.
pub(super) struct RestartLimiter {
    window: Duration,
    max_restarts: usize,
    backoff_ms: u64,
    history: VecDeque<Instant>,
}

impl RestartLimiter {
    pub(super) fn new() -> Self {
        Self::with_limits(RESTART_WINDOW, MAX_RESTARTS_PER_WINDOW)
    }

    pub(super) fn with_limits(window: Duration, max_restarts: usize) -> Self {
        Self {
            window,
            max_restarts,
            backoff_ms: RESPAWN_INITIAL_BACKOFF_MS,
            history: VecDeque::with_capacity(max_restarts + 1),
        }
    }

    fn prune(&mut self, now: Instant) {
        while let Some(&oldest) = self.history.front() {
            if now.saturating_duration_since(oldest) >= self.window {
                self.history.pop_front();
            } else {
                break;
            }
        }
    }

    /// Resets exponential backoff only after uninterrupted healthy child uptime.
    pub(super) fn note_uptime(&mut self, uptime: Duration) {
        if uptime >= Duration::from_millis(HEALTHY_UPTIME_MS) {
            self.backoff_ms = RESPAWN_INITIAL_BACKOFF_MS;
        }
    }

    /// Returns `None` if a spawn is currently permitted within the sliding window,
    /// or `Some(wait)` with the remaining cooldown before the next spawn slot opens.
    pub(super) fn throttle_remaining(&mut self, now: Instant) -> Option<Duration> {
        self.prune(now);
        if self.history.len() < self.max_restarts {
            return None;
        }
        let oldest = *self.history.front()?;
        let expiry = oldest + self.window;
        let rem = expiry.saturating_duration_since(now);
        Some(rem.max(Duration::from_millis(1)))
    }

    /// Computes the next respawn schedule for a restart trigger.
    ///
    /// Never resets `backoff_ms` or clears `history`; guest-initiated resets
    /// share the exact same budget and backoff progression as crash restarts.
    pub(super) fn schedule_restart(&mut self, now: Instant, immediate_if_clear: bool) -> RestartDecision {
        if let Some(wait) = self.throttle_remaining(now) {
            return RestartDecision::Throttled(wait);
        }
        if immediate_if_clear && self.history.is_empty() {
            return RestartDecision::Now;
        }
        let delay = Duration::from_millis(self.backoff_ms);
        self.backoff_ms = (self.backoff_ms * 2).min(RESPAWN_MAX_BACKOFF_MS);
        RestartDecision::Backoff(delay)
    }

    /// Evaluates whether a `HELLO`-triggered immediate spawn is permitted right now.
    ///
    /// Shares the exact same sliding window and exponential backoff progression as
    /// crash/reset restarts so reconnect-and-`HELLO` loops cannot bypass rate limiting:
    /// - `RestartDecision::Throttled(wait)` when the window cap is reached.
    /// - `RestartDecision::Backoff(rem)` when the previous spawn occurred more recently
    ///   than the current backoff interval (caller rejects `HELLO` without spawning).
    /// - `RestartDecision::Now` when the window is clear or the cooldown has elapsed.
    pub(super) fn check_hello_spawn(&mut self, now: Instant) -> RestartDecision {
        if let Some(wait) = self.throttle_remaining(now) {
            return RestartDecision::Throttled(wait);
        }
        let Some(&last) = self.history.back() else {
            return RestartDecision::Now;
        };
        let required = Duration::from_millis(self.backoff_ms);
        let elapsed = now.saturating_duration_since(last);
        if elapsed < required {
            return RestartDecision::Backoff(required - elapsed);
        }
        self.backoff_ms = (self.backoff_ms * 2).min(RESPAWN_MAX_BACKOFF_MS);
        RestartDecision::Now
    }

    /// Records a spawn attempt against the sliding window.
    pub(super) fn record_spawn(&mut self, now: Instant) {
        self.prune(now);
        self.history.push_back(now);
    }
}

/// Thin RAII macOS `kqueue` wrapper supporting bounded `kevent` timeouts so
/// `FsWorker` handles respawn deadlines directly in its event loop without
/// spawning detached timer threads.
pub(super) struct FsKqueue {
    fd: OwnedFd,
}

impl FsKqueue {
    pub(super) fn new() -> io::Result<Self> {
        // SAFETY: `kqueue` takes no arguments and returns a new fd or -1.
        let raw = unsafe { libc::kqueue() };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw` was just returned by `kqueue`.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        set_cloexec(fd.as_raw_fd())?;
        Ok(Self { fd })
    }

    fn apply_change(&self, fd: RawFd, filter: i16, flags: u16, tag: usize) -> io::Result<()> {
        let kev = libc::kevent {
            ident: fd as libc::uintptr_t,
            filter,
            flags,
            fflags: 0,
            data: 0,
            udata: tag as *mut libc::c_void,
        };
        // SAFETY: `kev` is a valid 1-element change list; null output/timeout returns immediately.
        let rc =
            unsafe { libc::kevent(self.fd.as_raw_fd(), &kev, 1, std::ptr::null_mut(), 0, std::ptr::null()) };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(super) fn add_read(&self, fd: RawFd, tag: usize) -> io::Result<()> {
        self.apply_change(fd, libc::EVFILT_READ, libc::EV_ADD | libc::EV_ENABLE, tag)
    }

    pub(super) fn delete_read(&self, fd: RawFd) {
        let _ = self.apply_change(fd, libc::EVFILT_READ, libc::EV_DELETE, 0);
    }

    pub(super) fn add_write(&self, fd: RawFd, tag: usize) -> io::Result<()> {
        self.apply_change(fd, libc::EVFILT_WRITE, libc::EV_ADD | libc::EV_ENABLE, tag)
    }

    pub(super) fn delete_write(&self, fd: RawFd) {
        let _ = self.apply_change(fd, libc::EVFILT_WRITE, libc::EV_DELETE, 0);
    }

    /// Waits for events up to `timeout` (`None` blocks indefinitely), retrying `EINTR`
    /// against the absolute deadline.
    pub(super) fn wait_timeout(
        &self,
        events: &mut [libc::kevent],
        timeout: Option<Duration>,
    ) -> io::Result<usize> {
        let deadline = timeout.map(|d| Instant::now() + d);
        loop {
            let ts = deadline.map(|dl| {
                let rem = dl.saturating_duration_since(Instant::now());
                libc::timespec {
                    tv_sec: rem.as_secs().min(i64::MAX as u64) as libc::time_t,
                    tv_nsec: rem.subsec_nanos() as libc::c_long,
                }
            });
            let ts_ptr = ts.as_ref().map_or(std::ptr::null(), std::ptr::from_ref);
            // SAFETY: `events` is a valid mutable slice; `ts_ptr` is either null or a valid `timespec`.
            let n = unsafe {
                libc::kevent(
                    self.fd.as_raw_fd(),
                    std::ptr::null(),
                    0,
                    events.as_mut_ptr(),
                    events.len() as libc::c_int,
                    ts_ptr,
                )
            };
            if n >= 0 {
                return Ok(n as usize);
            }
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(err);
        }
    }
}
