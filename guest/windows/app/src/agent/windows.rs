//! The agent's Windows side: the network, the port, the worker that runs scripts, and the look for
//! the VM's serial controller. Requests run one at a time, in the order they come.

mod port;

use super::{
    Options, PORT_MOST_LINE, PortLine, PortState, network_script, port_answer, read_port_line, token_now,
    token_of,
};
use guesthouse_basics::capped_line::read_capped_bytes;
use std::collections::VecDeque;
use std::io::{BufReader, Read, Write};
use std::net::{IpAddr, Shutdown, TcpListener, TcpStream};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

/// How long a connection has to send its whole first line. Connections wait for theirs side by side,
/// so one that is slow to send, or sends nothing, holds up no other.
const LINE_WAIT: Duration = Duration::from_secs(10);
/// How many connections wait for their line at once. One more takes the place of the one that has
/// waited longest.
const MOST_WAITING: usize = 16;
/// The longest first line the network takes, so a sender can't fill the guest's memory.
const MOST_NETWORK_LINE: usize = 2 * PORT_MOST_LINE;
/// How often the agent looks for the port while it has none, and at its files for a change.
const PORT_LOOK: Duration = Duration::from_secs(2);
const STAMP_LOOK: Duration = Duration::from_secs(1);
/// How long the agent looks for the controller at its start, as one read of Windows' list can fail.
const CONTROLLER_TRIES: usize = 5;
const CONTROLLER_WAIT: Duration = Duration::from_secs(2);
const NO_WINDOW: u32 = 0x0800_0000;
/// The longest line the worker says: an answer in Base64, which the network doesn't cut short.
const MOST_WORKER_LINE: usize = 4 * MOST_NETWORK_LINE;

/// What the agent's threads hand its loop.
enum Event {
    /// A connection from the host, and its first line.
    Network(TcpStream, String),
    /// A line from the port that has this number, or its host's end going.
    Port(u64, Option<String>),
}

/// Serves until the service ends it, or until its files change. 3 is for no serial controller, 2 for
/// no token; 0 is a change, which the service starts the new program for.
pub fn run(options: &Options) -> i32 {
    if !options.any_machine && !controller_here() {
        return 3;
    }
    let token = token_of(&std::fs::read(&options.token_file).unwrap_or_default());
    // Without its token it could only refuse every request, yet would look up to a hand-over.
    if token.is_empty() {
        return 2;
    }
    let Ok(listener) = TcpListener::bind((options.listen_address.as_str(), options.port)) else { return 1 };
    let Ok(host) = options.host_address.parse::<IpAddr>() else { return 64 };
    let (events, incoming) = channel();
    let waiting = Arc::new(Waiting::default());
    spawn_listener(listener, host, events.clone(), Arc::clone(&waiting));
    let mut agent = Agent {
        token,
        worker: None,
        events,
        port: None,
        port_number: 0,
        port_state: PortState::default(),
        port_next_look: Instant::now(),
        options: options.clone(),
    };
    let watched = watched_files();
    let stamp = options.restart_on_change.then(|| stamps(&watched));
    let mut stamp_next_look = Instant::now();
    loop {
        agent.look_for_port();
        let busy = match incoming.recv_timeout(Duration::from_millis(100)) {
            Ok(event) => {
                agent.serve(event);
                true
            }
            Err(RecvTimeoutError::Timeout) => false,
            Err(RecvTimeoutError::Disconnected) => return 1,
        };
        // Between requests: no line is waiting on the network, and the port's host has no hello to
        // ask on.
        let between = !busy && waiting.count() == 0 && agent.port_state.hello.is_none();
        if let Some(stamp) = &stamp
            && between
            && Instant::now() >= stamp_next_look
        {
            stamp_next_look = Instant::now() + STAMP_LOOK;
            if stamps(&watched) != *stamp {
                agent.close();
                return 0;
            }
        }
    }
}

struct Agent {
    token: String,
    worker: Option<Worker>,
    events: Sender<Event>,
    port: Option<port::AgentPort>,
    port_number: u64,
    port_state: PortState,
    port_next_look: Instant,
    options: Options,
}

impl Agent {
    /// Opens the port when there is none, or the one there was failed. It is a device of
    /// virtio-win's serial driver, which isn't there until the driver is in, nor on a QEMU an older
    /// app started, so the agent serves the network meanwhile.
    fn look_for_port(&mut self) {
        if self.options.port_path.is_empty() || Instant::now() < self.port_next_look {
            return;
        }
        if self.port.as_ref().is_some_and(|port| !port.failed()) {
            return;
        }
        self.port_next_look = Instant::now() + PORT_LOOK;
        if let Some(port) = self.port.take() {
            port.close();
        }
        self.port_state.hello = None;
        self.port_number += 1;
        let number = self.port_number;
        let events = self.events.clone();
        self.port = port::AgentPort::open(&self.options.port_path, PORT_MOST_LINE, move |line| {
            let _ = events.send(Event::Port(number, line));
        });
    }

    fn serve(&mut self, event: Event) {
        self.token = token_now(std::fs::read(&self.options.token_file).ok().as_deref(), &self.token);
        match event {
            Event::Network(mut stream, line) => {
                if let Some(script) = network_script(&line, &self.token)
                    && let Some(answer) = self.run_script(&script)
                {
                    let _ = stream.write_all(answer.as_bytes());
                    let _ = stream.flush();
                }
                let _ = stream.shutdown(Shutdown::Both);
            }
            Event::Port(number, line) => {
                // A line from a port the agent has let go of since.
                if number != self.port_number {
                    return;
                }
                match read_port_line(line.as_deref(), &mut self.port_state, &self.token) {
                    Some(PortLine::Say(said)) => self.send_port(said),
                    Some(PortLine::Run { id, script }) => {
                        if let Some(answer) = self.run_script(&script) {
                            self.send_port(port_answer(&id, &answer));
                        }
                    }
                    None => {}
                }
            }
        }
    }

    fn send_port(&self, line: String) {
        if let Some(port) = &self.port {
            port.send(line);
        }
    }

    /// What the script said, or nothing when its PowerShell ended under it, as a script that ends its
    /// process does. The next request gets a new one.
    fn run_script(&mut self, script: &str) -> Option<String> {
        if self.worker.is_none() {
            self.worker = Worker::start();
        }
        let answer = self.worker.as_mut()?.run(script);
        if answer.is_none()
            && let Some(mut worker) = self.worker.take()
        {
            worker.end();
        }
        answer
    }

    fn close(&mut self) {
        if let Some(port) = self.port.take() {
            port.close();
        }
        if let Some(mut worker) = self.worker.take() {
            worker.end();
        }
    }
}

/// The connections waiting for their first line, the oldest first, so the one that has waited
/// longest can be let go when too many wait.
#[derive(Default)]
struct Waiting {
    connections: Mutex<VecDeque<(u64, TcpStream)>>,
    next: AtomicUsize,
}

impl Waiting {
    fn count(&self) -> usize {
        self.connections.lock().map(|list| list.len()).unwrap_or(0)
    }

    fn add(&self, stream: &TcpStream) -> u64 {
        let number = self.next.fetch_add(1, Ordering::Relaxed) as u64;
        let Ok(mut list) = self.connections.lock() else { return number };
        if list.len() >= MOST_WAITING
            && let Some((_, oldest)) = list.pop_front()
        {
            let _ = oldest.shutdown(Shutdown::Both);
        }
        if let Ok(copy) = stream.try_clone() {
            list.push_back((number, copy));
        }
        number
    }

    fn remove(&self, number: u64) {
        if let Ok(mut list) = self.connections.lock() {
            list.retain(|(each, _)| *each != number);
        }
    }
}

/// Takes connections from the host's address alone, and hands each on once its first line is in.
fn spawn_listener(listener: TcpListener, host: IpAddr, events: Sender<Event>, waiting: Arc<Waiting>) {
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            if stream.peer_addr().map(|peer| peer.ip()).ok() != Some(host) {
                let _ = stream.shutdown(Shutdown::Both);
                continue;
            }
            let number = waiting.add(&stream);
            let events = events.clone();
            let waiting = Arc::clone(&waiting);
            std::thread::spawn(move || {
                let line = first_line(&stream);
                waiting.remove(number);
                match line {
                    Some(line) => {
                        let _ = events.send(Event::Network(stream, line));
                    }
                    None => {
                        let _ = stream.shutdown(Shutdown::Both);
                    }
                }
            });
        }
    });
}

/// The connection's first line, without its line end, if the whole of it comes in time.
fn first_line(stream: &TcpStream) -> Option<String> {
    let by = Instant::now() + LINE_WAIT;
    let mut reader = stream;
    let mut line = Vec::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let left = by.checked_duration_since(Instant::now()).filter(|left| !left.is_zero())?;
        stream.set_read_timeout(Some(left)).ok()?;
        let count = reader.read(&mut buffer).ok()?;
        if count == 0 {
            return None;
        }
        if let Some(end) = buffer[..count].iter().position(|byte| *byte == b'\n') {
            line.extend_from_slice(&buffer[..end]);
            let text = String::from_utf8_lossy(&line);
            return Some(text.trim_end_matches('\r').to_owned());
        }
        line.extend_from_slice(&buffer[..count]);
        if line.len() > MOST_NETWORK_LINE {
            return None;
        }
    }
}

/// The PowerShell scripts run in (see [`super::WORKER`]).
struct Worker {
    child: Child,
    input: ChildStdin,
    lines: Receiver<String>,
    mark: String,
}

impl Worker {
    fn start() -> Option<Self> {
        let mark = format!("guesthouse-answer-{:016x}", random());
        let system =
            std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        let powershell = system.join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
        let mut command = Command::new(powershell);
        command
            .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-EncodedCommand"])
            .arg(super::encoded_command(&super::worker_script(&mark)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(NO_WINDOW);
        // Scripts run from the program's folder, which the host's count on.
        if let Some(folder) = program_folder() {
            command.current_dir(folder);
        }
        let mut child = command.spawn().ok()?;
        let input = child.stdin.take()?;
        let output = child.stdout.take()?;
        let (lines_in, lines) = channel();
        std::thread::spawn(move || {
            let mut output = BufReader::new(output);
            // Whatever else a script had the console say is read too, and need not be text.
            while let Ok(Some(line)) = read_capped_bytes(&mut output, MOST_WORKER_LINE) {
                let line = String::from_utf8_lossy(&line).trim_end_matches(['\r', '\n']).to_owned();
                if lines_in.send(line).is_err() {
                    break;
                }
            }
        });
        Some(Self { child, input, lines, mark })
    }

    /// Runs one script and waits for what it said, for as long as it takes, as the agent always has.
    fn run(&mut self, script: &str) -> Option<String> {
        let line = guesthouse_basics::text::base64_encode(script.as_bytes());
        writeln!(self.input, "{line}").ok()?;
        self.input.flush().ok()?;
        loop {
            match self.lines.recv_timeout(Duration::from_millis(500)) {
                Ok(line) => {
                    if let Some(answer) = super::worker_answer(&line, &self.mark) {
                        return Some(answer);
                    }
                }
                // Something the script started may hold the output open after the worker ended.
                Err(RecvTimeoutError::Timeout) => {
                    if !matches!(self.child.try_wait(), Ok(None)) {
                        return None;
                    }
                }
                Err(RecvTimeoutError::Disconnected) => return None,
            }
        }
    }

    fn end(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A number no one guesses by chance, for the worker's mark.
fn random() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u128(
        SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|t| t.as_nanos()).unwrap_or(0),
    );
    hasher.write_u32(std::process::id());
    hasher.finish()
}

fn program_folder() -> Option<PathBuf> {
    std::env::current_exe().ok()?.parent().map(Path::to_path_buf)
}

/// The files whose change ends the agent: the program it runs as, and Guesthouse's program beside it,
/// which a start sends anew and then waits for an agent of another process to answer. They are one
/// file but when the service runs its own copy as the agent, which is to go once the program is back.
fn watched_files() -> Vec<PathBuf> {
    let Ok(own) = std::env::current_exe() else { return Vec::new() };
    let beside = own.with_file_name(crate::PROGRAM);
    if own == beside { vec![own] } else { vec![own, beside] }
}

fn stamps(files: &[PathBuf]) -> Vec<Option<(SystemTime, u64)>> {
    files
        .iter()
        .map(|file| std::fs::metadata(file).ok().and_then(|m| Some((m.modified().ok()?, m.len()))))
        .collect()
}

/// Whether Windows' list of devices shows the VM's serial controller. Every VM of Guesthouse's has
/// it, and a PC that also starts this Windows has none, so the agent serves only once the list has
/// shown it, however it was started. The list is read a few times, as one read can fail.
fn controller_here() -> bool {
    for attempt in 0..CONTROLLER_TRIES {
        if attempt > 0 {
            std::thread::sleep(CONTROLLER_WAIT);
        }
        if crate::controller::here() == Some(true) {
            return true;
        }
    }
    false
}
