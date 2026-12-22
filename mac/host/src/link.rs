// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Input delivery to `guesthouse-vmm`: zero-JSON shared-memory binary ring (`guesthouse-input-ring`)
//! attached via `<run_dir>/input.ring` (or `<run_dir>/kosm-input.shm`), with a persistent
//! non-blocking `<run_dir>/vmm.sock` `send_input` fallback while the guest Kosm-Input driver is
//! not yet armed (pre-OS UEFI, WinPE, OOBE, and pre-`0.4.0` Windows guests).
//!
//! When attached and guest-ready, events are written directly into shared memory using a lock-free
//! SPSC ring with Dekker wake suppression and zero per-event allocations. A background thread
//! attaches the ring, refreshes liveness, and flushes coalesced fallback batches without ever
//! blocking the window.

mod fallback;

use crate::input::{Button, Pointer};
use crate::input_ring::{
    self, InputRingWriter, KOSM_INPUT_WHEEL_HORIZONTAL, KOSM_INPUT_WHEEL_VERTICAL, RingEvent,
};
use crate::scroll::Notches;
use fallback::{ControlClient, FallbackEvent, SharedFallback, control_socket_for, flush_fallback};
use std::io;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// How long to wait between tries to attach the shared-memory ring when unattached.
const ATTACH_RETRY: Duration = Duration::from_millis(100);
/// How often to check ring liveness while attached (guest readiness is probed directly on sends).
const ALIVE_CHECK: Duration = Duration::from_secs(1);
/// How long control sockets have to greet us and answer a handshake.
pub(crate) const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);
/// How long one control command may take to write before the socket is given up on.
pub(crate) const WRITE_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Debug, PartialEq, Eq)]
enum Message {
    PointWith(Pointer),
    Flush,
    DisconnectFallback,
    Close,
}

struct SharedRing {
    active: AtomicBool,
    guest_ready: AtomicBool,
    has_mouse: AtomicBool,
    wanted_pointer: AtomicU8,
    writer: Mutex<Option<InputRingWriter>>,
}

impl SharedRing {
    fn new() -> Self {
        Self {
            active: AtomicBool::new(false),
            guest_ready: AtomicBool::new(false),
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

    fn try_attach(&self, ring_path: &Path) -> (bool, bool) {
        let Ok(mut writer) = InputRingWriter::open(ring_path) else {
            return (false, false);
        };
        let mouse = writer.has_mouse();
        let ready = writer.guest_ready();
        let wanted = self.wanted();
        if ready && wanted != Pointer::default() {
            let _ = writer.try_push_batch_if_ready(&[RingEvent::pointer_target(wanted == Pointer::Mouse)]);
        }
        let mut guard = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(writer);
        self.has_mouse.store(mouse, Ordering::Release);
        self.guest_ready.store(ready, Ordering::Release);
        self.active.store(true, Ordering::Release);
        (true, ready)
    }

    fn refresh_or_detach(&self) -> (bool, bool) {
        let mut guard = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        let Some(writer) = guard.as_mut() else {
            self.active.store(false, Ordering::Release);
            self.guest_ready.store(false, Ordering::Release);
            self.has_mouse.store(false, Ordering::Release);
            return (false, false);
        };
        if !writer.is_alive() {
            *guard = None;
            self.active.store(false, Ordering::Release);
            self.guest_ready.store(false, Ordering::Release);
            self.has_mouse.store(false, Ordering::Release);
            return (false, false);
        }
        let was_ready = self.guest_ready.load(Ordering::Acquire);
        let ready = writer.guest_ready();
        if ready && !was_ready {
            let wanted = self.wanted();
            if wanted != Pointer::default() {
                let _ =
                    writer.try_push_batch_if_ready(&[RingEvent::pointer_target(wanted == Pointer::Mouse)]);
            }
        }
        self.guest_ready.store(ready, Ordering::Release);
        self.has_mouse.store(writer.has_mouse(), Ordering::Release);
        (true, ready)
    }

    fn is_active_and_ready(&self) -> bool {
        if !self.active.load(Ordering::Acquire) {
            return false;
        }
        let guard = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        let Some(writer) = guard.as_ref() else {
            self.active.store(false, Ordering::Release);
            self.guest_ready.store(false, Ordering::Release);
            return false;
        };
        let ready = writer.guest_ready();
        self.guest_ready.store(ready, Ordering::Release);
        ready
    }

    /// Writes `events` directly to the shared-memory ring if attached, healthy, and guest-ready.
    /// Returns `(pushed, became_ready)`.
    fn try_push(&self, events: &[RingEvent]) -> (bool, bool) {
        if !self.active.load(Ordering::Acquire) {
            return (false, false);
        }
        let mut guard = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        let Some(writer) = guard.as_mut() else {
            self.active.store(false, Ordering::Release);
            self.guest_ready.store(false, Ordering::Release);
            return (false, false);
        };
        match writer.try_push_batch_if_ready(events) {
            Ok(Some(_)) => {
                let was_ready = self.guest_ready.swap(true, Ordering::AcqRel);
                (true, !was_ready)
            }
            Ok(None) => {
                self.guest_ready.store(false, Ordering::Release);
                (false, false)
            }
            Err(_) => {
                *guard = None;
                self.active.store(false, Ordering::Release);
                self.guest_ready.store(false, Ordering::Release);
                self.has_mouse.store(false, Ordering::Release);
                (false, false)
            }
        }
    }
}

/// The sending end. Dropping it stops the watcher thread, closes the fallback `vmm.sock`
/// connection (auto-releasing any held inputs there), and resets the pointer target to tablet.
pub struct Link {
    sender: Sender<Message>,
    ring: Arc<SharedRing>,
    fallback: Option<Arc<SharedFallback>>,
}

impl Link {
    pub fn open(path: PathBuf) -> Link {
        let ring_path = input_ring::ring_path_for_qmp(&path);
        Self::open_with_ring(path, ring_path)
    }

    pub fn open_with_ring(path: PathBuf, ring_path: Option<PathBuf>) -> Link {
        let (sender, receiver) = mpsc::channel();
        let ring = Arc::new(SharedRing::new());
        if let Some(rp) = ring_path.as_deref() {
            let _ = ring.try_attach(rp);
        }
        let control_path = control_socket_for(&path);
        let fallback = control_path.as_ref().map(|_| Arc::new(SharedFallback::new()));
        let on_thread_ring = ring.clone();
        let on_thread_fallback = fallback.clone();
        thread::Builder::new()
            .name("guesthouse-input".into())
            .spawn(move || {
                run(ring_path.as_deref(), control_path, &receiver, &on_thread_ring, on_thread_fallback)
            })
            .expect("a thread for the input ring");
        Link { sender, ring, fallback }
    }

    fn enqueue_fallback(&self, ev: FallbackEvent) {
        let Some(fb) = &self.fallback else {
            return;
        };
        let wake = fb.queue.lock().unwrap_or_else(|e| e.into_inner()).push(ev);
        if wake {
            let _ = self.sender.send(Message::Flush);
        }
    }

    fn enqueue_fallback_slice(&self, events: &[FallbackEvent]) {
        if events.is_empty() {
            return;
        }
        let Some(fb) = &self.fallback else {
            return;
        };
        let mut wake = false;
        {
            let mut guard = fb.queue.lock().unwrap_or_else(|e| e.into_inner());
            for &ev in events {
                wake |= guard.push(ev);
            }
        }
        if wake {
            let _ = self.sender.send(Message::Flush);
        }
    }

    fn try_push_ring(&self, events: &[RingEvent]) -> bool {
        let (pushed, became_ready) = self.ring.try_push(events);
        if became_ready {
            let wanted = self.ring.wanted();
            if wanted != Pointer::default() {
                let _ = self.ring.try_push(&[RingEvent::pointer_target(wanted == Pointer::Mouse)]);
            }
            let _ = self.sender.send(Message::DisconnectFallback);
        }
        pushed
    }

    /// True while input is travelling over the binary shared-memory ring (attached and guest-ready).
    pub fn using_ring(&self) -> bool {
        self.ring.active.load(Ordering::Acquire) && self.ring.guest_ready.load(Ordering::Acquire)
    }

    /// Sends an absolute tablet position `(x, y)` in `[0..32767]` via the binary ring, or
    /// queues a coalesced fallback update for `vmm.sock` `send_input`.
    pub fn send_abs(&self, x: u32, y: u32) {
        if self.try_push_ring(&[RingEvent::abs_xy(x, y)]) {
            return;
        }
        self.enqueue_fallback(FallbackEvent::Abs { x: x.min(32767) as i32, y: y.min(32767) as i32 });
    }

    /// Sends a relative mouse motion delta `(dx, dy)` via the binary ring or `vmm.sock` fallback.
    pub fn send_motion(&self, dx: i64, dy: i64) {
        if dx == 0 && dy == 0 {
            return;
        }
        let dx32 = dx.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
        let dy32 = dy.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
        if self.try_push_ring(&[RingEvent::rel_xy(dx32, dy32)]) {
            return;
        }
        self.enqueue_fallback(FallbackEvent::Rel { dx: dx32, dy: dy32 });
    }

    /// Sends a single button press/release via the binary ring or `vmm.sock` fallback.
    pub fn send_button(&self, button: Button, down: bool) {
        let code = button.ring_code();
        if self.try_push_ring(&[RingEvent::button(code, down, true)]) {
            return;
        }
        self.enqueue_fallback_slice(&[FallbackEvent::Button { code, down }, FallbackEvent::Sync]);
    }

    /// Sends scroll wheel notches via the binary ring or `vmm.sock` fallback.
    pub fn send_wheel(&self, notches: Notches) {
        if notches.up == 0 && notches.left == 0 {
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
        if self.try_push_ring(&batch[..n]) {
            return;
        }
        let mut fb = [FallbackEvent::Sync; 2];
        let mut fn_ = 0usize;
        if notches.up != 0 {
            fb[fn_] = FallbackEvent::Wheel { axis: KOSM_INPUT_WHEEL_VERTICAL, value: notches.up };
            fn_ += 1;
        }
        if notches.left != 0 {
            fb[fn_] = FallbackEvent::Wheel {
                axis: KOSM_INPUT_WHEEL_HORIZONTAL,
                value: notches.left.saturating_neg(),
            };
            fn_ += 1;
        }
        self.enqueue_fallback_slice(&fb[..fn_]);
    }

    /// Sends a single key press/release via the binary ring or `vmm.sock` fallback.
    pub fn send_key(&self, _qcode: &'static str, linux_code: u16, down: bool) {
        if self.try_push_ring(&[RingEvent::key(linux_code, down, true)]) {
            return;
        }
        if linux_code != 0 {
            self.enqueue_fallback(FallbackEvent::Key { code: linux_code, down });
        }
    }

    /// Sends a press+release tap (e.g. Caps Lock) via the binary ring or `vmm.sock` fallback.
    pub fn send_key_tap(&self, _qcode: &'static str, linux_code: u16) {
        if self
            .try_push_ring(&[RingEvent::key(linux_code, true, true), RingEvent::key(linux_code, false, true)])
        {
            return;
        }
        if linux_code != 0 {
            self.enqueue_fallback_slice(&[
                FallbackEvent::Key { code: linux_code, down: true },
                FallbackEvent::Key { code: linux_code, down: false },
                FallbackEvent::Sync,
            ]);
        }
    }

    /// Releases every held key and button in one batch via the binary ring or `vmm.sock` fallback.
    pub fn send_release_all(&self, keys: &[(&'static str, u16)], buttons: &[Button]) {
        if keys.is_empty() && buttons.is_empty() {
            return;
        }
        if self.ring.is_active_and_ready() {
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
            if self.try_push_ring(&batch) {
                return;
            }
        }
        let Some(fb) = &self.fallback else {
            return;
        };
        let mut wake = false;
        {
            let mut guard = fb.queue.lock().unwrap_or_else(|e| e.into_inner());
            for &(_, linux) in keys {
                if linux != 0 {
                    wake |= guard.push(FallbackEvent::Key { code: linux, down: false });
                }
            }
            for &b in buttons {
                wake |= guard.push(FallbackEvent::Button { code: b.ring_code(), down: false });
            }
            wake |= guard.push(FallbackEvent::Sync);
        }
        if wake {
            let _ = self.sender.send(Message::Flush);
        }
    }

    /// Whether the attached, guest-ready input ring reports a relative mouse beside the tablet.
    pub fn has_mouse(&self) -> bool {
        self.ring.active.load(Ordering::Acquire)
            && self.ring.guest_ready.load(Ordering::Acquire)
            && self.ring.has_mouse.load(Ordering::Acquire)
    }

    /// Which pointer buttons and the wheel go to from here on.
    pub fn point_with(&self, pointer: Pointer) {
        self.ring.wanted_pointer.store(SharedRing::pointer_to_u8(pointer), Ordering::Release);
        if self.try_push_ring(&[RingEvent::pointer_target(pointer == Pointer::Mouse)]) {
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

fn disconnect_fallback(fallback: Option<&SharedFallback>, control: Option<&mut ControlClient>) {
    if let Some(fb) = fallback {
        fb.clear();
    }
    if let Some(ctrl) = control {
        ctrl.disconnect(false);
    }
}

fn run(
    ring_path: Option<&Path>,
    control_path: Option<PathBuf>,
    receiver: &Receiver<Message>,
    ring: &SharedRing,
    fallback: Option<Arc<SharedFallback>>,
) {
    let mut control = control_path.map(ControlClient::new);
    let mut last_check = Instant::now();
    let (mut attached, mut ready) =
        (ring.active.load(Ordering::Acquire), ring.guest_ready.load(Ordering::Acquire));
    loop {
        let interval = if ring_path.is_none() {
            None
        } else if attached {
            Some(ALIVE_CHECK)
        } else {
            Some(ATTACH_RETRY)
        };
        let wait = interval.map(|d| d.saturating_sub(last_check.elapsed()));
        let msg = match wait {
            Some(d) => match receiver.recv_timeout(d) {
                Ok(m) => Some(m),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            },
            None => match receiver.recv() {
                Ok(m) => Some(m),
                Err(_) => return,
            },
        };
        match msg {
            Some(Message::Close) => return,
            Some(Message::DisconnectFallback) => {
                disconnect_fallback(fallback.as_deref(), control.as_mut());
            }
            Some(Message::PointWith(wanted)) => {
                if ring.is_active_and_ready() {
                    let _ = ring.try_push(&[RingEvent::pointer_target(wanted == Pointer::Mouse)]);
                }
            }
            Some(Message::Flush) => {
                if let (Some(fb), Some(ctrl)) = (fallback.as_deref(), control.as_mut()) {
                    flush_fallback(ring, fb, ctrl);
                }
                if let Some(rp) = ring_path
                    && last_check.elapsed() >= ATTACH_RETRY
                {
                    (attached, ready) = if ring.active.load(Ordering::Acquire) {
                        ring.refresh_or_detach()
                    } else {
                        ring.try_attach(rp)
                    };
                    if ready {
                        disconnect_fallback(fallback.as_deref(), control.as_mut());
                    }
                    last_check = Instant::now();
                }
            }
            None => {
                if let Some(rp) = ring_path {
                    (attached, ready) = if ring.active.load(Ordering::Acquire) {
                        ring.refresh_or_detach()
                    } else {
                        ring.try_attach(rp)
                    };
                    if ready {
                        disconnect_fallback(fallback.as_deref(), control.as_mut());
                    }
                    last_check = Instant::now();
                }
            }
        }
        let _ = ready;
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
    fn fallback_queue_coalesces_abs_and_caps_batches_at_rpc_limit() {
        let fb = SharedFallback::new();
        {
            let mut q = fb.queue.lock().unwrap();
            assert!(q.push(FallbackEvent::Abs { x: 1, y: 2 }));
            assert!(!q.push(FallbackEvent::Abs { x: 3, y: 4 }));
            assert!(!q.push(FallbackEvent::Button { code: 0, down: true }));
            assert!(!q.push(FallbackEvent::Sync));
            assert!(!q.push(FallbackEvent::Abs { x: 5, y: 6 }));
            assert!(!q.push(FallbackEvent::Abs { x: 7, y: 8 }));
        }
        let mut batch = Vec::new();
        fb.drain_batch(&mut batch);
        assert_eq!(
            batch,
            vec![
                FallbackEvent::Abs { x: 3, y: 4 },
                FallbackEvent::Button { code: 0, down: true },
                FallbackEvent::Sync,
                FallbackEvent::Abs { x: 7, y: 8 },
                FallbackEvent::Sync,
            ]
        );

        // Verify batches stay <= MAX_INPUT_EVENTS_PER_RPC (128) including trailing Sync.
        {
            let mut q = fb.queue.lock().unwrap();
            for code in 1..=140u16 {
                q.push(FallbackEvent::Key { code, down: true });
            }
        }
        fb.drain_batch(&mut batch);
        assert_eq!(batch.len(), fallback::MAX_INPUT_EVENTS_PER_RPC);
        assert_eq!(batch.last(), Some(&FallbackEvent::Sync));
        fb.drain_batch(&mut batch);
        assert_eq!(batch.len(), 14);
        assert_eq!(batch.last(), Some(&FallbackEvent::Sync));

        // Discrete events shed older motion/wheel events past soft cap and obey hard ceiling.
        {
            let mut q = fb.queue.lock().unwrap();
            for i in 0..fallback::MAX_QUEUED_FALLBACK {
                q.push(FallbackEvent::Wheel { axis: 0, value: i as i32 });
            }
            assert_eq!(q.len(), fallback::MAX_QUEUED_FALLBACK);
            // Extra wheel events are dropped at soft cap.
            assert!(!q.push(FallbackEvent::Wheel { axis: 0, value: 999 }));
            // Key pushes shed a wheel event instead of growing immediately past soft cap.
            q.push(FallbackEvent::Key { code: 30, down: true });
            assert_eq!(q.len(), fallback::MAX_QUEUED_FALLBACK);
            // Even pure key floods stop at HARD_QUEUED_FALLBACK.
            for _ in 0..fallback::HARD_QUEUED_FALLBACK + 50 {
                q.push(FallbackEvent::Key { code: 30, down: false });
            }
            assert_eq!(q.len(), fallback::HARD_QUEUED_FALLBACK);
        }
    }

    #[test]
    fn kosm_bus_unarmed_routes_to_vmm_sock_then_switches_to_shm_when_armed() {
        use crate::input_ring::test_support::FakeKosmInputServer;
        use crate::input_ring::{KOSM_BUS_INPUT_SHM_FILE, KOSM_IRQ_ALWAYS, KOSM_IRQ_ARMED};
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;

        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("input.sock");
        let shm_path = dir.path().join(KOSM_BUS_INPUT_SHM_FILE);
        let vmm_path = dir.path().join(crate::vmm::NATIVE_CONTROL_SOCKET);

        let server = FakeKosmInputServer::create(
            shm_path,
            input_ring::KOSM_BUS_INPUT_DEFAULT_CAPACITY,
            KOSM_INPUT_CAP_MOUSE | KOSM_INPUT_CAP_TABLET | KOSM_INPUT_CAP_KBD,
        )
        .unwrap();
        server.header().irq_state.store(KOSM_IRQ_ALWAYS, Ordering::Release);

        let listener = UnixListener::bind(&vmm_path).unwrap();
        let (tx_reqs, rx_reqs) = mpsc::channel::<serde_json::Value>();
        let (tx_eof, rx_eof) = mpsc::channel::<()>();
        let server_thread = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut writer = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap() > 0 {
                let req: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
                let _ = tx_reqs.send(req);
                writer.write_all(b"{\"ok\":true}\n").unwrap();
                writer.flush().unwrap();
                line.clear();
            }
            let _ = tx_eof.send(());
        });

        let link = Link::open(sock_path);
        assert!(!link.using_ring());
        assert!(!link.has_mouse());

        link.send_abs(100, 200);
        link.send_abs(16384, 8192);
        link.send_button(Button::Middle, true);
        link.send_button(Button::Right, false);
        link.send_wheel(Notches { up: 2, left: 1 });
        link.send_key("a", 30, true);
        link.send_release_all(&[("a", 30)], &[Button::Middle]);

        let mut received = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !received
            .iter()
            .any(|ev: &serde_json::Value| ev["kind"] == "btn" && ev["down"] == false && ev["code"] == 1)
            && Instant::now() < deadline
        {
            if let Ok(req) = rx_reqs.recv_timeout(Duration::from_millis(50)) {
                assert_eq!(req["op"], "send_input");
                let arr = req["events"].as_array().unwrap();
                assert!(arr.len() <= fallback::MAX_INPUT_EVENTS_PER_RPC);
                received.extend(arr.iter().cloned());
            }
        }
        assert!(received.iter().any(|ev| ev["kind"] == "key" && ev["code"] == 30 && ev["down"] == true));
        assert!(received.iter().any(|ev| ev["kind"] == "abs" && ev["x"] == 16384 && ev["y"] == 8192));
        assert!(received.iter().any(|ev| ev["kind"] == "btn" && ev["code"] == 1 && ev["down"] == true));
        assert!(received.iter().any(|ev| ev["kind"] == "btn" && ev["code"] == 2 && ev["down"] == false));
        assert!(received.iter().any(|ev| ev["kind"] == "wheel" && ev["code"] == 0 && ev["value"] == 2));
        assert!(received.iter().any(|ev| ev["kind"] == "wheel" && ev["code"] == 1 && ev["value"] == -1));
        assert!(received.iter().any(|ev| ev["kind"] == "key" && ev["code"] == 30 && ev["down"] == false));
        assert!(received.iter().any(|ev| ev["kind"] == "sync"));
        assert_eq!(server.header().head.load(Ordering::Acquire), 0);

        // Once the guest driver arms irq_state, events immediately go to kosm-input.shm with no
        // further vmm.sock traffic, and the fallback vmm.sock connection closes promptly.
        server.header().irq_state.store(KOSM_IRQ_ARMED, Ordering::Release);
        link.send_abs(1000, 2000);
        link.send_key("b", 48, true);
        link.send_button(Button::Right, true);
        assert!(link.using_ring());
        assert!(link.has_mouse());

        let shm_evs = server.drain();
        let kinds: Vec<u8> = shm_evs.iter().map(|e| e.kind).collect();
        assert_eq!(kinds, vec![KIND_ABS_XY, KIND_KEY, KIND_BTN]);
        assert_eq!((shm_evs[0].code, shm_evs[0].value), (1000, 2000));
        assert_eq!((shm_evs[1].code, shm_evs[1].value), (48, 1));
        assert_eq!((shm_evs[2].code, shm_evs[2].value), (input_ring::BTN_RIGHT, 1));
        assert!(
            rx_eof.recv_timeout(Duration::from_secs(1)).is_ok(),
            "fallback vmm.sock must disconnect promptly after kosm-input.shm handoff"
        );
        assert!(rx_reqs.recv_timeout(Duration::from_millis(100)).is_err());

        drop(link);
        server_thread.join().unwrap();
    }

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
