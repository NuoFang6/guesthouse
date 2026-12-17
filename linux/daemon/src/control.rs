//! The daemon's end of the control socket: see [`crate::park`] for what it says.
//!
//! Everything here runs from the main loop and no socket ever blocks, as with the frame socket. A
//! client gets one line, of at most [`MOST_LINE_BYTES`], within [`READ_LIMIT`], and one line back,
//! and is closed. One that sends too much, something else or nothing is refused and closed, and
//! nothing a client does reaches further than its own connection.

use crate::park::{MOST_LINE_BYTES, Op, State, refusal};
use crate::server::OWNER_ONLY;
use crate::slot::{CONTROL_SOCKET, control_beside};
use std::fs::{self, DirBuilder, Permissions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How many clients may be connected at once. One more takes the place of the one there longest.
pub(crate) const MOST_CLIENTS: usize = 4;
/// The control folder, which nobody but its owner has business in.
const OWNER_ONLY_FOLDER: u32 = 0o700;
/// How long a client has to send its line. The app's is out at once.
pub(crate) const READ_LIMIT: Duration = Duration::from_secs(1);
const NO_DESCRIPTOR: i32 = -1;

/// Makes the control folder beside `run_folder`, if it isn't there, open to its owner only, and gives
/// its path. One that was there is made so too.
pub(crate) fn make_control_folder(run_folder: &Path) -> io::Result<PathBuf> {
    let folder = control_beside(run_folder);
    DirBuilder::new().recursive(true).mode(OWNER_ONLY_FOLDER).create(&folder)?;
    fs::set_permissions(&folder, Permissions::from_mode(OWNER_ONLY_FOLDER))?;
    Ok(folder)
}

struct Client {
    stream: UnixStream,
    line: Vec<u8>,
    since: Instant,
}

/// What became of a client this turn.
enum Heard {
    Line(usize),
    Nothing,
    Closed,
}

pub struct ControlPort {
    listener: UnixListener,
    clients: Vec<Client>,
}

impl ControlPort {
    /// Listens in the control folder beside `run_folder`, which it makes if it isn't there, replacing a
    /// socket a previous daemon left behind.
    pub fn bind(run_folder: &Path) -> io::Result<Self> {
        let folder = make_control_folder(run_folder)?;
        let path = folder.join(CONTROL_SOCKET);
        match fs::remove_file(&path) {
            Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        let listener = UnixListener::bind(&path)?;
        fs::set_permissions(&path, Permissions::from_mode(OWNER_ONLY))?;
        listener.set_nonblocking(true)?;
        Ok(Self { listener, clients: Vec::with_capacity(MOST_CLIENTS) })
    }

    /// What to wait on: the listener, and each client's descriptor or none.
    pub fn wait_on(&self) -> (i32, [i32; MOST_CLIENTS]) {
        let mut clients = [NO_DESCRIPTOR; MOST_CLIENTS];
        for (place, client) in clients.iter_mut().zip(&self.clients) {
            *place = client.stream.as_raw_fd();
        }
        (self.listener.as_raw_fd(), clients)
    }

    pub fn has_clients(&self) -> bool {
        !self.clients.is_empty()
    }

    /// How long until a client that has said nothing runs out of time, if one is connected.
    pub fn due_in(&self, now: Instant) -> Option<Duration> {
        let ends =
            self.clients.iter().map(|client| (client.since + READ_LIMIT).saturating_duration_since(now));
        ends.min()
    }

    /// Takes on whoever is connecting, if `connecting`, and answers each client that has sent its
    /// line, with what `answer` makes of it.
    pub fn serve(&mut self, connecting: bool, now: Instant, mut answer: impl FnMut(Op) -> State) {
        if connecting {
            self.accept(now);
        }
        let mut index = 0;
        while index < self.clients.len() {
            let client = &mut self.clients[index];
            let reply = match hear(client) {
                Heard::Line(end) => Some(match Op::parse(&client.line[..end]) {
                    Some(op) => answer(op).line(),
                    None => {
                        log::warn!("the control socket was sent something that isn't a request");
                        refusal("malformed")
                    }
                }),
                Heard::Closed => None,
                Heard::Nothing if client.line.len() >= MOST_LINE_BYTES => Some(refusal("too long")),
                Heard::Nothing if now.saturating_duration_since(client.since) >= READ_LIMIT => {
                    Some(refusal("too slow"))
                }
                Heard::Nothing => {
                    index += 1;
                    continue;
                }
            };
            let client = self.clients.remove(index);
            if let Some(reply) = reply {
                // A fresh socket has room for a line this short, and a client that can't take it has
                // only itself to blame, so this is tried once.
                let _ = (&client.stream).write(reply.as_bytes());
            }
        }
    }

    fn accept(&mut self, now: Instant) {
        for _ in 0..MOST_CLIENTS {
            let stream = match self.listener.accept() {
                Ok((stream, _)) => stream,
                Err(error) if error.kind() == ErrorKind::WouldBlock => return,
                Err(error) => return log::warn!("accepting on the control socket: {error}"),
            };
            if let Err(error) = stream.set_nonblocking(true) {
                log::warn!("the control socket's client: {error}");
                continue;
            }
            if self.clients.len() == MOST_CLIENTS {
                log::warn!("too many clients on the control socket, so the one there longest is dropped");
                self.clients.remove(0);
            }
            self.clients.push(Client { stream, line: Vec::with_capacity(MOST_LINE_BYTES), since: now });
        }
    }
}

/// Reads what a client has sent, up to the limit. A client that closed its end after a line with no
/// newline is taken at its word.
fn hear(client: &mut Client) -> Heard {
    let mut chunk = [0; MOST_LINE_BYTES];
    loop {
        let room = MOST_LINE_BYTES - client.line.len();
        if room == 0 {
            return Heard::Nothing;
        }
        match client.stream.read(&mut chunk[..room]) {
            Ok(0) if client.line.is_empty() => return Heard::Closed,
            Ok(0) => return Heard::Line(client.line.len()),
            Ok(read) => {
                let start = client.line.len();
                client.line.extend_from_slice(&chunk[..read]);
                if let Some(at) = client.line[start..].iter().position(|&byte| byte == b'\n') {
                    return Heard::Line(start + at);
                }
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => return Heard::Nothing,
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(_) => return Heard::Closed,
        }
    }
}
