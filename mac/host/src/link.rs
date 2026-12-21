// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Input delivery to QEMU: fast zero-JSON shared-memory binary ring (`guesthouse-input-ring`)
//! when `<run_dir>/input.ring` is available, with automatic fallback to the QMP socket
//! (`input.sock`) for older QEMU builds, Windows guests, and remote/QMP-only setups.
//!
//! When the binary ring is attached, events are written directly into shared memory using a
//! lock-free SPSC ring with Dekker wake suppression: zero JSON formatting, zero per-event QMP
//! allocations, and no 1-second `mouse_set` HMP polling timer. When absent, a dedicated thread
//! connects to the QMP socket, negotiates `query-mice`, and writes coalesced commands without
//! ever blocking the window.

use crate::input::{self, Button, Pointer};
use crate::input_ring::{
    self, InputRingWriter, KOSM_INPUT_WHEEL_HORIZONTAL, KOSM_INPUT_WHEEL_VERTICAL, RingEvent,
};
use crate::scroll::Notches;
use guesthouse_basics::capped_line::read_capped_line;
use serde_json::{Value, json};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// How long to wait between tries to reach QEMU.
const RETRY: Duration = Duration::from_secs(1);
/// How long QEMU has to greet us and answer `qmp_capabilities`.
pub(crate) const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);
/// How long one command may take to write before the socket is given up on.
pub(crate) const WRITE_TIMEOUT: Duration = Duration::from_secs(1);

pub(crate) const CAPABILITIES: &str = "{\"execute\":\"qmp_capabilities\"}\r\n";
const QUERY_MICE: &str = "{\"execute\":\"query-mice\"}\r\n";
/// How often QEMU is told again which pointer is first (QMP fallback only).
const POINT_AGAIN: Duration = Duration::from_secs(1);

#[derive(Debug, PartialEq, Eq)]
enum Message {
    Command(String),
    Pointer(String),
    Motion(i64, i64),
    PointWith(Pointer),
    Close,
}

/// QEMU's numbers for a machine's two pointers (`index` in `query-mice`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Mice {
    tablet: u64,
    mouse: u64,
    /// Whether this QEMU can be told which is first: one built without the human monitor cannot.
    settable: bool,
}

impl Mice {
    /// From the list `query-mice` returns. `None` unless the machine has both.
    /// Prefers VirtIO devices when both VirtIO and USB HID are listed.
    fn from_list(list: &Value) -> Option<Mice> {
        let entries = list.as_array()?;
        let index = |pointer: Pointer| {
            for wanted in pointer.names() {
                if let Some(id) =
                    entries.iter().find(|m| m["name"] == *wanted).and_then(|m| m["index"].as_u64())
                {
                    return Some(id);
                }
            }
            None
        };
        Some(Mice { tablet: index(Pointer::Tablet)?, mouse: index(Pointer::Mouse)?, settable: true })
    }

    /// The command that puts `pointer` first, so that buttons and the wheel go to it.
    fn point_with(self, pointer: Pointer) -> String {
        let index = match pointer {
            Pointer::Tablet => self.tablet,
            Pointer::Mouse => self.mouse,
        };
        let command = json!({
            "execute": "human-monitor-command",
            "arguments": { "command-line": format!("mouse_set {index}") },
        });
        format!("{command}\r\n")
    }
}

struct SharedRing {
    active: AtomicBool,
    has_mouse: AtomicBool,
    wanted_pointer: AtomicU8,
    writer: Mutex<Option<InputRingWriter>>,
}

impl SharedRing {
    fn new() -> Self {
        Self {
            active: AtomicBool::new(false),
            has_mouse: AtomicBool::new(false),
            wanted_pointer: AtomicU8::new(0),
            writer: Mutex::new(None),
        }
    }

    fn pointer_to_u8(p: Pointer) -> u8 {
        match p {
            Pointer::Tablet => 0,
            Pointer::Mouse => 1,
        }
    }

    fn wanted(&self) -> Pointer {
        if self.wanted_pointer.load(Ordering::Acquire) != 0 { Pointer::Mouse } else { Pointer::Tablet }
    }

    fn try_attach(&self, ring_path: &Path) -> bool {
        let Ok(mut writer) = InputRingWriter::open(ring_path) else {
            return false;
        };
        let mouse = writer.has_mouse();
        let wanted = self.wanted();
        if wanted != Pointer::default() {
            let _ = writer.push(RingEvent::pointer_target(wanted == Pointer::Mouse));
        }
        let mut guard = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(writer);
        self.has_mouse.store(mouse, Ordering::Release);
        self.active.store(true, Ordering::Release);
        true
    }

    fn refresh_or_detach(&self) -> bool {
        let mut guard = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        let Some(writer) = guard.as_ref() else {
            self.active.store(false, Ordering::Release);
            return false;
        };
        if !writer.is_alive() {
            *guard = None;
            self.active.store(false, Ordering::Release);
            self.has_mouse.store(false, Ordering::Release);
            return false;
        }
        self.has_mouse.store(writer.has_mouse(), Ordering::Release);
        true
    }

    /// Writes `events` directly to the shared-memory ring if attached and healthy.
    /// Returns `true` when delivered via the ring, or `false` to fall back to QMP.
    fn try_push(&self, events: &[RingEvent]) -> bool {
        if !self.active.load(Ordering::Acquire) {
            return false;
        }
        let mut guard = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        let Some(writer) = guard.as_mut() else {
            self.active.store(false, Ordering::Release);
            return false;
        };
        match writer.push_batch(events) {
            Ok(_) => true,
            Err(_) => {
                *guard = None;
                self.active.store(false, Ordering::Release);
                self.has_mouse.store(false, Ordering::Release);
                false
            }
        }
    }
}

/// The sending end. Dropping it lets the thread write what is queued and close the socket.
pub struct Link {
    sender: Sender<Message>,
    has_mouse: Arc<AtomicBool>,
    ring: Arc<SharedRing>,
}

impl Link {
    pub fn open(path: PathBuf) -> Link {
        let ring_path = input_ring::ring_path_for_qmp(&path);
        Self::open_with_ring(path, ring_path)
    }

    pub fn open_with_ring(path: PathBuf, ring_path: Option<PathBuf>) -> Link {
        let (sender, receiver) = mpsc::channel();
        let has_mouse = Arc::new(AtomicBool::new(false));
        let ring = Arc::new(SharedRing::new());
        if let Some(rp) = ring_path.as_deref() {
            let _ = ring.try_attach(rp);
        }
        let on_thread_mouse = has_mouse.clone();
        let on_thread_ring = ring.clone();
        thread::Builder::new()
            .name("guesthouse-qmp".into())
            .spawn(move || run(&path, ring_path.as_deref(), &receiver, &on_thread_mouse, &on_thread_ring))
            .expect("a thread for the QMP socket");
        Link { sender, has_mouse, ring }
    }

    /// True while input is travelling over the binary shared-memory ring instead of QMP JSON.
    pub fn using_ring(&self) -> bool {
        self.ring.active.load(Ordering::Acquire)
    }

    pub fn send(&self, command: String) {
        // Legacy raw QMP line: fails only once the thread has stopped.
        let _ = self.sender.send(Message::Command(command));
    }

    /// Queues an absolute tablet position command (legacy QMP string API).
    pub fn send_pointer(&self, command: String) {
        let _ = self.sender.send(Message::Pointer(command));
    }

    /// Sends an absolute tablet position `(x, y)` in `[0..32767]`, directly via the binary ring
    /// when active or coalesced over QMP otherwise.
    pub fn send_abs(&self, x: u32, y: u32) {
        if self.ring.try_push(&[RingEvent::abs_xy(x, y)]) {
            return;
        }
        let _ = self.sender.send(Message::Pointer(input::abs_command(x, y)));
    }

    /// Sends a relative mouse motion delta `(dx, dy)`, directly via the binary ring when active
    /// or summed and flushed over QMP otherwise.
    pub fn send_motion(&self, dx: i64, dy: i64) {
        if dx == 0 && dy == 0 {
            return;
        }
        let dx32 = dx.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
        let dy32 = dy.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
        if self.ring.try_push(&[RingEvent::rel_xy(dx32, dy32)]) {
            return;
        }
        let _ = self.sender.send(Message::Motion(dx, dy));
    }

    /// Sends a single button press/release directly via the binary ring or QMP fallback.
    pub fn send_button(&self, button: Button, down: bool) {
        if self.ring.try_push(&[RingEvent::button(button.ring_code(), down, true)]) {
            return;
        }
        let _ = self.sender.send(Message::Command(input::button_command(button, down)));
    }

    /// Sends scroll wheel notches directly via the binary ring or QMP fallback.
    pub fn send_wheel(&self, notches: Notches) {
        if notches.up == 0 && notches.left == 0 {
            return;
        }
        if self.ring.active.load(Ordering::Acquire) {
            let mut batch = [RingEvent::default(); 2];
            let mut n = 0usize;
            if notches.up != 0 {
                batch[n] = RingEvent::wheel(KOSM_INPUT_WHEEL_VERTICAL, notches.up);
                n += 1;
            }
            if notches.left != 0 {
                // `Notches.left > 0` means wheel-left; ring horizontal axis uses + = right, - = left.
                batch[n] = RingEvent::wheel(KOSM_INPUT_WHEEL_HORIZONTAL, notches.left.saturating_neg());
                n += 1;
            }
            if self.ring.try_push(&batch[..n]) {
                return;
            }
        }
        if let Some(cmd) = input::wheel_command(notches) {
            let _ = self.sender.send(Message::Command(cmd));
        }
    }

    /// Sends a single key press/release directly via the binary ring or QMP fallback.
    pub fn send_key(&self, qcode: &'static str, linux_code: u16, down: bool) {
        if self.ring.try_push(&[RingEvent::key(linux_code, down, true)]) {
            return;
        }
        let _ = self.sender.send(Message::Command(input::key_command(qcode, down)));
    }

    /// Sends a press+release tap (e.g. Caps Lock) directly via the binary ring or QMP fallback.
    pub fn send_key_tap(&self, qcode: &'static str, linux_code: u16) {
        if self
            .ring
            .try_push(&[RingEvent::key(linux_code, true, true), RingEvent::key(linux_code, false, true)])
        {
            return;
        }
        let _ = self.sender.send(Message::Command(input::key_tap_command(qcode)));
    }

    /// Releases every held key and button in one batch via the binary ring or QMP fallback.
    pub fn send_release_all(&self, keys: &[(&'static str, u16)], buttons: &[Button]) {
        if keys.is_empty() && buttons.is_empty() {
            return;
        }
        if self.ring.active.load(Ordering::Acquire) {
            let total = keys.len() + buttons.len();
            let mut batch = Vec::with_capacity(total);
            for &(_, linux) in keys {
                batch.push(RingEvent::key(linux, false, false));
            }
            for &b in buttons {
                batch.push(RingEvent::button(b.ring_code(), false, false));
            }
            if let Some(last) = batch.last_mut() {
                last.flags |= input_ring::KOSM_INPUT_FLAG_SYNC;
            }
            if self.ring.try_push(&batch) {
                return;
            }
        }
        if let Some(cmd) = input::release_command(keys, buttons) {
            let _ = self.sender.send(Message::Command(cmd));
        }
    }

    /// Whether the QEMU on the socket or ring has said its machine has a mouse beside the tablet.
    pub fn has_mouse(&self) -> bool {
        if self.ring.active.load(Ordering::Acquire) {
            return self.ring.has_mouse.load(Ordering::Acquire);
        }
        self.has_mouse.load(Ordering::Relaxed)
    }

    /// Which pointer buttons and the wheel go to from here on, after what was sent before.
    pub fn point_with(&self, pointer: Pointer) {
        self.ring.wanted_pointer.store(SharedRing::pointer_to_u8(pointer), Ordering::Release);
        if self.ring.try_push(&[RingEvent::pointer_target(pointer == Pointer::Mouse)]) {
            return;
        }
        let _ = self.sender.send(Message::PointWith(pointer));
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        if self.ring.active.load(Ordering::Acquire) && self.ring.wanted() != Pointer::default() {
            let _ = self.ring.try_push(&[RingEvent::pointer_target(false)]);
        }
        let _ = self.sender.send(Message::Close);
    }
}

/// Coalesces consecutive pointer moves and relative motions while preserving ordering around
/// discrete commands (clicks, key presses, pointer switching).
#[derive(Default)]
struct Batcher {
    pending_pointer: Option<String>,
    pending_motion: (i64, i64),
    out: String,
    closed: bool,
}

impl Batcher {
    fn flush_pending(&mut self) {
        if let Some(pointer) = self.pending_pointer.take() {
            self.out.push_str(&pointer);
        }
        if self.pending_motion != (0, 0) {
            let (dx, dy) = std::mem::take(&mut self.pending_motion);
            self.out.push_str(&crate::input::rel_command(dx, dy));
        }
    }

    fn push(
        &mut self,
        message: Message,
        pointer: &mut Pointer,
        next_point: &mut Instant,
        mice: Option<Mice>,
    ) {
        match message {
            Message::Pointer(cmd) => {
                if self.pending_motion != (0, 0) {
                    let (dx, dy) = std::mem::take(&mut self.pending_motion);
                    self.out.push_str(&crate::input::rel_command(dx, dy));
                }
                self.pending_pointer = Some(cmd);
            }
            Message::Motion(dx, dy) => {
                if let Some(abs) = self.pending_pointer.take() {
                    self.out.push_str(&abs);
                }
                self.pending_motion.0 = self.pending_motion.0.saturating_add(dx);
                self.pending_motion.1 = self.pending_motion.1.saturating_add(dy);
            }
            Message::Command(text) => {
                self.flush_pending();
                self.out.push_str(&text);
            }
            Message::PointWith(wanted) => {
                self.flush_pending();
                *pointer = wanted;
                if let Some(mice) = mice
                    && mice.settable
                {
                    self.out.push_str(&mice.point_with(wanted));
                    *next_point = Instant::now() + POINT_AGAIN;
                } else {
                    *next_point = Instant::now();
                }
            }
            Message::Close => {
                self.flush_pending();
                self.closed = true;
            }
        }
    }

    fn finish(mut self) -> (String, bool) {
        self.flush_pending();
        (self.out, self.closed)
    }
}

fn run(
    path: &Path,
    ring_path: Option<&Path>,
    receiver: &Receiver<Message>,
    has_mouse: &AtomicBool,
    ring: &SharedRing,
) {
    let mut socket: Option<(UnixStream, Option<Mice>)> = None;
    let mut next_try = Instant::now();
    // The pointer that is to be first, and when QEMU is next told so (QMP fallback only).
    let mut pointer = Pointer::default();
    let mut next_point = Instant::now();
    // The last failure told, so a missing socket is reported once, not every second.
    let mut last_error = String::new();
    let mut fail = |error: io::Error, next_try: &mut Instant| {
        let text = error.to_string();
        if text != last_error {
            eprintln!("guesthouse: QMP socket {}: {text}", path.display());
            last_error = text;
        }
        has_mouse.store(false, Ordering::Relaxed);
        *next_try = Instant::now() + RETRY;
    };
    loop {
        if let Some(rp) = ring_path {
            if ring.active.load(Ordering::Acquire) {
                if ring.refresh_or_detach() {
                    // While the binary ring is live, skip QMP connection and 1s mouse_set polling.
                    if socket.is_some() {
                        hang_up(socket.take());
                        has_mouse.store(false, Ordering::Relaxed);
                    }
                    match receiver.recv_timeout(RETRY) {
                        Ok(Message::Close) | Err(RecvTimeoutError::Disconnected) => return,
                        Ok(Message::PointWith(wanted)) => {
                            pointer = wanted;
                            let _ = ring.try_push(&[RingEvent::pointer_target(wanted == Pointer::Mouse)]);
                        }
                        Ok(Message::Command(_) | Message::Pointer(_) | Message::Motion(..))
                        | Err(RecvTimeoutError::Timeout) => {}
                    }
                    continue;
                }
            } else if Instant::now() >= next_try && ring.try_attach(rp) {
                hang_up(socket.take());
                continue;
            }
        }

        if socket.is_none() && Instant::now() >= next_try {
            let native_vmm = path
                .parent()
                .is_some_and(|dir| crate::vmm::detect_kind(dir) == crate::vmm::VmmKind::GuesthouseVmm);
            if native_vmm {
                // Native `guesthouse-vmm` delivers input over `<run_dir>/kosm-input.shm` rather
                // than a QEMU `input.sock` QMP monitor; wait briefly and retry ring attachment.
                next_try = Instant::now() + Duration::from_millis(100);
                match receiver.recv_timeout(Duration::from_millis(100)) {
                    Ok(Message::Close) | Err(RecvTimeoutError::Disconnected) => return,
                    Ok(Message::PointWith(wanted)) => pointer = wanted,
                    Ok(Message::Command(_) | Message::Pointer(_) | Message::Motion(..))
                    | Err(RecvTimeoutError::Timeout) => {}
                }
                continue;
            }
            match connect(path) {
                Ok((stream, mice)) => {
                    has_mouse.store(mice.is_some(), Ordering::Relaxed);
                    socket = Some((stream, mice));
                    next_point = Instant::now();
                }
                Err(error) => {
                    fail(error, &mut next_try);
                    // What queued during the try is input for a guest we could not reach.
                    while let Ok(message) = receiver.try_recv() {
                        match message {
                            Message::Close => return,
                            Message::PointWith(wanted) => pointer = wanted,
                            Message::Command(_) | Message::Pointer(_) | Message::Motion(..) => {}
                        }
                    }
                }
            }
        }
        let current_mice = socket.as_ref().and_then(|(_, mice)| *mice);
        let mut batcher = Batcher::default();
        match receiver.recv_timeout(RETRY.min(POINT_AGAIN)) {
            Ok(first) => {
                batcher.push(first, &mut pointer, &mut next_point, current_mice);
                while !batcher.closed
                    && let Ok(more) = receiver.try_recv()
                {
                    batcher.push(more, &mut pointer, &mut next_point, current_mice);
                }
            }
            Err(RecvTimeoutError::Disconnected) => batcher.closed = true,
            Err(RecvTimeoutError::Timeout) => {}
        }
        let (batched, closed) = batcher.finish();
        if closed {
            // The machine keeps running, and whoever points at it next finds the tablet first.
            if let Some((stream, mice)) = socket.as_mut() {
                if !batched.is_empty() {
                    let _ = stream.write_all(batched.as_bytes());
                }
                if let Some(mice) = mice
                    && mice.settable
                    && pointer != Pointer::default()
                {
                    let _ = stream.write_all(mice.point_with(Pointer::default()).as_bytes());
                }
            }
            hang_up(socket.take());
            return;
        }
        let Some((stream, mice)) = socket.as_mut() else { continue };
        let mut lines = String::new();
        if let Some(mice) = mice
            && mice.settable
            && Instant::now() >= next_point
        {
            lines += &mice.point_with(pointer);
            next_point = Instant::now() + POINT_AGAIN;
        }
        lines += &batched;
        if !lines.is_empty()
            && let Err(error) = stream.write_all(lines.as_bytes())
        {
            hang_up(socket.take());
            fail(error, &mut next_try);
        }
    }
}

/// Closes the socket both ways, which also ends the thread that drains it.
fn hang_up(socket: Option<(UnixStream, Option<Mice>)>) {
    if let Some((socket, _)) = socket {
        let _ = socket.shutdown(Shutdown::Both);
    }
}

/// Connects and does the handshake: QEMU's greeting, then `qmp_capabilities` and its answer,
/// then which pointers the machine has. A second thread then reads and drops everything QEMU
/// says, answers and events alike, so the socket never fills.
fn connect(path: &Path) -> io::Result<(UnixStream, Option<Mice>)> {
    let stream = connect_long(path)?;
    stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let greeting = read_line(&mut reader)?;
    if !greeting.contains("\"QMP\"") {
        return Err(refused("no QMP greeting"));
    }
    (&stream).write_all(CAPABILITIES.as_bytes())?;
    loop {
        let line = read_line(&mut reader)?;
        if line.contains("\"return\"") {
            break;
        }
        if line.contains("\"error\"") {
            return Err(refused("qmp_capabilities refused"));
        }
        // Anything else is an event QEMU sent meanwhile.
    }
    (&stream).write_all(QUERY_MICE.as_bytes())?;
    let mut answer = || -> io::Result<Option<Value>> {
        loop {
            let line: Value = serde_json::from_str(&read_line(&mut reader)?).unwrap_or_default();
            if line.get("error").is_some() {
                return Ok(None);
            }
            if let Some(answer) = line.get("return") {
                return Ok(Some(answer.clone()));
            }
        }
    };
    let mut mice = answer()?.as_ref().and_then(Mice::from_list);
    if let Some(mice) = mice.as_mut() {
        // Asked once whether it can be told which is first, with the one every machine starts on.
        (&stream).write_all(mice.point_with(Pointer::default()).as_bytes())?;
        mice.settable = answer()?.is_some();
    }
    stream.set_read_timeout(None)?;
    thread::Builder::new().name("guesthouse-qmp-drain".into()).spawn(move || {
        let mut sink = [0u8; 4096];
        let mut reader = reader;
        while matches!(reader.read(&mut sink), Ok(n) if n > 0) {}
    })?;
    Ok((stream, mice))
}

/// The longest socket path a `sockaddr_un` holds on macOS, less its ending nul.
const MAX_SOCKET_PATH: usize = 103;

/// Connects to `path` even when it is longer than a socket address can hold, as run folders
/// often are: through a short symbolic link in the temporary folder, removed straight after.
pub(crate) fn connect_long(path: &Path) -> io::Result<UnixStream> {
    if path.as_os_str().len() <= MAX_SOCKET_PATH {
        return UnixStream::connect(path);
    }
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let link = std::env::temp_dir().join(format!(
        "guesthouse-qmp-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_file(&link);
    std::os::unix::fs::symlink(path, &link)?;
    let result = UnixStream::connect(&link);
    let _ = std::fs::remove_file(&link);
    result
}

/// The longest line of QEMU's monitor that is read.
const MOST_QMP_LINE: usize = 1 << 20;

pub(crate) fn read_line(reader: &mut impl BufRead) -> io::Result<String> {
    read_capped_line(reader, MOST_QMP_LINE)?.ok_or_else(|| refused("QEMU closed the socket"))
}

pub(crate) fn refused(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::ConnectionRefused, why)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input_ring::test_support::FakeRingServer;
    use crate::input_ring::{
        KIND_ABS_XY, KIND_BTN, KIND_KEY, KIND_POINTER_TARGET, KIND_REL_XY, KIND_WHEEL, KOSM_INPUT_CAP_KBD,
        KOSM_INPUT_CAP_MOUSE, KOSM_INPUT_CAP_TABLET, KOSM_INPUT_CAP_VIRTIO,
    };

    #[test]
    fn a_machine_s_pointers_are_found_by_qemu_s_names_and_only_when_it_has_both() {
        let both = json!([
            { "name": "QEMU HID Mouse", "index": 4, "current": true, "absolute": false },
            { "name": "QEMU HID Tablet", "index": 3, "current": false, "absolute": true },
        ]);
        let mice = Mice::from_list(&both).unwrap();
        assert_eq!(mice, Mice { tablet: 3, mouse: 4, settable: true });
        let line = mice.point_with(Pointer::Mouse);
        assert!(line.ends_with("\r\n"));
        let command: Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(command["execute"], "human-monitor-command");
        assert_eq!(command["arguments"]["command-line"], "mouse_set 4");
        assert!(mice.point_with(Pointer::Tablet).contains("mouse_set 3"));

        // VirtIO pointer devices are recognized and preferred over USB HID.
        let virtio = json!([
            { "name": "QEMU HID Mouse", "index": 4 },
            { "name": "QEMU HID Tablet", "index": 3 },
            { "name": "QEMU Virtio Mouse", "index": 6 },
            { "name": "QEMU Virtio Tablet", "index": 5 },
        ]);
        assert_eq!(Mice::from_list(&virtio), Some(Mice { tablet: 5, mouse: 6, settable: true }));

        let tablet_only = json!([{ "name": "QEMU HID Tablet", "index": 2 }]);
        assert_eq!(Mice::from_list(&tablet_only), None);
        assert_eq!(Mice::from_list(&json!({})), None);
        assert_eq!(Mice::from_list(&json!([{ "name": "QEMU HID Mouse" }, { "index": "3" }])), None);
    }

    #[test]
    fn queued_pointer_moves_coalesce_and_flush_around_discrete_commands() {
        let mut pointer = Pointer::default();
        let mut next_point = Instant::now();
        let mut batcher = Batcher::default();
        batcher.push(Message::Pointer("pos1\r\n".into()), &mut pointer, &mut next_point, None);
        batcher.push(Message::Pointer("pos2\r\n".into()), &mut pointer, &mut next_point, None);
        batcher.push(Message::Command("click\r\n".into()), &mut pointer, &mut next_point, None);
        batcher.push(Message::Pointer("pos3\r\n".into()), &mut pointer, &mut next_point, None);
        batcher.push(Message::Pointer("pos4\r\n".into()), &mut pointer, &mut next_point, None);
        let (out, closed) = batcher.finish();
        assert!(!closed);
        assert_eq!(out, "pos2\r\nclick\r\npos4\r\n");
    }

    #[test]
    fn queued_relative_motions_sum_and_flush_before_clicks() {
        let mut pointer = Pointer::Mouse;
        let mut next_point = Instant::now();
        let mut batcher = Batcher::default();
        batcher.push(Message::Motion(3, -2), &mut pointer, &mut next_point, None);
        batcher.push(Message::Motion(5, 7), &mut pointer, &mut next_point, None);
        batcher.push(Message::Command("fire\r\n".into()), &mut pointer, &mut next_point, None);
        batcher.push(Message::Motion(-1, 4), &mut pointer, &mut next_point, None);
        let (out, closed) = batcher.finish();
        assert!(!closed);
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 3);
        let first: Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(first["arguments"]["events"][0]["data"]["value"], 8);
        assert_eq!(first["arguments"]["events"][1]["data"]["value"], 5);
        assert_eq!(lines[1], "fire");
        let last: Value = serde_json::from_str(lines[2]).unwrap();
        assert_eq!(last["arguments"]["events"][0]["data"]["value"], -1);
        assert_eq!(last["arguments"]["events"][1]["data"]["value"], 4);
    }

    #[test]
    fn point_with_emits_mouse_set_after_prior_pointer_and_before_later_motion() {
        let mice = Some(Mice { tablet: 3, mouse: 4, settable: true });
        let mut pointer = Pointer::Tablet;
        let mut next_point = Instant::now();
        let mut batcher = Batcher::default();
        batcher.push(Message::Pointer("abs\r\n".into()), &mut pointer, &mut next_point, mice);
        batcher.push(Message::PointWith(Pointer::Mouse), &mut pointer, &mut next_point, mice);
        batcher.push(Message::Motion(2, -1), &mut pointer, &mut next_point, mice);
        let (out, closed) = batcher.finish();
        assert!(!closed);
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0], "abs");
        let switch: Value = serde_json::from_str(lines[1]).unwrap();
        assert_eq!(switch["execute"], "human-monitor-command");
        assert_eq!(switch["arguments"]["command-line"], "mouse_set 4");
        let rel: Value = serde_json::from_str(lines[2]).unwrap();
        assert_eq!(rel["arguments"]["events"][0]["data"]["value"], 2);
        assert_eq!(rel["arguments"]["events"][1]["data"]["value"], -1);
    }

    #[test]
    fn binary_ring_delivers_all_event_kinds_directly_without_qmp_socket() {
        let dir = tempfile::tempdir().unwrap();
        let qmp_path = dir.path().join("input.sock");
        let ring_path = dir.path().join("input.ring");
        let server = FakeRingServer::create(
            ring_path.clone(),
            256,
            KOSM_INPUT_CAP_MOUSE | KOSM_INPUT_CAP_TABLET | KOSM_INPUT_CAP_KBD | KOSM_INPUT_CAP_VIRTIO,
        )
        .unwrap();

        let link = Link::open(qmp_path);
        assert!(link.using_ring());
        assert!(link.has_mouse());

        link.send_abs(16384, 8192);
        link.send_button(Button::Left, true);
        link.point_with(Pointer::Mouse);
        link.send_motion(12, -7);
        link.send_wheel(Notches { up: 2, left: 1 });
        link.send_key("a", 30, true);
        link.send_release_all(&[("a", 30)], &[Button::Left]);
        drop(link);

        let evs = server.drain(100);
        let kinds: Vec<u8> = evs.iter().map(|e| e.kind).collect();
        assert_eq!(
            kinds,
            vec![
                KIND_ABS_XY,
                KIND_BTN,
                KIND_POINTER_TARGET,
                KIND_REL_XY,
                KIND_WHEEL,
                KIND_WHEEL,
                KIND_KEY,
                KIND_KEY,
                KIND_BTN,
                KIND_POINTER_TARGET, // Drop resets pointer target back to tablet
            ]
        );
        assert_eq!((evs[0].code, evs[0].value), (16384, 8192));
        assert_eq!((evs[3].code as i32, evs[3].value), (12, -7));
        assert_eq!((evs[4].code, evs[4].value), (KOSM_INPUT_WHEEL_VERTICAL, 2));
        assert_eq!((evs[5].code, evs[5].value), (KOSM_INPUT_WHEEL_HORIZONTAL, -1));
        assert_eq!((evs[6].code, evs[6].value), (30, 1));
        assert_eq!((evs[7].code, evs[7].value), (30, 0));
        assert_eq!(evs[9].code, input_ring::KOSM_INPUT_POINTER_TABLET);
    }
}
