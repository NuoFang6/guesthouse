//! The control socket over a real socket, with this test playing the app.

#![cfg(target_os = "linux")]

use guesthouse_backend::Backend;
use guesthouse_backend_standin::{SparseMemory, StandIn};
use guesthouse_core::{Config, MemoryLimits, Session};
use guesthouse_daemon::park::{self, Op, State};
use guesthouse_daemon::router::Router;
use guesthouse_daemon::server::Server;
use guesthouse_daemon::slot::{CONTROL_SOCKET, PARKED_NOTE, control_beside};
use std::env;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process;
use std::thread;
use std::time::{Duration, Instant};

const STEP: Option<Duration> = Some(Duration::from_millis(10));
const PATIENCE: Duration = Duration::from_secs(5);

type TestServer = Server<StandIn, SparseMemory>;

/// A run folder in a scratch folder of its own, which the control folder goes beside.
fn run_folder(name: &str) -> PathBuf {
    let scratch = env::temp_dir().join(format!("guesthouse-control-{}-{name}", process::id()));
    let _ = fs::remove_dir_all(&scratch);
    scratch.join("run")
}

/// Takes away the run folder's scratch folder, and the control folder with it.
fn remove(run_folder: &Path) {
    fs::remove_dir_all(run_folder.parent().unwrap()).unwrap();
}

fn server(folder: &Path) -> TestServer {
    let backend = StandIn::new();
    let limits = MemoryLimits::new(backend.facts(), None, 1 << 30);
    let session = Session::new(backend, SparseMemory::new(1 << 41), Config::new(limits));
    Server::bind(folder, Router::new(session)).unwrap()
}

/// Runs `client` on a thread of its own while the server serves on this one.
fn while_serving<T: Send + 'static>(
    server: &mut TestServer,
    client: impl FnOnce() -> T + Send + 'static,
) -> T {
    let client = thread::spawn(client);
    let end = Instant::now() + 2 * PATIENCE;
    while !client.is_finished() {
        assert!(Instant::now() < end, "the client is still waiting");
        server.step(STEP).unwrap();
    }
    client.join().unwrap()
}

fn ask(server: &mut TestServer, folder: &Path, op: Op) -> State {
    let folder = folder.to_owned();
    while_serving(server, move || park::ask(&folder, op, PATIENCE)).unwrap()
}

/// Sends `bytes` as they are and gives whatever comes back before the daemon closes.
fn exchange(folder: &Path, bytes: &[u8]) -> String {
    let mut stream = UnixStream::connect(control_beside(folder).join(CONTROL_SOCKET)).unwrap();
    stream.set_read_timeout(Some(PATIENCE)).unwrap();
    stream.write_all(bytes).unwrap();
    read_to_close(&mut stream)
}

/// What comes before the daemon closes. A close with what the daemon never read is a reset, which
/// ends it as well.
fn read_to_close(stream: &mut UnixStream) -> String {
    let mut got = Vec::new();
    let mut chunk = [0; 64];
    while let Ok(read) = stream.read(&mut chunk) {
        if read == 0 {
            break;
        }
        got.extend_from_slice(&chunk[..read]);
    }
    String::from_utf8(got).unwrap()
}

fn exchanged(server: &mut TestServer, folder: &Path, bytes: &[u8]) -> String {
    let (folder, bytes) = (folder.to_owned(), bytes.to_vec());
    while_serving(server, move || exchange(&folder, &bytes))
}

#[test]
fn only_its_owner_can_reach_the_socket_and_a_daemon_starts_unparked() {
    let folder = run_folder("modes");
    let control = control_beside(&folder);
    fs::create_dir_all(&folder).unwrap();
    fs::create_dir_all(&control).unwrap();
    fs::set_permissions(&control, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(control.join(PARKED_NOTE), "1\n").unwrap();
    let server = server(&folder);
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&control.join(CONTROL_SOCKET)), 0o600);
    assert_eq!(mode(&control), 0o700, "a control folder that was there is closed to others");
    assert!(!folder.join(CONTROL_SOCKET).exists(), "nothing of it in the run folder, which QEMU writes in");
    assert_eq!(park::read_note(&folder), None, "what a daemon before it left is gone");
    drop(server);
    remove(&folder);
}

#[test]
fn park_status_and_unpark_say_how_things_stand_and_the_note_follows() {
    let folder = run_folder("ops");
    let mut server = server(&folder);
    let running = State { parked: false, settled: true };
    let parked = State { parked: true, settled: true };
    assert_eq!(ask(&mut server, &folder, Op::Status), running);
    assert_eq!(ask(&mut server, &folder, Op::Park), parked);
    assert!(server.router().session().is_paused());
    assert_eq!(park::read_note(&folder), Some(process::id()));
    assert_eq!(ask(&mut server, &folder, Op::Park), parked, "parking twice is parked");
    assert_eq!(ask(&mut server, &folder, Op::Status), parked);
    assert_eq!(ask(&mut server, &folder, Op::Unpark), running);
    assert!(!server.router().session().is_paused());
    assert_eq!(park::read_note(&folder), None);
    assert_eq!(ask(&mut server, &folder, Op::Unpark), running, "unparking twice is running");
    drop(server);
    remove(&folder);
}

#[test]
fn a_line_that_is_no_request_is_refused_and_changes_nothing() {
    let folder = run_folder("malformed");
    let mut server = server(&folder);
    for line in [&b"{\"op\":\"stop\"}\n"[..], b"park\n", b"\xff\n", b"{\"op\":\"park\"}x\n", b"\n"] {
        assert_eq!(exchanged(&mut server, &folder, line), "{\"ok\":false,\"error\":\"malformed\"}\n");
    }
    assert!(!server.router().session().is_paused());
    let state = ask(&mut server, &folder, Op::Status);
    assert!(!state.parked, "it still answers");
    drop(server);
    remove(&folder);
}

#[test]
fn a_line_past_the_limit_is_refused() {
    let folder = run_folder("long");
    let mut server = server(&folder);
    let long = vec![b' '; 64 * park::MOST_LINE_BYTES];
    assert_eq!(exchanged(&mut server, &folder, &long), "{\"ok\":false,\"error\":\"too long\"}\n");
    // Space alone is allowed between the parts, so this would be a request but for its length.
    let mut padded = vec![b' '; park::MOST_LINE_BYTES];
    padded.extend_from_slice(b"{\"op\":\"park\"}\n");
    assert_eq!(exchanged(&mut server, &folder, &padded), "{\"ok\":false,\"error\":\"too long\"}\n");
    assert!(!server.router().session().is_paused());
    drop(server);
    remove(&folder);
}

#[test]
fn a_client_that_says_nothing_holds_nobody_up_and_is_let_go() {
    let folder = run_folder("silent");
    let mut server = server(&folder);
    let client_folder = folder.clone();
    let (answered, after, silent) = while_serving(&mut server, move || {
        let mut silent = UnixStream::connect(control_beside(&client_folder).join(CONTROL_SOCKET)).unwrap();
        silent.set_read_timeout(Some(PATIENCE)).unwrap();
        let asked = Instant::now();
        let answered = park::ask(&client_folder, Op::Park, PATIENCE).unwrap();
        let after = asked.elapsed();
        (answered, after, read_to_close(&mut silent))
    });
    assert!(answered.parked);
    assert!(after < Duration::from_millis(500), "the silent client held up the next for {after:?}");
    assert_eq!(silent, "{\"ok\":false,\"error\":\"too slow\"}\n");
    assert!(server.router().session().is_paused());
    drop(server);
    remove(&folder);
}

#[test]
fn a_client_that_goes_at_once_or_sends_without_a_newline_is_no_trouble() {
    let folder = run_folder("gone");
    let mut server = server(&folder);
    let client_folder = folder.clone();
    while_serving(&mut server, move || {
        drop(UnixStream::connect(control_beside(&client_folder).join(CONTROL_SOCKET)))
    });
    let client_folder = folder.clone();
    let answer = while_serving(&mut server, move || {
        let mut stream = UnixStream::connect(control_beside(&client_folder).join(CONTROL_SOCKET)).unwrap();
        stream.set_read_timeout(Some(PATIENCE)).unwrap();
        stream.write_all(b"{\"op\":\"status\"}").unwrap();
        stream.shutdown(std::net::Shutdown::Write).unwrap();
        read_to_close(&mut stream)
    });
    assert_eq!(answer, State { parked: false, settled: true }.line());
    drop(server);
    remove(&folder);
}

#[test]
fn many_clients_at_once_cost_only_the_oldest() {
    let folder = run_folder("many");
    let mut server = server(&folder);
    let client_folder = folder.clone();
    let answered = while_serving(&mut server, move || {
        let silent: Vec<UnixStream> = (0..16)
            .map(|_| UnixStream::connect(control_beside(&client_folder).join(CONTROL_SOCKET)).unwrap())
            .collect();
        let answered = park::ask(&client_folder, Op::Status, PATIENCE);
        drop(silent);
        answered
    });
    assert!(!answered.unwrap().parked);
    drop(server);
    remove(&folder);
}
