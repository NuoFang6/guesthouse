// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Bounded non-blocking `<run_dir>/vmm.sock` `send_input` fallback used while `kosm-input.shm`
//! is not yet attached or not guest-ready (pre-OS UEFI, WinPE, OOBE, and pre-`0.4.0` guests).

use super::{SharedRing, connect_long};
use std::collections::VecDeque;
use std::fmt::Write as _;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Maximum events allowed per `vmm.sock` `send_input` JSON-RPC request.
pub(super) const MAX_INPUT_EVENTS_PER_RPC: usize = 128;
/// Soft cap for motion/wheel events (`Abs`, `Rel`, `Wheel`) while `vmm.sock` is unreachable or slow.
pub(super) const MAX_QUEUED_FALLBACK: usize = 512;
/// Hard ceiling for all queued fallback events including discrete keys, buttons, and syncs.
pub(super) const HARD_QUEUED_FALLBACK: usize = MAX_QUEUED_FALLBACK * 2;
/// Backoff before retrying a failed `vmm.sock` connection.
const CONTROL_RETRY: Duration = Duration::from_millis(100);
/// Short timeouts on the persistent fallback `vmm.sock` stream.
const CONTROL_READ_TIMEOUT: Duration = Duration::from_millis(500);
const CONTROL_WRITE_TIMEOUT: Duration = Duration::from_millis(500);
/// Cap on a single reply line read from `vmm.sock`.
const MAX_CONTROL_REPLY_BYTES: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FallbackEvent {
    Abs { x: i32, y: i32 },
    Rel { dx: i32, dy: i32 },
    Button { code: u32, down: bool },
    Wheel { axis: u32, value: i32 },
    Key { code: u16, down: bool },
    Sync,
}

impl FallbackEvent {
    fn is_motion_or_wheel(self) -> bool {
        matches!(self, Self::Abs { .. } | Self::Rel { .. } | Self::Wheel { .. })
    }
}

#[derive(Default)]
pub(super) struct FallbackQueue {
    events: VecDeque<FallbackEvent>,
    flush_pending: bool,
}

impl FallbackQueue {
    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.events.len()
    }

    pub(super) fn push(&mut self, ev: FallbackEvent) -> bool {
        if matches!(ev, FallbackEvent::Abs { .. }) {
            if let Some(last @ FallbackEvent::Abs { .. }) = self.events.back_mut() {
                *last = ev;
            } else if self.events.len() < MAX_QUEUED_FALLBACK {
                self.events.push_back(ev);
            } else {
                return false;
            }
        } else if ev.is_motion_or_wheel() {
            if self.events.len() >= MAX_QUEUED_FALLBACK {
                return false;
            }
            self.events.push_back(ev);
        } else {
            // Discrete event (Key/Button/Sync): shed oldest motion/wheel event first once past
            // the soft cap, and enforce `HARD_QUEUED_FALLBACK` so the queue never grows unbounded.
            if self.events.len() >= MAX_QUEUED_FALLBACK
                && let Some(pos) = self.events.iter().position(|e| e.is_motion_or_wheel())
            {
                self.events.remove(pos);
            }
            if self.events.len() >= HARD_QUEUED_FALLBACK {
                return false;
            }
            self.events.push_back(ev);
        }
        if self.flush_pending {
            false
        } else {
            self.flush_pending = true;
            true
        }
    }
}

pub(super) struct SharedFallback {
    pub(super) queue: Mutex<FallbackQueue>,
}

impl SharedFallback {
    pub(super) fn new() -> Self {
        Self { queue: Mutex::new(FallbackQueue::default()) }
    }

    pub(super) fn clear(&self) {
        let mut guard = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        guard.events.clear();
        guard.flush_pending = false;
    }

    pub(super) fn drain_batch(&self, out: &mut Vec<FallbackEvent>) {
        out.clear();
        let mut guard = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        let limit = MAX_INPUT_EVENTS_PER_RPC - 1;
        while out.len() < limit {
            let Some(ev) = guard.events.pop_front() else {
                break;
            };
            out.push(ev);
        }
        if out.len() == limit && matches!(guard.events.front(), Some(FallbackEvent::Sync)) {
            out.push(guard.events.pop_front().unwrap());
        }
        if guard.events.is_empty() {
            guard.flush_pending = false;
        }
        drop(guard);
        if !out.is_empty() && !matches!(out.last(), Some(FallbackEvent::Sync)) {
            out.push(FallbackEvent::Sync);
        }
    }
}

pub(super) struct ControlClient {
    path: PathBuf,
    stream: Option<UnixStream>,
    reader: Option<BufReader<UnixStream>>,
    next_connect: Option<Instant>,
}

impl ControlClient {
    pub(super) fn new(path: PathBuf) -> Self {
        Self { path, stream: None, reader: None, next_connect: None }
    }

    pub(super) fn disconnect(&mut self, backoff: bool) {
        self.reader = None;
        self.stream = None;
        self.next_connect = backoff.then(|| Instant::now() + CONTROL_RETRY);
    }

    fn ensure_connected(&mut self) -> bool {
        if self.stream.is_some() {
            return true;
        }
        if let Some(until) = self.next_connect
            && Instant::now() < until
        {
            return false;
        }
        let Ok(stream) = connect_long(&self.path) else {
            self.disconnect(true);
            return false;
        };
        if stream.set_read_timeout(Some(CONTROL_READ_TIMEOUT)).is_err()
            || stream.set_write_timeout(Some(CONTROL_WRITE_TIMEOUT)).is_err()
        {
            self.disconnect(true);
            return false;
        }
        let Ok(read_clone) = stream.try_clone() else {
            self.disconnect(true);
            return false;
        };
        self.stream = Some(stream);
        self.reader = Some(BufReader::new(read_clone));
        self.next_connect = None;
        true
    }

    fn send_batch(&mut self, batch: &[FallbackEvent]) -> bool {
        if batch.is_empty() {
            return true;
        }
        if !self.ensure_connected() {
            return false;
        }
        let line = encode_send_input_line(batch);
        let (Some(stream), Some(reader)) = (self.stream.as_mut(), self.reader.as_mut()) else {
            return false;
        };
        if stream.write_all(line.as_bytes()).is_err() || stream.flush().is_err() {
            self.disconnect(true);
            return false;
        }
        if !drain_reply_line(reader) {
            self.disconnect(true);
            return false;
        }
        true
    }
}

fn drain_reply_line(reader: &mut BufReader<UnixStream>) -> bool {
    let mut read = 0usize;
    loop {
        let buf = match reader.fill_buf() {
            Ok(b) if !b.is_empty() => b,
            Ok(_) => return false,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return false,
        };
        if let Some(pos) = buf.iter().position(|&b| b == b'\n') {
            reader.consume(pos + 1);
            return true;
        }
        let len = buf.len();
        read = read.saturating_add(len);
        reader.consume(len);
        if read > MAX_CONTROL_REPLY_BYTES {
            return false;
        }
    }
}

fn encode_send_input_line(batch: &[FallbackEvent]) -> String {
    let mut out = String::with_capacity(32 + batch.len() * 36);
    out.push_str("{\"op\":\"send_input\",\"events\":[");
    for (i, ev) in batch.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        match *ev {
            FallbackEvent::Abs { x, y } => {
                let _ = write!(out, "{{\"kind\":\"abs\",\"x\":{x},\"y\":{y}}}");
            }
            FallbackEvent::Rel { dx, dy } => {
                let _ = write!(out, "{{\"kind\":\"rel\",\"dx\":{dx},\"dy\":{dy}}}");
            }
            FallbackEvent::Button { code, down } => {
                let _ = write!(out, "{{\"kind\":\"btn\",\"code\":{code},\"down\":{down}}}");
            }
            FallbackEvent::Wheel { axis, value } => {
                let _ = write!(out, "{{\"kind\":\"wheel\",\"code\":{axis},\"value\":{value}}}");
            }
            FallbackEvent::Key { code, down } => {
                let _ = write!(out, "{{\"kind\":\"key\",\"code\":{code},\"down\":{down}}}");
            }
            FallbackEvent::Sync => out.push_str("{\"kind\":\"sync\"}"),
        }
    }
    out.push_str("]}\n");
    out
}

pub(super) fn control_socket_for(path: &Path) -> Option<PathBuf> {
    match path.file_name().and_then(|n| n.to_str()) {
        Some(name) if name == crate::launch::INPUT_SOCKET_FILE => {
            Some(path.with_file_name(crate::vmm::NATIVE_CONTROL_SOCKET))
        }
        Some(name) if name == crate::vmm::NATIVE_CONTROL_SOCKET => Some(path.to_path_buf()),
        _ => None,
    }
}

pub(super) fn flush_fallback(ring: &SharedRing, fallback: &SharedFallback, control: &mut ControlClient) {
    let mut batch = Vec::new();
    loop {
        if ring.is_active_and_ready() {
            fallback.clear();
            control.disconnect(false);
            return;
        }
        fallback.drain_batch(&mut batch);
        if batch.is_empty() {
            return;
        }
        if !control.send_batch(&batch) {
            fallback.clear();
            return;
        }
    }
}
