//! The agent's serial port, a device of virtio-win's serial driver (vioser). A thread of its own does
//! all the port's reads and writes, as calling off a read calls off every other on the device too.
//! The driver's ways are those of its source (vioserial/sys/Port.c) and of the Mac host's clipboard
//! helper (guest/drivers/windows-pvg/clipboard), as the C# this was before had them: a read while nobody
//! is at the host's end and nothing waits is refused with ERROR_NO_SYSTEM_RESOURCES, or ends at once
//! with nothing; a pending read isn't ended when the host's end goes, so it is called off now and
//! then and made again; and a write while nobody is there, or while its queue to the host is full,
//! is refused with ERROR_CANT_WAIT.

use super::super::LineSplitter;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_IO_PENDING, ERROR_OPERATION_ABORTED, GENERIC_READ, GENERIC_WRITE, GetLastError,
    HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, OPEN_EXISTING, ReadFile, WriteFile,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Threading::{
    CreateEventW, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
};

const ERROR_CANT_WAIT: u32 = 554;
const ERROR_NO_SYSTEM_RESOURCES: u32 = 1450;
const READ_BUFFER_BYTES: usize = 64 * 1024;
const PROBE_MS: u32 = 1000;
/// How soon to read again while nobody is at the host's end: the host waits this long, at most, for
/// its hello to be read.
const NOBODY_MS: u32 = 20;
/// A port whose reads fail for this long is opened anew, in case its device went.
const FAILING: Duration = Duration::from_secs(5);
/// An answer goes in pieces small enough for the driver's queue to the host.
const WRITE_PIECE_BYTES: usize = 32 * 1024;
const WRITE_RETRY: Duration = Duration::from_millis(20);
/// A line starts only once its host has read the one before, so a queue still full then has nobody
/// reading it: the line is dropped soon, and the port is free for the next host.
const FIRST_PIECE: Duration = Duration::from_secs(1);
const WRITE_PATIENCE: Duration = Duration::from_secs(10);
/// What ends a line cut short, before the next: a host that has its start never takes it for a whole
/// answer, as it isn't Base64, nor runs the next line into it.
const CUT_END: &[u8] = b"!\n";

/// A handle the port's thread and the agent's loop share; Windows' handles may be used from any
/// thread.
#[derive(Clone, Copy)]
struct Handle(HANDLE);
// SAFETY: a kernel handle isn't tied to the thread that made it.
unsafe impl Send for Handle {}
// SAFETY: as above; the calls made with it here are safe from several threads at once.
unsafe impl Sync for Handle {}

struct Shared {
    to_host: Mutex<VecDeque<String>>,
    wake: Handle,
    failed: AtomicBool,
}

impl Drop for Shared {
    fn drop(&mut self) {
        // SAFETY: the event was made for this and nothing else closes it.
        unsafe { CloseHandle(self.wake.0) };
    }
}

pub struct AgentPort {
    shared: Arc<Shared>,
}

impl AgentPort {
    /// The port, or nothing when there is none to open. Its lines, and a `None` each time its host's
    /// end is found gone after it said something, go to `lines`.
    pub fn open(
        path: &str,
        most_line: usize,
        lines: impl FnMut(Option<String>) + Send + 'static,
    ) -> Option<Self> {
        let name: Vec<u16> = path.encode_utf16().chain([0]).collect();
        // SAFETY: the name ends with a nul; the rest are plain values.
        let port = unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                std::ptr::null_mut(),
            )
        };
        if port == INVALID_HANDLE_VALUE {
            return None;
        }
        let wake = event(false);
        if wake.is_null() {
            // SAFETY: the port was opened above.
            unsafe { CloseHandle(port) };
            return None;
        }
        let shared = Arc::new(Shared {
            to_host: Mutex::new(VecDeque::new()),
            wake: Handle(wake),
            failed: AtomicBool::new(false),
        });
        let thread_shared = Arc::clone(&shared);
        let port = Handle(port);
        std::thread::spawn(move || {
            let mut serving = Serving::new(port, thread_shared, most_line, lines);
            serving.serve();
            serving.finish();
        });
        Some(Self { shared })
    }

    /// Whether the port has failed and should be opened anew.
    pub fn failed(&self) -> bool {
        self.shared.failed.load(Ordering::SeqCst)
    }

    /// Hands a line to the port's thread, which sends it to whoever is at the host's end.
    pub fn send(&self, line: String) {
        if let Ok(mut queue) = self.shared.to_host.lock() {
            queue.push_back(line);
        }
        // SAFETY: the event lives as long as `shared`.
        unsafe { SetEvent(self.shared.wake.0) };
    }

    /// The port's thread lets the port go, once it has called off its read.
    pub fn close(&self) {
        self.shared.failed.store(true, Ordering::SeqCst);
        // SAFETY: as in `send`.
        unsafe { SetEvent(self.shared.wake.0) };
    }
}

fn event(manual: bool) -> HANDLE {
    // SAFETY: an unnamed event with default security.
    unsafe { CreateEventW(std::ptr::null(), i32::from(manual), 0, std::ptr::null()) }
}

/// A read under way: its buffer and its OVERLAPPED stay where they are until Windows has done with
/// them, so both are boxed and kept here.
struct Reading {
    overlapped: Box<OVERLAPPED>,
    buffer: Box<[u8]>,
    pending: bool,
}

struct Serving<F> {
    port: Handle,
    shared: Arc<Shared>,
    lines: F,
    splitter: LineSplitter,
    reading: Reading,
    read_event: HANDLE,
    write_event: HANDLE,
}

impl<F: FnMut(Option<String>)> Serving<F> {
    fn new(port: Handle, shared: Arc<Shared>, most_line: usize, lines: F) -> Self {
        let read_event = event(true);
        let write_event = event(true);
        // SAFETY: OVERLAPPED is plain data, and all of it zero is its empty state.
        let mut overlapped: Box<OVERLAPPED> = Box::new(unsafe { std::mem::zeroed() });
        overlapped.hEvent = read_event;
        Self {
            port,
            shared,
            lines,
            splitter: LineSplitter::new(most_line),
            reading: Reading {
                overlapped,
                buffer: vec![0; READ_BUFFER_BYTES].into_boxed_slice(),
                pending: false,
            },
            read_event,
            write_event,
        }
    }

    fn failed(&self) -> bool {
        self.shared.failed.load(Ordering::SeqCst)
    }

    fn take_line(&self) -> Option<String> {
        self.shared.to_host.lock().ok()?.pop_front()
    }

    fn nap(&self, ms: u32) {
        // SAFETY: the event lives as long as `shared`.
        unsafe { WaitForSingleObject(self.shared.wake.0, ms) };
    }

    fn serve(&mut self) {
        if self.read_event.is_null() || self.write_event.is_null() {
            return;
        }
        let mut heard = false;
        let mut cut = false;
        let mut failing: Option<Instant> = None;
        while !self.failed() {
            // Nothing has come since the host's end went, so what is waiting is for that host.
            while !self.failed() {
                let Some(line) = self.take_line() else { break };
                if heard {
                    cut = self.write(&line, cut);
                }
            }
            if self.failed() {
                return;
            }
            let mut probed = false;
            let read = match self.read(&mut probed) {
                Read::Woken => continue,
                Read::Got(count) => {
                    failing = None;
                    count
                }
                Read::Nobody => {
                    failing = None;
                    0
                }
                Read::Failed => {
                    let since = *failing.get_or_insert_with(Instant::now);
                    if since.elapsed() > FAILING {
                        self.shared.failed.store(true, Ordering::SeqCst);
                    }
                    self.nap(NOBODY_MS);
                    continue;
                }
            };
            if read == 0 {
                if probed {
                    continue;
                }
                // Nobody is at the host's end: what it left half sent, and what was for it, go.
                self.splitter.reset();
                while self.take_line().is_some() {}
                if heard {
                    (self.lines)(None);
                }
                heard = false;
                self.nap(NOBODY_MS);
                continue;
            }
            heard = true;
            let data = self.reading.buffer[..read].to_vec();
            for line in self.splitter.push(&data) {
                (self.lines)(Some(line));
            }
        }
    }

    /// Starts a read when none is under way, and waits for it, for a line to send, or for a while,
    /// after which the read is called off to see whether anyone is there.
    fn read(&mut self, probed: &mut bool) -> Read {
        if !self.reading.pending {
            let overlapped: *mut OVERLAPPED = &mut *self.reading.overlapped;
            // SAFETY: the buffer and OVERLAPPED are boxed in `self` and outlive the read, which is
            // waited for before either goes.
            let done = unsafe {
                ReadFile(
                    self.port.0,
                    self.reading.buffer.as_mut_ptr(),
                    self.reading.buffer.len() as u32,
                    std::ptr::null_mut(),
                    overlapped,
                )
            };
            // SAFETY: reads the calling thread's last error.
            let error = unsafe { GetLastError() };
            if done == 0 && error != ERROR_IO_PENDING {
                // The driver's word for a read with nobody at the host's end.
                return if error == ERROR_NO_SYSTEM_RESOURCES { Read::Nobody } else { Read::Failed };
            }
            self.reading.pending = true;
        }
        let events = [self.read_event, self.shared.wake.0];
        // SAFETY: both events are open.
        let woke = unsafe { WaitForMultipleObjects(2, events.as_ptr(), 0, PROBE_MS) };
        if woke == WAIT_OBJECT_0 + 1 {
            return Read::Woken;
        }
        if woke == WAIT_TIMEOUT {
            *probed = true;
            // No write is under way on this thread, so this calls off the read alone.
            // SAFETY: the port is open.
            unsafe { CancelIoEx(self.port.0, &*self.reading.overlapped) };
        }
        let mut count = 0u32;
        // SAFETY: waits for the read this OVERLAPPED started, which ends now one way or the other.
        let done = unsafe { GetOverlappedResult(self.port.0, &*self.reading.overlapped, &mut count, 1) };
        self.reading.pending = false;
        if done != 0 {
            return Read::Got(count as usize);
        }
        // SAFETY: as above.
        match unsafe { GetLastError() } {
            ERROR_OPERATION_ABORTED => Read::Got(0),
            ERROR_NO_SYSTEM_RESOURCES => Read::Nobody,
            _ => Read::Failed,
        }
    }

    /// Sends a line, after the end of one cut short before it, and says whether this one was cut
    /// short in turn. With nobody at the host's end, as when the host gave up on an answer, it goes
    /// nowhere.
    fn write(&mut self, line: &str, after_cut: bool) -> bool {
        let mut data = Vec::with_capacity(line.len() + 3);
        if after_cut {
            data.extend_from_slice(CUT_END);
        }
        data.extend_from_slice(line.as_bytes());
        data.push(b'\n');
        let mut patience = Instant::now();
        let mut at = 0;
        while at < data.len() && !self.failed() {
            let count = WRITE_PIECE_BYTES.min(data.len() - at);
            match self.write_piece(&data[at..at + count]) {
                Ok(written) => {
                    at += written;
                    patience = Instant::now();
                }
                Err(error) => {
                    let limit = if at == 0 { FIRST_PIECE } else { WRITE_PATIENCE };
                    if error != ERROR_CANT_WAIT || patience.elapsed() > limit {
                        break;
                    }
                    std::thread::sleep(WRITE_RETRY);
                }
            }
        }
        at < data.len() && (at > 0 || after_cut)
    }

    fn write_piece(&mut self, piece: &[u8]) -> Result<usize, u32> {
        // SAFETY: as in `read`; this OVERLAPPED is waited for before it goes.
        let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
        overlapped.hEvent = self.write_event;
        // SAFETY: the piece and OVERLAPPED live until the wait below has the write done.
        let done = unsafe {
            WriteFile(self.port.0, piece.as_ptr(), piece.len() as u32, std::ptr::null_mut(), &mut overlapped)
        };
        // SAFETY: reads the calling thread's last error.
        let error = unsafe { GetLastError() };
        if done == 0 && error != ERROR_IO_PENDING {
            return Err(error);
        }
        let mut count = 0u32;
        // SAFETY: waits for the write just started.
        if unsafe { GetOverlappedResult(self.port.0, &overlapped, &mut count, 1) } == 0 {
            // SAFETY: as above.
            return Err(unsafe { GetLastError() });
        }
        Ok(count as usize)
    }

    /// Calls off a read under way and lets the port go.
    fn finish(&mut self) {
        self.shared.failed.store(true, Ordering::SeqCst);
        if self.reading.pending {
            let mut count = 0u32;
            // SAFETY: the read was started with this OVERLAPPED, which stays until it has ended.
            unsafe {
                CancelIoEx(self.port.0, &*self.reading.overlapped);
                GetOverlappedResult(self.port.0, &*self.reading.overlapped, &mut count, 1);
            }
            self.reading.pending = false;
        }
        // SAFETY: each was opened by this port and is closed once.
        unsafe {
            CloseHandle(self.port.0);
            if !self.read_event.is_null() {
                CloseHandle(self.read_event);
            }
            if !self.write_event.is_null() {
                CloseHandle(self.write_event);
            }
        }
    }
}

enum Read {
    /// A line was handed to the thread to send.
    Woken,
    Got(usize),
    Nobody,
    Failed,
}
