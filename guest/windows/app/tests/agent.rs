//! The agent as it runs in a guest: the program itself, asked over a socket as the host asks it, with
//! Windows' own PowerShell for its scripts. It serves on this PC's loopback, with a port and a token
//! file of the test's. Only on Windows, where CI runs it.
#![cfg(windows)]

use guesthouse_basics::text::base64_encode;
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

const TOKEN: &str = "0123456789abcdef0123456789abcdef";
const NEXT_TOKEN: &str = "fedcba9876543210fedcba9876543210";
/// PowerShell takes a while to start on a busy PC.
const PATIENCE: Duration = Duration::from_secs(60);
/// The agent looks at its files every second.
const NOTICED: Duration = Duration::from_secs(20);

/// The program's folder in a guest, with a copy of the program and a token, and the agent in it. Both
/// go when this does.
struct Guest {
    folder: PathBuf,
    port: u16,
    agent: Child,
}

impl Guest {
    fn new(copy: &str, more: &[&str]) -> Self {
        let guest = Self::with_host("127.0.0.1", copy, more);
        assert_eq!(guest.ask(TOKEN, "'up'"), "up");
        guest
    }

    /// An agent that listens, for a host at this address.
    fn with_host(host: &str, copy: &str, more: &[&str]) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let folder =
            std::env::temp_dir().join(format!("guesthouse-agent-test-{}-{number}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::copy(env!("CARGO_BIN_EXE_guesthouse-guest"), folder.join(copy)).unwrap();
        std::fs::write(folder.join("token.txt"), format!("{TOKEN}\r\n")).unwrap();
        // Free a moment ago, which is as near as a port to give another program gets.
        let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap().local_addr().unwrap().port();
        let agent = Command::new(folder.join(copy))
            .args(["agent", "--any-machine", "--host-address", host, "--listen-address", "127.0.0.1"])
            .args(["--port", &port.to_string(), "--port-path", "", "--token-file"])
            .arg(folder.join("token.txt"))
            .args(more)
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        let mut guest = Self { folder, port, agent };
        let until = Instant::now() + PATIENCE;
        while TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_err() {
            assert!(guest.agent.try_wait().unwrap().is_none(), "the agent ended before it listened");
            assert!(Instant::now() < until, "the agent never listened");
            std::thread::sleep(Duration::from_millis(100));
        }
        guest
    }

    fn file(&self, name: &str) -> PathBuf {
        self.folder.join(name)
    }

    /// What the agent answers, without the space around it; nothing where it takes no notice, and either
    /// closes or cuts the connection off.
    fn ask(&self, token: &str, script: &str) -> String {
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port)).unwrap();
        stream.set_read_timeout(Some(PATIENCE)).unwrap();
        let mut answer = Vec::new();
        let done = writeln!(stream, "{token} {}", base64_encode(script.as_bytes()))
            .and_then(|()| stream.take(8 << 20).read_to_end(&mut answer));
        if let Err(error) = done {
            let cut = [ErrorKind::ConnectionReset, ErrorKind::ConnectionAborted].contains(&error.kind());
            assert!(cut, "the agent closes once it has answered: {error}");
        }
        String::from_utf8_lossy(&answer).trim().to_owned()
    }

    /// The agent's exit code, once it ends by itself.
    fn ended(&mut self) -> Option<i32> {
        let until = Instant::now() + NOTICED;
        while Instant::now() < until {
            if let Some(status) = self.agent.try_wait().unwrap() {
                return status.code();
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        None
    }
}

impl Drop for Guest {
    fn drop(&mut self) {
        let _ = self.agent.kill();
        let _ = self.agent.wait();
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

fn quoted(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "''"))
}

#[test]
fn a_script_runs_with_the_token_and_not_without() {
    let guest = Guest::new("guesthouse-guest.exe", &[]);
    assert_eq!(guest.ask(TOKEN, "'ran it'"), "ran it");
    assert_eq!(guest.ask(NEXT_TOKEN, "'ran it'"), "");
}

/// The firewall lets only the host's address in, and so does the agent, token or not.
#[test]
fn a_caller_that_is_not_the_host_gets_nothing() {
    let guest = Guest::with_host("127.0.0.2", "guesthouse-guest.exe", &[]);
    assert_eq!(guest.ask(TOKEN, "'ran it'"), "");
}

/// The host gives a guest a new token by a script that writes the file, and asks with the new one next.
#[test]
fn a_new_token_counts_from_the_next_request() {
    let guest = Guest::new("guesthouse-guest.exe", &[]);
    let file = quoted(&guest.file("token.txt"));
    let said = guest.ask(TOKEN, &format!("Set-Content -LiteralPath {file} -Value '{NEXT_TOKEN}'; 'changed'"));
    assert_eq!(said, "changed");
    assert_eq!(guest.ask(NEXT_TOKEN, "'ran it'"), "ran it");
    assert_eq!(guest.ask(TOKEN, "'ran it'"), "", "the old one is nobody's now");
}

#[test]
fn callers_that_say_nothing_hold_nobody_up() {
    let guest = Guest::new("guesthouse-guest.exe", &[]);
    let silent: Vec<TcpStream> =
        (0..3).map(|_| TcpStream::connect((Ipv4Addr::LOCALHOST, guest.port)).unwrap()).collect();
    let asked = Instant::now();
    assert_eq!(guest.ask(TOKEN, "'ran it'"), "ran it");
    assert!(asked.elapsed() < Duration::from_secs(5), "it waited {:?} behind them", asked.elapsed());
    drop(silent);
}

/// A file goes to the guest inside a script, in Base64.
#[test]
fn a_request_of_megabytes_is_taken_whole() {
    let guest = Guest::new("guesthouse-guest.exe", &[]);
    let text = "a".repeat(3 << 20);
    assert_eq!(guest.ask(TOKEN, &format!("'{text}'.Length")), text.len().to_string());
}

/// The service starts the agent again once it ends itself, so a program sent anew is the one that runs.
/// The one that runs can't be written over: guest-tools.ps1 renames it and puts the new one in its place.
#[test]
fn an_agent_ends_for_its_new_program_when_the_service_asked_it_to() {
    for (more, code) in [(&["--restart-on-change"][..], Some(0)), (&[][..], None)] {
        let mut guest = Guest::new("guesthouse-guest.exe", more);
        let program = guest.file("guesthouse-guest.exe");
        std::fs::rename(&program, guest.file("guesthouse-guest.exe.old-1")).unwrap();
        std::fs::write(&program, "a new program").unwrap();
        assert_eq!(guest.ended(), code, "{more:?}");
        if code.is_none() {
            assert_eq!(guest.ask(TOKEN, "'still here'"), "still here");
        }
    }
}

/// The service's own copy is the agent while the program is missing, and ends once a start has sent it.
#[test]
fn the_services_copy_gives_way_when_the_program_is_back() {
    let mut guest = Guest::new("guesthouse-agent-0123456789ab.exe", &["--restart-on-change"]);
    assert_eq!(guest.ask(TOKEN, "'ran it'"), "ran it");
    std::fs::write(guest.file("guesthouse-guest.exe"), "the program").unwrap();
    assert_eq!(guest.ended(), Some(0));
}

#[test]
fn an_agent_with_no_token_says_so_and_ends() {
    let mut guest = Guest::new("guesthouse-guest.exe", &[]);
    let empty = guest.file("empty.txt");
    std::fs::write(&empty, "\r\n").unwrap();
    let _ = guest.agent.kill();
    let status = Command::new(guest.file("guesthouse-guest.exe"))
        .args(["agent", "--any-machine", "--port", &guest.port.to_string(), "--token-file"])
        .arg(&empty)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(2));
}
