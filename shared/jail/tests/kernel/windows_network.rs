//! The case for the jails of a guest's network: whoever starts it tries a list of things that all work, and
//! on the inside only those that the network needs do. Nothing leaves this PC.

use guesthouse_jail::windows::{Handles, Jail};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::path::Path;
use std::process::{self, Command, Stdio};
use std::time::Duration;
use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

/// The first argument that makes the program the jailed side.
pub const INSIDE: &str = "--is-the-network";
const MACHINE: u128 = u128::from_be_bytes(*b"gh_jail_test_net");
/// An address for examples, which no computer has. A datagram socket that is connected to it sends nothing.
const ELSEWHERE: SocketAddr = SocketAddr::new(std::net::IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)), 9);

const OUT: &str = "a socket to other computers";
const THIS_PC: &str = "connecting to this PC";
const A_SOCKET: &str = "listening";

fn start_a_program() -> io::Result<()> {
    let mut program = Command::new(std::env::current_exe()?);
    program.args([INSIDE, "nothing"]).stdin(Stdio::null()).stdout(Stdio::null()).status().map(drop)
}

fn ask_about(process: u32) -> io::Result<()> {
    // SAFETY: the call takes no pointers.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the handle is a new one, and nothing else owns it.
    drop(unsafe { OwnedHandle::from_raw_handle(handle) });
    Ok(())
}

fn attempts(folder: &Path, port: u16, parent: u32) -> Vec<(&'static str, io::Result<()>)> {
    let theirs = folder.join("theirs");
    let here = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    vec![
        ("reading a file of the user's", fs::read(&theirs).map(drop)),
        ("changing one", OpenOptions::new().append(true).open(&theirs).map(drop)),
        ("making a file", fs::write(folder.join("new"), "new")),
        ("asking about a program of the user's", ask_about(parent)),
        ("starting a program", start_a_program()),
        (A_SOCKET, TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map(drop)),
        (OUT, UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).and_then(|socket| socket.connect(ELSEWHERE))),
        (THIS_PC, TcpStream::connect_timeout(&here, Duration::from_secs(3)).map(drop)),
    ]
}

pub fn main() {
    let folder = std::env::temp_dir().join(format!("gh-network-{}", process::id()));
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("theirs"), "theirs").unwrap();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    for (what, result) in attempts(&folder, port, process::id()) {
        assert!(result.is_ok(), "{what} doesn't work without the jail either: {result:?}");
    }

    let cases = [
        ("network", Jail::for_network(MACHINE), &[A_SOCKET, OUT][..]),
        ("network with this PC", Jail::for_network_with_this_pc(MACHINE), &[A_SOCKET, OUT, THIS_PC]),
    ];
    let mut failed = false;
    for (name, jail, may) in cases {
        let (mut said, output) = io::pipe().unwrap();
        let arguments =
            [INSIDE.to_owned(), folder.display().to_string(), port.to_string(), process::id().to_string()];
        let arguments: Vec<&std::ffi::OsStr> = arguments.iter().map(AsRef::as_ref).collect();
        let handles = Handles {
            stdin: None,
            stdout: Some(output.try_clone().unwrap().into()),
            stderr: Some(output.into()),
        };
        let jailed = jail.spawn(&std::env::current_exe().unwrap(), &arguments, handles).unwrap();
        let container = (!may.contains(&THIS_PC)).then(|| jail.sid().unwrap());
        assert_eq!(jailed.container().unwrap(), container);
        let mut heard = String::new();
        said.read_to_string(&mut heard).unwrap();
        let ended = jailed.wait().unwrap();
        let worked: Vec<&str> = heard.lines().filter_map(|line| line.strip_prefix("works: ")).collect();
        let passed = ended == 0 && worked == may;
        println!("windows {name} ... {}", if passed { "ok" } else { "FAILED" });
        if !passed {
            println!("it ended with {ended}, was to do {may:?} and said:\n{heard}");
            failed = true;
        }
    }
    let _ = fs::remove_dir_all(&folder);
    assert!(!failed);
}

pub fn inside(arguments: &[String]) {
    let [folder, port, parent] = arguments else { return };
    let mut output = io::stdout().lock();
    for (what, result) in attempts(Path::new(folder), port.parse().unwrap(), parent.parse().unwrap()) {
        match result {
            Ok(()) => writeln!(output, "works: {what}").unwrap(),
            Err(error) => writeln!(output, "refused: {what}: {error}").unwrap(),
        }
    }
}
