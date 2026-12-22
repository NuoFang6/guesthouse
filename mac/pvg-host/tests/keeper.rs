// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The real --keep child, with a replacement waiting as soon as the socket is there.
#![cfg(target_os = "macos")]

use guesthouse_helper_mac::keep;
use guesthouse_helper_mac::link::{MESSAGE_BYTES, send};
use std::io::{ErrorKind, Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

unsafe extern "C" {
    /// libSystem's, in no header: with no operation, whether the process is in a sandbox at all.
    fn sandbox_check(
        pid: libc::pid_t,
        operation: *const std::ffi::c_char,
        kind: std::ffi::c_int,
        ...
    ) -> std::ffi::c_int;
}

fn hand_over(off: bool) {
    let folder = std::env::temp_dir().join(format!("keeper-{}-{off}", std::process::id()));
    std::fs::create_dir(&folder).unwrap();
    let path = folder.join("host.keep");
    let (feed, input) = UnixStream::pair().unwrap();
    let (connection, mut qemu) = UnixStream::pair().unwrap();
    let (range, bell) = UnixStream::pair().unwrap();
    for (kind, file) in [(0x100u32, Some(&connection)), (1, None), (2, Some(&range)), (6, Some(&bell))] {
        let mut message = [0; MESSAGE_BYTES];
        message[..4].copy_from_slice(&kind.to_le_bytes());
        send(&feed, &message, file.map(AsFd::as_fd)).unwrap();
    }
    drop(feed);
    qemu.write_all(b"next").unwrap();

    let mut command = Command::new(env!("CARGO_BIN_EXE_guesthouse-pvg-host"));
    command.env_remove("GUESTHOUSE_JAIL");
    if off {
        command.env("GUESTHOUSE_JAIL", "off");
    }
    let mut keeper = command
        .arg("--keep")
        .arg(&path)
        .stdin(Stdio::from(OwnedFd::from(input)))
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    while !path.exists() {
        assert!(Instant::now() < until && keeper.try_wait().unwrap().is_none());
        std::thread::sleep(Duration::from_millis(1));
    }
    drop(connection);
    // bind creates the path just before listen makes it possible to connect.
    let mut resumed = loop {
        match keep::resume(&path) {
            Ok(resumed) => break resumed,
            Err(why) if why.kind() == ErrorKind::ConnectionRefused && Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(why) => {
                let _ = keeper.kill();
                let _ = keeper.wait();
                panic!("handover: {why}");
            }
        }
    };
    let mut word = [0; 4];
    resumed.qemu.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    resumed.qemu.read_exact(&mut word).unwrap();
    assert_eq!(&word, b"next");
    // SAFETY: a null operation only asks whether that process has a sandbox at all.
    let confined = unsafe { sandbox_check(keeper.id().cast_signed(), std::ptr::null(), 0) } == 1;
    let disabled = off && cfg!(debug_assertions);
    assert_eq!(confined, !disabled);
    drop(qemu);
    while keeper.try_wait().unwrap().is_none() {
        if Instant::now() >= until {
            let _ = keeper.kill();
            let _ = keeper.wait();
            panic!("the keeper stayed after QEMU left");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let output = keeper.wait_with_output().unwrap();
    assert!(output.status.success());
    // Nothing is said when the sandbox was entered: the agent reads the log's last line.
    let said =
        if disabled { "pvg-host: keeper: running without a sandbox (GUESTHOUSE_JAIL=off)\n" } else { "" };
    assert_eq!(output.stderr, said.as_bytes());
    assert!(!path.exists());
    std::fs::remove_dir(folder).unwrap();
}

#[test]
fn the_keeper_hands_over_from_inside_its_sandbox() {
    hand_over(false);
}

#[test]
fn only_development_builds_honor_the_keeper_sandbox_override() {
    hand_over(true);
}
