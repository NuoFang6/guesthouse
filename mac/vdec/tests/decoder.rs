// SPDX-License-Identifier: GPL-2.0-or-later
//! The decoder's command line and the operations its sandbox must refuse.
#![cfg(target_os = "macos")]

use std::env;
use std::fs;
use std::io::ErrorKind;
use std::net::{TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};

#[test]
fn usage_is_the_original_line_and_exit_status_even_with_the_sandbox_off() {
    let long = "x".repeat(104);
    for args in [&[][..], &["--help"], &["--socket"], &["--socket", &long]] {
        let output = Command::new(env!("CARGO_BIN_EXE_guesthouse-vdec"))
            .arg0("a decoder")
            .args(args)
            .env("GUESTHOUSE_JAIL", "off")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        assert_eq!(output.stderr, b"usage: a decoder --socket /path/to/vdec.sock\n");
    }
}

#[test]
fn decoder_sandbox() {
    const CASE: &str = "VDEC_TEST_CASE";
    if let Ok(case) = env::var(CASE) {
        let home = env::home_dir().unwrap();
        let private = home.join("private");
        let socket = home.join("vdec.sock");
        let other = home.join("other.sock");
        let _qemu = UnixListener::bind(&socket).unwrap();
        let _other = UnixListener::bind(&other).unwrap();
        let tcp = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = tcp.local_addr().unwrap();
        fs::File::create_new(&private).unwrap();

        guesthouse_helper_mac::jail::decode(&socket);
        UnixStream::connect(&socket).unwrap();
        let error = match case.as_str() {
            "home" => fs::File::open(private).unwrap_err(),
            "write" => fs::File::create_new(home.parent().unwrap().join("outside")).unwrap_err(),
            "unix" => UnixStream::connect(other).unwrap_err(),
            "tcp" => TcpStream::connect(address).unwrap_err(),
            "exec" => Command::new("/usr/bin/true").status().unwrap_err(),
            _ => panic!("unknown case"),
        };
        assert_eq!(error.kind(), ErrorKind::PermissionDenied, "{case}: {error}");
        return;
    }

    // Each child gets its own home folder and enters the sandbox once.
    for case in ["home", "write", "unix", "tcp", "exec"] {
        let folder = env::temp_dir().join(format!("vdec-{}-{case}", std::process::id()));
        fs::create_dir(&folder).unwrap();
        let home = folder.join("home");
        fs::create_dir(&home).unwrap();
        let output = Command::new(env::current_exe().unwrap())
            .args(["--exact", "decoder_sandbox", "--nocapture"])
            .env_remove("GUESTHOUSE_JAIL")
            .env(CASE, case)
            .env("HOME", home)
            .output()
            .unwrap();
        fs::remove_dir_all(folder).unwrap();
        assert!(output.status.success(), "{case}: {output:?}");
        assert!(output.stderr.is_empty(), "{case}: {output:?}");
        println!("refused {case}");
    }
}

unsafe extern "C" {
    fn sandbox_check(pid: libc::pid_t, operation: *const libc::c_char, kind: libc::c_int, ...)
    -> libc::c_int;
}

#[test]
fn the_program_is_confined_before_it_connects_unless_explicitly_disabled() {
    for off in [false, true] {
        let path = env::temp_dir().join(format!("vdec-{}-{off}.sock", std::process::id()));
        let listener = UnixListener::bind(&path).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_guesthouse-vdec"));
        command.env_remove("GUESTHOUSE_JAIL");
        if off {
            command.env("GUESTHOUSE_JAIL", "off");
        }
        let mut child = command.arg("--socket").arg(&path).stderr(Stdio::piped()).spawn().unwrap();
        let mut socket = libc::pollfd { fd: listener.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one live listener and one entry for poll. A null operation asks only about confinement.
        let ready = unsafe { libc::poll(&raw mut socket, 1, 5000) };
        let confined = unsafe { sandbox_check(child.id().cast_signed(), std::ptr::null(), 0) };
        let _ = child.kill();
        let output = child.wait_with_output().unwrap();
        fs::remove_file(path).unwrap();
        assert_eq!(ready, 1, "{output:?}");
        assert_eq!(confined, i32::from(!off));
        let said = String::from_utf8(output.stderr).unwrap();
        let opt_out = "guesthouse-vdec: running without a sandbox (GUESTHOUSE_JAIL=off)\n";
        assert_eq!(said.starts_with(opt_out), off, "{said}");
        assert_eq!(said.matches("without a sandbox").count(), usize::from(off), "{said}");
    }
}
