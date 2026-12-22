// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Out-of-process `NetHelper` server hosting the entire Kosm-Net user-mode NAT stack
//! (`smoltcp`, BSD sockets, `EgressPolicy`, DNS proxy, `hostfwd`, `guestfwd`) so
//! `guesthouse-vmm` runs with zero host network syscalls inside strict Seatbelt.
//!
//! Supports the pre-sandbox bind split required by `plans::net_helper`:
//! 1. [`BoundNetHelper::bind`] binds `<run_dir>/net-sup.sock` (`0600`, race-free staging
//!    + rename) before entering Seatbelt.
//! 2. [`BoundNetHelper::run`] enters the event loop inside Seatbelt, accepts one VMM
//!    session, validates and maps the 16 MiB `PROX_FDTYPE_PSHM` slab, runs `NetEngine`,
//!    relays doorbell/RESET/PING control traffic, and tears down cleanly on VMM EOF or
//!    `SIGTERM`/stop signal.
//!
//! [`NetHelperServer`] wraps `BoundNetHelper` on a background thread for tests and
//! in-process hosting.

use super::dhcp_dns::discover_upstream_dns;
use super::helper_proto::{
    NET_HELLO_F_TCP_TX_CSUM, NET_REQ_HELLO, NET_REQ_PING, NET_REQ_RESET, NET_SUP_MAX_FDS, NET_SUP_MSG_BYTES,
    NetHelperRep, NetHelperReq, RecvMsgOutcome, recv_msg_with_fds, reject_symlink_socket_path,
    send_frame_timeout, set_sock_nosigpipe, validate_hello_fds,
};
use super::nat::{NetEngine, NetStats, PreboundHostFwds};
use super::ring::{MappedNetShm, NetRingSet};
use super::vmnet::{BridgedBackend, BridgedNetEngine, VmnetBridgedBackend};
use crate::shm::{
    PipePair, UnixStreamListener, drain_pipe_fd, set_cloexec, set_nonblock, set_nosigpipe, write_wake_byte,
};
use crate::{ClockOffsetHandler, HostCallbacks, NetConfig, RaiseMsixHandler};
use guesthouse_kosm_bus_proto::{
    KOSM_BUS_BAR4_NET_SIZE, KOSM_BUS_MSIX_NET_RX_BASE, KOSM_BUS_MSIX_NET_TX_BASE, KOSM_NET_DEFAULT_MTU,
    KOSM_NET_MAX_DOORBELL_QUEUES, KOSM_NET_MAX_MTU, KOSM_NET_MAX_QUEUES, KOSM_NET_MIN_MTU,
    net_arena_size_for_queues, net_rx_queue, net_tx_queue,
};
use smoltcp::wire::EthernetAddress;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const TAG_STOP: usize = 1;
const TAG_LISTENER: usize = 2;
const TAG_SIGNAL: usize = 3;
const TAG_CLIENT: usize = 4;
const TAG_DB_BASE: usize = 16; // 16..24 map to queue_id 0..8

const PRE_HELLO_TIMEOUT: Duration = Duration::from_secs(5);
const REPLY_TIMEOUT: Duration = Duration::from_secs(2);

/// Configuration for an out-of-process Kosm-Net helper (`BoundNetHelper` / `NetHelperServer`).
///
/// `net` (`host_loopback`, `host_fwds`, `guest_fwds`, defaults) is supplied directly by the
/// trusted launcher so a compromised VMM can never bind arbitrary host ports or open
/// arbitrary host Unix sockets.
#[derive(Clone, Debug)]
pub struct NetHelperConfig {
    /// Path for the `0600` Unix stream control socket (e.g. `<run_dir>/net-sup.sock`).
    pub socket_path: PathBuf,
    /// Authoritative Kosm-Net policy and forwarding configuration.
    pub net: NetConfig,
    /// Optional physical host interface name (e.g. `"en0"`) for `VMNET_BRIDGED_MODE`.
    /// When `Some`, bypasses `smoltcp` NAT and relays raw Ethernet frames directly.
    pub bridge_interface: Option<String>,
}

/// Thread-safe handle allowing a caller to stop a running [`BoundNetHelper::run`] cleanly.
#[derive(Clone)]
pub struct NetHelperStopHandle {
    stop_pipe: Arc<PipePair>,
}

impl NetHelperStopHandle {
    /// Signals [`BoundNetHelper::run`] to tear down any active session and return `Ok(())`.
    pub fn stop(&self) {
        self.stop_pipe.kick();
    }
}

#[derive(Default)]
struct HelperSharedState {
    bound_hostfwd_ports: Mutex<Vec<(u16, bool)>>,
    active_stats: Mutex<Option<Arc<NetStats>>>,
    active_connected: AtomicBool,
    reset_count: AtomicU64,
}

/// Pre-bound out-of-process Kosm-Net helper ready to enter Seatbelt before calling [`Self::run`].
pub struct BoundNetHelper {
    socket_path: PathBuf,
    cfg: NetHelperConfig,
    listener: UnixStreamListener,
    prebound_hostfwds: PreboundHostFwds,
    prebound_bridged: Option<Box<dyn BridgedBackend>>,
    bound_hostfwd_ports: Vec<(u16, bool)>,
    kq: HelperKqueue,
    stop_pipe: Arc<PipePair>,
    shared: Arc<HelperSharedState>,
}

impl BoundNetHelper {
    /// Validates `cfg.socket_path` (rejecting symlinks and non-sockets), binds a `0600`
    /// Unix stream listener using race-free staging + `chmod 0600` + `listen` + atomic rename,
    /// and pre-binds all configured TCP/UDP `cfg.net.host_fwds` listeners on `127.0.0.1` (or
    /// opens the `vmnet` bridged interface when `cfg.bridge_interface` is `Some`).
    ///
    /// Call this **before** entering `plans::net_helper` / `plans::net_helper_with_policy` Seatbelt.
    pub fn bind(cfg: NetHelperConfig) -> io::Result<Self> {
        let bridged = match cfg.bridge_interface.as_deref() {
            Some(ifname) => Some(Box::new(VmnetBridgedBackend::open(ifname)?) as Box<dyn BridgedBackend>),
            None => None,
        };
        Self::bind_inner(cfg, bridged)
    }

    #[cfg(test)]
    pub(crate) fn bind_with_bridged(
        cfg: NetHelperConfig,
        backend: Box<dyn BridgedBackend>,
    ) -> io::Result<Self> {
        Self::bind_inner(cfg, Some(backend))
    }

    fn bind_inner(
        cfg: NetHelperConfig,
        prebound_bridged: Option<Box<dyn BridgedBackend>>,
    ) -> io::Result<Self> {
        reject_symlink_socket_path(&cfg.socket_path, true)?;

        let listener = UnixStreamListener::bind(cfg.socket_path.clone())?;
        set_sock_nosigpipe(listener.as_raw_fd())?;

        // Pre-bind ALL configured TCP and UDP hostfwd sockets BEFORE Seatbelt entry so
        // `net-helper` can enforce `(deny network-bind)` inside the kernel.
        let prebound_hostfwds = if prebound_bridged.is_some() {
            PreboundHostFwds::bind(&[])?
        } else {
            PreboundHostFwds::bind(&cfg.net.host_fwds)?
        };
        let bound_hostfwd_ports = prebound_hostfwds.bound_ports().to_vec();

        let stop_pipe = Arc::new(PipePair::new()?);
        let kq = HelperKqueue::new()?;
        kq.add_read(stop_pipe.read_fd(), TAG_STOP)?;
        kq.add_read(listener.as_raw_fd(), TAG_LISTENER)?;
        let _ = kq.add_signal(libc::SIGTERM, TAG_SIGNAL);
        let _ = kq.add_signal(libc::SIGINT, TAG_SIGNAL);

        let shared = Arc::new(HelperSharedState::default());
        if let Ok(mut guard) = shared.bound_hostfwd_ports.lock() {
            *guard = bound_hostfwd_ports.clone();
        }

        Ok(Self {
            socket_path: cfg.socket_path.clone(),
            cfg,
            listener,
            prebound_hostfwds,
            prebound_bridged,
            bound_hostfwd_ports,
            kq,
            stop_pipe,
            shared,
        })
    }

    /// Returns `true` when this helper is configured for `vmnet` bridged networking.
    #[inline]
    pub fn is_bridged(&self) -> bool {
        self.cfg.bridge_interface.is_some()
    }

    /// Path of the bound `net-sup.sock` Unix stream socket.
    #[inline]
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Returns `true` if any upstream DNS resolver discovered from `/etc/resolv.conf`
    /// is a loopback address (`127.0.0.0/8` or `::1`).
    pub fn uses_loopback_dns(&self) -> bool {
        discover_upstream_dns().iter().any(|sa| sa.ip().is_loopback())
    }

    /// Returns whether host loopback egress is permitted by this helper's trusted config.
    #[inline]
    pub fn host_loopback(&self) -> bool {
        self.cfg.net.host_loopback
    }

    /// Returns the `(host_port, is_udp)` tuples for all pre-bound `hostfwd` sockets,
    /// available immediately after [`Self::bind`] (before Seatbelt entry or VMM `HELLO`).
    #[inline]
    pub fn bound_hostfwd_ports(&self) -> Vec<(u16, bool)> {
        self.bound_hostfwd_ports.clone()
    }

    /// Returns a cloneable handle that wakes and stops [`Self::run`].
    #[inline]
    pub fn stop_handle(&self) -> NetHelperStopHandle {
        NetHelperStopHandle { stop_pipe: Arc::clone(&self.stop_pipe) }
    }

    /// Returns a closure reporting whether an authenticated VMM session is currently connected.
    pub fn is_vmm_connected_fn(&self) -> impl Fn() -> bool + Send + Sync + 'static {
        let shared = Arc::clone(&self.shared);
        move || shared.active_connected.load(Ordering::Acquire)
    }

    /// Runs the helper event loop until the active VMM session disconnects after `HELLO`,
    /// `SIGTERM`/`SIGINT` arrives (when ignored/blocked by the host process), or
    /// [`NetHelperStopHandle::stop`] is called.
    pub fn run(self) -> io::Result<()> {
        self.run_inner(true)
    }

    fn run_inner(self, exit_on_session_eof: bool) -> io::Result<()> {
        let loop_state = HelperLoop {
            cfg: self.cfg,
            listener: self.listener,
            prebound_hostfwds: Some(self.prebound_hostfwds),
            prebound_bridged: self.prebound_bridged,
            kq: self.kq,
            stop_pipe: self.stop_pipe,
            shared: self.shared,
            exit_on_session_eof,
            active: None,
        };
        loop_state.run()
    }
}

/// Background-thread wrapper around [`BoundNetHelper`] with clean `Drop` teardown.
pub struct NetHelperServer {
    socket_path: PathBuf,
    stop_handle: NetHelperStopHandle,
    shared: Arc<HelperSharedState>,
    worker: Option<JoinHandle<io::Result<()>>>,
}

impl NetHelperServer {
    /// Binds `cfg.socket_path` synchronously and spawns the `"kosm-net-helper"` event loop.
    pub fn start(cfg: NetHelperConfig) -> io::Result<Self> {
        let bound = BoundNetHelper::bind(cfg)?;
        let socket_path = bound.socket_path().to_path_buf();
        let stop_handle = bound.stop_handle();
        let shared = Arc::clone(&bound.shared);

        let worker = thread::Builder::new()
            .name("kosm-net-helper".to_owned())
            .spawn(move || bound.run_inner(false))?;

        Ok(Self { socket_path, stop_handle, shared, worker: Some(worker) })
    }

    /// Path of the bound `net-sup.sock` Unix stream socket.
    #[inline]
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Returns the `(host_port, is_udp)` tuples bound by `NetEngine` for the active VMM session.
    pub fn bound_hostfwd_ports(&self) -> Vec<(u16, bool)> {
        self.shared.bound_hostfwd_ports.lock().map(|g| g.clone()).unwrap_or_default()
    }

    #[cfg(test)]
    pub(crate) fn blocked_loopback_count(&self) -> u64 {
        self.shared
            .active_stats
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|s| s.blocked_loopback.load(Ordering::Acquire)))
            .unwrap_or(0)
    }

    #[cfg(test)]
    pub(crate) fn reset_count(&self) -> u64 {
        self.shared.reset_count.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(crate) fn active_client_connected(&self) -> bool {
        self.shared.active_connected.load(Ordering::Acquire)
    }
}

impl Drop for NetHelperServer {
    fn drop(&mut self) {
        self.stop_handle.stop();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

// ---------------------------------------------------------------------------
// Internal Helper Event Loop & Active VMM Session
// ---------------------------------------------------------------------------

struct IrqPipeSender {
    fd: OwnedFd,
    num_queues: u16,
}

impl IrqPipeSender {
    fn send_vector(&self, vec: u32) {
        let rx_base = u32::from(KOSM_BUS_MSIX_NET_RX_BASE);
        let tx_base = u32::from(KOSM_BUS_MSIX_NET_TX_BASE);
        let nq = u32::from(self.num_queues);
        if (rx_base..rx_base + nq).contains(&vec) || (tx_base..tx_base + nq).contains(&vec) {
            write_wake_byte(self.fd.as_raw_fd(), vec as u8);
        }
    }
}

enum EngineExit {
    Nat(PreboundHostFwds),
    Bridged(Box<dyn BridgedBackend>),
}

struct ActiveNetSession {
    sock: OwnedFd,
    rx_buf: [u8; NET_SUP_MSG_BYTES],
    rx_used: usize,
    rx_fds: Vec<OwnedFd>,
    hello_done: bool,
    hello_deadline: Instant,
    db_rd_fds: [Option<OwnedFd>; KOSM_NET_MAX_DOORBELL_QUEUES as usize],
    engine_doorbells: Option<Arc<[Option<PipePair>; KOSM_NET_MAX_DOORBELL_QUEUES as usize]>>,
    engine_stop: Option<Arc<PipePair>>,
    reset_flag: Option<Arc<AtomicBool>>,
    engine_worker: Option<JoinHandle<EngineExit>>,
}

impl ActiveNetSession {
    fn new_pending(sock: OwnedFd) -> Self {
        Self {
            sock,
            rx_buf: [0u8; NET_SUP_MSG_BYTES],
            rx_used: 0,
            rx_fds: Vec::new(),
            hello_done: false,
            hello_deadline: Instant::now() + PRE_HELLO_TIMEOUT,
            db_rd_fds: [const { None }; KOSM_NET_MAX_DOORBELL_QUEUES as usize],
            engine_doorbells: None,
            engine_stop: None,
            reset_flag: None,
            engine_worker: None,
        }
    }
}

struct HelperLoop {
    cfg: NetHelperConfig,
    listener: UnixStreamListener,
    prebound_hostfwds: Option<PreboundHostFwds>,
    prebound_bridged: Option<Box<dyn BridgedBackend>>,
    kq: HelperKqueue,
    stop_pipe: Arc<PipePair>,
    shared: Arc<HelperSharedState>,
    exit_on_session_eof: bool,
    active: Option<ActiveNetSession>,
}

impl HelperLoop {
    fn run(mut self) -> io::Result<()> {
        // SAFETY: zeroed `kevent` array is valid output storage for `kevent`.
        let mut events = [unsafe { std::mem::zeroed::<libc::kevent>() }; 16];

        loop {
            let timeout = self.pre_hello_wait_timeout();
            let n = self.kq.wait_timeout(&mut events, timeout)?;

            if n == 0 {
                // Pre-HELLO deadline expired for an idle peer: disconnect without exiting.
                if self.active.as_ref().is_some_and(|s| !s.hello_done && Instant::now() >= s.hello_deadline) {
                    let _ = self.teardown_active_session();
                }
                continue;
            }

            let mut should_stop = false;
            for ev in &events[..n] {
                let tag = ev.udata as usize;
                match tag {
                    TAG_STOP => {
                        self.stop_pipe.drain();
                        should_stop = true;
                        break;
                    }
                    TAG_SIGNAL => {
                        should_stop = true;
                        break;
                    }
                    TAG_LISTENER => self.accept_clients(),
                    TAG_CLIENT => {
                        let is_cur = self
                            .active
                            .as_ref()
                            .is_some_and(|s| s.sock.as_raw_fd() as libc::uintptr_t == ev.ident);
                        if is_cur && self.read_client_requests() {
                            should_stop = true;
                            break;
                        }
                    }
                    t if (TAG_DB_BASE..TAG_DB_BASE + KOSM_NET_MAX_DOORBELL_QUEUES as usize).contains(&t) => {
                        let q = t - TAG_DB_BASE;
                        if self.relay_doorbell(q, ev.ident) {
                            should_stop = true;
                            break;
                        }
                    }
                    _ => {}
                }
            }

            if should_stop {
                break;
            }
        }

        let _ = self.teardown_active_session();
        Ok(())
    }

    fn pre_hello_wait_timeout(&self) -> Option<Duration> {
        let sess = self.active.as_ref()?;
        if sess.hello_done {
            return None;
        }
        Some(sess.hello_deadline.saturating_duration_since(Instant::now()))
    }

    fn accept_clients(&mut self) {
        while let Ok(Some(peer_fd)) = self.listener.accept_nonblocking() {
            if self.active.is_some() {
                // Strictly one active VMM client at a time: reject additional peers.
                drop(peer_fd);
                continue;
            }
            if set_sock_nosigpipe(peer_fd.as_raw_fd()).is_err()
                || self.kq.add_read(peer_fd.as_raw_fd(), TAG_CLIENT).is_err()
            {
                drop(peer_fd);
                continue;
            }
            self.active = Some(ActiveNetSession::new_pending(peer_fd));
        }
    }

    /// Reads and dispatches all ready control frames. Returns `true` if the server loop
    /// itself should exit (`exit_on_session_eof` after a post-`HELLO` disconnect).
    fn read_client_requests(&mut self) -> bool {
        loop {
            let Some(ref mut sess) = self.active else {
                return false;
            };
            let max_fds = if sess.hello_done { 0 } else { NET_SUP_MAX_FDS };
            let remaining_fds = max_fds.saturating_sub(sess.rx_fds.len());
            let dst = &mut sess.rx_buf[sess.rx_used..];
            match recv_msg_with_fds(sess.sock.as_raw_fd(), dst, remaining_fds) {
                Ok(RecvMsgOutcome::WouldBlock) => return false,
                Ok(RecvMsgOutcome::FatalCtrunc) => {
                    eprintln!(
                        "kosm-net-helper: fatal MSG_CTRUNC on control socket; terminating helper cleanly"
                    );
                    let _ = self.teardown_active_session();
                    return true;
                }
                Ok(RecvMsgOutcome::Eof) | Err(_) => {
                    let was_hello = self.teardown_active_session();
                    return was_hello && self.exit_on_session_eof;
                }
                Ok(RecvMsgOutcome::Data { bytes, fds }) => {
                    sess.rx_used += bytes;
                    sess.rx_fds.extend(fds);
                    if sess.rx_fds.len() > max_fds {
                        let was_hello = self.teardown_active_session();
                        return was_hello && self.exit_on_session_eof;
                    }
                    if sess.rx_used == NET_SUP_MSG_BYTES {
                        let req = NetHelperReq::from_bytes(&sess.rx_buf);
                        let req_fds = std::mem::take(&mut sess.rx_fds);
                        sess.rx_used = 0;
                        if !self.handle_client_req(req, req_fds) {
                            let was_hello = self.teardown_active_session();
                            return was_hello && self.exit_on_session_eof;
                        }
                    }
                }
            }
        }
    }

    fn handle_client_req(&mut self, req: NetHelperReq, req_fds: Vec<OwnedFd>) -> bool {
        let Some(sock_fd) = self.active.as_ref().map(|s| s.sock.as_raw_fd()) else {
            return false;
        };
        if !req.has_valid_header() {
            let _ = send_frame_timeout(
                sock_fd,
                &NetHelperRep::err(req.op, 0, libc::EINVAL).to_bytes(),
                &[],
                REPLY_TIMEOUT,
            );
            return false;
        }
        match req.op {
            NET_REQ_HELLO => self.handle_hello(req, req_fds),
            NET_REQ_RESET => {
                if !req_fds.is_empty() {
                    let _ = send_frame_timeout(
                        sock_fd,
                        &NetHelperRep::err(NET_REQ_RESET, req.seq_or_shm_size, libc::EINVAL).to_bytes(),
                        &[],
                        REPLY_TIMEOUT,
                    );
                    return false;
                }
                self.handle_reset(req.seq_or_shm_size)
            }
            NET_REQ_PING => {
                if !req_fds.is_empty() {
                    let _ = send_frame_timeout(
                        sock_fd,
                        &NetHelperRep::err(NET_REQ_PING, req.seq_or_shm_size, libc::EINVAL).to_bytes(),
                        &[],
                        REPLY_TIMEOUT,
                    );
                    return false;
                }
                self.handle_ping(req.seq_or_shm_size)
            }
            other => {
                let _ = send_frame_timeout(
                    sock_fd,
                    &NetHelperRep::err(other, req.seq_or_shm_size, libc::ENOSYS).to_bytes(),
                    &[],
                    REPLY_TIMEOUT,
                );
                false
            }
        }
    }

    fn handle_hello(&mut self, req: NetHelperReq, req_fds: Vec<OwnedFd>) -> bool {
        let Some(ref mut sess) = self.active else {
            return false;
        };
        let sock_fd = sess.sock.as_raw_fd();
        let send_err = |code: i32| {
            let _ = send_frame_timeout(
                sock_fd,
                &NetHelperRep::err(NET_REQ_HELLO, 0, code).to_bytes(),
                &[],
                REPLY_TIMEOUT,
            );
        };

        let mtu_valid = req.mtu == 0 || (KOSM_NET_MIN_MTU..=KOSM_NET_MAX_MTU).contains(&req.mtu);
        let queues_valid = (1..=(KOSM_NET_MAX_QUEUES as u16)).contains(&req.num_queues);
        let expected_fds = 2 + 2 * usize::from(req.num_queues);
        if sess.hello_done
            || !queues_valid
            || !mtu_valid
            || req.host_loopback > 1
            || (req.flags & !NET_HELLO_F_TCP_TX_CSUM) != 0
            || req.pad != [0, 0]
            || req.seq_or_shm_size != KOSM_BUS_BAR4_NET_SIZE
            || req_fds.len() != expected_fds
        {
            send_err(libc::EINVAL);
            return false;
        }

        if validate_hello_fds(&req_fds, KOSM_BUS_BAR4_NET_SIZE).is_err() {
            send_err(libc::EINVAL);
            return false;
        }

        let Some(arena_size) = net_arena_size_for_queues(req.num_queues) else {
            send_err(libc::EINVAL);
            return false;
        };

        let mut iter = req_fds.into_iter();
        let shm_fd = iter.next().expect("shm fd");
        let irq_wr_fd = iter.next().expect("irq wr fd");
        if set_cloexec(irq_wr_fd.as_raw_fd()).is_err()
            || set_nonblock(irq_wr_fd.as_raw_fd()).is_err()
            || set_nosigpipe(irq_wr_fd.as_raw_fd()).is_err()
        {
            send_err(libc::EINVAL);
            return false;
        }

        let mapped_shm = match MappedNetShm::map_fd(shm_fd, KOSM_BUS_BAR4_NET_SIZE as usize) {
            Ok(m) => Arc::new(m),
            Err(err) => {
                send_err(err.raw_os_error().unwrap_or(libc::ENOMEM));
                return false;
            }
        };

        let nq = u32::from(req.num_queues);
        let mut engine_db_arr: [Option<PipePair>; KOSM_NET_MAX_DOORBELL_QUEUES as usize] =
            [const { None }; KOSM_NET_MAX_DOORBELL_QUEUES as usize];
        let mut db_rd_arr: [Option<OwnedFd>; KOSM_NET_MAX_DOORBELL_QUEUES as usize] =
            [const { None }; KOSM_NET_MAX_DOORBELL_QUEUES as usize];

        for q in 0..nq {
            let tx_q = net_tx_queue(q).expect("valid tx queue") as usize;
            let fd = iter.next().expect("tx db fd");
            if set_cloexec(fd.as_raw_fd()).is_err() || set_nonblock(fd.as_raw_fd()).is_err() {
                send_err(libc::EINVAL);
                return false;
            }
            match PipePair::new() {
                Ok(p) => engine_db_arr[tx_q] = Some(p),
                Err(err) => {
                    send_err(err.raw_os_error().unwrap_or(libc::EMFILE));
                    return false;
                }
            }
            db_rd_arr[tx_q] = Some(fd);
        }
        for q in 0..nq {
            let rx_q = net_rx_queue(q).expect("valid rx queue") as usize;
            let fd = iter.next().expect("rx db fd");
            if set_cloexec(fd.as_raw_fd()).is_err() || set_nonblock(fd.as_raw_fd()).is_err() {
                send_err(libc::EINVAL);
                return false;
            }
            match PipePair::new() {
                Ok(p) => engine_db_arr[rx_q] = Some(p),
                Err(err) => {
                    send_err(err.raw_os_error().unwrap_or(libc::EMFILE));
                    return false;
                }
            }
            db_rd_arr[rx_q] = Some(fd);
        }

        let engine_doorbells = Arc::new(engine_db_arr);
        let engine_stop = match PipePair::new() {
            Ok(p) => Arc::new(p),
            Err(err) => {
                send_err(err.raw_os_error().unwrap_or(libc::EMFILE));
                return false;
            }
        };
        let reset_flag = Arc::new(AtomicBool::new(false));
        let stats = Arc::new(NetStats::default());

        let irq_sender = Arc::new(IrqPipeSender { fd: irq_wr_fd, num_queues: req.num_queues });
        let callbacks = Arc::new(HostCallbacks {
            raise_msix: RaiseMsixHandler::Rust(Arc::new(move |vec| irq_sender.send_vector(vec))),
            clock_offset: ClockOffsetHandler::None,
        });

        let rings = NetRingSet::from_mapped(mapped_shm, callbacks, req.num_queues, arena_size);

        // Enforce trusted launcher config: host_fwds & guest_fwds come solely from `self.cfg.net`,
        // and VMM can never relax `host_loopback = false` to `true`.
        let mut effective_cfg = self.cfg.net.clone();
        effective_cfg.host_loopback = self.cfg.net.host_loopback && (req.host_loopback != 0);

        let mtu = if req.mtu != 0 {
            req.mtu
        } else if self.cfg.net.mtu != 0 {
            self.cfg.net.mtu.clamp(KOSM_NET_MIN_MTU, KOSM_NET_MAX_MTU)
        } else {
            KOSM_NET_DEFAULT_MTU
        };
        let mac_bytes = if req.mac != [0; 6] {
            req.mac
        } else if self.cfg.net.mac != [0; 6] {
            self.cfg.net.mac
        } else {
            NetConfig::default().mac
        };

        let worker = if let Some(backend) = self.prebound_bridged.take() {
            let engine = match BridgedNetEngine::new(
                rings,
                Arc::clone(&engine_doorbells),
                Arc::clone(&engine_stop),
                Arc::clone(&reset_flag),
                Arc::clone(&stats),
                backend,
            ) {
                Ok(e) => e,
                Err((returned, err)) => {
                    self.prebound_bridged = Some(returned);
                    send_err(err.raw_os_error().unwrap_or(libc::EIO));
                    return false;
                }
            };
            for (q, slot) in db_rd_arr.iter().enumerate() {
                if let Some(fd) = slot
                    && let Err(err) = self.kq.add_read(fd.as_raw_fd(), TAG_DB_BASE + q)
                {
                    for prev in db_rd_arr[..q].iter().flatten() {
                        self.kq.delete_read(prev.as_raw_fd());
                    }
                    self.prebound_bridged = Some(engine.into_backend());
                    send_err(err.raw_os_error().unwrap_or(libc::EIO));
                    return false;
                }
            }
            if let Ok(mut guard) = self.shared.bound_hostfwd_ports.lock() {
                guard.clear();
            }
            match thread::Builder::new()
                .name("kosm-net-bridged".to_owned())
                .spawn(move || EngineExit::Bridged(engine.run()))
            {
                Ok(h) => h,
                Err(err) => {
                    for fd in db_rd_arr.iter().flatten() {
                        self.kq.delete_read(fd.as_raw_fd());
                    }
                    send_err(err.raw_os_error().unwrap_or(libc::EAGAIN));
                    return false;
                }
            }
        } else {
            let Some(prebound) = self.prebound_hostfwds.take() else {
                send_err(libc::EBUSY);
                return false;
            };

            let tcp_tx_csum = (req.flags & NET_HELLO_F_TCP_TX_CSUM) != 0;
            let prepared = match NetEngine::prepare_with_prebound(
                &effective_cfg,
                mtu,
                EthernetAddress(mac_bytes),
                rings,
                Arc::clone(&engine_doorbells),
                Arc::clone(&engine_stop),
                Arc::clone(&reset_flag),
                Arc::clone(&stats),
                prebound,
                tcp_tx_csum,
            ) {
                Ok(p) => p,
                Err((returned, err)) => {
                    self.prebound_hostfwds = Some(returned);
                    send_err(err.raw_os_error().unwrap_or(libc::EIO));
                    return false;
                }
            };

            for (q, slot) in db_rd_arr.iter().enumerate() {
                if let Some(fd) = slot
                    && let Err(err) = self.kq.add_read(fd.as_raw_fd(), TAG_DB_BASE + q)
                {
                    for prev in db_rd_arr[..q].iter().flatten() {
                        self.kq.delete_read(prev.as_raw_fd());
                    }
                    self.prebound_hostfwds = Some(prepared.engine.into_prebound());
                    send_err(err.raw_os_error().unwrap_or(libc::EIO));
                    return false;
                }
            }

            let engine = prepared.engine;
            let worker = match thread::Builder::new()
                .name("kosm-net-io".to_owned())
                .spawn(move || EngineExit::Nat(engine.run()))
            {
                Ok(h) => h,
                Err(err) => {
                    for fd in db_rd_arr.iter().flatten() {
                        self.kq.delete_read(fd.as_raw_fd());
                    }
                    send_err(err.raw_os_error().unwrap_or(libc::EAGAIN));
                    return false;
                }
            };

            if let Ok(mut guard) = self.shared.bound_hostfwd_ports.lock() {
                *guard = prepared.bound_hostfwd_ports;
            }
            worker
        };
        if let Ok(mut guard) = self.shared.active_stats.lock() {
            *guard = Some(stats);
        }
        self.shared.active_connected.store(true, Ordering::Release);

        sess.db_rd_fds = db_rd_arr;
        sess.engine_doorbells = Some(engine_doorbells);
        sess.engine_stop = Some(engine_stop);
        sess.reset_flag = Some(reset_flag);
        sess.engine_worker = Some(worker);
        sess.hello_done = true;

        let ok_rep = NetHelperRep::ok(NET_REQ_HELLO, 0, u64::from(req.num_queues)).to_bytes();
        send_frame_timeout(sock_fd, &ok_rep, &[], REPLY_TIMEOUT).is_ok()
    }

    fn handle_reset(&mut self, seq: u64) -> bool {
        let Some(ref sess) = self.active else {
            return false;
        };
        let sock_fd = sess.sock.as_raw_fd();
        if !sess.hello_done {
            let _ = send_frame_timeout(
                sock_fd,
                &NetHelperRep::err(NET_REQ_RESET, seq, libc::EINVAL).to_bytes(),
                &[],
                REPLY_TIMEOUT,
            );
            return false;
        }
        if let Some(ref flag) = sess.reset_flag {
            flag.store(true, Ordering::Release);
        }
        if let Some(ref dbs) = sess.engine_doorbells
            && let Some(Some(db0)) = dbs.first()
        {
            db0.kick();
        }
        self.shared.reset_count.fetch_add(1, Ordering::AcqRel);
        send_frame_timeout(sock_fd, &NetHelperRep::ok(NET_REQ_RESET, seq, 0).to_bytes(), &[], REPLY_TIMEOUT)
            .is_ok()
    }

    fn handle_ping(&mut self, seq: u64) -> bool {
        let Some(ref sess) = self.active else {
            return false;
        };
        let sock_fd = sess.sock.as_raw_fd();
        let aux = u64::from(sess.hello_done);
        send_frame_timeout(sock_fd, &NetHelperRep::ok(NET_REQ_PING, seq, aux).to_bytes(), &[], REPLY_TIMEOUT)
            .is_ok()
    }

    /// Relays a VMM doorbell pipe wakeup into `NetEngine`'s internal `PipePair`.
    /// Returns `true` if VMM closed the doorbell pipe and the server loop should exit.
    fn relay_doorbell(&mut self, q: usize, ev_ident: libc::uintptr_t) -> bool {
        let saw_eof = {
            let Some(ref sess) = self.active else {
                return false;
            };
            let Some(Some(rd_fd)) = sess.db_rd_fds.get(q) else {
                return false;
            };
            if rd_fd.as_raw_fd() as libc::uintptr_t != ev_ident {
                return false;
            }
            let (_, eof) = drain_pipe_fd(rd_fd.as_raw_fd());
            if !eof
                && let Some(ref dbs) = sess.engine_doorbells
                && let Some(Some(pipe)) = dbs.get(q)
            {
                pipe.kick();
            }
            eof
        };

        if saw_eof {
            let was_hello = self.teardown_active_session();
            return was_hello && self.exit_on_session_eof;
        }
        false
    }

    fn teardown_active_session(&mut self) -> bool {
        let Some(mut sess) = self.active.take() else {
            return false;
        };
        let was_hello = sess.hello_done;
        self.kq.delete_read(sess.sock.as_raw_fd());
        for fd in sess.db_rd_fds.iter().flatten() {
            self.kq.delete_read(fd.as_raw_fd());
        }
        if let Some(ref stop) = sess.engine_stop {
            stop.kick();
        }
        if let Some(worker) = sess.engine_worker.take()
            && let Ok(reclaimed) = worker.join()
        {
            match reclaimed {
                EngineExit::Nat(prebound) => self.prebound_hostfwds = Some(prebound),
                EngineExit::Bridged(backend) => self.prebound_bridged = Some(backend),
            }
        }
        self.shared.active_connected.store(false, Ordering::Release);
        if let Ok(mut guard) = self.shared.active_stats.lock() {
            *guard = None;
        }
        drop(sess);
        was_hello
    }
}

// ---------------------------------------------------------------------------
// Dedicated macOS kqueue Wrapper with Signal & Timeout Support
// ---------------------------------------------------------------------------

struct HelperKqueue {
    fd: OwnedFd,
}

impl HelperKqueue {
    fn new() -> io::Result<Self> {
        // SAFETY: `kqueue()` takes no arguments and returns a new fd or -1.
        let raw = unsafe { libc::kqueue() };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw` was returned by `kqueue`.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        set_cloexec(fd.as_raw_fd())?;
        Ok(Self { fd })
    }

    fn apply(&self, ident: libc::uintptr_t, filter: i16, flags: u16, tag: usize) -> io::Result<()> {
        let kev = libc::kevent { ident, filter, flags, fflags: 0, data: 0, udata: tag as *mut libc::c_void };
        // SAFETY: `kev` points to 1 valid kevent; null eventlist/timeout applies synchronously.
        let rc =
            unsafe { libc::kevent(self.fd.as_raw_fd(), &kev, 1, std::ptr::null_mut(), 0, std::ptr::null()) };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn add_read(&self, fd: RawFd, tag: usize) -> io::Result<()> {
        self.apply(fd as libc::uintptr_t, libc::EVFILT_READ, libc::EV_ADD | libc::EV_ENABLE, tag)
    }

    fn delete_read(&self, fd: RawFd) {
        let _ = self.apply(fd as libc::uintptr_t, libc::EVFILT_READ, libc::EV_DELETE, 0);
    }

    fn add_signal(&self, sig: libc::c_int, tag: usize) -> io::Result<()> {
        self.apply(sig as libc::uintptr_t, libc::EVFILT_SIGNAL, libc::EV_ADD | libc::EV_ENABLE, tag)
    }

    fn wait_timeout(&self, events: &mut [libc::kevent], timeout: Option<Duration>) -> io::Result<usize> {
        let ts = timeout.map(|d| libc::timespec {
            tv_sec: d.as_secs().min(i64::MAX as u64) as libc::time_t,
            tv_nsec: d.subsec_nanos() as libc::c_long,
        });
        let ts_ptr = ts.as_ref().map_or(std::ptr::null(), |t| t as *const libc::timespec);
        loop {
            // SAFETY: `events` is a valid mutable slice; `ts_ptr` is null or valid timespec.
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
