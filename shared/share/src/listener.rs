// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! One listener for every connection of a machine's guest, on a socket in its private run folder.

use crate::{MOST_QUIET, Share};
use rustix::io::Errno;
use rustix::process::{Resource, getrlimit, setrlimit};
use std::io::{self, ErrorKind};
use std::os::unix::net::UnixListener;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

/// Windows Explorer can open dozens of connections in a burst. This bounds the workers, and the
/// quiet limit bounds how long a stalled reader or writer holds one.
const MOST_CONNECTIONS: usize = 128;
/// Every worker holds one handle for each folder on the way to its file. A program started from
/// the Dock gets 256 for all of them, which a burst a few folders down already uses up. This is
/// the most macOS gives without asking the kernel's own limit.
const HANDLES: u64 = 10_240;
/// How long to leave connections waiting when there is no handle for the next one.
const NO_HANDLES_PAUSE: Duration = Duration::from_millis(100);

/// Raises this process's limit of open files towards `HANDLES`, as far as it is allowed to.
pub(crate) fn raise_handle_limit() {
    let mut limit = getrlimit(Resource::Nofile);
    let most = limit.maximum.map_or(HANDLES, |maximum| maximum.min(HANDLES));
    if limit.current.is_some_and(|current| current < most) {
        limit.current = Some(most);
        let _ = setrlimit(Resource::Nofile, limit);
    }
}

/// What to do about a connection that could not be taken: go on at once, go on after a pause, or
/// (`None`) give up, as the listener itself is broken. Running out of handles or memory is the
/// guest's doing, with many connections deep in the folder, and passes when they end. Ending the
/// server for it would let a guest take the share away until the machine is started again.
pub(crate) fn after_refused(error: &io::Error) -> Option<Duration> {
    let passes = [Errno::MFILE, Errno::NFILE, Errno::NOBUFS, Errno::NOMEM];
    if matches!(error.kind(), ErrorKind::Interrupted | ErrorKind::ConnectionAborted) {
        Some(Duration::ZERO)
    } else if passes.iter().any(|errno| error.raw_os_error() == Some(errno.raw_os_error())) {
        Some(NO_HANDLES_PAUSE)
    } else {
        None
    }
}

/// Serves every connection to `listener` until the listener fails. Each connection gets a
/// worker with its own parser, reader and writer; they share the folder and its policy.
pub fn serve_listener(share: Share, listener: &UnixListener) -> io::Result<()> {
    raise_handle_limit();
    let share = Arc::new(share);
    for incoming in listener.incoming() {
        let stream = match incoming {
            Ok(stream) => stream,
            Err(error) => {
                thread::sleep(after_refused(&error).ok_or(error)?);
                continue;
            }
        };
        // Only this loop creates references. One belongs to the listener.
        if Arc::strong_count(&share) > MOST_CONNECTIONS
            || stream.set_read_timeout(Some(MOST_QUIET)).is_err()
            || stream.set_write_timeout(Some(MOST_QUIET)).is_err()
        {
            continue;
        }
        let share = Arc::clone(&share);
        let _ = thread::Builder::new().spawn(move || {
            // A disconnected client ends this request only. Never log URLs with the share key.
            let _ = share.serve_socket(&stream);
        });
    }
    Ok(())
}

/// Lets a set number in at a time. The rest wait their turn.
pub(crate) struct Gate {
    free: Mutex<usize>,
    freed: Condvar,
}

pub(crate) struct Entered<'a>(&'a Gate);

impl Gate {
    pub(crate) fn new(most: usize) -> Self {
        Self { free: Mutex::new(most), freed: Condvar::new() }
    }

    pub(crate) fn enter(&self) -> Entered<'_> {
        let mut free = self.free.lock().unwrap_or_else(PoisonError::into_inner);
        while *free == 0 {
            free = self.freed.wait(free).unwrap_or_else(PoisonError::into_inner);
        }
        *free -= 1;
        Entered(self)
    }
}

impl Drop for Entered<'_> {
    fn drop(&mut self) {
        *self.0.free.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        self.0.freed.notify_one();
    }
}
