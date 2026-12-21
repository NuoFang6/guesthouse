// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! The QMP socket that input goes to. A thread of its own connects, does the handshake and
//! writes the commands, so the window never waits on QEMU: a hung guest cannot freeze it.
//!
//! Commands sent while the handshake runs wait for it; commands sent while there is no QEMU
//! are dropped, since old input means nothing later. The thread tries again every second.
//!
//! A machine with a mouse beside its tablet has two devices that take buttons, and QEMU gives a
//! button to the one it has first. The thread asks QEMU for its pointers when it connects
//! (`query-mice`) and puts first the one the window points with (`mouse_set`, through the human
//! monitor, as the Linux host does). It says so again every second: a guest's driver puts its
//! own device first when it starts, and that can be at any time. A machine with no mouse is left
//! as it is. So is one on a QEMU built without the human monitor, which answers the first
//! `mouse_set` with an error: its buttons go to the device its guest started last.

use crate::input::Pointer;
use guesthouse_basics::capped_line::read_capped_line;
use serde_json::{Value, json};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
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
/// How often QEMU is told again which pointer is first.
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
    fn from_list(list: &Value) -> Option<Mice> {
        let index = |pointer: Pointer| {
            list.as_array()?.iter().find(|mouse| mouse["name"] == pointer.name())?["index"].as_u64()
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

/// The sending end. Dropping it lets the thread write what is queued and close the socket.
pub struct Link {
    sender: Sender<Message>,
    has_mouse: Arc<AtomicBool>,
}

impl Link {
    pub fn open(path: PathBuf) -> Link {
        let (sender, receiver) = mpsc::channel();
        let has_mouse = Arc::new(AtomicBool::new(false));
        let on_thread = has_mouse.clone();
        thread::Builder::new()
            .name("guesthouse-qmp".into())
            .spawn(move || run(&path, &receiver, &on_thread))
            .expect("a thread for the QMP socket");
        Link { sender, has_mouse }
    }

    pub fn send(&self, command: String) {
        // Fails only once the thread has stopped, when there is nothing left to tell.
        let _ = self.sender.send(Message::Command(command));
    }

    /// Queues an absolute tablet position command, coalescing with any un-flushed pointer move.
    pub fn send_pointer(&self, command: String) {
        let _ = self.sender.send(Message::Pointer(command));
    }

    /// Queues a relative mouse motion delta, summing with any un-flushed relative motion.
    pub fn send_motion(&self, dx: i64, dy: i64) {
        if dx != 0 || dy != 0 {
            let _ = self.sender.send(Message::Motion(dx, dy));
        }
    }

    /// Whether the QEMU on the socket has said its machine has a mouse beside the tablet. False
    /// while there is no QEMU, and for a machine started without one.
    pub fn has_mouse(&self) -> bool {
        self.has_mouse.load(Ordering::Relaxed)
    }

    /// Which pointer buttons and the wheel go to from here on, after what was sent before.
    pub fn point_with(&self, pointer: Pointer) {
        let _ = self.sender.send(Message::PointWith(pointer));
    }
}

impl Drop for Link {
    fn drop(&mut self) {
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

fn run(path: &Path, receiver: &Receiver<Message>, has_mouse: &AtomicBool) {
    let mut socket: Option<(UnixStream, Option<Mice>)> = None;
    let mut next_try = Instant::now();
    // The pointer that is to be first, and when QEMU is next told so.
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
        if socket.is_none() && Instant::now() >= next_try {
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
}
