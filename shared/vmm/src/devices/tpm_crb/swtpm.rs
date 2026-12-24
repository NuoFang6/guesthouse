// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! External `swtpm` Unix control + `SCM_RIGHTS` data socket client (`SwtpmBackend`).
//!
//! `swtpm` can take long, on a host with much else to do or when it makes a key. A thread waits for its answer then,
//! and the guest's processor goes on. Once that has taken too long, the guest's commands fail until the machine
//! restarts. The connection stays, as the VMM's jail lets it make no other: the late answer is read off it at the
//! restart, and `swtpm` starts anew.

use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, mpsc};
use std::time::{Duration, Instant};

use super::proto::{TPM_RC_COMMAND_SIZE, TPM_RC_FAILURE, TPM2_HEADER_SIZE, tpm2_simple_response};
use super::{Answer, TPM_CRB_DATA_BUFFER_SIZE, TpmBackend};
use crate::os::{disable_sigpipe, verify_peer_euid};

/// How long `swtpm` may take.
#[derive(Clone, Copy)]
struct Limits {
    /// For each answer while the VMM starts.
    start: Duration,
    /// For one command. The longest makes an RSA key, in a second or so, or in many on a host with much else to do.
    /// A restart of the machine gets as long for all of it.
    command: Duration,
    /// So long a guest's processor waits for the commands in [`SOON`]. A restart of the machine gives up on one that is
    /// away for 30 s, and Linux complains after 20.
    hold: Duration,
    /// For everything at the machine's end.
    end: Duration,
}

const LIMITS: Limits = Limits {
    start: Duration::from_secs(30),
    command: Duration::from_secs(60),
    hold: Duration::from_secs(15),
    end: Duration::from_secs(5),
};

/// Some versions of Linux wait three seconds at most for these commands, and less than one for a few. Linux counts from
/// when it has sent the command, so it keeps its TPM if its processor comes back with the answer. It waits half a
/// minute or more for any other.
const SOON: [u32; 13] = [
    0x121, // HierarchyControl
    0x129, // HierarchyChangeAuth
    0x13e, // SequenceComplete
    0x143, // SelfTest
    0x144, // Startup
    0x14e, // NV_Read
    0x15c, // SequenceUpdate
    0x177, // VerifySignature
    0x17a, // GetCapability
    0x17b, // GetRandom
    0x182, // PCR_Extend
    0x185, // EventSequenceComplete
    0x186, // HashSequenceStart
];

impl Limits {
    /// How long the guest's processor waits for the answer to `command`.
    fn hold(&self, command: &[u8]) -> Duration {
        let code = command.get(6..10).map(|code| u32::from_be_bytes([code[0], code[1], code[2], code[3]]));
        if code.is_some_and(|code| SOON.contains(&code)) {
            self.hold
        } else {
            // Nearly every answer is there by then.
            Duration::from_millis(100)
        }
    }
}

// ---------------------------------------------------------------------------
// `swtpm` Unix control channel wire protocol (`backends/tpm/tpm_ioctl.h`)
// ---------------------------------------------------------------------------

pub(super) const CMD_GET_CAPABILITY: u32 = 1;
pub(super) const CMD_INIT: u32 = 2;
pub(super) const CMD_SHUTDOWN: u32 = 3;
pub(super) const CMD_SET_LOCALITY: u32 = 5;
pub(super) const CMD_SET_DATAFD: u32 = 16;
pub(super) const CMD_SET_BUFFERSIZE: u32 = 17;

const PTM_CAP_INIT: u32 = 1 << 0;
const PTM_CAP_SHUTDOWN: u32 = 1 << 1;
const PTM_CAP_SET_LOCALITY: u32 = 1 << 3;
const PTM_CAP_SET_DATAFD: u32 = 1 << 12;
const PTM_CAP_SET_BUFFERSIZE: u32 = 1 << 13;

pub(super) const SWTPM_REQUIRED_CAPS: u32 =
    PTM_CAP_INIT | PTM_CAP_SHUTDOWN | PTM_CAP_SET_LOCALITY | PTM_CAP_SET_DATAFD | PTM_CAP_SET_BUFFERSIZE;

pub(super) const SWTPM_REQUESTED_BUFFER_SIZE: u32 = 4096;

/// One of the two sockets. `swtpm` answers everything on it, in order.
struct Line {
    socket: UnixStream,
    /// An answer hasn't come, or not all of it.
    owed: bool,
    /// What has come of it.
    part: Vec<u8>,
}

impl Line {
    fn new(socket: UnixStream) -> Self {
        Self { socket, owed: false, part: Vec::new() }
    }

    fn send(&mut self, bytes: &[u8], until: Instant) -> io::Result<()> {
        self.socket.set_write_timeout(Some(left(until)?))?;
        // Half of it may be there now, so this is not only late.
        self.socket.write_all(bytes).map_err(|err| io::Error::new(io::ErrorKind::BrokenPipe, err))?;
        self.owed = true;
        Ok(())
    }

    /// Waits until `len` bytes of the answer have come. What has come stays for the next try if that takes too long.
    fn fill(&mut self, len: usize, until: Instant) -> io::Result<()> {
        let mut buf = [0u8; 4096];
        while self.part.len() < len {
            // macOS refuses a limit once the other end is closed. What it sent last can still be read, without a wait.
            match self.socket.set_read_timeout(Some(left(until)?)) {
                Err(err) if err.kind() != io::ErrorKind::InvalidInput => return Err(err),
                _ => {}
            }
            let room = (len - self.part.len()).min(buf.len());
            match self.socket.read(&mut buf[..room]) {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(n) => self.part.extend_from_slice(&buf[..n]),
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                Err(err) => return Err(err),
            }
        }
        Ok(())
    }

    fn take(&mut self) -> Vec<u8> {
        self.owed = false;
        std::mem::take(&mut self.part)
    }
}

fn left(until: Instant) -> io::Result<Duration> {
    let left = until.saturating_duration_since(Instant::now());
    if left.is_zero() { Err(io::ErrorKind::TimedOut.into()) } else { Ok(left) }
}

/// Nothing is wrong with the connection, `swtpm` only hasn't answered yet.
fn is_late(err: &io::Error) -> bool {
    matches!(err.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock)
}

struct SwtpmConn {
    ctrl: Line,
    data: Line,
    max_buffer_size: usize,
    current_locality: Option<u8>,
    /// An answer was late, so nothing more is asked until the machine restarts.
    needs_init: bool,
    /// None while connected. A broken connection can never confirm shutdown later.
    shutdown_ok: Option<bool>,
}

impl SwtpmConn {
    fn disconnect(&mut self) {
        self.shutdown_ok = Some(false);
        let _ = self.data.socket.shutdown(Shutdown::Both);
        let _ = self.ctrl.socket.shutdown(Shutdown::Both);
    }

    fn control(&mut self, what: &str, cmd: u32, payload: &[u8], until: Instant) -> io::Result<()> {
        self.ctrl.send(&ctrl_request(cmd, payload), until)?;
        self.ctrl.fill(4, until)?;
        let result = self.ctrl.take();
        if result != [0; 4] {
            return Err(io::Error::other(format!("swtpm {what} failed with ptm_res={result:02x?}")));
        }
        Ok(())
    }

    fn response(&mut self, until: Instant) -> io::Result<Vec<u8>> {
        self.data.fill(TPM2_HEADER_SIZE, until)?;
        let len =
            u32::from_be_bytes([self.data.part[2], self.data.part[3], self.data.part[4], self.data.part[5]]);
        let len = len as usize;
        if len < TPM2_HEADER_SIZE || len > self.max_buffer_size {
            return Err(io::ErrorKind::InvalidData.into());
        }
        self.data.fill(len, until)?;
        Ok(self.data.take())
    }

    fn try_execute(&mut self, cmd: &[u8], locality: u8, until: Instant) -> io::Result<Vec<u8>> {
        if self.current_locality != Some(locality) {
            // `struct ptm_loc` is a 4-byte union (`u.req.loc` at byte 0, bytes 1..3 zeroed).
            self.control("CMD_SET_LOCALITY", CMD_SET_LOCALITY, &[locality, 0, 0, 0], until)?;
            self.current_locality = Some(locality);
        }
        self.data.send(cmd, until)?;
        self.response(until)
    }

    fn execute(&mut self, cmd: &[u8], locality: u8, limit: Duration) -> Vec<u8> {
        if self.needs_init || self.shutdown_ok.is_some() {
            return tpm2_simple_response(TPM_RC_FAILURE);
        }
        if cmd.len() > self.max_buffer_size {
            return tpm2_simple_response(TPM_RC_COMMAND_SIZE);
        }
        self.try_execute(cmd, locality, Instant::now() + limit).unwrap_or_else(|err| {
            if is_late(&err) {
                self.needs_init = true;
                eprintln!("guesthouse-vmm: swtpm took too long. The guest has no TPM until it restarts");
            } else {
                eprintln!(
                    "guesthouse-vmm: lost swtpm: {err}. The guest has no TPM until the VMM starts anew"
                );
                self.disconnect();
            }
            tpm2_simple_response(TPM_RC_FAILURE)
        })
    }

    /// Reads the answers that were late.
    fn settle(&mut self, until: Instant) -> io::Result<()> {
        if self.data.owed {
            self.response(until)?;
        }
        if self.ctrl.owed {
            self.ctrl.fill(4, until)?;
            self.ctrl.take();
        }
        Ok(())
    }

    /// `CMD_INIT` on a running emulator is a `_TPM_Init` pulse: swtpm terminates libtpms and starts it again from the
    /// permanent state.
    fn restart(&mut self, until: Instant) -> io::Result<()> {
        if self.shutdown_ok.is_some() {
            return Err(io::ErrorKind::NotConnected.into());
        }
        // Never talk to one in an unknown state.
        self.needs_init = true;
        // A new instance starts without a locality.
        self.current_locality = None;
        let result =
            self.settle(until).and_then(|()| self.control("CMD_INIT", CMD_INIT, &0u32.to_be_bytes(), until));
        match &result {
            Ok(()) => self.needs_init = false,
            Err(err) if is_late(err) => {}
            Err(_) => self.disconnect(),
        }
        result
    }

    fn end(&mut self, until: Instant) {
        if self.shutdown_ok.is_some() {
            return;
        }
        let result = self.settle(until).and_then(|()| self.control("CMD_SHUTDOWN", CMD_SHUTDOWN, &[], until));
        self.disconnect();
        match result {
            Ok(()) => self.shutdown_ok = Some(true),
            Err(err) => eprintln!("guesthouse-vmm: swtpm shutdown failed: {err}"),
        }
    }
}

struct State {
    /// Whoever asks `swtpm` something has it meanwhile.
    conn: Option<SwtpmConn>,
    /// The machine restarted while somebody had it.
    needs_init: bool,
    ended: bool,
}

struct Desk {
    state: Mutex<State>,
    back: Condvar,
}

impl Desk {
    fn new(conn: SwtpmConn) -> Self {
        let state = State { conn: Some(conn), needs_init: false, ended: false };
        Self { state: Mutex::new(state), back: Condvar::new() }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn take(&self, until: Instant) -> Option<SwtpmConn> {
        let left = until.saturating_duration_since(Instant::now());
        let waited = self.back.wait_timeout_while(self.state(), left, |state| state.conn.is_none());
        waited.unwrap_or_else(|poisoned| poisoned.into_inner()).0.conn.take()
    }

    fn put(&self, mut conn: SwtpmConn) {
        let mut state = self.state();
        conn.needs_init |= std::mem::take(&mut state.needs_init);
        state.conn = Some(conn);
        drop(state);
        self.back.notify_all();
    }
}

/// A command for the thread that waits in place of the guest's processor.
struct Order {
    conn: SwtpmConn,
    cmd: Vec<u8>,
    locality: u8,
    answer: Answer,
    /// Dropped once the answer is there.
    done: mpsc::Sender<()>,
}

impl Order {
    fn run(self, desk: &Desk, limit: Duration) {
        let Self { mut conn, cmd, locality, answer, done } = self;
        let response = conn.execute(&cmd, locality, limit);
        // First, as the guest can send its next command as soon as it has the answer.
        desk.put(conn);
        answer(response);
        drop(done);
    }
}

/// Real `swtpm` external emulator client communicating over the Unix control socket
/// (`swtpm socket --tpm2 --ctrl type=unixio,path=...`) and an `SCM_RIGHTS` data socketpair.
pub struct SwtpmBackend {
    desk: Arc<Desk>,
    limits: Limits,
    locality: AtomicU8,
    /// Started with the first command, as the jail is made for a process with one thread. `None` inside if it couldn't.
    waiter: OnceLock<Option<mpsc::Sender<Order>>>,
}

#[repr(C)]
pub(super) struct AlignedCmsgBuf {
    pub(super) _align: [libc::cmsghdr; 0],
    pub(super) bytes: [u8; 64],
}

fn send_ctrl_cmd_with_fd(ctrl: &mut UnixStream, cmd: u32, fd_to_send: RawFd) -> io::Result<()> {
    let payload = cmd.to_be_bytes();
    let mut iov = libc::iovec { iov_base: payload.as_ptr().cast_mut().cast(), iov_len: payload.len() };
    let mut cmsg_buf = AlignedCmsgBuf { _align: [], bytes: [0u8; 64] };
    let fd_len = std::mem::size_of::<RawFd>() as libc::c_uint;
    // SAFETY: `CMSG_SPACE` is a pure size calculation helper.
    let cmsg_space = unsafe { libc::CMSG_SPACE(fd_len) } as usize;
    if cmsg_space > cmsg_buf.bytes.len() {
        return Err(io::Error::other("SCM_RIGHTS control buffer too small"));
    }

    // SAFETY: `msghdr` is zero-initialized and populated with valid stack-local pointers
    // (`iov` and properly aligned `cmsg_buf`) before invoking `libc::sendmsg`.
    let sent = unsafe {
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &raw mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = cmsg_buf.bytes.as_mut_ptr().cast();
        msg.msg_controllen = cmsg_space as _;

        let cmsg = libc::CMSG_FIRSTHDR(&raw const msg);
        if cmsg.is_null() {
            return Err(io::Error::other("CMSG_FIRSTHDR returned null"));
        }
        (*cmsg).cmsg_level = libc::SOL_SOCKET;
        (*cmsg).cmsg_type = libc::SCM_RIGHTS;
        (*cmsg).cmsg_len = libc::CMSG_LEN(fd_len) as _;
        std::ptr::copy_nonoverlapping(
            (&raw const fd_to_send).cast::<u8>(),
            libc::CMSG_DATA(cmsg),
            std::mem::size_of::<RawFd>(),
        );

        loop {
            let n = libc::sendmsg(ctrl.as_raw_fd(), &raw const msg, 0);
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err);
            }
            break n as usize;
        }
    };

    if sent == 0 {
        return Err(io::Error::new(
            io::ErrorKind::WriteZero,
            "swtpm control socket closed while sending CMD_SET_DATAFD",
        ));
    }
    if sent < payload.len() {
        ctrl.write_all(&payload[sent..])?;
    }
    Ok(())
}

fn ctrl_request(cmd: u32, payload: &[u8]) -> Vec<u8> {
    [&cmd.to_be_bytes(), payload].concat()
}

fn swtpm_ctrl_write(ctrl: &mut UnixStream, cmd: u32, req_payload: &[u8]) -> io::Result<()> {
    ctrl.write_all(&ctrl_request(cmd, req_payload))
}

pub(super) fn swtpm_read_u32_be(stream: &mut UnixStream) -> io::Result<u32> {
    let mut b = [0u8; 4];
    stream.read_exact(&mut b)?;
    Ok(u32::from_be_bytes(b))
}

impl SwtpmBackend {
    /// Connect to a running `swtpm` Unix control socket and perform
    /// peer-UID verification + the full control channel handshake (`CMD_GET_CAPABILITY`,
    /// `CMD_SET_DATAFD`, `CMD_SET_BUFFERSIZE`, `CMD_INIT`).
    pub fn connect(ctrl_socket: &Path) -> io::Result<Self> {
        Self::connect_within(ctrl_socket, LIMITS)
    }

    fn over(conn: SwtpmConn, limits: Limits) -> Self {
        let desk = Arc::new(Desk::new(conn));
        Self { desk, limits, locality: AtomicU8::new(0), waiter: OnceLock::new() }
    }

    fn connect_within(ctrl_socket: &Path, limits: Limits) -> io::Result<Self> {
        let io_timeout = limits.start;
        let mut ctrl = UnixStream::connect(ctrl_socket)?;
        disable_sigpipe(ctrl.as_raw_fd());
        verify_peer_euid(ctrl.as_raw_fd())?;
        ctrl.set_read_timeout(Some(io_timeout))?;
        ctrl.set_write_timeout(Some(io_timeout))?;

        // 1. CMD_GET_CAPABILITY -> 8-byte `ptm_cap_n` (`ptm_res` BE32 + `caps` BE32).
        swtpm_ctrl_write(&mut ctrl, CMD_GET_CAPABILITY, &[])?;
        let cap_res = swtpm_read_u32_be(&mut ctrl)?;
        if cap_res != 0 {
            return Err(io::Error::other(format!(
                "swtpm CMD_GET_CAPABILITY failed with ptm_res=0x{cap_res:08x}"
            )));
        }
        let caps = swtpm_read_u32_be(&mut ctrl)?;
        if (caps & SWTPM_REQUIRED_CAPS) != SWTPM_REQUIRED_CAPS {
            return Err(io::Error::other(format!(
                "swtpm missing required capabilities: got 0x{caps:08x}, need 0x{SWTPM_REQUIRED_CAPS:08x}"
            )));
        }

        // 2. CMD_SET_DATAFD -> create Unix socketpair and pass remote fd via SCM_RIGHTS.
        // Keep `data_remote` open until the server acknowledges receipt (`datafd_res`) so macOS
        // XNU never observes a zero-owner in-flight socketpair endpoint during `SCM_RIGHTS` transit.
        let (data_local, data_remote) = UnixStream::pair()?;
        disable_sigpipe(data_local.as_raw_fd());
        disable_sigpipe(data_remote.as_raw_fd());
        send_ctrl_cmd_with_fd(&mut ctrl, CMD_SET_DATAFD, data_remote.as_raw_fd())?;
        let datafd_res = swtpm_read_u32_be(&mut ctrl)?;
        drop(data_remote);
        if datafd_res != 0 {
            return Err(io::Error::other(format!(
                "swtpm CMD_SET_DATAFD failed with ptm_res=0x{datafd_res:08x}"
            )));
        }

        // 3. CMD_SET_BUFFERSIZE -> request 4096 bytes, read 16-byte response, and strictly clamp
        // the peer-negotiated size to `[TPM2_HEADER_SIZE, TPM_CRB_DATA_BUFFER_SIZE]`.
        swtpm_ctrl_write(&mut ctrl, CMD_SET_BUFFERSIZE, &SWTPM_REQUESTED_BUFFER_SIZE.to_be_bytes())?;
        let buf_res = swtpm_read_u32_be(&mut ctrl)?;
        if buf_res != 0 {
            return Err(io::Error::other(format!(
                "swtpm CMD_SET_BUFFERSIZE failed with ptm_res=0x{buf_res:08x}"
            )));
        }
        let negotiated = swtpm_read_u32_be(&mut ctrl)?;
        let _minsize = swtpm_read_u32_be(&mut ctrl)?;
        let _maxsize = swtpm_read_u32_be(&mut ctrl)?;
        let max_buffer_size = (negotiated as usize).clamp(TPM2_HEADER_SIZE, TPM_CRB_DATA_BUFFER_SIZE);

        // 4. CMD_INIT -> initialize emulator with `init_flags = 0`.
        let mut conn = SwtpmConn {
            ctrl: Line::new(ctrl),
            data: Line::new(data_local),
            max_buffer_size,
            current_locality: None,
            needs_init: true,
            shutdown_ok: None,
        };
        conn.restart(Instant::now() + io_timeout)?;
        Ok(Self::over(conn, limits))
    }

    fn waiter(&self) -> Option<&mpsc::Sender<Order>> {
        let start = || {
            let (orders, to_run) = mpsc::channel::<Order>();
            let (desk, limit) = (Arc::clone(&self.desk), self.limits.command);
            let work = move || to_run.into_iter().for_each(|order| order.run(&desk, limit));
            std::thread::Builder::new().name("swtpm-answers".into()).spawn(work).ok()?;
            Some(orders)
        };
        self.waiter.get_or_init(start).as_ref()
    }
}

/// The command without what is behind it, if its length can be right.
fn whole_command(cmd: &[u8]) -> Option<&[u8]> {
    let declared: [u8; 4] = cmd.get(2..6)?.try_into().ok()?;
    cmd.get(..u32::from_be_bytes(declared) as usize).filter(|cmd| cmd.len() >= TPM2_HEADER_SIZE)
}

impl TpmBackend for SwtpmBackend {
    fn execute(&self, cmd: &[u8]) -> Vec<u8> {
        let (sender, answer) = mpsc::channel();
        self.execute_then(cmd, Box::new(move |response| drop(sender.send(response))));
        answer.recv().unwrap_or_else(|_| tpm2_simple_response(TPM_RC_FAILURE))
    }

    fn execute_then(&self, cmd: &[u8], answer: Answer) {
        let Some(cmd) = whole_command(cmd) else {
            return answer(tpm2_simple_response(TPM_RC_COMMAND_SIZE));
        };
        // The registers take one command at a time, so nobody else has it but one from before a restart.
        let Some(conn) = self.desk.take(Instant::now()) else {
            return answer(tpm2_simple_response(TPM_RC_FAILURE));
        };
        let (done, waits) = mpsc::channel();
        let order =
            Order { conn, cmd: cmd.to_vec(), locality: self.locality.load(Ordering::Relaxed), answer, done };
        let not_taken = match self.waiter() {
            Some(waiter) => waiter.send(order).err().map(|refused| refused.0),
            None => Some(order),
        };
        if let Some(order) = not_taken {
            return order.run(&self.desk, self.limits.command.min(self.limits.hold)); // This is the guest's processor.
        }
        // It ends when the answer is there, or when the guest's processor has waited long enough.
        let _ = waits.recv_timeout(self.limits.hold(cmd));
    }

    /// `swtpm` hears of it with the next command.
    fn set_locality(&self, locality: u8) {
        if locality <= 4 {
            self.locality.store(locality, Ordering::Relaxed);
        }
    }

    /// Waits for the command that `swtpm` is still at, as it can't be told to leave it.
    fn reset(&self) -> io::Result<()> {
        let until = Instant::now() + self.limits.command;
        let Some(mut conn) = self.desk.take(until) else {
            let mut state = self.desk.state();
            match &mut state.conn {
                Some(conn) => conn.needs_init = true, // It has just come back.
                None => state.needs_init = true,
            }
            return Err(io::ErrorKind::TimedOut.into());
        };
        let result = conn.restart(until);
        self.desk.put(conn);
        result
    }

    fn shutdown(&self) {
        if std::mem::replace(&mut self.desk.state().ended, true) {
            return;
        }
        let until = Instant::now() + self.limits.end;
        let Some(mut conn) = self.desk.take(until) else {
            eprintln!("guesthouse-vmm: swtpm is still at a command at the machine's end");
            return;
        };
        conn.end(until);
        self.desk.put(conn);
    }

    /// `swtpm` keeps the state itself, and only its answer to the shutdown says that it's written.
    fn saved(&self) -> bool {
        self.desk.state().conn.as_ref().is_some_and(|conn| conn.shutdown_ok == Some(true))
    }

    fn backend_name(&self) -> &'static str {
        "swtpm"
    }
}

impl Drop for SwtpmBackend {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod late_tests;
#[cfg(test)]
mod protocol_tests;

#[cfg(test)]
mod tests {
    use super::super::proto::{TPM_RC_SUCCESS, TPM_ST_NO_SESSIONS, TPM2_CC_STARTUP};
    use super::*;
    use std::thread;

    pub(super) fn conn(ctrl: UnixStream, data: UnixStream, max_buffer_size: usize) -> SwtpmConn {
        SwtpmConn {
            ctrl: Line::new(ctrl),
            data: Line::new(data),
            max_buffer_size,
            current_locality: None,
            needs_init: false,
            shutdown_ok: None,
        }
    }

    pub(super) fn limits(all: Duration) -> Limits {
        Limits { start: all, command: all, hold: Duration::from_secs(60), end: all }
    }

    fn shutdown_pair() -> (super::super::TpmCrb, UnixStream) {
        let (ctrl, peer) = UnixStream::pair().unwrap();
        let (data, _) = UnixStream::pair().unwrap();
        let conn = conn(ctrl, data, TPM_CRB_DATA_BUFFER_SIZE);
        let backend = SwtpmBackend::over(conn, limits(Duration::from_secs(1)));
        (super::super::TpmCrb::new(Arc::new(backend)), peer)
    }

    #[test]
    fn shutdown_requires_a_success_reply_and_remembers_it() {
        for reply in [Some(0u32), Some(1), None] {
            let (tpm, mut peer) = shutdown_pair();
            let server = thread::spawn(move || {
                assert_eq!(swtpm_read_u32_be(&mut peer).unwrap(), CMD_SHUTDOWN);
                if let Some(code) = reply {
                    peer.write_all(&code.to_be_bytes()).unwrap();
                }
            });
            let ok = tpm.shutdown();
            server.join().unwrap();
            assert_eq!(ok, reply == Some(0), "{reply:?}");
            assert_eq!(tpm.shutdown(), ok);
        }
    }

    #[test]
    fn losing_the_peer_before_shutdown_never_counts_as_a_save() {
        let (tpm, peer) = shutdown_pair();
        drop(peer);
        assert!(tpm.backend.reset().is_err());
        assert!(!tpm.shutdown());
        assert!(!tpm.shutdown());
    }

    #[test]
    fn execute_rejects_command_exceeding_max_buffer_size_without_desync() {
        let (ctrl_client, ctrl_server) = UnixStream::pair().unwrap();
        let (data_client, mut data_server) = UnixStream::pair().unwrap();
        // Drop the peer ctrl end so `SwtpmBackend::drop` shutdown fails cleanly without waiting.
        drop(ctrl_server);
        data_server.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        data_server.set_write_timeout(Some(Duration::from_secs(2))).unwrap();

        let mut conn = conn(ctrl_client, data_client, 64);
        conn.current_locality = Some(0);
        let backend = SwtpmBackend::over(conn, limits(Duration::from_secs(1)));

        // 1. Outbound command larger than negotiated `max_buffer_size` (64) must return
        //    TPM_RC_COMMAND_SIZE before writing anything to the data socket.
        let mut oversized = vec![0u8; 128];
        let oversized_len = oversized.len() as u32;
        oversized[0..2].copy_from_slice(&TPM_ST_NO_SESSIONS.to_be_bytes());
        oversized[2..6].copy_from_slice(&oversized_len.to_be_bytes());
        oversized[6..10].copy_from_slice(&TPM2_CC_STARTUP.to_be_bytes());
        let rsp = backend.execute(&oversized);
        assert_eq!(rsp, tpm2_simple_response(TPM_RC_COMMAND_SIZE));

        // Verify zero bytes were written to `data_server` and the connection stayed open.
        data_server.set_nonblocking(true).unwrap();
        let mut probe = [0u8; 1];
        let err = data_server.read(&mut probe).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::WouldBlock, "oversized cmd must not write to data socket");
        data_server.set_nonblocking(false).unwrap();
        assert!(backend.desk.state().conn.as_ref().unwrap().shutdown_ok.is_none());

        // 2. Subsequent valid command (<= 64 bytes) still frames cleanly with zero desync.
        let mut valid_cmd = vec![0u8; 12];
        let valid_len = valid_cmd.len() as u32;
        valid_cmd[0..2].copy_from_slice(&TPM_ST_NO_SESSIONS.to_be_bytes());
        valid_cmd[2..6].copy_from_slice(&valid_len.to_be_bytes());
        valid_cmd[6..10].copy_from_slice(&TPM2_CC_STARTUP.to_be_bytes());
        let expected_cmd = valid_cmd.clone();

        let responder = thread::spawn(move || {
            let mut got = vec![0u8; 12];
            data_server.read_exact(&mut got).unwrap();
            assert_eq!(got, expected_cmd);
            data_server.write_all(&tpm2_simple_response(TPM_RC_SUCCESS)).unwrap();
        });

        let ok_rsp = backend.execute(&valid_cmd);
        responder.join().unwrap();
        assert_eq!(ok_rsp, tpm2_simple_response(TPM_RC_SUCCESS));
    }
}
