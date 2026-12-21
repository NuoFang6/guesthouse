// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Input through the same C functions the screen window calls, into a stand-in for QEMU's
//! QMP socket that greets, answers every line and records what it got.
#![cfg(target_os = "macos")]
#![allow(clippy::disallowed_methods)] // a test's own sockets

use guesthouse_core::*;
use serde_json::{Value, json};
use std::ffi::CString;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::thread;

/// Accepts one client, greets it like QEMU, and returns every line it sent until it closed. Asked
/// for its pointers (`query-mice`), it lists `mice`.
fn stand_in(path: PathBuf, mice: Value) -> thread::JoinHandle<Vec<Value>> {
    stand_in_with(path, mice, true)
}

/// The same, built with the human monitor (`human_monitor`) or without, as the Mac's QEMU was
/// before it had to say which pointer is first.
fn stand_in_with(path: PathBuf, mice: Value, human_monitor: bool) -> thread::JoinHandle<Vec<Value>> {
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).unwrap();
    thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut writer = stream.try_clone().unwrap();
        writer.write_all(b"{\"QMP\": {\"version\": {}, \"capabilities\": [\"oob\"]}}\r\n").unwrap();
        let mut lines = Vec::new();
        for line in BufReader::new(stream).lines() {
            let Ok(line) = line else { break };
            let line: Value = serde_json::from_str(&line).unwrap();
            let answer = if line["execute"] == "query-mice" { mice.clone() } else { json!({}) };
            let refused = line["execute"] == "human-monitor-command" && !human_monitor;
            lines.push(line);
            // An event in between, as QEMU sends them, before the answer. The client may
            // have hung up after its last line, so a failed write is fine.
            let _ = writer.write_all(b"{\"event\": \"RESET\", \"data\": {}}\r\n");
            let answer = if refused {
                json!({ "error": { "class": "CommandNotFound", "desc": "no such command" } })
            } else {
                json!({ "return": answer })
            };
            let _ = writer.write_all(format!("{answer}\r\n").as_bytes());
        }
        let _ = std::fs::remove_file(&path);
        lines
    })
}

fn send(events: Value) -> Value {
    json!({ "execute": "input-send-event", "arguments": { "events": events } })
}

fn key(name: &str, down: bool) -> Value {
    json!({ "type": "key", "data": { "down": down, "key": { "type": "qcode", "data": name } } })
}

fn btn(name: &str, down: bool) -> Value {
    json!({ "type": "btn", "data": { "down": down, "button": name } })
}

fn rel(x: i64, y: i64) -> Value {
    json!([
        { "type": "rel", "data": { "axis": "x", "value": x } },
        { "type": "rel", "data": { "axis": "y", "value": y } }
    ])
}

/// QEMU told to put the pointer with this number first.
fn first(index: u64) -> Value {
    json!({ "execute": "human-monitor-command", "arguments": { "command-line": format!("mouse_set {index}") } })
}

fn abs(x: u32, y: u32) -> Value {
    json!([
        { "type": "abs", "data": { "axis": "x", "value": x } },
        { "type": "abs", "data": { "axis": "y", "value": y } }
    ])
}

#[test]
fn scripted_input_reaches_qmp_and_held_keys_are_let_go_on_close() {
    // Longer than a socket address holds, as run folders often are.
    let folder = std::env::temp_dir().join(format!(
        "guesthouse-qmp-test-{}-a-folder-name-long-enough-to-pass-the-socket-limit",
        std::process::id()
    ));
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join("rmhost-qmp.sock");
    assert!(path.as_os_str().len() > 104);
    // The stand-in binds from inside the folder, where the name is short.
    std::env::set_current_dir(&folder).unwrap();
    // A machine with a tablet and no mouse: nothing is said about which pointer is first.
    let server =
        stand_in(PathBuf::from("rmhost-qmp.sock"), json!([{ "name": "QEMU HID Tablet", "index": 2 }]));
    let c_path = CString::new(path.to_str().unwrap()).unwrap();

    // SAFETY: one handle, used by this thread only, closed once at the end.
    let lines = unsafe {
        let input = guesthouse_input_open(c_path.as_ptr());
        assert!(!input.is_null());
        // A 1080p picture in a 1000 x 1000 view: the picture runs from y 218.75 to 781.25.
        guesthouse_input_pointer(input, 500.0, 500.0, 1000.0, 1000.0, 1920.0, 1080.0);
        guesthouse_input_pointer(input, 500.0, 500.0, 1000.0, 1000.0, 1920.0, 1080.0); // no move
        guesthouse_input_button(input, 0, true);
        guesthouse_input_pointer(input, 10.0, 5.0, 1000.0, 1000.0, 1920.0, 1080.0); // drag into the bar
        guesthouse_input_button(input, 0, false);
        guesthouse_input_button(input, 7, true); // no such button
        // Shift, A, A up, Shift up.
        guesthouse_input_modifier(input, 0x38, true);
        guesthouse_input_key(input, 0x00, true);
        guesthouse_input_key(input, 0x00, false);
        guesthouse_input_modifier(input, 0x38, false);
        // A mouse wheel notch up, then a trackpad scroll down that makes one step.
        guesthouse_input_scroll(input, 0.0, 1.0, false, 0);
        guesthouse_input_scroll(input, 0.0, -25.0, true, 0);
        guesthouse_input_scroll(input, 0.0, -25.0, true, 0);
        // Command (the Windows key), Fn (no name), F12.
        guesthouse_input_modifier(input, 0x37, true);
        guesthouse_input_modifier(input, 0x3F, true);
        guesthouse_input_key(input, 0x6F, true);
        guesthouse_input_key(input, 0x6F, false);
        guesthouse_input_modifier(input, 0x37, false);
        // Held when the window lets go: Control, C and the right button.
        guesthouse_input_modifier(input, 0x3B, true);
        guesthouse_input_key(input, 0x08, true);
        guesthouse_input_button(input, 1, true);
        // No mouse, so the pointer cannot be taken, and motion goes nowhere.
        assert!(!guesthouse_input_has_mouse(input));
        assert!(!guesthouse_input_take_pointer(input, true));
        guesthouse_input_motion(input, 4.0, 4.0);
        guesthouse_input_close(input);
        server.join().unwrap()
    };

    let expected = vec![
        json!({ "execute": "qmp_capabilities" }),
        json!({ "execute": "query-mice" }),
        send(abs(16384, 16384)),
        send(json!([btn("left", true)])),
        send(abs(328, 0)),
        send(json!([btn("left", false)])),
        send(json!([key("shift", true)])),
        send(json!([key("a", true)])),
        send(json!([key("a", false)])),
        send(json!([key("shift", false)])),
        send(json!([btn("wheel-up", true), btn("wheel-up", false)])),
        send(json!([btn("wheel-down", true), btn("wheel-down", false)])),
        send(json!([key("meta_l", true)])),
        send(json!([key("f12", true)])),
        send(json!([key("f12", false)])),
        send(json!([key("meta_l", false)])),
        send(json!([key("ctrl", true)])),
        send(json!([key("c", true)])),
        send(json!([btn("right", true)])),
        // The close.
        send(json!([key("c", false), key("ctrl", false), btn("right", false)])),
    ];
    assert_eq!(lines.len(), expected.len(), "got {lines:#?}");
    for (got, want) in lines.iter().zip(&expected) {
        assert_eq!(got, want);
    }
    let _ = std::fs::remove_dir_all(&folder);
}

#[test]
fn a_taken_pointer_moves_the_mouse_and_takes_the_buttons_with_it_and_back() {
    let path = std::env::temp_dir().join(format!("guesthouse-qmp-mouse-{}.sock", std::process::id()));
    let mice = json!([
        { "name": "QEMU HID Mouse", "index": 4, "current": true, "absolute": false },
        { "name": "QEMU HID Tablet", "index": 3, "current": false, "absolute": true },
    ]);
    let server = stand_in(path.clone(), mice);
    let c_path = CString::new(path.to_str().unwrap()).unwrap();
    let picture = (1000.0, 1000.0, 1920.0, 1080.0);
    // SAFETY: one handle, used by this thread only, closed once at the end.
    let lines = unsafe {
        let input = guesthouse_input_open(c_path.as_ptr());
        let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !guesthouse_input_has_mouse(input) {
            assert!(std::time::Instant::now() < end, "QEMU's pointers were never learned");
            thread::sleep(std::time::Duration::from_millis(5));
        }
        guesthouse_input_pointer(input, 500.0, 500.0, picture.0, picture.1, picture.2, picture.3);
        guesthouse_input_button(input, 0, true);
        // Taken: the left button goes up where it went down, then the mouse is first.
        assert!(guesthouse_input_take_pointer(input, true));
        assert!(guesthouse_input_take_pointer(input, true));
        guesthouse_input_pointer(input, 10.0, 5.0, picture.0, picture.1, picture.2, picture.3); // dropped
        guesthouse_input_motion(input, 3.0, -2.0);
        guesthouse_input_motion(input, 0.5, 0.5); // not a count yet
        guesthouse_input_button(input, 1, true);
        guesthouse_input_scroll(input, 0.0, 1.0, false, 0);
        // Given back: the right button goes up on the mouse, then the tablet is first, and the
        // spot it was at before counts again.
        assert!(!guesthouse_input_take_pointer(input, false));
        guesthouse_input_motion(input, 9.0, 9.0); // dropped
        guesthouse_input_pointer(input, 500.0, 500.0, picture.0, picture.1, picture.2, picture.3);
        // Closed while taken: the key goes up and the tablet is first for whoever comes next.
        assert!(guesthouse_input_take_pointer(input, true));
        guesthouse_input_key(input, 0x00, true);
        guesthouse_input_close(input);
        server.join().unwrap()
    };
    // QEMU is told which pointer is first again every second; only a change counts here.
    let mut last_first = Value::Null;
    let lines: Vec<Value> = lines
        .into_iter()
        .filter(|line| {
            if line["execute"] != "human-monitor-command" {
                return true;
            }
            let changed = *line != last_first;
            last_first = line.clone();
            changed
        })
        .collect();
    let expected = vec![
        json!({ "execute": "qmp_capabilities" }),
        json!({ "execute": "query-mice" }),
        first(3),
        send(abs(16384, 16384)),
        send(json!([btn("left", true)])),
        send(json!([btn("left", false)])),
        first(4),
        send(rel(3, -2)),
        send(json!([btn("right", true)])),
        send(json!([btn("wheel-up", true), btn("wheel-up", false)])),
        send(json!([btn("right", false)])),
        first(3),
        send(abs(16384, 16384)),
        first(4),
        send(json!([key("a", true)])),
        send(json!([key("a", false)])),
        first(3),
    ];
    assert_eq!(lines, expected, "got {lines:#?}");
}

#[test]
fn a_qemu_without_the_human_monitor_is_asked_once_and_the_pointer_is_still_taken() {
    let path = std::env::temp_dir().join(format!("guesthouse-qmp-plain-{}.sock", std::process::id()));
    let mice = json!([{ "name": "QEMU HID Tablet", "index": 2 }, { "name": "QEMU HID Mouse", "index": 3 }]);
    let server = stand_in_with(path.clone(), mice, false);
    let c_path = CString::new(path.to_str().unwrap()).unwrap();
    // SAFETY: one handle, used by this thread only, closed once at the end.
    let lines = unsafe {
        let input = guesthouse_input_open(c_path.as_ptr());
        let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !guesthouse_input_has_mouse(input) {
            assert!(std::time::Instant::now() < end, "QEMU's pointers were never learned");
            thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(guesthouse_input_take_pointer(input, true));
        guesthouse_input_motion(input, -4.0, 6.0);
        // Longer than the time after which a QEMU that can be told is told again.
        thread::sleep(std::time::Duration::from_millis(1200));
        guesthouse_input_close(input);
        server.join().unwrap()
    };
    let expected = vec![
        json!({ "execute": "qmp_capabilities" }),
        json!({ "execute": "query-mice" }),
        first(2),
        send(rel(-4, 6)),
    ];
    assert_eq!(lines, expected, "got {lines:#?}");
}

#[test]
fn no_socket_means_input_is_dropped_without_waiting() {
    let path = CString::new("/nonexistent/guesthouse-qmp.sock").unwrap();
    // SAFETY: as above.
    unsafe {
        let input = guesthouse_input_open(path.as_ptr());
        assert!(!input.is_null());
        guesthouse_input_key(input, 0x00, true);
        guesthouse_input_close(input);
        assert!(guesthouse_input_open(std::ptr::null()).is_null());
    }
}
