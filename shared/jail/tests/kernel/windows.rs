//! The case for Windows' jail: the test program runs itself jailed, and from inside it tries what
//! the jail must allow and what it must refuse.

use guesthouse_jail::windows::{Applied, Handles, Jail, applied};
use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io::{self, BufRead, ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::windows::io::OwnedHandle;
use std::path::Path;
use std::process::{self, Command};
use std::time::Duration;

/// The first argument that makes the program the jailed side.
const INSIDE: &str = "--inside-the-jail";
/// What it should find there: every promise, or all but the one that a graphics card can't do with.
const WHOLE: &str = "whole";
pub const WITH_WIN32K: &str = "with-win32k";
const PROFILE: &str = "guesthouse.jail-test";
const CONNECT_SECONDS: u64 = 3;

pub fn main() {
    let arguments: Vec<String> = env::args().skip(1).collect();
    if arguments.first().map(String::as_str) == Some(INSIDE) {
        inside(Path::new(&arguments[1]), arguments[2].parse().unwrap(), &arguments[3]);
        return;
    }
    try_jail(&Jail::new(PROFILE), &[], "windows jail", WHOLE);
}

/// `first` are the arguments of a program in the jail that starts the one that tries, if it isn't that itself.
pub fn try_jail(jail: &Jail, first: &[&str], name: &str, kind: &str) {
    let folder = env::temp_dir().join(format!("gh-jail-{}", process::id()));
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("theirs"), "theirs").unwrap();
    // A file every application package may read, as most of Program Files is.
    let packages = folder.join("packages");
    fs::write(&packages, "packages").unwrap();
    let granted = Command::new("icacls").arg(&packages).args(["/grant", "*S-1-15-2-1:(R)"]).output().unwrap();
    assert!(granted.status.success(), "{}", String::from_utf8_lossy(&granted.stdout));
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port().to_string();

    let (child_input, mut to_child) = io::pipe().unwrap();
    let (mut from_child, child_output) = io::pipe().unwrap();
    let child_errors = child_output.try_clone().unwrap();
    let handles = Handles {
        stdin: Some(OwnedHandle::from(child_input)),
        stdout: Some(OwnedHandle::from(child_output)),
        stderr: Some(OwnedHandle::from(child_errors)),
    };
    let program = env::current_exe().unwrap();
    let mut arguments: Vec<&OsStr> = first.iter().map(OsStr::new).collect();
    arguments.extend([OsStr::new(INSIDE), folder.as_os_str(), OsStr::new(&port), OsStr::new(kind)]);
    let jailed = jail.spawn(&program, &arguments, handles).unwrap();
    to_child
        .write_all(
            b"ping
",
        )
        .unwrap();
    drop(to_child);
    let mut said = String::new();
    from_child.read_to_string(&mut said).unwrap();
    let code = jailed.wait().unwrap();
    let _ = fs::remove_dir_all(&folder);

    assert!(!applied().whole(), "the test's own process isn't jailed, so the check can tell");
    let passed = code == 0 && said.contains("pong");
    println!("{name} ... {}", if passed { "ok" } else { "FAILED" });
    assert!(
        passed,
        "the jailed side exited {code} and said:
{said}"
    );
}

#[allow(clippy::disallowed_methods)] // the line is the test's own
fn inside(folder: &Path, port: u16, kind: &str) {
    let mut line = String::new();
    io::stdin().lock().read_line(&mut line).unwrap();
    assert_eq!(line.trim(), "ping", "its own input reaches it");
    let got = applied();
    assert_eq!(got.no_win32k_calls, kind == WHOLE);
    assert!(Applied { no_win32k_calls: true, ..got }.whole(), "Windows says the rest is all there: {got:?}");

    assert!(refused(fs::read(folder.join("theirs"))), "a user's file can't be read");
    assert!(refused(fs::read(folder.join("packages"))), "nor one granted to all application packages");
    assert!(refused(fs::write(folder.join("new"), "")), "a user's folder can't be written");
    assert!(Command::new(env::current_exe().unwrap()).spawn().is_err(), "nothing can be started");
    let address = SocketAddr::from(([127, 0, 0, 1], port));
    // In a less privileged container Windows' sockets don't start at all, which std takes as a panic.
    std::panic::set_hook(Box::new(|_| {}));
    let connected = std::panic::catch_unwind(|| {
        TcpStream::connect_timeout(&address, Duration::from_secs(CONNECT_SECONDS)).is_ok()
    });
    drop(std::panic::take_hook());
    assert!(!connected.unwrap_or(false), "there's no network, not even loopback");

    println!("pong");
    io::stdout().flush().unwrap();
}

fn refused(result: io::Result<impl Sized>) -> bool {
    matches!(result, Err(error) if error.kind() == ErrorKind::PermissionDenied)
}
