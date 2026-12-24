//! A pipe served by this test itself stands in for the VMM's.

use super::*;
use crate::serial::tests::{pipe_name, serve};
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::ptr::null_mut;
use std::thread;
use windows_sys::Win32::Storage::FileSystem::{ReadFile, WriteFile};
use windows_sys::Win32::System::Pipes::{ConnectNamedPipe, DisconnectNamedPipe};

/// What the client says next, up to `most` bytes. Nothing once it has let go.
fn hear(pipe: &OwnedHandle, most: usize) -> Vec<u8> {
    let (mut buffer, mut read) = (vec![0; most], 0);
    // SAFETY: the instance is ours and not overlapped, and the buffer is as long as said.
    let ok =
        unsafe { ReadFile(pipe.as_raw_handle(), buffer.as_mut_ptr(), most as u32, &mut read, null_mut()) };
    buffer.truncate(if ok == 0 { 0 } else { read as usize });
    buffer
}

/// Whether there was somebody to hear it.
fn say(pipe: &OwnedHandle, bytes: &[u8]) -> bool {
    let mut written = 0;
    // SAFETY: the instance is ours and not overlapped, and the buffer is as long as said.
    unsafe {
        WriteFile(pipe.as_raw_handle(), bytes.as_ptr(), bytes.len() as u32, &mut written, null_mut()) != 0
    }
}

/// Hears one question, says `answer`, and waits for the client to let go, as what it hasn't read is lost
/// with the pipe. The question comes back.
fn answer(pipe: &OwnedHandle, answer: &[u8]) -> String {
    let asked = hear(pipe, 4096);
    say(pipe, answer);
    while !hear(pipe, 1).is_empty() {}
    String::from_utf8(asked).unwrap()
}

/// Asks a VMM that says `said`: what was asked, and how it went.
fn asked<T>(
    said: &'static str,
    ask: impl FnOnce(&NativeControl) -> io::Result<T>,
) -> (String, io::Result<T>) {
    let name = pipe_name();
    let server = serve(&name, move |pipe| answer(pipe, said.as_bytes()));
    let result = ask(&NativeControl::new(name, std::process::id()));
    (server.join().unwrap(), result)
}

#[test]
fn each_question_is_a_line_the_vmm_knows() {
    const DONE: &str = "{\"ok\":true}\n";
    let status = "{\"ok\":true,\"running\":true,\"paused\":false,\"online_vcpus\":2,\"total_vcpus\":2}\n";
    let (question, running) = asked(status, NativeControl::is_running);
    assert_eq!((question.as_str(), running.unwrap()), ("{\"op\":\"status\"}\n", Some(true)));
    assert_eq!(asked(status, NativeControl::last_key).1.unwrap(), None);
    let typed = "{\"ok\":true,\"running\":true,\"last_key_ms\":1500}\n";
    let (question, ago) = asked(typed, NativeControl::last_key);
    assert_eq!(
        (question.as_str(), ago.unwrap()),
        ("{\"op\":\"status\"}\n", Some(Duration::from_millis(1500)))
    );
    assert_eq!(asked(typed, NativeControl::system_said).1.unwrap(), None);
    let spoke = "{\"ok\":true,\"running\":true,\"system_said\":true}\n";
    assert_eq!(asked(spoke, NativeControl::system_said).1.unwrap(), Some(true));
    let counts = "{\"ok\":true,\"hd_wr_bytes\":4096,\"hd_rd_bytes\":1,\"cd_rd_bytes\":512}\n";
    let (question, written) = asked(counts, NativeControl::bytes_written);
    assert_eq!((question.as_str(), written.unwrap()), ("{\"op\":\"blockstats\"}\n", Some(4096)));
    assert_eq!(asked(counts, NativeControl::disc_bytes_read).1.unwrap(), Some(512));
    let (question, stopped) = asked(DONE, NativeControl::stop);
    assert_eq!(question, "{\"op\":\"stop\"}\n");
    assert!(matches!(stopped, Ok(Stop::Held)));
    type Ask = fn(&NativeControl) -> io::Result<()>;
    for (operation, ask) in [
        ("cont", NativeControl::cont as Ask),
        ("powerdown", NativeControl::powerdown),
        ("reset", NativeControl::reset),
        ("quit", NativeControl::quit),
    ] {
        let (question, done) = asked(DONE, ask);
        assert_eq!(question, format!("{{\"op\":\"{operation}\"}}\n"));
        done.unwrap();
    }
    let (question, _) = asked(DONE, |control| control.send_key("spc"));
    let question: Value = serde_json::from_str(&question).unwrap();
    assert_eq!(question, json!({"op": "send_key", "qcode": "spc"}));
    let (question, _) = asked(DONE, NativeControl::powerdown_by_force);
    let question: Value = serde_json::from_str(&question).unwrap();
    assert_eq!(question, json!({"op": "powerdown", "force": true}));
}

#[test]
fn a_refusal_and_an_answer_that_is_none_are_errors() {
    let refused = asked("{\"ok\":false,\"error\":\"not while it is paused\"}\n", NativeControl::powerdown);
    assert_eq!(refused.1.unwrap_err().to_string(), "not while it is paused");
    for (said, kind) in
        [("{\"running\":true}\n", ErrorKind::InvalidData), ("no JSON\n", ErrorKind::InvalidData)]
    {
        assert_eq!(asked(said, NativeControl::powerdown).1.unwrap_err().kind(), kind, "{said}");
    }
    let name = pipe_name();
    let server = serve(&name, |pipe| drop(hear(pipe, 4096)));
    let error = NativeControl::new(name, std::process::id()).powerdown().unwrap_err();
    assert_eq!(error.kind(), ErrorKind::UnexpectedEof);
    server.join().unwrap();
}

#[test]
fn a_guest_whose_disks_were_not_written_out_may_be_held_and_the_vmms_words_are_kept() {
    let held = "{\"ok\":false,\"error\":\"VM remains paused: disk\",\"paused\":true}\n";
    match asked(held, NativeControl::stop).1 {
        Ok(Stop::Unconfirmed(why)) => assert_eq!(why.to_string(), "VM remains paused: disk"),
        other => panic!("{other:?}"),
    }
    let runs = "{\"ok\":false,\"error\":\"a processor is busy\",\"paused\":false}\n";
    assert_eq!(asked(runs, NativeControl::stop).1.unwrap_err().to_string(), "a processor is busy");
}

#[test]
fn an_answer_that_never_ends_is_given_up() {
    let name = pipe_name();
    let server = serve(&name, |pipe| {
        hear(pipe, 4096);
        for _ in 0..MOST_BYTES / 1024 + 8 {
            say(pipe, &[b' '; 1024]);
        }
    });
    let error = NativeControl::new(name, std::process::id()).powerdown().unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidData, "{error}");
    server.join().unwrap();

    // A little now and then doesn't make it wait for longer.
    let name = pipe_name();
    let server = serve(&name, |pipe| {
        hear(pipe, 4096);
        // Until the client lets go, or for so long that it never would have.
        let started = Instant::now();
        while say(pipe, b" ") && started.elapsed() < PATIENCE * 30 {
            thread::sleep(Duration::from_millis(100));
        }
    });
    let started = Instant::now();
    let error = NativeControl::new(name, std::process::id()).powerdown().unwrap_err();
    assert_eq!(error.kind(), ErrorKind::TimedOut);
    assert!(started.elapsed() >= PATIENCE, "{:?}", started.elapsed());
    server.join().unwrap();
}

#[test]
fn only_the_vmms_own_process_is_asked() {
    let name = pipe_name();
    let server = serve(&name, |pipe| hear(pipe, 4096));
    let other = NativeControl::new(name, std::process::id().wrapping_add(4));
    assert_eq!(other.quit().unwrap_err().kind(), ErrorKind::PermissionDenied);
    assert!(server.join().unwrap().is_empty(), "nothing was said to it");
    let nobody = NativeControl::new(pipe_name(), std::process::id());
    assert_eq!(nobody.quit().unwrap_err().kind(), ErrorKind::NotFound);
}

#[test]
fn a_pipe_that_is_taken_is_waited_for() {
    let name = pipe_name();
    let server = serve(&name, |pipe| {
        thread::sleep(Duration::from_millis(200));
        // SAFETY: plain calls on an instance of ours, which is not overlapped.
        unsafe {
            DisconnectNamedPipe(pipe.as_raw_handle());
            ConnectNamedPipe(pipe.as_raw_handle(), null_mut());
        }
        answer(pipe, b"{\"ok\":true}\n")
    });
    let first = SerialPort::open(&name, &[Server::Process(std::process::id())]).unwrap();
    NativeControl::new(name, std::process::id()).powerdown().unwrap();
    assert_eq!(server.join().unwrap(), "{\"op\":\"powerdown\"}\n");
    drop(first);
}
