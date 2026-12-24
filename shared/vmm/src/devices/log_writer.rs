// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Writes a guest's log on a thread of its own, so that no processor waits for the disk.
//!
//! What the guest says waits in a queue of a fixed size. What comes while that is full is left out, and the
//! log says how much that was.

use std::io::{self, Write};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// How much waits for the disk at most. The thread may have as much again in its hands.
const MOST_WAITING: usize = 1024 * 1024;
/// A line is written once it is whole, or this long.
const LONG_LINE: usize = 1024;
/// How long the end of the VM waits for a disk that doesn't answer.
const PATIENCE: Duration = Duration::from_secs(5);

struct Queue<W> {
    waiting: Vec<u8>,
    /// How many bytes came after `waiting` was full.
    left_out: u64,
    /// `waiting` has something to be written: a whole line, a long one, or what a flush asked for.
    due: bool,
    /// A flush asked for all of it, also for a line that isn't whole.
    all: bool,
    /// With the thread while that writes, and gone for good after an error.
    log: Option<W>,
    writing: bool,
    ending: bool,
}

struct Shared<W> {
    queue: Mutex<Queue<W>>,
    changed: Condvar,
}

impl<W: Write> Shared<W> {
    fn lock(&self) -> MutexGuard<'_, Queue<W>> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Writes what is due, without the lock. `taken` is the room for it, used again each time.
    fn write_out<'a>(
        &'a self,
        mut queue: MutexGuard<'a, Queue<W>>,
        taken: &mut Vec<u8>,
    ) -> MutexGuard<'a, Queue<W>> {
        queue.due = false;
        let all = std::mem::take(&mut queue.all);
        let Some(mut log) = queue.log.take() else { return queue };
        taken.clear();
        std::mem::swap(taken, &mut queue.waiting);
        let left_out = std::mem::take(&mut queue.left_out);
        // The log may cut between two writes, so the start of a line waits for its end. Not if something was left
        // out after it, as the log says that at this place.
        let whole = taken.iter().rposition(|&byte| byte == b'\n').map_or(0, |end| end + 1);
        if !all && left_out == 0 && taken.len() - whole < LONG_LINE {
            queue.waiting.extend_from_slice(&taken[whole..]);
            taken.truncate(whole);
        }
        queue.writing = true;
        drop(queue);
        // Line by line, as the log may have to leave out older ones for each.
        let mut result =
            taken.split_inclusive(|&byte| byte == b'\n').try_for_each(|line| log.write_all(line));
        if left_out != 0 && result.is_ok() {
            let said = format!(
                "\n[Guesthouse: the disk was too slow for this log, {left_out} bytes were left out here.]\n"
            );
            result = log.write_all(said.as_bytes());
        }
        let mut queue = self.lock();
        queue.writing = false;
        if result.is_ok() {
            queue.log = Some(log);
        } else {
            queue.waiting = Vec::new();
            (queue.due, queue.all) = (false, false);
        }
        self.changed.notify_all();
        queue
    }

    fn run(&self) {
        let mut taken = Vec::new();
        let mut queue = self.lock();
        loop {
            if queue.due {
                queue = self.write_out(queue, &mut taken);
            } else if queue.ending {
                return;
            } else {
                queue = self.changed.wait(queue).unwrap_or_else(|e| e.into_inner());
            }
        }
    }
}

/// A log with its queue. Until [`Self::start`] nothing is written but by [`Self::flush`].
pub struct LogWriter<W: Write + Send + 'static> {
    shared: Arc<Shared<W>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl<W: Write + Send + 'static> LogWriter<W> {
    pub fn new(log: W) -> Self {
        let queue = Queue {
            waiting: Vec::new(),
            left_out: 0,
            due: false,
            all: false,
            log: Some(log),
            writing: false,
            ending: false,
        };
        let shared = Arc::new(Shared { queue: Mutex::new(queue), changed: Condvar::new() });
        Self { shared, thread: Mutex::new(None) }
    }

    /// Not part of [`Self::new`], as a process that locks itself in may have no other thread before that.
    pub fn start(&self) -> io::Result<()> {
        let mut thread = self.thread.lock().unwrap_or_else(|e| e.into_inner());
        if thread.is_none() {
            let shared = Arc::clone(&self.shared);
            *thread = Some(thread::Builder::new().name("console-log".into()).spawn(move || shared.run())?);
        }
        Ok(())
    }

    /// Never waits for the disk.
    pub fn say(&self, byte: u8) {
        let mut queue = self.shared.lock();
        if queue.log.is_none() && !queue.writing {
            return;
        }
        // Once something is left out, so is what follows, until the log can say so at that place.
        if queue.left_out != 0 || queue.waiting.len() == MOST_WAITING {
            queue.left_out += 1;
            return;
        }
        queue.waiting.push(byte);
        if !queue.due && (byte == b'\n' || queue.waiting.len() >= LONG_LINE) {
            queue.due = true;
            self.shared.changed.notify_all();
        }
    }

    /// Waits until all that was said is written, but not for ever. `false` if it isn't.
    ///
    /// For a guest that no longer talks. With one that does, this can wait to the end of its time, and say
    /// `false` though all from before is written.
    pub fn flush(&self) -> bool {
        self.flush_within(PATIENCE)
    }

    fn flush_within(&self, patience: Duration) -> bool {
        let started = self.thread.lock().unwrap_or_else(|e| e.into_inner()).is_some();
        let mut queue = self.shared.lock();
        if !started {
            queue.all = true;
            return self.shared.write_out(queue, &mut Vec::new()).log.is_some();
        }
        if !queue.waiting.is_empty() {
            (queue.due, queue.all) = (true, true);
            self.shared.changed.notify_all();
        }
        let deadline = Instant::now() + patience;
        while queue.due || queue.writing {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            queue = self.shared.changed.wait_timeout(queue, left).unwrap_or_else(|e| e.into_inner()).0;
        }
        queue.log.is_some()
    }
}

impl<W: Write + Send + 'static> Drop for LogWriter<W> {
    fn drop(&mut self) {
        self.flush();
        let mut queue = self.shared.lock();
        queue.ending = true;
        self.shared.changed.notify_all();
        let stuck = queue.writing;
        drop(queue);
        let thread = self.thread.get_mut().unwrap_or_else(|e| e.into_inner()).take();
        if stuck {
            // The end of the process mustn't wait for that disk either.
            #[cfg(windows)]
            crate::os::leave_thread_behind();
        } else if let Some(thread) = thread {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests;
