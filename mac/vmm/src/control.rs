// SPDX-License-Identifier: GPL-2.0-or-later
//! Quiescent `<run_dir>/vmm.sock` Unix-domain JSON-RPC control server (`kqueue` with
//! `timeout = NULL` when idle -> 0 idle wakeups/s), supporting non-blocking multi-client
//! multiplexing, persistent input sessions with per-client held-key cleanup on disconnect,
//! `0600` socket permissions, `getpeereid()` peer-UID enforcement, and offloaded blocking
//! barrier RPCs (`stop`/`cont`) so slow operations never starve `status`/`quit`.

pub mod input;
mod scm;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{self, DirBuilder, Permissions};
use std::io::{self, ErrorKind, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use input::is_stateful_button;
pub use input::{MAX_INPUT_EVENTS_PER_RPC, parse_send_input_events, qcode_to_evdev};

use crate::traits::{VmControlTarget, VmmInputEvent};

/// Maximum length of one incoming JSON-RPC request line (64 KiB).
pub const MAX_REQUEST_BYTES: usize = 64 * 1024;
/// Maximum concurrent connected control clients.
pub const MAX_CLIENTS: usize = 16;
/// Idle timeout for non-persistent connected clients (or stalled partial lines).
const CLIENT_IDLE_TIMEOUT: Duration = Duration::from_secs(5);
/// Maximum queued outgoing bytes per client before disconnecting a stalled reader.
const MAX_WRITE_BUF_BYTES: usize = 256 * 1024;

struct OpRequest {
    client_id: u64,
    fd: RawFd,
    req: Value,
}

struct PendingReply {
    client_id: u64,
    fd: RawFd,
    bytes: Vec<u8>,
}

struct ClientConn {
    id: u64,
    stream: UnixStream,
    read_buf: Vec<u8>,
    pending_fd: Option<OwnedFd>,
    write_buf: VecDeque<u8>,
    last_activity: Instant,
    in_flight: bool,
    eof: bool,
    close_after_write: bool,
    quit_after_write: bool,
    want_write_event: bool,
    /// True once this client has issued a valid `send_input` RPC (e.g. `rmhost` / `mcp-screen`),
    /// allowing it to stay persistently connected with 0 idle wakeups while cleanly idle.
    persistent_input: bool,
    /// Linux evdev keycodes currently held down by this client (auto-released on disconnect).
    held_keys: BTreeSet<u16>,
    /// Canonical Kosm-Input button codes currently held down by this client (auto-released on disconnect).
    held_buttons: BTreeSet<u32>,
}

impl ClientConn {
    fn queue_json(&mut self, val: &Value) -> bool {
        let mut line = val.to_string();
        line.push('\n');
        self.queue_bytes(line.as_bytes())
    }

    fn queue_bytes(&mut self, data: &[u8]) -> bool {
        if self.write_buf.len().saturating_add(data.len()) > MAX_WRITE_BUF_BYTES {
            return false;
        }
        self.write_buf.extend(data);
        true
    }

    fn is_idle_exempt(&self) -> bool {
        self.in_flight || (self.persistent_input && self.read_buf.is_empty() && self.write_buf.is_empty())
    }

    fn update_held(&mut self, events: &[VmmInputEvent]) {
        for &ev in events {
            match ev {
                VmmInputEvent::Key { code, down: true } => {
                    self.held_keys.insert(code);
                }
                VmmInputEvent::Key { code, down: false } => {
                    self.held_keys.remove(&code);
                }
                VmmInputEvent::Button { code, down: true } if is_stateful_button(code) => {
                    self.held_buttons.insert(code);
                }
                VmmInputEvent::Button { code, down: false } => {
                    self.held_buttons.remove(&code);
                }
                _ => {}
            }
        }
    }

    fn release_held(&mut self, target: &dyn VmControlTarget) {
        if self.held_keys.is_empty() && self.held_buttons.is_empty() {
            return;
        }
        let mut release = Vec::with_capacity(self.held_keys.len() + self.held_buttons.len() + 1);
        for code in std::mem::take(&mut self.held_keys) {
            release.push(VmmInputEvent::Key { code, down: false });
        }
        for code in std::mem::take(&mut self.held_buttons) {
            release.push(VmmInputEvent::Button { code, down: false });
        }
        release.push(VmmInputEvent::Sync);
        let _ = target.send_input(&release);
    }
}

/// Running `<run_dir>/vmm.sock` JSON-RPC control server.
///
/// Stops its `kqueue` + blocking-op worker threads and unlinks the socket file cleanly on
/// [`Drop`] or [`Self::shutdown`].
pub struct ControlServer {
    socket_path: PathBuf,
    stop: Arc<AtomicBool>,
    wake_write: Arc<OwnedFd>,
    thread: Option<JoinHandle<()>>,
    op_thread: Option<JoinHandle<()>>,
}

impl ControlServer {
    /// Bind `socket_path` with owner-only `0600` permissions and spawn the quiescent
    /// non-blocking multi-client `kqueue` server thread.
    pub fn start(socket_path: PathBuf, target: Arc<dyn VmControlTarget>) -> io::Result<Self> {
        Self::start_with_idle_timeout(socket_path, target, CLIENT_IDLE_TIMEOUT)
    }

    pub(crate) fn start_with_idle_timeout(
        socket_path: PathBuf,
        target: Arc<dyn VmControlTarget>,
        idle_timeout: Duration,
    ) -> io::Result<Self> {
        if let Some(parent) = socket_path.parent()
            && !parent.as_os_str().is_empty()
            && !parent.exists()
        {
            DirBuilder::new().recursive(true).mode(0o700).create(parent)?;
        }

        let listener = bind_socket_0600(&socket_path)?;
        let (kq, wake_read, wake_write) = match setup_event_fds(&listener) {
            Ok(fds) => fds,
            Err(err) => {
                let _ = fs::remove_file(&socket_path);
                return Err(err);
            }
        };

        let stop = Arc::new(AtomicBool::new(false));
        let pending_replies = Arc::new(Mutex::new(Vec::<PendingReply>::new()));
        let (op_tx, op_rx) = mpsc::sync_channel::<OpRequest>(MAX_CLIENTS);

        let op_target = Arc::clone(&target);
        let op_replies = Arc::clone(&pending_replies);
        let op_wake = Arc::clone(&wake_write);
        let op_handle = thread::Builder::new()
            .name("vmm-control-op".into())
            .spawn(move || {
                while let Ok(item) = op_rx.recv() {
                    let (reply, _) = dispatch_rpc(&item.req, op_target.as_ref());
                    let mut bytes = reply.to_string().into_bytes();
                    bytes.push(b'\n');
                    op_replies.lock().unwrap_or_else(|e| e.into_inner()).push(PendingReply {
                        client_id: item.client_id,
                        fd: item.fd,
                        bytes,
                    });
                    wake_pipe(&op_wake);
                }
            })
            .inspect_err(|_| {
                let _ = fs::remove_file(&socket_path);
            })?;

        let stop_t = Arc::clone(&stop);
        let handle = match thread::Builder::new().name("vmm-control".into()).spawn(move || {
            control_loop(kq, listener, wake_read, stop_t, target, op_tx, pending_replies, idle_timeout);
        }) {
            Ok(h) => h,
            Err(err) => {
                // `op_tx` was dropped when spawn failed, so `op_handle` exits immediately.
                let _ = op_handle.join();
                let _ = fs::remove_file(&socket_path);
                return Err(err);
            }
        };

        Ok(Self { socket_path, stop, wake_write, thread: Some(handle), op_thread: Some(op_handle) })
    }

    /// Path of the bound Unix control socket.
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Stop the control server threads and unlink the Unix socket file.
    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Release);
        wake_pipe(&self.wake_write);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
        if let Some(h) = self.op_thread.take() {
            let _ = h.join();
        }
        let _ = fs::remove_file(&self.socket_path);
    }
}

impl Drop for ControlServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn setup_event_fds(listener: &UnixListener) -> io::Result<(OwnedFd, OwnedFd, Arc<OwnedFd>)> {
    listener.set_nonblocking(true)?;
    // SAFETY: `listener` is a live socket descriptor.
    unsafe {
        libc::fcntl(listener.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC);
    }

    let mut pipe_fds = [0 as libc::c_int; 2];
    // SAFETY: `pipe_fds` is a valid 2-element array.
    if unsafe { libc::pipe(pipe_fds.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: both descriptors were returned by `pipe()`.
    let wake_read = unsafe { OwnedFd::from_raw_fd(pipe_fds[0]) };
    let wake_write = Arc::new(unsafe { OwnedFd::from_raw_fd(pipe_fds[1]) });
    for fd in [wake_read.as_raw_fd(), wake_write.as_raw_fd()] {
        // SAFETY: setting O_NONBLOCK and FD_CLOEXEC on newly created pipe ends.
        unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFL);
            libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        }
    }

    // SAFETY: `kqueue()` creates a new kernel event queue descriptor.
    let kq_raw = unsafe { libc::kqueue() };
    if kq_raw < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `kq_raw` is a newly created kqueue fd.
    let kq = unsafe { OwnedFd::from_raw_fd(kq_raw) };
    // SAFETY: newly created kqueue fd.
    unsafe {
        libc::fcntl(kq.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC);
    }

    let reg = [
        kevent_entry(listener.as_raw_fd(), libc::EVFILT_READ, libc::EV_ADD),
        kevent_entry(wake_read.as_raw_fd(), libc::EVFILT_READ, libc::EV_ADD),
    ];
    // SAFETY: `reg` contains 2 initialized `kevent` registrations.
    if unsafe { libc::kevent(kq.as_raw_fd(), reg.as_ptr(), 2, core::ptr::null_mut(), 0, core::ptr::null()) }
        < 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok((kq, wake_read, wake_write))
}

fn bind_socket_0600(socket_path: &Path) -> io::Result<UnixListener> {
    // Prefer binding a short sibling temp path -> chmod 0600 -> atomic rename so `socket_path`
    // is never visible with permissive mode, while respecting macOS's 104-byte `sun_path` limit.
    let sibling_tmp = socket_path.parent().and_then(|parent| {
        let mut rnd = [0u8; 4];
        // SAFETY: 4-byte stack buffer <= 256 bytes for `getentropy(2)`.
        if unsafe { libc::getentropy(rnd.as_mut_ptr().cast(), rnd.len()) } != 0 {
            return None;
        }
        let candidate = parent.join(format!(".v{:08x}", u32::from_ne_bytes(rnd)));
        (candidate.as_os_str().len() <= 96).then_some(candidate)
    });

    let bind_target = sibling_tmp.as_deref().unwrap_or(socket_path);
    let _ = fs::remove_file(bind_target);
    let listener = UnixListener::bind(bind_target)?;
    if let Err(err) = fs::set_permissions(bind_target, Permissions::from_mode(0o600))
        .and_then(|()| sibling_tmp.as_ref().map_or(Ok(()), |tmp| fs::rename(tmp, socket_path)))
    {
        let _ = fs::remove_file(bind_target);
        return Err(err);
    }
    Ok(listener)
}

fn verify_peer_euid(fd: RawFd) -> io::Result<()> {
    let mut euid: libc::uid_t = 0;
    let mut egid: libc::gid_t = 0;
    // SAFETY: `fd` is a connected AF_UNIX stream socket; `euid`/`egid` are writable locals.
    if unsafe { libc::getpeereid(fd, &mut euid, &mut egid) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `geteuid` has no preconditions and never fails.
    let my_uid = unsafe { libc::geteuid() };
    if euid != my_uid {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            format!("peer uid {euid} does not match expected uid {my_uid}"),
        ));
    }
    Ok(())
}

fn configure_client_socket(stream: &UnixStream) -> io::Result<()> {
    stream.set_nonblocking(true)?;
    let fd = stream.as_raw_fd();
    // SAFETY: `fd` is an open accepted socket descriptor.
    unsafe {
        libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        #[cfg(target_os = "macos")]
        {
            let on: libc::c_int = 1;
            let _ = libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_NOSIGPIPE,
                (&raw const on).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            );
        }
    }
    Ok(())
}

#[inline]
fn kevent_entry(fd: RawFd, filter: i16, flags: u16) -> libc::kevent {
    libc::kevent { ident: fd as usize, filter, flags, fflags: 0, data: 0, udata: core::ptr::null_mut() }
}

fn kq_ctl(kq: RawFd, fd: RawFd, filter: i16, flags: u16) -> bool {
    let ev = kevent_entry(fd, filter, flags);
    // SAFETY: single initialized `kevent` registration.
    unsafe { libc::kevent(kq, &raw const ev, 1, core::ptr::null_mut(), 0, core::ptr::null()) >= 0 }
}

#[inline]
fn wake_pipe(fd: &OwnedFd) {
    let one = [1u8; 1];
    // SAFETY: non-blocking write of 1 byte to owned wake pipe end.
    let _ = unsafe { libc::write(fd.as_raw_fd(), one.as_ptr().cast(), 1) };
}

fn remove_client(clients: &mut BTreeMap<RawFd, ClientConn>, fd: RawFd, target: &dyn VmControlTarget) {
    if let Some(mut client) = clients.remove(&fd) {
        client.release_held(target);
    }
}

#[allow(clippy::too_many_arguments)]
fn control_loop(
    kq: OwnedFd,
    listener: UnixListener,
    wake_read: OwnedFd,
    stop: Arc<AtomicBool>,
    target: Arc<dyn VmControlTarget>,
    op_tx: mpsc::SyncSender<OpRequest>,
    pending_replies: Arc<Mutex<Vec<PendingReply>>>,
    idle_timeout: Duration,
) {
    let mut events = [kevent_entry(0, 0, 0); 32];
    let mut clients: BTreeMap<RawFd, ClientConn> = BTreeMap::new();
    let mut next_client_id = 1u64;

    while !stop.load(Ordering::Acquire) {
        reap_idle_clients(&mut clients, target.as_ref(), idle_timeout);
        let timeout_ts = next_idle_timeout(&clients, idle_timeout);
        let timeout_ptr = timeout_ts.as_ref().map_or(core::ptr::null(), |ts| ts as *const libc::timespec);

        // Sleep with `timeout = NULL` when no idle-tracked clients exist -> 0 idle wakeups/s!
        // SAFETY: `events` is valid writable memory; `timeout_ptr` is NULL or valid `timespec`.
        let n = unsafe {
            libc::kevent(
                kq.as_raw_fd(),
                core::ptr::null(),
                0,
                events.as_mut_ptr(),
                events.len() as libc::c_int,
                timeout_ptr,
            )
        };
        if n < 0 {
            if io::Error::last_os_error().kind() == ErrorKind::Interrupted {
                continue;
            }
            break;
        }

        let mut woke = false;
        let mut accept_ready = false;
        let mut readable_fds = Vec::new();
        let mut writable_fds = Vec::new();

        for ev in &events[..n as usize] {
            let ident = ev.ident as RawFd;
            if ident == wake_read.as_raw_fd() {
                woke = true;
            } else if ident == listener.as_raw_fd() {
                accept_ready = true;
            } else if ev.filter == libc::EVFILT_READ {
                readable_fds.push(ident);
            } else if ev.filter == libc::EVFILT_WRITE {
                writable_fds.push(ident);
            }
        }

        if woke {
            let mut drain = [0u8; 64];
            // SAFETY: non-blocking drain of wake pipe.
            while unsafe { libc::read(wake_read.as_raw_fd(), drain.as_mut_ptr().cast(), drain.len()) } > 0 {}
            if stop.load(Ordering::Acquire) {
                break;
            }
            deliver_pending_replies(kq.as_raw_fd(), &mut clients, &pending_replies, target.as_ref(), &op_tx);
        }

        if accept_ready {
            accept_new_clients(
                kq.as_raw_fd(),
                &listener,
                &mut clients,
                &mut next_client_id,
                target.as_ref(),
                idle_timeout,
            );
        }

        for fd in readable_fds {
            handle_client_read(kq.as_raw_fd(), fd, &mut clients, target.as_ref(), &op_tx);
        }

        for fd in writable_fds {
            flush_client_writes(kq.as_raw_fd(), fd, &mut clients, target.as_ref());
        }
    }

    for mut client in clients.into_values() {
        client.release_held(target.as_ref());
    }
}

fn reap_idle_clients(
    clients: &mut BTreeMap<RawFd, ClientConn>,
    target: &dyn VmControlTarget,
    idle_timeout: Duration,
) {
    let now = Instant::now();
    let expired: Vec<RawFd> = clients
        .iter()
        .filter(|(_, c)| !c.is_idle_exempt() && now.duration_since(c.last_activity) >= idle_timeout)
        .map(|(&fd, _)| fd)
        .collect();
    for fd in expired {
        remove_client(clients, fd, target);
    }
}

fn next_idle_timeout(
    clients: &BTreeMap<RawFd, ClientConn>,
    idle_timeout: Duration,
) -> Option<libc::timespec> {
    let now = Instant::now();
    let mut min_rem: Option<Duration> = None;
    for c in clients.values() {
        if c.is_idle_exempt() {
            continue;
        }
        let rem =
            idle_timeout.saturating_sub(now.duration_since(c.last_activity)).max(Duration::from_millis(1));
        min_rem = Some(match min_rem {
            Some(cur) => cur.min(rem),
            None => rem,
        });
    }
    min_rem.map(|d| libc::timespec { tv_sec: d.as_secs() as libc::time_t, tv_nsec: d.subsec_nanos() as _ })
}

fn accept_new_clients(
    kq: RawFd,
    listener: &UnixListener,
    clients: &mut BTreeMap<RawFd, ClientConn>,
    next_client_id: &mut u64,
    target: &dyn VmControlTarget,
    idle_timeout: Duration,
) {
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                let fd = stream.as_raw_fd();
                if verify_peer_euid(fd).is_err() {
                    continue;
                }
                if clients.len() >= MAX_CLIENTS {
                    reap_idle_clients(clients, target, idle_timeout);
                    if clients.len() >= MAX_CLIENTS {
                        continue;
                    }
                }
                if configure_client_socket(&stream).is_err() {
                    continue;
                }
                if !kq_ctl(kq, fd, libc::EVFILT_READ, libc::EV_ADD) {
                    continue;
                }
                let id = *next_client_id;
                *next_client_id = next_client_id.wrapping_add(1);
                clients.insert(
                    fd,
                    ClientConn {
                        id,
                        stream,
                        read_buf: Vec::new(),
                        pending_fd: None,
                        write_buf: VecDeque::new(),
                        last_activity: Instant::now(),
                        in_flight: false,
                        eof: false,
                        close_after_write: false,
                        quit_after_write: false,
                        want_write_event: false,
                        persistent_input: false,
                        held_keys: BTreeSet::new(),
                        held_buttons: BTreeSet::new(),
                    },
                );
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => break,
            Err(_) => break,
        }
    }
}

fn deliver_pending_replies(
    kq: RawFd,
    clients: &mut BTreeMap<RawFd, ClientConn>,
    pending_replies: &Mutex<Vec<PendingReply>>,
    target: &dyn VmControlTarget,
    op_tx: &mpsc::SyncSender<OpRequest>,
) {
    let replies = std::mem::take(&mut *pending_replies.lock().unwrap_or_else(|e| e.into_inner()));
    for rep in replies {
        let mut should_remove = false;
        if let Some(client) = clients.get_mut(&rep.fd)
            && client.id == rep.client_id
        {
            client.in_flight = false;
            client.last_activity = Instant::now();
            if !client.queue_bytes(&rep.bytes) {
                should_remove = true;
            } else {
                process_buffered_lines(rep.fd, client, target, op_tx);
            }
        }
        if should_remove {
            remove_client(clients, rep.fd, target);
        } else {
            flush_client_writes(kq, rep.fd, clients, target);
        }
    }
}

fn handle_client_read(
    kq: RawFd,
    fd: RawFd,
    clients: &mut BTreeMap<RawFd, ClientConn>,
    target: &dyn VmControlTarget,
    op_tx: &mpsc::SyncSender<OpRequest>,
) {
    let mut should_remove = false;
    if let Some(client) = clients.get_mut(&fd) {
        if client.close_after_write {
            return;
        }
        let mut chunk = [0u8; 4096];
        loop {
            match scm::recv_with_fd(client.stream.as_raw_fd(), &mut chunk) {
                scm::RecvOutcome::Eof => {
                    client.eof = true;
                    break;
                }
                scm::RecvOutcome::Data { len, fd: attached_fd } => {
                    client.last_activity = Instant::now();
                    if let Some(new_fd) = attached_fd {
                        if client.pending_fd.is_some() {
                            client.pending_fd = None;
                            drop(new_fd);
                            let _ = client.queue_json(
                                &json!({"ok": false, "error": "multiple SCM_RIGHTS file descriptors are not allowed"}),
                            );
                            client.read_buf.clear();
                            client.close_after_write = true;
                            break;
                        }
                        client.pending_fd = Some(new_fd);
                    }
                    if !append_checked_input(client, &chunk[..len]) {
                        client.pending_fd = None;
                        break;
                    }
                    process_buffered_lines(fd, client, target, op_tx);
                    if client.close_after_write || client.in_flight {
                        break;
                    }
                }
                scm::RecvOutcome::ControlError(msg) => {
                    client.pending_fd = None;
                    let _ = client.queue_json(&json!({"ok": false, "error": msg}));
                    client.read_buf.clear();
                    client.close_after_write = true;
                    break;
                }
                scm::RecvOutcome::WouldBlock => break,
                scm::RecvOutcome::IoError => {
                    client.pending_fd = None;
                    should_remove = true;
                    break;
                }
            }
        }
        if !should_remove && client.eof {
            process_buffered_lines(fd, client, target, op_tx);
            client.pending_fd = None;
            if !client.in_flight && client.write_buf.is_empty() {
                should_remove = true;
            } else {
                client.close_after_write = true;
            }
        }
    }
    if should_remove {
        remove_client(clients, fd, target);
    } else {
        flush_client_writes(kq, fd, clients, target);
    }
}

/// Append incoming bytes while strictly capping total buffered unread input per client
/// (and any single JSON-RPC line) at [`MAX_REQUEST_BYTES`].
fn append_checked_input(client: &mut ClientConn, incoming: &[u8]) -> bool {
    if client.read_buf.len().saturating_add(incoming.len()) > MAX_REQUEST_BYTES {
        let _ = client.queue_json(&json!({"ok": false, "error": "request exceeds maximum line length"}));
        client.read_buf.clear();
        client.close_after_write = true;
        return false;
    }
    client.read_buf.extend_from_slice(incoming);
    true
}

fn process_buffered_lines(
    fd: RawFd,
    client: &mut ClientConn,
    target: &dyn VmControlTarget,
    op_tx: &mpsc::SyncSender<OpRequest>,
) {
    while !client.in_flight && !client.close_after_write {
        let line_bytes = if let Some(nl) = client.read_buf.iter().position(|&b| b == b'\n') {
            client.read_buf.drain(..=nl).collect::<Vec<u8>>()
        } else if client.eof && !client.read_buf.is_empty() {
            std::mem::take(&mut client.read_buf)
        } else {
            break;
        };

        let attached_fd = client.pending_fd.take();

        let line = match String::from_utf8(line_bytes) {
            Ok(s) => s,
            Err(err) => {
                drop(attached_fd);
                let _ = client.queue_json(&json!({"ok": false, "error": format!("invalid utf-8: {err}")}));
                client.close_after_write = true;
                break;
            }
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            drop(attached_fd);
            continue;
        }

        let req = match serde_json::from_str::<Value>(trimmed) {
            Ok(v) => v,
            Err(err) => {
                drop(attached_fd);
                let _ = client.queue_json(&json!({"ok": false, "error": format!("invalid json: {err}")}));
                continue;
            }
        };

        if matches!(req["op"].as_str(), Some("stop" | "cont")) {
            drop(attached_fd);
            match op_tx.try_send(OpRequest { client_id: client.id, fd, req }) {
                Ok(()) => {
                    client.in_flight = true;
                    break;
                }
                Err(_) => {
                    let _ = client.queue_json(&json!({"ok": false, "error": "control op queue busy"}));
                    continue;
                }
            }
        }

        if req["op"].as_str() == Some("send_input") {
            drop(attached_fd);
            let reply = match parse_send_input_events(&req) {
                Ok(events) => {
                    client.persistent_input = true;
                    if events.is_empty() {
                        json!({"ok": true})
                    } else {
                        match target.send_input(&events) {
                            Ok(()) => {
                                client.update_held(&events);
                                json!({"ok": true})
                            }
                            Err(err) => json!({"ok": false, "error": err}),
                        }
                    }
                }
                Err(err) => json!({"ok": false, "error": err}),
            };
            if !client.queue_json(&reply) {
                client.close_after_write = true;
                break;
            }
            continue;
        }

        let (reply, is_quit) = dispatch_rpc_with_fd(&req, attached_fd, target);
        if !client.queue_json(&reply) {
            client.close_after_write = true;
            break;
        }
        if is_quit {
            client.quit_after_write = true;
            client.close_after_write = true;
            break;
        }
    }
}

fn flush_client_writes(
    kq: RawFd,
    fd: RawFd,
    clients: &mut BTreeMap<RawFd, ClientConn>,
    target: &dyn VmControlTarget,
) {
    let mut remove = false;
    let mut invoke_quit = false;

    if let Some(client) = clients.get_mut(&fd) {
        while !client.write_buf.is_empty() {
            let (front, _) = client.write_buf.as_slices();
            match client.stream.write(front) {
                Ok(0) => {
                    remove = true;
                    break;
                }
                Ok(n) => {
                    client.write_buf.drain(..n);
                    client.last_activity = Instant::now();
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(_) => {
                    remove = true;
                    break;
                }
            }
        }

        if client.write_buf.is_empty() {
            if client.want_write_event {
                let _ = kq_ctl(kq, fd, libc::EVFILT_WRITE, libc::EV_DELETE);
                client.want_write_event = false;
            }
            if client.quit_after_write {
                client.quit_after_write = false;
                invoke_quit = true;
            }
            if client.close_after_write && !client.in_flight {
                remove = true;
            }
        } else if !remove && !client.want_write_event {
            if kq_ctl(kq, fd, libc::EVFILT_WRITE, libc::EV_ADD) {
                client.want_write_event = true;
            } else {
                remove = true;
            }
        }

        if remove && client.quit_after_write {
            invoke_quit = true;
        }
    }

    if remove {
        remove_client(clients, fd, target);
    }
    if invoke_quit {
        target.quit();
    }
}

fn ok_or_err(res: Result<(), String>) -> (Value, bool) {
    match res {
        Ok(()) => (json!({"ok": true}), false),
        Err(err) => (json!({"ok": false, "error": err}), false),
    }
}

/// Dispatch one parsed JSON-RPC object against `target`. Returns `(reply_json, invoke_quit_after_reply)`.
pub fn dispatch_rpc(req: &Value, target: &dyn VmControlTarget) -> (Value, bool) {
    dispatch_rpc_with_fd(req, None, target)
}

/// Dispatch one parsed JSON-RPC object with an optional accompanying `SCM_RIGHTS` descriptor.
///
/// Any unexpected FD attached to an RPC other than `disc_change` with `use_fd: true` is closed
/// immediately before executing the command.
pub fn dispatch_rpc_with_fd(
    req: &Value,
    attached_fd: Option<OwnedFd>,
    target: &dyn VmControlTarget,
) -> (Value, bool) {
    let Some(op) = req["op"].as_str() else {
        drop(attached_fd);
        return (json!({"ok": false, "error": "missing 'op' field"}), false);
    };
    if op == "disc_change" && req["use_fd"].as_bool() == Some(true) {
        let force = req["force"].as_bool().unwrap_or(false);
        return match attached_fd {
            Some(fd) => ok_or_err(target.change_disc_fd(fd, force).map_err(|e| e.to_string())),
            None => (
                json!({"ok": false, "error": "disc_change with use_fd=true requires an SCM_RIGHTS file descriptor"}),
                false,
            ),
        };
    }
    // Close any unexpected FD immediately on all non-FD-passing RPCs.
    drop(attached_fd);

    match op {
        "status" => {
            let st = target.status();
            let mut reply = st.to_rpc_json();
            reply["cpus"] = json!(st.total_vcpus);
            reply["tso"] = json!(target.tso_enabled());
            let (sandbox_state, sandbox_reasons) = target.sandbox_status();
            reply["sandbox"] = json!(sandbox_state);
            if !sandbox_reasons.is_empty() {
                reply["sandbox_reasons"] = json!(sandbox_reasons);
            }
            (reply, false)
        }
        "stop" => ok_or_err(target.stop()),
        "cont" => ok_or_err(target.cont()),
        "powerdown" => ok_or_err(target.powerdown()),
        "reset" => ok_or_err(target.reset()),
        "quit" => (json!({"ok": true}), true),
        "send_key" => match req["qcode"].as_str() {
            Some(qcode) => ok_or_err(target.send_key(qcode)),
            None => (json!({"ok": false, "error": "missing 'qcode' field"}), false),
        },
        "send_input" => match parse_send_input_events(req) {
            Ok(events) if events.is_empty() => (json!({"ok": true}), false),
            Ok(events) => ok_or_err(target.send_input(&events)),
            Err(err) => (json!({"ok": false, "error": err}), false),
        },
        "blockstats" => (target.block_stats().to_rpc_json(), false),
        "audio_mixer" => {
            let desired = match (req.get("level"), req.get("muted")) {
                (Some(lv), Some(mu)) => {
                    match (lv.as_u64().and_then(|v| u8::try_from(v).ok()), mu.as_bool()) {
                        (Some(l), Some(m)) => Some((l, m)),
                        _ => return (json!({"ok": false, "error": "invalid level or muted value"}), false),
                    }
                }
                (None, None) => None,
                _ => {
                    return (
                        json!({"ok": false, "error": "audio_mixer requires both level and muted"}),
                        false,
                    );
                }
            };
            match target.audio_mixer(desired) {
                Ok((level, muted)) => (json!({"ok": true, "level": level, "muted": muted}), false),
                Err(err) => (json!({"ok": false, "error": err}), false),
            }
        }
        "accel_stats" => (target.accel_stats().to_rpc_json(), false),
        "disc_change" => {
            ok_or_err(target.change_disc(req["path"].as_str(), req["force"].as_bool().unwrap_or(false)))
        }
        "disc_eject" => ok_or_err(target.eject_disc()),
        other => (json!({"ok": false, "error": format!("unknown op: {other}")}), false),
    }
}
