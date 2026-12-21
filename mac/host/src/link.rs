// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Input delivery to `guesthouse-vmm`: zero-JSON shared-memory binary ring (`guesthouse-input-ring`)
//! attached via `<run_dir>/input.ring` (or `<run_dir>/kosm-input.shm`).
//!
//! Events are written directly into shared memory using a lock-free SPSC ring with Dekker wake
//! suppression and zero per-event allocations. A background thread attaches when the ring appears
//! and refreshes liveness without ever blocking the window.

use crate::input::{Button, Pointer};
use crate::input_ring::{
    self, InputRingWriter, KOSM_INPUT_WHEEL_HORIZONTAL, KOSM_INPUT_WHEEL_VERTICAL, RingEvent,
};
use crate::scroll::Notches;
use std::io;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

/// How long to wait between tries to attach the shared-memory ring.
const ATTACH_RETRY: Duration = Duration::from_millis(100);
/// How often to check ring liveness while attached.
const ALIVE_CHECK: Duration = Duration::from_secs(1);
/// How long control sockets have to greet us and answer a handshake.
pub(crate) const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);
/// How long one control command may take to write before the socket is given up on.
pub(crate) const WRITE_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Debug, PartialEq, Eq)]
enum Message {
    PointWith(Pointer),
    Close,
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

/// The sending end. Dropping it stops the watcher thread and resets the pointer target to tablet.
pub struct Link {
    sender: Sender<Message>,
    ring: Arc<SharedRing>,
}

impl Link {
    pub fn open(path: PathBuf) -> Link {
        let ring_path = input_ring::ring_path_for_qmp(&path);
        Self::open_with_ring(path, ring_path)
    }

    pub fn open_with_ring(_path: PathBuf, ring_path: Option<PathBuf>) -> Link {
        let (sender, receiver) = mpsc::channel();
        let ring = Arc::new(SharedRing::new());
        if let Some(rp) = ring_path.as_deref() {
            let _ = ring.try_attach(rp);
        }
        let on_thread_ring = ring.clone();
        thread::Builder::new()
            .name("guesthouse-input".into())
            .spawn(move || run(ring_path.as_deref(), &receiver, &on_thread_ring))
            .expect("a thread for the input ring");
        Link { sender, ring }
    }

    /// True while input is travelling over the binary shared-memory ring.
    pub fn using_ring(&self) -> bool {
        self.ring.active.load(Ordering::Acquire)
    }

    /// Sends an absolute tablet position `(x, y)` in `[0..32767]` via the binary ring.
    pub fn send_abs(&self, x: u32, y: u32) {
        let _ = self.ring.try_push(&[RingEvent::abs_xy(x, y)]);
    }

    /// Sends a relative mouse motion delta `(dx, dy)` via the binary ring.
    pub fn send_motion(&self, dx: i64, dy: i64) {
        if dx == 0 && dy == 0 {
            return;
        }
        let dx32 = dx.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
        let dy32 = dy.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
        let _ = self.ring.try_push(&[RingEvent::rel_xy(dx32, dy32)]);
    }

    /// Sends a single button press/release via the binary ring.
    pub fn send_button(&self, button: Button, down: bool) {
        let _ = self.ring.try_push(&[RingEvent::button(button.ring_code(), down, true)]);
    }

    /// Sends scroll wheel notches via the binary ring.
    pub fn send_wheel(&self, notches: Notches) {
        if notches.up == 0 && notches.left == 0 {
            return;
        }
        if !self.ring.active.load(Ordering::Acquire) {
            return;
        }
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
        let _ = self.ring.try_push(&batch[..n]);
    }

    /// Sends a single key press/release via the binary ring.
    pub fn send_key(&self, _qcode: &'static str, linux_code: u16, down: bool) {
        let _ = self.ring.try_push(&[RingEvent::key(linux_code, down, true)]);
    }

    /// Sends a press+release tap (e.g. Caps Lock) via the binary ring.
    pub fn send_key_tap(&self, _qcode: &'static str, linux_code: u16) {
        let _ = self
            .ring
            .try_push(&[RingEvent::key(linux_code, true, true), RingEvent::key(linux_code, false, true)]);
    }

    /// Releases every held key and button in one batch via the binary ring.
    pub fn send_release_all(&self, keys: &[(&'static str, u16)], buttons: &[Button]) {
        if (keys.is_empty() && buttons.is_empty()) || !self.ring.active.load(Ordering::Acquire) {
            return;
        }
        let mut batch = Vec::with_capacity(keys.len() + buttons.len());
        for &(_, linux) in keys {
            batch.push(RingEvent::key(linux, false, false));
        }
        for &b in buttons {
            batch.push(RingEvent::button(b.ring_code(), false, false));
        }
        if let Some(last) = batch.last_mut() {
            last.flags |= input_ring::KOSM_INPUT_FLAG_SYNC;
        }
        let _ = self.ring.try_push(&batch);
    }

    /// Whether the attached input ring reports a relative mouse beside the tablet.
    pub fn has_mouse(&self) -> bool {
        self.ring.active.load(Ordering::Acquire) && self.ring.has_mouse.load(Ordering::Acquire)
    }

    /// Which pointer buttons and the wheel go to from here on.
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

fn run(ring_path: Option<&Path>, receiver: &Receiver<Message>, ring: &SharedRing) {
    let Some(rp) = ring_path else {
        while let Ok(msg) = receiver.recv() {
            if matches!(msg, Message::Close) {
                return;
            }
        }
        return;
    };
    loop {
        let attached =
            if ring.active.load(Ordering::Acquire) { ring.refresh_or_detach() } else { ring.try_attach(rp) };
        let wait = if attached { ALIVE_CHECK } else { ATTACH_RETRY };
        match receiver.recv_timeout(wait) {
            Ok(Message::Close) | Err(RecvTimeoutError::Disconnected) => return,
            Ok(Message::PointWith(wanted)) => {
                if ring.active.load(Ordering::Acquire) {
                    let _ = ring.try_push(&[RingEvent::pointer_target(wanted == Pointer::Mouse)]);
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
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
        "guesthouse-sock-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_file(&link);
    std::os::unix::fs::symlink(path, &link)?;
    let result = UnixStream::connect(&link);
    let _ = std::fs::remove_file(&link);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input_ring::test_support::FakeRingServer;
    use crate::input_ring::{
        KIND_ABS_XY, KIND_BTN, KIND_KEY, KIND_POINTER_TARGET, KIND_REL_XY, KIND_WHEEL, KOSM_INPUT_CAP_KBD,
        KOSM_INPUT_CAP_MOUSE, KOSM_INPUT_CAP_TABLET, KOSM_INPUT_CAP_VIRTIO,
    };
    use std::ffi::CString;

    #[test]
    fn binary_ring_delivers_all_event_kinds_directly_without_qmp_socket() {
        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("input.sock");
        let ring_path = dir.path().join("input.ring");
        let server = FakeRingServer::create(
            ring_path.clone(),
            256,
            KOSM_INPUT_CAP_MOUSE | KOSM_INPUT_CAP_TABLET | KOSM_INPUT_CAP_KBD | KOSM_INPUT_CAP_VIRTIO,
        )
        .unwrap();

        let link = Link::open(sock_path);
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

    #[test]
    fn c_ffi_input_delivers_events_to_ring_and_drops_when_missing() {
        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("input.sock");
        let ring_path = dir.path().join("input.ring");
        let server = FakeRingServer::create(
            ring_path,
            256,
            KOSM_INPUT_CAP_MOUSE | KOSM_INPUT_CAP_TABLET | KOSM_INPUT_CAP_KBD | KOSM_INPUT_CAP_VIRTIO,
        )
        .unwrap();
        let c_path = CString::new(sock_path.to_str().unwrap()).unwrap();

        // SAFETY: single-threaded test owns the handle from open to close.
        unsafe {
            assert!(crate::guesthouse_input_open(std::ptr::null()).is_null());

            let input = crate::guesthouse_input_open(c_path.as_ptr());
            assert!(!input.is_null());
            assert!(crate::guesthouse_input_has_mouse(input));
            crate::guesthouse_input_pointer(input, 500.0, 500.0, 1000.0, 1000.0, 1920.0, 1080.0);
            crate::guesthouse_input_pointer(input, 500.0, 500.0, 1000.0, 1000.0, 1920.0, 1080.0);
            crate::guesthouse_input_button(input, 0, true);
            crate::guesthouse_input_scroll(input, 0.0, 1.0, false, 0);
            crate::guesthouse_input_modifier(input, 0x38, true);
            crate::guesthouse_input_key(input, 0x00, true);
            assert!(crate::guesthouse_input_take_pointer(input, true));
            crate::guesthouse_input_motion(input, 3.0, -2.0);
            crate::guesthouse_input_close(input);
        }

        let evs = server.drain(100);
        let kinds: Vec<u8> = evs.iter().map(|e| e.kind).collect();
        assert_eq!(
            kinds,
            vec![
                KIND_ABS_XY,
                KIND_BTN,
                KIND_WHEEL,
                KIND_KEY,
                KIND_KEY,
                KIND_BTN, // left released when taking pointer
                KIND_POINTER_TARGET,
                KIND_REL_XY,
                KIND_KEY,            // a released on close
                KIND_KEY,            // shift released on close
                KIND_POINTER_TARGET, // tablet restored on close
            ]
        );
        assert_eq!((evs[0].code, evs[0].value), (16384, 16384));
        assert_eq!((evs[7].code as i32, evs[7].value), (3, -2));

        let missing = CString::new("/nonexistent/guesthouse-input.sock").unwrap();
        // SAFETY: as above.
        unsafe {
            let input = crate::guesthouse_input_open(missing.as_ptr());
            assert!(!input.is_null());
            assert!(!crate::guesthouse_input_has_mouse(input));
            crate::guesthouse_input_key(input, 0x00, true);
            crate::guesthouse_input_close(input);
        }
    }
}
