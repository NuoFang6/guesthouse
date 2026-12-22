// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Connection to `guesthouse-agent` over Unix socket (dev/isolated) or XPC (signed bundle).

use std::collections::{HashMap, VecDeque};
use std::io::{BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, LazyLock, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use guesthouse_basics::capped_line::read_capped_line;
use guesthouse_core::agent_build::{self, Identity};
use guesthouse_core::agent_left;
use guesthouse_core::install::state::InstallInfo;
use guesthouse_core::protocol::{self, MachineState, Op, Request, Response, ShareInfo};
use guesthouse_core::tools;
use serde::Deserialize;

use crate::app::message::AppMsg;
use crate::args::{AgentMode, LaunchOptions};
use crate::shell::native::{gh_mac_xpc_close, gh_mac_xpc_connect, gh_mac_xpc_peer_pid, gh_mac_xpc_send};
use crate::shell::{AgentRegistration, Shell};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentTransport {
    Socket,
    Xpc,
}

/// Incoming state or reply decoded from one JSON line off the agent wire.
#[derive(Debug, Clone)]
pub enum AgentPacket {
    State(MachineState),
    Share(ShareInfo),
    Install(InstallInfo),
    Reply(Arc<Response>),
}

/// Lifecycle and payload events delivered from the agent worker to `App`.
#[derive(Debug, Clone)]
pub enum AgentEvent {
    Connected { transport: AgentTransport, peer_pid: Option<i32> },
    Packet(Box<AgentPacket>),
    NeedsApproval,
    Disconnected { why: String },
}

#[derive(Deserialize)]
struct WireProbe {
    event: Option<String>,
    ok: Option<bool>,
}

/// Parses one JSON line emitted by `guesthouse-agent`.
pub fn parse_agent_line(line: &str) -> Result<AgentPacket, String> {
    let trimmed = line.trim();
    let probe: WireProbe = serde_json::from_str(trimmed).map_err(|e| format!("bad agent JSON: {e}"))?;
    if let Some(ev) = probe.event.as_deref() {
        return match ev {
            "state" => {
                #[derive(Deserialize)]
                struct StateEvt {
                    #[serde(flatten)]
                    state: MachineState,
                }
                let parsed: StateEvt =
                    serde_json::from_str(trimmed).map_err(|e| format!("bad state event: {e}"))?;
                Ok(AgentPacket::State(parsed.state))
            }
            "share" => {
                let share: ShareInfo =
                    serde_json::from_str(trimmed).map_err(|e| format!("bad share event: {e}"))?;
                Ok(AgentPacket::Share(share))
            }
            "install" => {
                let inst: InstallInfo =
                    serde_json::from_str(trimmed).map_err(|e| format!("bad install event: {e}"))?;
                Ok(AgentPacket::Install(inst))
            }
            other => Err(format!("unknown agent event '{other}'")),
        };
    }
    if probe.ok.is_some() {
        let resp: Response = serde_json::from_str(trimmed).map_err(|e| format!("bad agent response: {e}"))?;
        return Ok(AgentPacket::Reply(Arc::new(resp)));
    }
    Err("unrecognized agent packet".into())
}

static NEXT_XPC_TOKEN: AtomicU64 = AtomicU64::new(1);
struct XpcRoute {
    messages: Sender<AppMsg>,
    closed: flume::Sender<String>,
}
static XPC_ROUTES: LazyLock<Mutex<HashMap<u64, XpcRoute>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

extern "C" fn xpc_on_line(ctx: *mut std::os::raw::c_void, line: *const std::os::raw::c_char) {
    let token = ctx as usize as u64;
    let tx = XPC_ROUTES.lock().ok().and_then(|m| m.get(&token).map(|r| r.messages.clone()));
    let Some(tx) = tx else { return };
    if line.is_null() {
        return;
    }
    let text = unsafe { std::ffi::CStr::from_ptr(line) }.to_string_lossy();
    if let Ok(pkt) = parse_agent_line(&text) {
        let _ = tx.send(AppMsg::Agent(AgentEvent::Packet(Box::new(pkt))));
    }
}

extern "C" fn xpc_on_close(ctx: *mut std::os::raw::c_void) {
    let token = ctx as usize as u64;
    if let Some(route) = XPC_ROUTES.lock().ok().and_then(|mut m| m.remove(&token)) {
        let _ = route.closed.send("agent XPC connection closed".into());
    }
}

enum OutboundCmd {
    Send(String),
    Reconnect,
    Shutdown,
}

/// Async handle to `guesthouse-agent`.
pub struct AgentClient {
    transport: AgentTransport,
    next_id: AtomicU64,
    cmd_tx: flume::Sender<OutboundCmd>,
    msg_tx: Sender<AppMsg>,
    app_identity: Option<Identity>,
    /// Every request line sent, for a test to read.
    #[cfg(test)]
    pub sent: std::sync::Mutex<Vec<String>>,
}

impl AgentClient {
    /// Decides transport (`Socket` vs `Xpc`) and spawns the background agent worker thread.
    pub fn start(
        opts: &LaunchOptions,
        support_dir: PathBuf,
        custom_support_dir: bool,
        shell: Arc<dyn Shell>,
        msg_tx: Sender<AppMsg>,
    ) -> Self {
        let transport = choose_transport(opts, custom_support_dir, shell.as_ref());
        let bundle = shell.bundle_info();
        let app_identity =
            agent_build::identity_of(Path::new(&bundle.exe_path), &bundle.version, &bundle.build);
        let fake_agent = opts
            .fake_agent
            .clone()
            .or_else(|| guesthouse_core::environment::development("GUESTHOUSE_AGENT_BIN").map(PathBuf::from));
        let (cmd_tx, cmd_rx) = flume::unbounded::<OutboundCmd>();
        let worker_tx = msg_tx.clone();

        thread::Builder::new()
            .name("agent-client".into())
            .spawn(move || {
                run_worker(transport, support_dir, fake_agent, shell, worker_tx, cmd_rx);
            })
            .expect("spawn agent-client thread");

        Self {
            transport,
            next_id: AtomicU64::new(1),
            cmd_tx,
            msg_tx,
            app_identity,
            #[cfg(test)]
            sent: Default::default(),
        }
    }

    pub fn transport(&self) -> AgentTransport {
        self.transport
    }

    pub fn app_identity(&self) -> Option<&Identity> {
        self.app_identity.as_ref()
    }

    /// Encodes and enqueues a `protocol::Op`, returning the assigned request `id`.
    pub fn send(&self, op: Op) -> u64 {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let req = Request { v: protocol::VERSION, id, op };
        let reason = match serde_json::to_string(&req) {
            Ok(line) if line.len() <= protocol::MAX_REQUEST_BYTES => {
                #[cfg(test)]
                self.sent.lock().unwrap().push(line.clone());
                if self.cmd_tx.send(OutboundCmd::Send(line)).is_ok() {
                    return id;
                }
                "The agent connection has closed."
            }
            Ok(_) => protocol::REQUEST_TOO_LONG,
            Err(_) => "Could not encode the agent request.",
        };
        // Complete the same pending action even if the request never left the app.
        let packet = AgentPacket::Reply(Arc::new(Response::error(id, reason)));
        let _ = self.msg_tx.send(AppMsg::Agent(AgentEvent::Packet(Box::new(packet))));
        id
    }

    /// Triggers an immediate reconnect (e.g. after retiring a mismatched agent).
    pub fn reconnect(&self) {
        let _ = self.cmd_tx.send(OutboundCmd::Reconnect);
    }

    /// Gracefully stops the background worker on app exit.
    pub fn shutdown(&self) {
        let _ = self.cmd_tx.send(OutboundCmd::Shutdown);
    }
}

pub fn choose_transport(opts: &LaunchOptions, custom_support_dir: bool, shell: &dyn Shell) -> AgentTransport {
    if opts.agent_mode == Some(AgentMode::Socket)
        || opts.fake_agent.is_some()
        || custom_support_dir
        || guesthouse_core::environment::text("GUESTHOUSE_AGENT").as_deref() == Some("socket")
        || !shell.is_signed_build()
    {
        return AgentTransport::Socket;
    }
    if opts.agent_mode == Some(AgentMode::Xpc) {
        return AgentTransport::Xpc;
    }
    AgentTransport::Xpc
}

fn run_worker(
    transport: AgentTransport,
    support_dir: PathBuf,
    fake_agent: Option<PathBuf>,
    shell: Arc<dyn Shell>,
    msg_tx: Sender<AppMsg>,
    cmd_rx: flume::Receiver<OutboundCmd>,
) {
    let mut backoff = Duration::from_millis(250);
    // Keep unsent requests in order across failed connections. Never replay a command
    // already handed to a transport, since the agent may have acted on it.
    let mut early = VecDeque::new();
    loop {
        loop {
            match cmd_rx.try_recv() {
                Ok(OutboundCmd::Shutdown) | Err(flume::TryRecvError::Disconnected) => return,
                Ok(OutboundCmd::Send(line)) => early.push_back(line),
                Ok(OutboundCmd::Reconnect) => {}
                Err(flume::TryRecvError::Empty) => break,
            }
        }
        let result = match transport {
            AgentTransport::Socket => {
                run_socket_session(&support_dir, fake_agent.as_deref(), &msg_tx, &cmd_rx, &mut early)
            }
            AgentTransport::Xpc => {
                run_xpc_session(shell.as_ref(), &support_dir.join("Machines"), &msg_tx, &cmd_rx, &mut early)
            }
        };
        match result {
            SessionEnd::Shutdown => return,
            SessionEnd::RetryImmediately => {
                backoff = Duration::from_millis(250);
            }
            SessionEnd::Disconnected(why) => {
                let _ = msg_tx.send(AppMsg::Agent(AgentEvent::Disconnected { why }));
                let deadline = Instant::now() + backoff;
                while let Some(left) = deadline.checked_duration_since(Instant::now()) {
                    match cmd_rx.recv_timeout(left) {
                        Ok(OutboundCmd::Shutdown) | Err(flume::RecvTimeoutError::Disconnected) => return,
                        Ok(OutboundCmd::Reconnect) | Err(flume::RecvTimeoutError::Timeout) => break,
                        Ok(OutboundCmd::Send(line)) => early.push_back(line),
                    }
                }
                backoff = (backoff * 2).min(Duration::from_secs(3));
            }
        }
    }
}

enum SessionEnd {
    Shutdown,
    RetryImmediately,
    Disconnected(String),
}

// Each connection has its own close channel. Late callbacks cannot end a newer session.
fn next_command(
    commands: &flume::Receiver<OutboundCmd>,
    closed: &flume::Receiver<String>,
) -> Result<OutboundCmd, SessionEnd> {
    flume::Selector::new()
        .recv(commands, |command| command.map_err(|_| SessionEnd::Shutdown))
        .recv(closed, |reason| {
            Err(SessionEnd::Disconnected(reason.unwrap_or_else(|_| "agent reader stopped".into())))
        })
        .wait()
}

fn run_socket_session(
    support_dir: &Path,
    fake_agent: Option<&Path>,
    msg_tx: &Sender<AppMsg>,
    cmd_rx: &flume::Receiver<OutboundCmd>,
    early: &mut VecDeque<String>,
) -> SessionEnd {
    let sock = support_dir.join("agent.sock");
    let stream = match UnixStream::connect(&sock) {
        Ok(s) => s,
        Err(_) => {
            if let Err(err) = spawn_socket_agent(support_dir, fake_agent) {
                return SessionEnd::Disconnected(err);
            }
            let deadline = Instant::now() + Duration::from_secs(4);
            let mut connected = None;
            while Instant::now() < deadline {
                if let Ok(s) = UnixStream::connect(&sock) {
                    connected = Some(s);
                    break;
                }
                thread::sleep(Duration::from_millis(75));
            }
            match connected {
                Some(s) => s,
                None => return SessionEnd::Disconnected("timed out waiting for agent.sock".into()),
            }
        }
    };

    let Ok(mut writer) = stream.try_clone() else {
        return SessionEnd::Disconnected("failed to clone socket stream".into());
    };
    let (closed_tx, closed_rx) = flume::unbounded();
    let tx_clone = msg_tx.clone();
    let Ok(reader_handle) = thread::Builder::new().name("agent-sock-rx".into()).spawn(move || {
        let mut reader = BufReader::new(stream);
        let reason = loop {
            match read_capped_line(&mut reader, 4 * 1024 * 1024) {
                Ok(None) => break "agent socket EOF".into(),
                Ok(Some(line)) => {
                    if let Ok(pkt) = parse_agent_line(&line) {
                        let _ = tx_clone.send(AppMsg::Agent(AgentEvent::Packet(Box::new(pkt))));
                    }
                }
                Err(e) => break format!("agent socket read error: {e}"),
            }
        };
        let _ = closed_tx.send(reason);
    }) else {
        return SessionEnd::Disconnected("failed to start agent reader".into());
    };

    let _ = msg_tx
        .send(AppMsg::Agent(AgentEvent::Connected { transport: AgentTransport::Socket, peer_pid: None }));

    // Ask for initial snapshot immediately.
    let list_req = serde_json::to_string(&Request { v: protocol::VERSION, id: 0, op: Op::List }).unwrap();
    early.push_front(list_req);

    let end = loop {
        let command = match early.pop_front() {
            Some(line) => Ok(OutboundCmd::Send(line)),
            None => next_command(cmd_rx, &closed_rx),
        };
        match command {
            Ok(OutboundCmd::Send(line)) => {
                if writeln!(writer, "{line}").is_err() || writer.flush().is_err() {
                    break SessionEnd::Disconnected("agent socket write failed".into());
                }
            }
            Ok(OutboundCmd::Reconnect) => break SessionEnd::RetryImmediately,
            Ok(OutboundCmd::Shutdown) => break SessionEnd::Shutdown,
            Err(end) => break end,
        }
    };
    let _ = writer.shutdown(std::net::Shutdown::Both);
    let _ = reader_handle.join();
    end
}

fn run_xpc_session(
    shell: &dyn Shell,
    machines: &Path,
    msg_tx: &Sender<AppMsg>,
    cmd_rx: &flume::Receiver<OutboundCmd>,
    early: &mut VecDeque<String>,
) -> SessionEnd {
    // The agent of a replaced copy of the app would take requests and never be heard.
    if let Err(why) = agent_left::make_way(machines, &|pid| shell.agent_checks_out(pid)) {
        return SessionEnd::Disconnected(why);
    }
    match shell.register_launch_agent() {
        AgentRegistration::Ready => {}
        AgentRegistration::NeedsApproval => {
            let _ = msg_tx.send(AppMsg::Agent(AgentEvent::NeedsApproval));
            return SessionEnd::Disconnected("waiting for Login Items approval".into());
        }
        AgentRegistration::Failed(err) => {
            return SessionEnd::Disconnected(format!("LaunchAgent registration failed: {err}"));
        }
    }

    let token = NEXT_XPC_TOKEN.fetch_add(1, Ordering::Relaxed);
    let (closed, closed_rx) = flume::unbounded();
    if let Ok(mut map) = XPC_ROUTES.lock() {
        map.insert(token, XpcRoute { messages: msg_tx.clone(), closed });
    }
    let raw = unsafe {
        gh_mac_xpc_connect(Some(xpc_on_line), Some(xpc_on_close), token as usize as *mut std::os::raw::c_void)
    };
    if raw.is_null() {
        if let Ok(mut map) = XPC_ROUTES.lock() {
            map.remove(&token);
        }
        return SessionEnd::Disconnected("XPC connect failed".into());
    }

    let pid = unsafe { gh_mac_xpc_peer_pid(raw) };
    let _ = msg_tx.send(AppMsg::Agent(AgentEvent::Connected {
        transport: AgentTransport::Xpc,
        peer_pid: (pid > 0).then_some(pid),
    }));

    if let Ok(list_line) = serde_json::to_string(&Request { v: protocol::VERSION, id: 0, op: Op::List })
        && let Ok(c) = std::ffi::CString::new(list_line)
    {
        unsafe { gh_mac_xpc_send(raw, c.as_ptr()) };
    }
    for line in early.drain(..) {
        if let Ok(c) = std::ffi::CString::new(line) {
            unsafe { gh_mac_xpc_send(raw, c.as_ptr()) };
        }
    }

    let end = loop {
        match next_command(cmd_rx, &closed_rx) {
            Ok(OutboundCmd::Send(line)) => {
                if let Ok(c) = std::ffi::CString::new(line) {
                    unsafe { gh_mac_xpc_send(raw, c.as_ptr()) };
                }
            }
            Ok(OutboundCmd::Reconnect) => break SessionEnd::RetryImmediately,
            Ok(OutboundCmd::Shutdown) => break SessionEnd::Shutdown,
            Err(end) => break end,
        }
    };

    if let Ok(mut map) = XPC_ROUTES.lock() {
        map.remove(&token);
    }
    unsafe { gh_mac_xpc_close(raw) };
    end
}

fn spawn_socket_agent(support_dir: &Path, fake_agent: Option<&Path>) -> Result<(), String> {
    let bin = if let Some(path) = fake_agent {
        path.to_path_buf()
    } else {
        locate_agent_binary().ok_or_else(|| "guesthouse-agent helper not found".to_string())?
    };
    let mut cmd = guesthouse_core::environment::Child::Agent(support_dir).command(&bin);
    cmd.arg("--socket").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    cmd.spawn().map_err(|e| format!("failed to launch {}: {e}", bin.display()))?;
    Ok(())
}

fn locate_agent_binary() -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(beside) = tools::helpers_beside(&exe) {
            let helper = beside.join("guesthouse-agent");
            if helper.is_file() {
                return Some(helper);
            }
        }
        if let Some(dir) = exe.parent() {
            let sibling = dir.join("guesthouse-agent");
            if sibling.is_file() {
                return Some(sibling);
            }
        }
    }
    if guesthouse_core::environment::isolated() {
        return None;
    }
    let app_helper = PathBuf::from("/Applications/Guesthouse.app/Contents/Helpers/guesthouse-agent");
    app_helper.is_file().then_some(app_helper)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    use std::sync::mpsc;

    #[test]
    fn an_oversize_request_finishes_its_action_without_disconnect_or_replay() {
        let (msg_tx, msg_rx) = mpsc::channel();
        let (cmd_tx, cmd_rx) = flume::unbounded();
        let client = AgentClient {
            transport: AgentTransport::Xpc,
            next_id: AtomicU64::new(7),
            cmd_tx,
            msg_tx,
            app_identity: None,
            sent: Default::default(),
        };
        let id = client.send(Op::Pause { machine: "ü".repeat(protocol::MAX_REQUEST_BYTES / 2) });
        assert!(cmd_rx.is_empty());
        let AppMsg::Agent(AgentEvent::Packet(packet)) = msg_rx.try_recv().unwrap() else { panic!() };
        let AgentPacket::Reply(reply) = *packet else { panic!() };
        assert_eq!(reply.id, id);
        assert_eq!(reply.error.as_deref(), Some(protocol::REQUEST_TOO_LONG));
        assert_eq!(client.send(Op::List), id + 1);
        assert!(matches!(cmd_rx.try_recv(), Ok(OutboundCmd::Send(_))));
    }

    #[test]
    fn shutdown_after_a_request_skips_the_connection_attempt() {
        let tmp = tempfile::tempdir().unwrap();
        let (msg_tx, msg_rx) = mpsc::channel();
        let (cmd_tx, cmd_rx) = flume::unbounded();
        cmd_tx.send(OutboundCmd::Send("first".into())).unwrap();
        cmd_tx.send(OutboundCmd::Shutdown).unwrap();
        run_worker(
            AgentTransport::Socket,
            tmp.path().to_owned(),
            Some(tmp.path().join("missing-agent")),
            Arc::new(crate::shell::native::MockShell::new()),
            msg_tx,
            cmd_rx,
        );
        assert!(matches!(msg_rx.try_recv(), Err(mpsc::TryRecvError::Disconnected)));
    }

    #[test]
    fn requests_survive_failed_connect_and_backoff_without_replay() {
        let tmp = tempfile::tempdir().unwrap();
        let support = tmp.path().to_owned();
        let missing = support.join("missing-agent");
        let (msg_tx, msg_rx) = mpsc::channel();
        let (cmd_tx, cmd_rx) = flume::unbounded();
        cmd_tx.send(OutboundCmd::Send("before connect".into())).unwrap();
        let worker = thread::spawn(move || {
            run_worker(
                AgentTransport::Socket,
                support,
                Some(missing),
                Arc::new(crate::shell::native::MockShell::new()),
                msg_tx,
                cmd_rx,
            );
        });
        let wait = Duration::from_secs(5);
        assert!(matches!(msg_rx.recv_timeout(wait).unwrap(), AppMsg::Agent(AgentEvent::Disconnected { .. })));
        cmd_tx.send(OutboundCmd::Send("during backoff".into())).unwrap();
        let listener = UnixListener::bind(tmp.path().join("agent.sock")).unwrap();
        cmd_tx.send(OutboundCmd::Reconnect).unwrap();
        cmd_tx.send(OutboundCmd::Send("after retry".into())).unwrap();
        let check_session = |expected: &[&str]| {
            // Closing the previous socket can also report EOF.
            let deadline = Instant::now() + wait;
            loop {
                let left = deadline.checked_duration_since(Instant::now()).expect("no connection");
                if matches!(msg_rx.recv_timeout(left).unwrap(), AppMsg::Agent(AgentEvent::Connected { .. })) {
                    break;
                }
            }
            let (stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(wait)).unwrap();
            let mut reader = BufReader::new(stream);
            let mut next = || read_capped_line(&mut reader, 1024).unwrap().unwrap();
            assert!(next().contains("\"list\""));
            for line in expected {
                assert_eq!(next(), *line);
            }
            reader
        };
        let _first = check_session(&["before connect", "during backoff", "after retry"]);
        cmd_tx.send(OutboundCmd::Reconnect).unwrap();
        cmd_tx.send(OutboundCmd::Send("new request".into())).unwrap();
        let _second = check_session(&["new request"]);
        cmd_tx.send(OutboundCmd::Shutdown).unwrap();
        worker.join().unwrap();
    }

    /// The app sends its first request the moment it starts (`--start NAME`, a click as the agent
    /// comes back). The worker looks at the queue for a shutdown before each session: what it
    /// finds there instead must still reach the agent.
    #[test]
    fn a_request_queued_before_the_session_is_up_reaches_the_agent() {
        let tmp = tempfile::tempdir().unwrap();
        let listener = UnixListener::bind(tmp.path().join("agent.sock")).unwrap();
        let (msg_tx, _msg_rx) = std::sync::mpsc::channel();
        let (cmd_tx, cmd_rx) = flume::unbounded();
        cmd_tx.send(OutboundCmd::Send("first request".into())).unwrap();
        cmd_tx.send(OutboundCmd::Send("second request".into())).unwrap();
        let support = tmp.path().to_path_buf();
        let shell: Arc<dyn Shell> = Arc::new(crate::shell::native::MockShell::new());
        let worker = thread::spawn(move || {
            run_worker(AgentTransport::Socket, support, None, shell, msg_tx, cmd_rx);
        });
        let (stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut reader = BufReader::new(stream);
        let mut lines = Vec::new();
        while lines.len() < 3 {
            lines.push(read_capped_line(&mut reader, 1 << 20).unwrap().expect("the app closed the socket"));
        }
        assert!(lines[0].contains("\"list\""), "{}", lines[0]);
        assert_eq!(&lines[1..], ["first request", "second request"]);
        cmd_tx.send(OutboundCmd::Shutdown).unwrap();
        worker.join().unwrap();
    }

    /// The agent goes away while the worker has nothing to do and waits: the worker must notice
    /// without a request being sent, say so, and connect again, where the next request arrives.
    #[test]
    fn an_agent_that_goes_away_wakes_the_waiting_worker_which_connects_again() {
        let tmp = tempfile::tempdir().unwrap();
        let listener = UnixListener::bind(tmp.path().join("agent.sock")).unwrap();
        let (msg_tx, msg_rx) = std::sync::mpsc::channel();
        let (cmd_tx, cmd_rx) = flume::unbounded();
        let support = tmp.path().to_path_buf();
        let shell: Arc<dyn Shell> = Arc::new(crate::shell::native::MockShell::new());
        let worker = thread::spawn(move || {
            run_worker(AgentTransport::Socket, support, None, shell, msg_tx, cmd_rx);
        });
        let next_event = |what: &str| loop {
            match msg_rx.recv_timeout(Duration::from_secs(10)) {
                Ok(AppMsg::Agent(event)) => break event,
                Ok(_) => {}
                Err(_) => panic!("no {what} within 10 s"),
            }
        };

        let (first, _) = listener.accept().unwrap();
        first.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut reader = BufReader::new(first);
        let list = read_capped_line(&mut reader, 1 << 20).unwrap().expect("the first list");
        assert!(list.contains("\"list\""), "{list}");
        assert!(matches!(next_event("connect"), AgentEvent::Connected { .. }));
        // Nothing is queued: give the worker time to park in its wait, then end the agent's side.
        thread::sleep(Duration::from_millis(300));
        drop(reader);
        loop {
            if let AgentEvent::Disconnected { .. } = next_event("word that the agent went away") {
                break;
            }
        }

        // The worker comes back by itself (after its first, short backoff) and is usable.
        listener.set_nonblocking(true).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let second = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(_) if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
                Err(e) => panic!("the worker did not connect again: {e}"),
            }
        };
        second.set_nonblocking(false).unwrap();
        second.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut reader = BufReader::new(second);
        let list = read_capped_line(&mut reader, 1 << 20).unwrap().expect("the second list");
        assert!(list.contains("\"list\""), "{list}");
        cmd_tx.send(OutboundCmd::Send("after the reconnect".into())).unwrap();
        let line = read_capped_line(&mut reader, 1 << 20).unwrap().expect("the request");
        assert_eq!(line, "after the reconnect");
        cmd_tx.send(OutboundCmd::Shutdown).unwrap();
        worker.join().unwrap();
    }

    #[test]
    fn connection_end_wakes_an_idle_worker_and_stays_with_its_session() {
        let (commands, rx) = flume::unbounded();
        let (old, old_rx) = flume::unbounded();
        let (current, current_rx) = flume::unbounded();
        old.send("EOF".into()).unwrap();
        assert!(matches!(next_command(&rx, &old_rx), Err(SessionEnd::Disconnected(why)) if why == "EOF"));
        old.send("late".into()).unwrap();
        commands.send(OutboundCmd::Reconnect).unwrap();
        assert!(matches!(next_command(&rx, &current_rx), Ok(OutboundCmd::Reconnect)));
        drop(current);
        assert!(matches!(next_command(&rx, &current_rx), Err(SessionEnd::Disconnected(_))));
    }
}
