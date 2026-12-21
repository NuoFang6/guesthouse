// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! The agent's Unix socket: what the app talks to when the agent was not started by launchd.
//! One request or event per line, as in `protocol`. Each connection hears every state change
//! from the moment it connects, and its answers share the line with them.
//!
//! The same file holds the other end, `Connection`, which the app uses.

use crate::agent::Agent;
use guesthouse_basics::capped_line::read_capped_line;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};

/// A fresh agent that nobody has talked to, and one left with nothing to do, goes after this.
const IDLE_LIMIT: Duration = Duration::from_secs(10);
/// As in the XPC agent, check for system wake and idle exit once a second.
/// A connection wakes poll immediately.
const HOUSEKEEPING_MS: libc::c_int = 1000;

/// Why `serve` did not run.
#[derive(Debug)]
pub enum ServeError {
    /// Another agent holds the lock.
    AlreadyRunning,
    Io(io::Error),
}

impl From<io::Error> for ServeError {
    fn from(error: io::Error) -> Self {
        ServeError::Io(error)
    }
}

/// Answers on the socket at `path` until the agent has been idle for ten seconds. Takes the
/// lock `path` + ".lock" first, so two agents never share a socket.
pub fn serve(agent: &Agent, path: &Path) -> Result<(), ServeError> {
    let (listener, lock) = listen(path)?;
    listener.set_nonblocking(true)?;
    let mut idle_since = Instant::now();
    loop {
        let mut fd = libc::pollfd { fd: listener.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: listener owns the descriptor and fd has room for one result.
        let ready = unsafe { libc::poll(&raw mut fd, 1, HOUSEKEEPING_MS) };
        if ready < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error.into());
        }
        if ready > 0 {
            match listener.accept() {
                Ok((stream, _)) => {
                    // Only this user's own programs may talk to the agent, whatever the file's mode.
                    if !peer_is_this_user(&stream) {
                        continue;
                    }
                    // A socket accepted from a non-blocking listener is non-blocking on macOS too.
                    stream.set_nonblocking(false)?;
                    let agent = agent.clone();
                    thread::spawn(move || talk(&agent, stream));
                    idle_since = Instant::now();
                }
                Err(error)
                    if matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => {}
                Err(error) => return Err(error.into()),
            }
        }
        agent.check_for_wake();
        if !agent.is_idle() {
            idle_since = Instant::now();
        } else if idle_since.elapsed() >= IDLE_LIMIT {
            let _ = remove_socket(path);
            drop(lock);
            return Ok(());
        }
    }
}

/// The mode of the socket, and of the folder it is in: this user only.
const SOCKET_MODE: u32 = 0o600;
const FOLDER_MODE: u32 = 0o700;

/// Prepare the folder before opening the lock, including on the first launch.
fn listen(path: &Path) -> Result<(UnixListener, File), ServeError> {
    if let Some(folder) = path.parent().filter(|f| !f.as_os_str().is_empty()) {
        fs::create_dir_all(folder)?;
        fs::set_permissions(folder, fs::Permissions::from_mode(FOLDER_MODE))?;
    }
    let lock = lock_file(&path.with_extension("lock"))?;
    remove_socket(path)?;
    // The private parent protects the socket until chmod. Other threads may already
    // be watching adopted machines, so leave the process-wide umask alone.
    let listener = UnixListener::bind(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(SOCKET_MODE))?;
    Ok((listener, lock))
}

/// Only while holding the agent lock. Leave an unrelated entry in place.
fn remove_socket(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
        Ok(meta) if meta.file_type().is_socket() => fs::remove_file(path),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("The agent needs a socket at {}. Move the existing item first.", path.display()),
        )),
    }
}

/// Whether the program on the other end of `stream` runs as the user this agent runs as.
fn peer_is_this_user(stream: &UnixStream) -> bool {
    let (mut uid, mut gid) = (0 as libc::uid_t, 0 as libc::gid_t);
    // SAFETY: getpeereid reads the descriptor's peer credentials into the two integers.
    let found = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) } == 0;
    // SAFETY: geteuid has no arguments and cannot fail.
    found && uid == unsafe { libc::geteuid() }
}

fn lock_file(path: &Path) -> Result<File, ServeError> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 {
        return Err(io::Error::other("expected a regular agent lock file with one name").into());
    }
    // SAFETY: flock on a descriptor we own; the lock goes when the file is closed.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let error = io::Error::last_os_error();
        return Err(if error.kind() == io::ErrorKind::WouldBlock {
            ServeError::AlreadyRunning
        } else {
            error.into()
        });
    }
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    Ok(file)
}

/// The longest response or event read by a socket client.
const MOST_REPLY: usize = 1 << 20;

/// One connection: a writer thread owns the socket's output, so answers and events never mix
/// in the middle of a line.
fn talk(agent: &Agent, stream: UnixStream) {
    let Ok(output) = stream.try_clone() else {
        return;
    };
    let (sender, receiver) = mpsc::channel::<String>();
    let subscription = agent.subscribe(sender.clone());
    thread::spawn(move || write_lines(output, receiver));
    let mut reader = BufReader::new(stream);
    while let Ok(Some(line)) = read_capped_line(&mut reader, crate::protocol::MAX_REQUEST_BYTES) {
        if line.trim().is_empty() {
            continue;
        }
        if sender.send(agent.handle(&line)).is_err() {
            break;
        }
    }
    // Dropping the subscription and the sender ends the writer.
    drop(subscription);
}

fn write_lines(mut output: UnixStream, receiver: Receiver<String>) {
    for line in receiver {
        if output.write_all(line.as_bytes()).and_then(|()| output.write_all(b"\n")).is_err() {
            break;
        }
    }
    let _ = output.shutdown(std::net::Shutdown::Both);
}

/// The app's end: lines in, lines out. A thread reads the socket so `receive` can time out.
pub struct Connection {
    output: UnixStream,
    lines: Receiver<io::Result<String>>,
}

impl Connection {
    /// Connects to the agent's socket, which must be there already.
    pub fn open(path: &Path) -> io::Result<Connection> {
        let stream = UnixStream::connect(path)?;
        let input = stream.try_clone()?;
        let (sender, lines) = mpsc::channel();
        thread::spawn(move || read_lines(input, sender));
        Ok(Connection { output: stream, lines })
    }

    /// The process id of the agent at the other end of the socket.
    pub fn peer_pid(&self) -> Option<i32> {
        use std::os::fd::AsRawFd;
        let mut pid: libc::pid_t = 0;
        let mut size = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
        // SAFETY: the socket is open for as long as `self`, and `pid` has room for its answer.
        let failed = unsafe {
            libc::getsockopt(
                self.output.as_raw_fd(),
                libc::SOL_LOCAL,
                libc::LOCAL_PEERPID,
                (&mut pid as *mut libc::pid_t).cast(),
                &mut size,
            )
        } != 0;
        (!failed && pid > 0).then_some(pid)
    }

    pub fn send(&self, line: &str) -> io::Result<()> {
        (&self.output).write_all(format!("{line}\n").as_bytes())
    }

    /// The next line, `Ok(None)` after `timeout` with nothing, or an error once the agent has
    /// hung up.
    pub fn receive(&self, timeout: Duration) -> io::Result<Option<String>> {
        match self.lines.recv_timeout(timeout) {
            Ok(line) => line.map(Some),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err(closed()),
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        let _ = self.output.shutdown(std::net::Shutdown::Both);
    }
}

fn read_lines(input: UnixStream, sender: Sender<io::Result<String>>) {
    let mut reader = BufReader::new(input);
    while let Some(line) = read_capped_line(&mut reader, MOST_REPLY).transpose() {
        let failed = line.is_err();
        if sender.send(line).is_err() || failed {
            return;
        }
    }
    let _ = sender.send(Err(closed()));
}

fn closed() -> io::Error {
    io::Error::new(io::ErrorKind::UnexpectedEof, "the agent closed the connection")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_start_competition_and_stale_socket_recovery() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let path = dir.path().join("support/agent.sock");
        let owner = listen(&path).unwrap();
        assert_eq!(fs::metadata(path.with_extension("lock")).unwrap().mode() & 0o777, 0o600);
        assert!(matches!(listen(&path), Err(ServeError::AlreadyRunning)));
        assert!(fs::symlink_metadata(&path).unwrap().file_type().is_socket());
        drop(owner);
        let _next = listen(&path).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, SOCKET_MODE);
    }

    #[test]
    fn a_non_socket_is_preserved_and_named_in_the_error() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let path = dir.path().join("agent.sock");
        fs::write(&path, "keep").unwrap();
        let ServeError::Io(e) = listen(&path).unwrap_err() else { panic!("no other agent") };
        assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
        assert!(e.to_string().contains("agent.sock"));
        assert_eq!(fs::read_to_string(&path).unwrap(), "keep");
    }
}
