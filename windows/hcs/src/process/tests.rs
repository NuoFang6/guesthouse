//! Windows' own `cmd.exe` and `ping.exe` are the programs.

use super::*;
use crate::job::Job;
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::thread;
use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};

const LIMIT: Duration = Duration::from_secs(60);

fn system(program: &str) -> std::path::PathBuf {
    Path::new(&std::env::var_os("SystemRoot").unwrap()).join("System32").join(program)
}

/// What comes out of `pipe` until every end that writes to it has closed, or an error if that takes longer
/// than `patience`.
fn all_of(mut pipe: io::PipeReader, patience: Duration) -> Result<String, RecvTimeoutError> {
    let (send, said) = channel();
    thread::spawn(move || {
        let mut all = String::new();
        let _ = pipe.read_to_string(&mut all);
        let _ = send.send(all);
    });
    said.recv_timeout(patience)
}

#[test]
fn a_program_says_its_errors_and_its_exit_code() {
    let job = Job::new().unwrap();
    let (errors, write) = io::pipe().unwrap();
    let process = job.start(&system("cmd.exe"), &["/d", "/c", "echo went wrong>&2& exit 7"], write.into());
    let process = process.unwrap();
    assert_eq!(process.ended_within(LIMIT).unwrap(), Some(7));
    assert_eq!(process.try_wait().unwrap(), Some(7));
    // This process kept no end of its own.
    assert_eq!(all_of(errors, LIMIT).unwrap(), "went wrong\r\n");
    let (_, write) = io::pipe().unwrap();
    let error = job.start(Path::new(r"C:\no such folder\no.exe"), &[""; 0], write.into()).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::NotFound);
}

/// As a VMM and a viewer that start at the same time have, each for the other.
#[test]
fn a_program_does_not_get_what_another_is_to_inherit() {
    let (others, write) = io::pipe().unwrap();
    let write = OwnedHandle::from(write);
    // SAFETY: our own handle.
    check(unsafe { SetHandleInformation(write.as_raw_handle(), HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) })
        .unwrap();
    let job = Job::new().unwrap();
    let (_errors, mine) = io::pipe().unwrap();
    let waits = ["-n", "600", "127.0.0.1"];
    let process = job.start(&system("ping.exe"), &waits, mine.into()).unwrap();
    // The standard library's way does hand it down, so this one could have got it.
    let mut inherits = Command::new(system("ping.exe"));
    inherits.args(waits).creation_flags(CREATE_NO_WINDOW).stdin(Stdio::null()).stdout(Stdio::null());
    let mut inherits = inherits.spawn().unwrap();
    drop(write);
    let (send, closed) = channel();
    thread::spawn(move || send.send(all_of(others, LIMIT * 2)));
    let before = closed.recv_timeout(Duration::from_millis(500));
    inherits.kill().unwrap();
    let _ = inherits.wait();
    let after = closed.recv_timeout(LIMIT);
    assert_eq!(process.try_wait().unwrap(), None, "it runs on");
    assert!(before.is_err(), "nothing held the pipe open");
    assert_eq!(after, Ok(Ok(String::new())), "it holds what it wasn't given");
}

/// As curl or dism, started by the service while it starts a viewer or a VMM.
#[test]
fn a_program_of_the_standard_librarys_waits_until_anothers_handles_are_its_own_again() {
    let (others, write) = io::pipe().unwrap();
    let write = OwnedHandle::from(write);
    let given = Given::new(&[write.as_handle()], None).unwrap();
    let mut command = Command::new(system("ping.exe"));
    command.args(["-n", "600", "127.0.0.1"]).creation_flags(CREATE_NO_WINDOW);
    command.stdin(Stdio::null()).stdout(Stdio::null());
    let (send, started) = channel();
    thread::spawn(move || send.send(start_apart(|| command.spawn().unwrap())));
    assert!(started.recv_timeout(Duration::from_millis(300)).is_err(), "it didn't wait");
    drop(given);
    let mut program = started.recv_timeout(LIMIT).unwrap();
    drop(write);
    let closed = all_of(others, Duration::from_secs(10));
    let runs = program.try_wait().unwrap().is_none();
    program.kill().unwrap();
    program.wait().unwrap();
    assert!(runs, "it had ended already");
    assert_eq!(closed, Ok(String::new()), "it holds what it wasn't given");
}

#[test]
fn a_program_is_in_its_job_from_the_start_and_ends_with_it() {
    let job = Job::new().unwrap();
    let start = |job: &Job| {
        let (_, errors) = io::pipe().unwrap();
        job.start(&system("ping.exe"), &["-n", "600", "127.0.0.1"], errors.into()).unwrap()
    };
    let process = start(&job);
    assert_eq!(process.try_wait().unwrap(), None);
    // At once, with nothing in between that could have put it there.
    job.end().unwrap();
    assert!(process.ended_within(LIMIT).unwrap().is_some());
    let process = start(&job);
    drop(job);
    assert!(process.ended_within(LIMIT).unwrap().is_some());

    let job = Job::new().unwrap();
    let process = start(&job);
    process.kill().unwrap();
    assert_eq!(process.ended_within(LIMIT).unwrap(), Some(ENDED));
}

#[test]
fn arguments_survive_the_command_line() {
    let line = |arguments: &[&str]| command_line(OsStr::new(r"C:\a b\x.exe"), arguments);
    assert_eq!(line(&["plain", r#"{"path":"C:\\d"}"#]), r#""C:\a b\x.exe" plain "{\"path\":\"C:\\d\"}""#);
    assert_eq!(
        line(&["", r"C:\with space\", r"C:\without\"]),
        r#""C:\a b\x.exe" "" "C:\with space\\" C:\without\"#
    );
    assert_eq!(line(&[r#"a \"b"#]), r#""C:\a b\x.exe" "a \\\"b""#);
}
