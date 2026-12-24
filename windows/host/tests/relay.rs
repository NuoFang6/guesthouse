//! The serial relay in its real jail, fed what a guest might send.

#![cfg(windows)]

use guesthouse_host_windows::windows::reader::{GRACE, read_to_the_end};
use guesthouse_jail::windows::{Handles, Jail, Jailed};
use std::io::{self, PipeReader, PipeWriter, Read, Write};
use std::os::windows::io::OwnedHandle;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

const SHORT: Duration = Duration::from_millis(300);

/// The relay, where the guest writes, and what the relay says of it.
fn relay() -> (Jailed, PipeWriter, PipeReader) {
    let (relay_input, guest) = io::pipe().unwrap();
    let (lines, relay_output) = io::pipe().unwrap();
    let handles = Handles {
        stdin: Some(OwnedHandle::from(relay_input)),
        stderr: Some(OwnedHandle::from(relay_output.try_clone().unwrap())),
        stdout: Some(OwnedHandle::from(relay_output)),
    };
    let program = Path::new(env!("CARGO_BIN_EXE_guesthouse-serial-relay"));
    let jailed = Jail::new("guesthouse.serial-relay-test").spawn(program, &[], handles).unwrap();
    (jailed, guest, lines)
}

#[test]
fn the_jailed_relay_passes_lines_on_and_shows_escapes_as_codes() {
    let (jailed, mut guest, mut lines) = relay();
    guest.write_all(b"guesthouse: card: ok\r\n\x1b]52;c;bad\x07title\nno end").unwrap();
    drop(guest);
    let mut said = String::new();
    lines.read_to_string(&mut said).unwrap();

    assert_eq!(jailed.wait().unwrap(), 0, "the relay said: {said}");
    assert_eq!(said.replace("\r\n", "\n"), "guesthouse: card: ok\n<1b>]52;c;bad<07>title\nno end\n");
}

#[test]
fn a_relay_that_ends_by_itself_is_read_to_its_last_line() {
    let (jailed, mut guest, mut lines) = relay();
    guest.write_all(b"the last line\n").unwrap();
    drop(guest);
    let mut said = String::new();
    let started = Instant::now();
    read_to_the_end(&jailed, &AtomicBool::new(true), GRACE, || drop(lines.read_to_string(&mut said)));
    assert_eq!(said.replace("\r\n", "\n"), "the last line\n");
    assert_eq!(jailed.try_wait().unwrap(), Some(0));
    assert!(started.elapsed() < GRACE, "it took {:?}", started.elapsed());
}

/// Its input stays open, so it has no reason to end.
#[test]
fn a_relay_has_only_so_long_once_its_machine_is_over() {
    let (jailed, _guest, mut lines) = relay();
    let over = AtomicBool::new(false);
    let started = Instant::now();
    thread::scope(|scope| {
        scope.spawn(|| {
            thread::sleep(2 * SHORT);
            let ended = jailed.try_wait().unwrap();
            over.store(true, Ordering::SeqCst);
            assert_eq!(ended, None, "its machine still runs");
        });
        read_to_the_end(&jailed, &over, SHORT, || drop(lines.read_to_end(&mut Vec::new())));
    });
    assert!(started.elapsed() < GRACE, "it took {:?}", started.elapsed());
    assert_eq!(jailed.wait().unwrap(), 1, "it was ended");
}

#[test]
fn a_relay_has_only_so_long_once_nothing_more_is_read() {
    let (jailed, _guest, lines) = relay();
    let started = Instant::now();
    read_to_the_end(&jailed, &AtomicBool::new(false), SHORT, || drop(lines));
    assert!(started.elapsed() < GRACE, "it took {:?}", started.elapsed());
    assert_eq!(jailed.wait().unwrap(), 1, "it was ended");
}
