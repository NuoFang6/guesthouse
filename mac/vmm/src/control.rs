// SPDX-License-Identifier: GPL-2.0-or-later
//! Quiescent `<run_dir>/vmm.sock` Unix-domain JSON-RPC control server (`kqueue` with
//! `timeout = NULL` -> 0 idle wakeups/s), matching `mac/host/src/vmm/native.rs` wire schema.

use std::io::{self, BufRead, BufReader, ErrorKind, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde_json::{Value, json};

use crate::traits::VmControlTarget;

/// Maximum length of one incoming JSON-RPC request line (1 MiB).
const MAX_REQUEST_BYTES: usize = 1 << 20;
/// Read/write timeout applied to each accepted control client connection.
const CLIENT_IO_TIMEOUT: Duration = Duration::from_secs(5);

/// Running `<run_dir>/vmm.sock` JSON-RPC control server.
///
/// Stops its `kqueue` thread and unlinks the socket file cleanly on [`Drop`] or [`Self::shutdown`].
pub struct ControlServer {
    socket_path: PathBuf,
    stop: Arc<AtomicBool>,
    wake_write: OwnedFd,
    thread: Option<JoinHandle<()>>,
}

impl ControlServer {
    /// Bind `socket_path` (removing any stale socket first) and spawn the quiescent `kqueue` server thread.
    pub fn start(socket_path: PathBuf, target: Arc<dyn VmControlTarget>) -> io::Result<Self> {
        if let Some(parent) = socket_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let _ = std::fs::remove_file(&socket_path);

        let listener = UnixListener::bind(&socket_path)?;
        listener.set_nonblocking(true)?;

        let mut pipe_fds = [0 as libc::c_int; 2];
        // SAFETY: `pipe_fds` is a valid 2-element array.
        if unsafe { libc::pipe(pipe_fds.as_mut_ptr()) } != 0 {
            let err = io::Error::last_os_error();
            let _ = std::fs::remove_file(&socket_path);
            return Err(err);
        }
        // SAFETY: both descriptors were returned by `pipe()`.
        let wake_read = unsafe { OwnedFd::from_raw_fd(pipe_fds[0]) };
        let wake_write = unsafe { OwnedFd::from_raw_fd(pipe_fds[1]) };
        for fd in [wake_read.as_raw_fd(), wake_write.as_raw_fd()] {
            unsafe {
                let flags = libc::fcntl(fd, libc::F_GETFL);
                libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
                libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            }
        }

        // SAFETY: `kqueue()` creates a new kernel event queue descriptor.
        let kq_raw = unsafe { libc::kqueue() };
        if kq_raw < 0 {
            let err = io::Error::last_os_error();
            let _ = std::fs::remove_file(&socket_path);
            return Err(err);
        }
        // SAFETY: `kq_raw` is a newly created kqueue fd.
        let kq = unsafe { OwnedFd::from_raw_fd(kq_raw) };
        unsafe {
            libc::fcntl(kq.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC);
        }

        let reg = [
            libc::kevent {
                ident: listener.as_raw_fd() as usize,
                filter: libc::EVFILT_READ,
                flags: libc::EV_ADD,
                fflags: 0,
                data: 0,
                udata: core::ptr::null_mut(),
            },
            libc::kevent {
                ident: wake_read.as_raw_fd() as usize,
                filter: libc::EVFILT_READ,
                flags: libc::EV_ADD,
                fflags: 0,
                data: 0,
                udata: core::ptr::null_mut(),
            },
        ];
        // SAFETY: `reg` contains 2 initialized `kevent` registrations.
        if unsafe {
            libc::kevent(
                kq.as_raw_fd(),
                reg.as_ptr(),
                reg.len() as libc::c_int,
                core::ptr::null_mut(),
                0,
                core::ptr::null(),
            )
        } < 0
        {
            let err = io::Error::last_os_error();
            let _ = std::fs::remove_file(&socket_path);
            return Err(err);
        }

        let stop = Arc::new(AtomicBool::new(false));
        let stop_t = Arc::clone(&stop);

        let handle = thread::Builder::new()
            .name("vmm-control".into())
            .spawn(move || {
                control_loop(kq, listener, wake_read, stop_t, target);
            })?;

        Ok(Self { socket_path, stop, wake_write, thread: Some(handle) })
    }

    /// Path of the bound Unix control socket.
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Stop the control server thread and unlink the Unix socket file.
    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Release);
        let one = [1u8; 1];
        // SAFETY: non-blocking write to owned wake pipe end.
        let _ = unsafe { libc::write(self.wake_write.as_raw_fd(), one.as_ptr().cast(), 1) };
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

impl Drop for ControlServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn control_loop(
    kq: OwnedFd,
    listener: UnixListener,
    wake_read: OwnedFd,
    stop: Arc<AtomicBool>,
    target: Arc<dyn VmControlTarget>,
) {
    let mut events = [libc::kevent {
        ident: 0,
        filter: 0,
        flags: 0,
        fflags: 0,
        data: 0,
        udata: core::ptr::null_mut(),
    }; 16];

    while !stop.load(Ordering::Acquire) {
        // Sleep with `timeout = NULL` -> 0 idle wakeups/s!
        // SAFETY: `events` is valid writable memory; NULL timeout blocks until an event arrives.
        let n = unsafe {
            libc::kevent(
                kq.as_raw_fd(),
                core::ptr::null(),
                0,
                events.as_mut_ptr(),
                events.len() as libc::c_int,
                core::ptr::null(),
            )
        };
        if n < 0 {
            if io::Error::last_os_error().kind() == ErrorKind::Interrupted {
                continue;
            }
            break;
        }

        let mut woke = false;
        for ev in &events[..n as usize] {
            if ev.ident == wake_read.as_raw_fd() as usize {
                woke = true;
            }
        }
        if woke {
            let mut drain = [0u8; 64];
            // SAFETY: non-blocking drain of wake pipe.
            while unsafe { libc::read(wake_read.as_raw_fd(), drain.as_mut_ptr().cast(), drain.len()) } > 0 {}
        }
        if stop.load(Ordering::Acquire) {
            break;
        }

        // Accept and handle all queued client connections.
        loop {
            match listener.accept() {
                Ok((stream, _)) => {
                    handle_client(stream, target.as_ref());
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }
    }
}

fn read_capped_line<R: BufRead>(reader: &mut R, max_bytes: usize) -> io::Result<Option<String>> {
    let mut buf = Vec::new();
    loop {
        let avail = reader.fill_buf()?;
        if avail.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            break;
        }
        if let Some(nl) = avail.iter().position(|&b| b == b'\n') {
            let take = nl + 1;
            if buf.len().saturating_add(take) > max_bytes {
                reader.consume(take);
                return Err(io::Error::new(
                    ErrorKind::InvalidData,
                    "request exceeds maximum line length",
                ));
            }
            buf.extend_from_slice(&avail[..take]);
            reader.consume(take);
            break;
        }
        let n = avail.len();
        if buf.len().saturating_add(n) > max_bytes {
            reader.consume(n);
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                "request exceeds maximum line length",
            ));
        }
        buf.extend_from_slice(avail);
        reader.consume(n);
    }
    String::from_utf8(buf).map(Some).map_err(|e| io::Error::new(ErrorKind::InvalidData, e))
}

fn handle_client(mut stream: UnixStream, target: &dyn VmControlTarget) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(CLIENT_IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(CLIENT_IO_TIMEOUT));

    let Ok(read_clone) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(read_clone);

    loop {
        let line = match read_capped_line(&mut reader, MAX_REQUEST_BYTES) {
            Ok(Some(line)) => line,
            Ok(None) => break,
            Err(err) if err.kind() == ErrorKind::InvalidData => {
                let _ = writeln!(stream, r#"{{"ok":false,"error":"{err}"}}"#);
                let _ = stream.flush();
                break;
            }
            Err(_) => break,
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let (reply, is_quit) = match serde_json::from_str::<Value>(trimmed) {
            Ok(req) => dispatch_rpc(&req, target),
            Err(err) => (json!({"ok": false, "error": format!("invalid json: {err}")}), false),
        };
        let _ = writeln!(stream, "{reply}");
        let _ = stream.flush();

        if is_quit {
            target.quit();
            break;
        }
    }
}

/// Dispatch one parsed JSON-RPC object against `target`. Returns `(reply_json, invoke_quit_after_reply)`.
pub fn dispatch_rpc(req: &Value, target: &dyn VmControlTarget) -> (Value, bool) {
    let Some(op) = req["op"].as_str() else {
        return (json!({"ok": false, "error": "missing 'op' field"}), false);
    };
    match op {
        "status" => {
            let st = target.status();
            let mut reply = st.to_rpc_json();
            reply["cpus"] = json!(st.total_vcpus);
            reply["tso"] = json!(target.tso_enabled());
            (reply, false)
        }
        "stop" => match target.stop() {
            Ok(()) => (json!({"ok": true}), false),
            Err(err) => (json!({"ok": false, "error": err}), false),
        },
        "cont" => match target.cont() {
            Ok(()) => (json!({"ok": true}), false),
            Err(err) => (json!({"ok": false, "error": err}), false),
        },
        "powerdown" => match target.powerdown() {
            Ok(()) => (json!({"ok": true}), false),
            Err(err) => (json!({"ok": false, "error": err}), false),
        },
        "reset" => match target.reset() {
            Ok(()) => (json!({"ok": true}), false),
            Err(err) => (json!({"ok": false, "error": err}), false),
        },
        "quit" => (json!({"ok": true}), true),
        "send_key" => match req["qcode"].as_str() {
            Some(qcode) => match target.send_key(qcode) {
                Ok(()) => (json!({"ok": true}), false),
                Err(err) => (json!({"ok": false, "error": err}), false),
            },
            None => (json!({"ok": false, "error": "missing 'qcode' field"}), false),
        },
        "blockstats" => (target.block_stats().to_rpc_json(), false),
        "audio_mixer" => {
            let desired = match (req.get("level"), req.get("muted")) {
                (Some(lv), Some(mu)) => match (lv.as_u64().and_then(|v| u8::try_from(v).ok()), mu.as_bool()) {
                    (Some(l), Some(m)) => Some((l, m)),
                    _ => return (json!({"ok": false, "error": "invalid level or muted value"}), false),
                },
                (None, None) => None,
                _ => return (json!({"ok": false, "error": "audio_mixer requires both level and muted"}), false),
            };
            match target.audio_mixer(desired) {
                Ok((level, muted)) => (json!({"ok": true, "level": level, "muted": muted}), false),
                Err(err) => (json!({"ok": false, "error": err}), false),
            }
        }
        "accel_stats" => (target.accel_stats().to_rpc_json(), false),
        "disc_change" => {
            let path = req["path"].as_str();
            let force = req["force"].as_bool().unwrap_or(false);
            match target.change_disc(path, force) {
                Ok(()) => (json!({"ok": true}), false),
                Err(err) => (json!({"ok": false, "error": err}), false),
            }
        }
        "disc_eject" => match target.eject_disc() {
            Ok(()) => (json!({"ok": true}), false),
            Err(err) => (json!({"ok": false, "error": err}), false),
        },
        other => (json!({"ok": false, "error": format!("unknown op: {other}")}), false),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use std::sync::atomic::AtomicUsize;

    use super::*;
    use crate::traits::{AccelStats, BlockStats, VcpuAccelStats, VcpuExitCounts, VmStatus};

    struct FakeTarget {
        running: Mutex<bool>,
        powerdown_called: AtomicBool,
        quit_called: AtomicBool,
        mixer: Mutex<(u8, bool)>,
        accel_stats_calls: AtomicUsize,
    }

    impl FakeTarget {
        fn new() -> Self {
            Self {
                running: Mutex::new(true),
                powerdown_called: AtomicBool::new(false),
                quit_called: AtomicBool::new(false),
                mixer: Mutex::new((85, false)),
                accel_stats_calls: AtomicUsize::new(0),
            }
        }
    }

    impl VmControlTarget for FakeTarget {
        fn status(&self) -> VmStatus {
            let running = *self.running.lock().unwrap();
            VmStatus {
                running,
                paused: !running,
                online_vcpus: 4,
                total_vcpus: 4,
                exit_reason: None,
            }
        }

        fn stop(&self) -> Result<(), String> {
            *self.running.lock().unwrap() = false;
            Ok(())
        }

        fn cont(&self) -> Result<(), String> {
            *self.running.lock().unwrap() = true;
            Ok(())
        }

        fn powerdown(&self) -> Result<(), String> {
            self.powerdown_called.store(true, Ordering::Release);
            Ok(())
        }

        fn reset(&self) -> Result<(), String> {
            Ok(())
        }

        fn quit(&self) {
            self.quit_called.store(true, Ordering::Release);
        }

        fn send_key(&self, _qcode: &str) -> Result<(), String> {
            Ok(())
        }

        fn block_stats(&self) -> BlockStats {
            BlockStats { hd_wr_bytes: 99_000, hd_rd_bytes: 44_000, cd_rd_bytes: 0 }
        }

        fn audio_mixer(&self, desired: Option<(u8, bool)>) -> Result<(u8, bool), String> {
            let mut g = self.mixer.lock().unwrap();
            if let Some(d) = desired {
                *g = d;
            }
            Ok(*g)
        }

        fn accel_stats(&self) -> AccelStats {
            self.accel_stats_calls.fetch_add(1, Ordering::Relaxed);
            AccelStats {
                tso_enabled: true,
                online_vcpus: 4,
                total_vcpus: 4,
                wfi_time_ns: 1_234_567,
                psci_suspend_count: 17,
                vcpus: vec![VcpuAccelStats {
                    vcpu_index: 0,
                    online: true,
                    exec_time_ns: 5_000_000,
                    wfi_time_ns: 1_234_567,
                    thread_cpu_ns: 6_000_000,
                    psci_suspend_count: 17,
                    tso_enabled: true,
                    cntv_ctl_el0: 0,
                    cntp_ctl_el0: 0,
                    exits: VcpuExitCounts::default(),
                }],
            }
        }

        fn tso_enabled(&self) -> bool {
            true
        }
    }

    fn rpc(sock: &Path, req: Value) -> Value {
        let mut s = UnixStream::connect(sock).unwrap();
        writeln!(s, "{req}").unwrap();
        s.flush().unwrap();
        let mut reader = BufReader::new(s);
        let line = read_capped_line(&mut reader, MAX_REQUEST_BYTES).unwrap().unwrap();
        serde_json::from_str(&line).unwrap()
    }

    #[test]
    fn control_server_handles_full_native_control_rpc_over_unix_socket() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let sock = dir.path().join("vmm.sock");
        let target = Arc::new(FakeTarget::new());
        let mut server = ControlServer::start(sock.clone(), target.clone()).unwrap();

        let st = rpc(&sock, json!({"op": "status"}));
        assert_eq!(st["ok"], true);
        assert_eq!(st["running"], true);
        assert_eq!(st["cpus"], 4);
        assert_eq!(st["tso"], true);
        assert_eq!(
            target.accel_stats_calls.load(Ordering::Relaxed),
            0,
            "status RPC must use lock-free tso_enabled() without invoking accel_stats()"
        );

        assert_eq!(rpc(&sock, json!({"op": "stop"}))["ok"], true);
        assert_eq!(rpc(&sock, json!({"op": "status"}))["running"], false);

        assert_eq!(rpc(&sock, json!({"op": "cont"}))["ok"], true);
        assert_eq!(rpc(&sock, json!({"op": "status"}))["running"], true);

        let bs = rpc(&sock, json!({"op": "blockstats"}));
        assert_eq!(bs["ok"], true);
        assert_eq!(bs["hd_wr_bytes"], 99_000);
        assert_eq!(bs["hd_rd_bytes"], 44_000);
        assert_eq!(bs["cd_rd_bytes"], 0);

        let acc = rpc(&sock, json!({"op": "accel_stats"}));
        assert_eq!(acc["ok"], true);
        assert_eq!(acc["tso_enabled"], true);
        assert_eq!(acc["psci_suspend_count"], 17);
        assert_eq!(acc["vcpus"][0]["wfi_time_ns"], 1_234_567);

        let mx = rpc(&sock, json!({"op": "audio_mixer", "level": 204, "muted": true}));
        assert_eq!(mx["ok"], true);
        assert_eq!(mx["level"], 204);
        assert_eq!(mx["muted"], true);

        assert_eq!(rpc(&sock, json!({"op": "send_key", "qcode": "spc"}))["ok"], true);

        assert_eq!(rpc(&sock, json!({"op": "powerdown"}))["ok"], true);
        assert!(target.powerdown_called.load(Ordering::Acquire));

        let disc = rpc(&sock, json!({"op": "disc_eject"}));
        assert_eq!(disc["ok"], false);

        assert_eq!(rpc(&sock, json!({"op": "quit"}))["ok"], true);
        // Wait briefly for server loop to invoke target.quit() right after flushing reply.
        let deadline = std::time::Instant::now() + Duration::from_secs(1);
        while !target.quit_called.load(Ordering::Acquire) {
            assert!(std::time::Instant::now() < deadline, "quit not delivered");
            thread::sleep(Duration::from_millis(2));
        }

        server.shutdown();
        assert!(!sock.exists());
    }
}
