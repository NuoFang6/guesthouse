// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
use super::*;

#[test]
fn only_the_focused_idle_viewer_accepts_a_send_command() {
    let mut status = TransferStatus::default();
    assert!(!status.can_start(false));
    assert!(status.can_start(true));
    let (send, result) = mpsc::channel();
    status.running =
        Some(Running { desktop_stop: None, transfer: None, target_watch: None, result, shown: None });
    assert!(!status.can_start(true));
    assert!(!status.can_start(false));
    send.send(Ok("Done".into())).unwrap();
    status.tick(std::ptr::null_mut());
    assert!(status.can_start(true));
}

#[test]
fn progress_distinguishes_sending_from_guest_confirmation() {
    assert_eq!(progress(0, 0), None);
    assert_eq!(progress(10, 100), None);
    assert_eq!(progress(1 << 20, 4 << 20).unwrap(), "Sending to guest · 25% of 4.0 MiB · Esc to cancel");
    assert_eq!(progress(4 << 20, 4 << 20).unwrap(), "Waiting for guest confirmation…");
}

#[test]
fn drop_respects_drag_settings_and_reports_desktop_destination() {
    use std::io::{BufReader, Read, Write};
    use std::os::unix::net::UnixListener;
    let tmp = tempfile::tempdir().unwrap();
    let sample = tmp.path().join("hello.txt");
    std::fs::write(&sample, b"hi").unwrap();
    let settings = tmp.path().join("machine.json");
    let socket = tmp.path().join("clip");
    let listener = UnixListener::bind(&socket).unwrap();
    let mut bridge = Bridge::open(socket.to_str().unwrap(), settings.clone());
    let (mut peer, _) = listener.accept().unwrap();
    peer.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    let mut reader = BufReader::new(peer.try_clone().unwrap());
    let kinds = format!("[\"text\",\"{DROP}\",\"{}\"]", guesthouse_core::clipboard::DROP_TARGET);
    peer.write_all(format!("{{\"hello\":2,\"start\":true,\"kinds\":{kinds}}}\n").as_bytes()).unwrap();
    let hello = guesthouse_basics::capped_line::read_capped_line(&mut reader, 1 << 16).unwrap().unwrap();
    assert!(hello.contains("\"hello\":2"));
    bridge.set_focus(true);
    // Drag off, clipboard off, or plain-text-only must refuse the drop.
    for json in [
        r#"{"clipboard":false}"#,
        r#"{"clipboard":true,"clipboard_drag_to_guest":false}"#,
        r#"{"clipboard":true,"clipboard_plain_text":true}"#,
        r#"{"clipboard":true,"clipboard_to_guest":"off"}"#,
    ] {
        std::fs::write(&settings, json).unwrap();
        let err = bridge.prepare(vec![sample.clone()], None, false, || true).err().unwrap();
        assert_eq!(err, "File sharing in this direction is off");
    }
    std::fs::write(&settings, r#"{"clipboard":true,"clipboard_drag_to_guest":true}"#).unwrap();
    bridge.drop_settle_wait = Duration::from_millis(150);
    for (to_desktop, expected) in [(false, "Copied to Windows"), (true, "Copied to Windows Desktop")] {
        let job = bridge.prepare(vec![sample.clone()], None, to_desktop, || true).unwrap();
        // The drop-target settle line goes out immediately before packing even starts on the worker.
        let settle_line =
            guesthouse_basics::capped_line::read_capped_line(&mut reader, 1 << 16).unwrap().unwrap();
        let settle: serde_json::Value = serde_json::from_str(&settle_line).unwrap();
        let reserved = settle["drop"]["id"].as_u64().unwrap();
        let handle = thread::spawn(move || (job.run)());
        // Helper confirms the settled folder before the worker packs and sends the body.
        peer.write_all(format!("{{\"drop\":{{\"id\":{reserved},\"folder\":\"C:\\\\TabA\"}}}}\n").as_bytes())
            .unwrap();
        let line = guesthouse_basics::capped_line::read_capped_line(&mut reader, 1 << 16).unwrap().unwrap();
        let header: serde_json::Value = serde_json::from_str(&line).unwrap();
        let id = header["data"]["id"].as_u64().unwrap();
        assert_eq!(id, reserved);
        let size = header["data"]["bytes"].as_u64().unwrap() as usize;
        assert_eq!(header["data"]["kind"].as_str(), Some(DROP));
        let mut body = vec![0u8; size];
        reader.read_exact(&mut body).unwrap();
        peer.write_all(format!("{{\"took\":{id}}}\n").as_bytes()).unwrap();
        assert_eq!(handle.join().unwrap().unwrap(), expected);
    }
    // Switching the target window cancels immediately with a clear message and frees the reservation.
    let still_same = Arc::new(AtomicBool::new(true));
    let check_same = Arc::clone(&still_same);
    let job = bridge
        .prepare(vec![sample.clone()], None, false, move || check_same.load(Ordering::Acquire))
        .unwrap();
    let settle_line =
        guesthouse_basics::capped_line::read_capped_line(&mut reader, 1 << 16).unwrap().unwrap();
    let reserved =
        serde_json::from_str::<serde_json::Value>(&settle_line).unwrap()["drop"]["id"].as_u64().unwrap();
    still_same.store(false, Ordering::Release);
    assert_eq!((job.run)().unwrap_err(), "The drop target changed");
    let cancel_line =
        guesthouse_basics::capped_line::read_capped_line(&mut reader, 1 << 16).unwrap().unwrap();
    let cancel: serde_json::Value = serde_json::from_str(&cancel_line).unwrap();
    assert_eq!(cancel["drop"]["id"].as_u64(), Some(reserved));
    assert_eq!(cancel["drop"]["cancel"].as_bool(), Some(true));
    // Failed packing after settling also frees the reservation.
    let missing = tmp.path().join("does-not-exist.txt");
    let job = bridge.prepare(vec![missing], None, false, || true).unwrap();
    let settle_line =
        guesthouse_basics::capped_line::read_capped_line(&mut reader, 1 << 16).unwrap().unwrap();
    let reserved =
        serde_json::from_str::<serde_json::Value>(&settle_line).unwrap()["drop"]["id"].as_u64().unwrap();
    peer.write_all(format!("{{\"drop\":{{\"id\":{reserved},\"folder\":\"C:\\\\TabA\"}}}}\n").as_bytes())
        .unwrap();
    assert!((job.run)().is_err());
    let cancel_line =
        guesthouse_basics::capped_line::read_capped_line(&mut reader, 1 << 16).unwrap().unwrap();
    let cancel: serde_json::Value = serde_json::from_str(&cancel_line).unwrap();
    assert_eq!(cancel["drop"]["id"].as_u64(), Some(reserved));
    assert_eq!(cancel["drop"]["cancel"].as_bool(), Some(true));
    // Refusal during reservation stops immediately before packing.
    let job = bridge.prepare(vec![sample.clone()], None, false, || true).unwrap();
    let settle_line =
        guesthouse_basics::capped_line::read_capped_line(&mut reader, 1 << 16).unwrap().unwrap();
    let reserved =
        serde_json::from_str::<serde_json::Value>(&settle_line).unwrap()["drop"]["id"].as_u64().unwrap();
    let handle = thread::spawn(move || (job.run)());
    peer.write_all(
        format!("{{\"refuse\":{{\"id\":{reserved},\"why\":\"Expected a local Explorer folder\"}}}}\n")
            .as_bytes(),
    )
    .unwrap();
    assert_eq!(handle.join().unwrap().unwrap_err(), "Expected a local Explorer folder");
    // Older/unresponsive helper that never answers the reservation is refused cleanly and cancelled.
    let job = bridge.prepare(vec![sample.clone()], None, false, || true).unwrap();
    let settle_line =
        guesthouse_basics::capped_line::read_capped_line(&mut reader, 1 << 16).unwrap().unwrap();
    let reserved =
        serde_json::from_str::<serde_json::Value>(&settle_line).unwrap()["drop"]["id"].as_u64().unwrap();
    assert_eq!((job.run)().unwrap_err(), "Windows did not confirm the drop folder in time");
    let cancel_line =
        guesthouse_basics::capped_line::read_capped_line(&mut reader, 1 << 16).unwrap().unwrap();
    let cancel: serde_json::Value = serde_json::from_str(&cancel_line).unwrap();
    assert_eq!(cancel["drop"]["id"].as_u64(), Some(reserved));
    assert_eq!(cancel["drop"]["cancel"].as_bool(), Some(true));
    // A guest refusal after packing (e.g. Explorer tab switched during packing) surfaces clearly.
    let job = bridge.prepare(vec![sample.clone()], None, false, || true).unwrap();
    let settle_line =
        guesthouse_basics::capped_line::read_capped_line(&mut reader, 1 << 16).unwrap().unwrap();
    let reserved =
        serde_json::from_str::<serde_json::Value>(&settle_line).unwrap()["drop"]["id"].as_u64().unwrap();
    let handle = thread::spawn(move || (job.run)());
    peer.write_all(format!("{{\"drop\":{{\"id\":{reserved},\"folder\":\"C:\\\\TabA\"}}}}\n").as_bytes())
        .unwrap();
    let line = guesthouse_basics::capped_line::read_capped_line(&mut reader, 1 << 16).unwrap().unwrap();
    let header: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(header["data"]["id"].as_u64(), Some(reserved));
    let mut body = vec![0u8; header["data"]["bytes"].as_u64().unwrap() as usize];
    reader.read_exact(&mut body).unwrap();
    peer.write_all(
        format!("{{\"refuse\":{{\"id\":{reserved},\"why\":\"Keep the target Explorer tab open and selected\"}}}}\n")
            .as_bytes(),
    )
    .unwrap();
    assert_eq!(handle.join().unwrap().unwrap_err(), "Keep the target Explorer tab open and selected");
}

#[test]
fn a_helper_that_settles_no_folder_gets_the_files_as_before() {
    use guesthouse_basics::capped_line::read_capped_line;
    use std::io::{BufReader, Read, Write};
    use std::os::unix::net::UnixListener;
    let tmp = tempfile::tempdir().unwrap();
    let sample = tmp.path().join("hello.txt");
    std::fs::write(&sample, b"hi").unwrap();
    let settings = tmp.path().join("machine.json");
    std::fs::write(&settings, r#"{"clipboard":true}"#).unwrap();
    let listener = UnixListener::bind(tmp.path().join("clip")).unwrap();
    let mut bridge = Bridge::open(tmp.path().join("clip").to_str().unwrap(), settings);
    let (mut peer, _) = listener.accept().unwrap();
    peer.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    let mut reader = BufReader::new(peer.try_clone().unwrap());
    peer.write_all(format!("{{\"hello\":2,\"start\":true,\"kinds\":[\"{DROP}\"]}}\n").as_bytes()).unwrap();
    read_capped_line(&mut reader, 1 << 16).unwrap().unwrap();
    bridge.set_focus(true);
    let job = bridge.prepare(vec![sample], None, false, || true).unwrap();
    let handle = thread::spawn(move || (job.run)());
    // The files come at once, with no word of a target before them.
    let line = read_capped_line(&mut reader, 1 << 16).unwrap().unwrap();
    let header: serde_json::Value = serde_json::from_str(&line).unwrap();
    let mut body = vec![0u8; header["data"]["bytes"].as_u64().unwrap() as usize];
    reader.read_exact(&mut body).unwrap();
    peer.write_all(format!("{{\"took\":{}}}\n", header["data"]["id"]).as_bytes()).unwrap();
    assert_eq!(handle.join().unwrap().unwrap(), "Copied to Windows");
    // With an older helper (no drop-target), user input before files are packed and sent cancels
    // with "The drop target changed" and sends no data frame.
    let job = bridge.prepare(vec![tmp.path().join("hello.txt")], None, false, || true).unwrap();
    let mut status = TransferStatus::default();
    let (tx, rx) = mpsc::channel();
    status.running = Some(Running {
        desktop_stop: None,
        transfer: job.transfer.clone(),
        target_watch: job.target_watch.clone(),
        result: rx,
        shown: None,
    });
    status.input_may_change_target();
    let err = (job.run)().unwrap_err();
    assert_eq!(err, "The drop target changed");
    let _ = tx.send(Err(err));
    status.tick(std::ptr::null_mut());
    // Once Windows has every byte it takes the files, whatever is clicked then. What it says counts:
    // that it took them, or why it did not.
    for (said, shown) in [
        ("{\"took\":ID}\n", Ok("Copied to Windows".to_owned())),
        ("{\"refuse\":{\"id\":ID,\"why\":\"No room\"}}\n", Err("No room".to_owned())),
    ] {
        let job = bridge.prepare(vec![tmp.path().join("hello.txt")], None, false, || true).unwrap();
        status.running = Some(Running {
            desktop_stop: None,
            transfer: job.transfer.clone(),
            target_watch: job.target_watch.clone(),
            result: mpsc::channel().1,
            shown: None,
        });
        let worker = thread::spawn(move || (job.run)());
        let line = read_capped_line(&mut reader, 1 << 16).unwrap().unwrap();
        let header: serde_json::Value = serde_json::from_str(&line).unwrap();
        let mut body = vec![0u8; header["data"]["bytes"].as_u64().unwrap() as usize];
        reader.read_exact(&mut body).unwrap();
        status.input_may_change_target();
        peer.write_all(said.replace("ID", &header["data"]["id"].to_string()).as_bytes()).unwrap();
        assert_eq!(worker.join().unwrap(), shown);
    }
    // With a settling helper, user input before the helper confirms the drop folder cancels
    // immediately with "The drop target changed" and frees the reservation.
    peer.write_all(
        format!(
            "{{\"hello\":2,\"start\":true,\"kinds\":[\"text\",\"{DROP}\",\"{}\"]}}\n",
            guesthouse_core::clipboard::DROP_TARGET
        )
        .as_bytes(),
    )
    .unwrap();
    read_capped_line(&mut reader, 1 << 16).unwrap().unwrap();
    let job = bridge.prepare(vec![tmp.path().join("hello.txt")], None, false, || true).unwrap();
    let settle_line = read_capped_line(&mut reader, 1 << 16).unwrap().unwrap();
    let reserved =
        serde_json::from_str::<serde_json::Value>(&settle_line).unwrap()["drop"]["id"].as_u64().unwrap();
    let (tx, rx) = mpsc::channel();
    status.running = Some(Running {
        desktop_stop: None,
        transfer: job.transfer.clone(),
        target_watch: job.target_watch.clone(),
        result: rx,
        shown: None,
    });
    let worker = thread::spawn(move || (job.run)());
    // Give the worker a moment to enter wait_drop, then simulate a click/key switching tabs.
    thread::sleep(Duration::from_millis(20));
    status.input_may_change_target();
    let err = worker.join().unwrap().unwrap_err();
    assert_eq!(err, "The drop target changed");
    let cancel_line = read_capped_line(&mut reader, 1 << 16).unwrap().unwrap();
    let cancel: serde_json::Value = serde_json::from_str(&cancel_line).unwrap();
    assert_eq!(cancel["drop"]["id"].as_u64(), Some(reserved));
    assert_eq!(cancel["drop"]["cancel"].as_bool(), Some(true));
    let _ = tx.send(Err(err));
    status.tick(std::ptr::null_mut());
    // After a settling helper has confirmed the folder, input_may_change_target() does not cancel it.
    let job = bridge.prepare(vec![tmp.path().join("hello.txt")], None, false, || true).unwrap();
    let settle_line = read_capped_line(&mut reader, 1 << 16).unwrap().unwrap();
    let reserved =
        serde_json::from_str::<serde_json::Value>(&settle_line).unwrap()["drop"]["id"].as_u64().unwrap();
    let (tx, rx) = mpsc::channel();
    status.running = Some(Running {
        desktop_stop: None,
        transfer: job.transfer.clone(),
        target_watch: job.target_watch.clone(),
        result: rx,
        shown: None,
    });
    let worker = thread::spawn(move || (job.run)());
    peer.write_all(format!("{{\"drop\":{{\"id\":{reserved},\"folder\":\"C:\\\\TabA\"}}}}\n").as_bytes())
        .unwrap();
    let line = read_capped_line(&mut reader, 1 << 16).unwrap().unwrap();
    let header: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(header["data"]["id"].as_u64(), Some(reserved));
    // Now settled and already sending: late user input does not trip the disarmed watch.
    status.input_may_change_target();
    let mut body = vec![0u8; header["data"]["bytes"].as_u64().unwrap() as usize];
    reader.read_exact(&mut body).unwrap();
    peer.write_all(format!("{{\"took\":{reserved}}}\n").as_bytes()).unwrap();
    assert_eq!(worker.join().unwrap().unwrap(), "Copied to Windows");
    let _ = tx.send(Ok("Copied to Windows".into()));
    status.tick(std::ptr::null_mut());
}

#[test]
fn private_pasteboard_round_trip() {
    assert_eq!(unsafe { gh_screen_test_pasteboard() }, 0);
}

/// The next line the viewer wrote to its port, without the line end.
#[cfg(private_drag_board)]
fn next_line(reader: &mut impl std::io::BufRead) -> String {
    guesthouse_basics::capped_line::read_capped_line(reader, 1 << 16).unwrap().expect("a line")
}

/// The private board is one for the process: the tests that write to it take turns.
#[cfg(private_drag_board)]
static PRIVATE_BOARD: std::sync::Mutex<()> = std::sync::Mutex::new(());

// GH_TEST_FULL_DRAG links a unique pasteboard in place of the Mac's general clipboard.
#[cfg(private_drag_board)]
#[test]
fn only_the_explicit_command_sends_a_private_board_item() {
    let _turn = PRIVATE_BOARD.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    use std::io::{BufReader, Write};
    use std::os::unix::net::UnixListener;
    unsafe extern "C" {
        fn gh_test_set_private_board(concealed: bool);
    }
    let tmp = tempfile::tempdir().unwrap();
    let settings = tmp.path().join("machine.json");
    std::fs::write(&settings, r#"{"clipboard":true}"#).unwrap();
    let socket = tmp.path().join("clip");
    let listener = UnixListener::bind(&socket).unwrap();
    let mut bridge = Bridge::open(socket.to_str().unwrap(), settings);
    let (mut peer, _) = listener.accept().unwrap();
    peer.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    let mut lines = BufReader::new(peer.try_clone().unwrap());
    let hello = b"{\"hello\":2,\"start\":true,\"kinds\":[\"text\",\"image/png\"]}\n";
    let ui = std::ptr::null_mut();
    unsafe { gh_test_set_private_board(false) };
    peer.write_all(hello).unwrap();
    let greeting = next_line(&mut lines);
    assert!(greeting.contains("\"hello\":2"));
    bridge.sync(ui, true);
    bridge.sync(ui, true);
    // A restart is a barrier on the port. No sleep or live desktop is needed.
    peer.write_all(hello).unwrap();
    assert_eq!(next_line(&mut lines), greeting);
    unsafe { gh_test_set_private_board(true) };
    assert!(bridge.send_mac(ui).is_err());
    unsafe { gh_test_set_private_board(false) };
    let job = bridge.send_mac(ui).unwrap().unwrap();
    (job.run)().unwrap();
    assert_eq!(next_line(&mut lines), r#"{"text":"test copy"}"#);
    peer.write_all(hello).unwrap();
    assert_eq!(next_line(&mut lines), greeting);
    let job = bridge.send_mac(ui).unwrap().unwrap();
    unsafe { gh_test_set_private_board(true) };
    assert!((job.run)().is_err());
    unsafe { gh_test_set_private_board(false) };
    let job = bridge.send_mac(ui).unwrap().unwrap();
    job.transfer.as_ref().unwrap().cancel();
    assert!((job.run)().is_err());
    peer.write_all(hello).unwrap();
    assert_eq!(next_line(&mut lines), greeting);
}

/// What the private board holds as text, for the tests below.
#[cfg(private_drag_board)]
fn private_board_text() -> Option<String> {
    let (mut kind, mut len) = (-1, 0);
    let raw = unsafe { gh_screen_read_item(false, false, false, &mut kind, &mut len) };
    if raw.is_null() || kind != 0 {
        return None;
    }
    let text = String::from_utf8(unsafe { std::slice::from_raw_parts(raw, len) }.to_vec()).ok();
    unsafe { libc::free(raw.cast()) };
    text
}

// The guest may write to the Mac's pasteboard only while its window has the person's focus.
#[cfg(private_drag_board)]
#[test]
fn a_guest_copy_waits_for_the_viewers_focus_before_it_replaces_the_board() {
    let _turn = PRIVATE_BOARD.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    use std::io::{BufReader, Write};
    use std::os::unix::net::UnixListener;
    unsafe extern "C" {
        fn gh_test_set_private_board(concealed: bool);
    }
    let tmp = tempfile::tempdir().unwrap();
    let settings = tmp.path().join("machine.json");
    std::fs::write(&settings, r#"{"clipboard":true}"#).unwrap();
    let socket = tmp.path().join("clip");
    let listener = UnixListener::bind(&socket).unwrap();
    let mut bridge = Bridge::open(socket.to_str().unwrap(), settings);
    let (mut peer, _) = listener.accept().unwrap();
    peer.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    let mut lines = BufReader::new(peer.try_clone().unwrap());
    let ui = std::ptr::null_mut();
    // The person copied this in another Mac app, and the machine's window is in the background.
    unsafe { gh_test_set_private_board(false) };
    let before = change();
    peer.write_all(b"{\"hello\":2,\"start\":true,\"kinds\":[\"text\",\"image/png\"]}\n").unwrap();
    assert!(next_line(&mut lines).contains("\"hello\":2"));
    peer.write_all(b"{\"text\":\"guest one\"}\n{\"text\":\"guest two\"}\n").unwrap();
    let arrived = |what: &str, mut done: Box<dyn FnMut() -> bool + '_>| {
        let waited = Instant::now();
        while !done() {
            assert!(waited.elapsed() < Duration::from_secs(3), "{what} never arrived");
            thread::sleep(Duration::from_millis(5));
        }
    };
    arrived("the guest's text", Box::new(|| bridge.port.text_waiting()));
    for _ in 0..3 {
        bridge.sync(ui, false);
    }
    assert_eq!(change(), before, "an unfocused viewer wrote to the pasteboard");
    assert_eq!(private_board_text().as_deref(), Some("test copy"));
    // The person comes back to the machine: its latest copy is taken, once.
    bridge.sync(ui, true);
    assert_eq!(private_board_text().as_deref(), Some("guest two"));
    let after = change();
    bridge.sync(ui, true);
    assert_eq!(change(), after);
    // The same for an offer of bytes: nothing is asked of the guest from the background.
    unsafe { gh_test_set_private_board(false) };
    let before = change();
    peer.write_all(b"{\"offer\":{\"id\":7,\"kind\":\"image/png\"}}\n").unwrap();
    // Asking for the offer without waiting says whether it arrived, and leaves it untaken.
    let asked =
        || bridge.port.fetch(7, Duration::ZERO) == Err(guesthouse_core::clipboard::FetchError::Timeout);
    arrived("the guest's offer", Box::new(asked));
    for _ in 0..3 {
        bridge.sync(ui, false);
    }
    assert!(bridge.incoming.is_none(), "an unfocused viewer took the guest's offer");
    assert_eq!(change(), before);
    bridge.sync(ui, true);
    assert!(bridge.incoming.is_some(), "the focused viewer did not take the guest's offer");
    assert_eq!(private_board_text().as_deref(), Some("test copy"));
}

// What a Mac program finds on the pasteboard after the guest copied rich text.
#[cfg(private_drag_board)]
#[test]
fn a_guests_rich_text_reaches_the_board_rewritten_and_as_text_alone_under_the_limit() {
    use guesthouse_core::clipboard::wire;
    use std::io::{BufReader, Write};
    use std::os::unix::net::UnixListener;
    unsafe extern "C" {
        fn gh_test_set_private_board(concealed: bool);
    }
    let _turn = PRIVATE_BOARD.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let tmp = tempfile::tempdir().unwrap();
    let settings = tmp.path().join("machine.json");
    std::fs::write(&settings, r#"{"clipboard":true}"#).unwrap();
    let socket = tmp.path().join("clip");
    let listener = UnixListener::bind(&socket).unwrap();
    let mut bridge = Bridge::open(socket.to_str().unwrap(), settings.clone());
    let (mut peer, _) = listener.accept().unwrap();
    peer.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    let mut lines = BufReader::new(peer.try_clone().unwrap());
    let ui = std::ptr::null_mut();
    peer.write_all(b"{\"hello\":2,\"start\":true,\"kinds\":[\"text\",\"text/rtf+plain\"]}\n").unwrap();
    assert!(next_line(&mut lines).contains("text/rtf+plain"));
    // The board's item as `text NUL rtf`, or its text alone, with the kind the shim names.
    let board = || {
        let (mut kind, mut len) = (-1, 0);
        let raw = unsafe { gh_screen_read_item(true, false, false, &mut kind, &mut len) };
        if raw.is_null() {
            return (kind, Vec::new());
        }
        let bytes = unsafe { std::slice::from_raw_parts(raw, len) }.to_vec();
        unsafe { libc::free(raw.cast()) };
        (kind, bytes)
    };
    let mut copy = |bridge: &mut Bridge, id: u64, text: &str| {
        unsafe { gh_test_set_private_board(false) };
        let body = format!(
            "{text}\0{{\\rtf1\\ansi {{\\field{{\\*\\fldinst HYPERLINK \"file:///Users/Shared/x.command\"}}\
             {{\\fldrslt {text}}}}}{{\\pict\\pngblip 8950}}{{\\object\\objemb{{\\*\\objdata 01}}}}}}"
        );
        peer.write_all(format!("{{\"offer\":{{\"id\":{id},\"kind\":\"text/rtf+plain\"}}}}\n").as_bytes())
            .unwrap();
        let waited = Instant::now();
        while bridge.incoming.is_none() {
            assert!(waited.elapsed() < Duration::from_secs(3), "the offer never arrived");
            bridge.sync(ui, true);
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(next_line(&mut lines), wire::want_line(id, RICH).trim_end());
        let sum = wire::sha256(body.as_bytes());
        peer.write_all(wire::data_line(id, RICH, body.len() as u64, &sum).as_bytes()).unwrap();
        peer.write_all(body.as_bytes()).unwrap();
        let waited = Instant::now();
        while bridge.incoming.is_some() {
            assert!(waited.elapsed() < Duration::from_secs(3), "the item never arrived");
            bridge.sync(ui, true);
            thread::sleep(Duration::from_millis(5));
        }
    };
    copy(&mut bridge, 1, "first");
    assert_eq!(board(), (2, b"first\0{\\rtf1 \\ansi {first}}".to_vec()));
    std::fs::write(&settings, r#"{"clipboard":true,"clipboard_plain_text":true}"#).unwrap();
    copy(&mut bridge, 2, "second");
    assert_eq!(board(), (0, b"second".to_vec()));
    // Under the limit the explicit command sends text alone, and no Finder items.
    assert!(bridge.send_mac(ui).unwrap().is_some());
}

// What the system's decoder and a Mac program get after the guest copied an image.
#[cfg(private_drag_board)]
#[test]
fn a_guests_image_reaches_the_board_written_anew_without_what_it_carried() {
    use guesthouse_core::clipboard::wire;
    use std::io::{BufReader, Write};
    use std::os::unix::net::UnixListener;
    unsafe extern "C" {
        fn gh_test_set_private_board(concealed: bool);
    }
    // One pixel with a text chunk, as a guest may send it.
    const CARRIED: &[u8] = b"\x89\x50\x4e\x47\x0d\x0a\x1a\x0a\x00\x00\x00\x0d\x49\x48\x44\x52\x00\x00\x00\x01\x00\x00\x00\x01\x08\x06\x00\x00\x00\x1f\x15\xc4\x89\x00\x00\x00\x16\x74\x45\x58\x74\x43\x6f\x6d\x6d\x65\x6e\x74\x00\x66\x72\x6f\x6d\x20\x74\x68\x65\x20\x67\x75\x65\x73\x74\x15\x40\x06\x84\x00\x00\x00\x0d\x49\x44\x41\x54\x78\x9c\x63\x10\x54\x32\xfe\x0f\x00\x02\x14\x01\x66\x04\xe0\xde\x7f\x00\x00\x00\x00\x49\x45\x4e\x44\xae\x42\x60\x82";
    let _turn = PRIVATE_BOARD.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let tmp = tempfile::tempdir().unwrap();
    let settings = tmp.path().join("machine.json");
    std::fs::write(&settings, r#"{"clipboard":true}"#).unwrap();
    let socket = tmp.path().join("clip");
    let listener = UnixListener::bind(&socket).unwrap();
    let mut bridge = Bridge::open(socket.to_str().unwrap(), settings);
    let (mut peer, _) = listener.accept().unwrap();
    peer.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    let mut lines = BufReader::new(peer.try_clone().unwrap());
    let ui = std::ptr::null_mut();
    unsafe { gh_test_set_private_board(false) };
    peer.write_all(b"{\"hello\":2,\"start\":true,\"kinds\":[\"text\",\"image/png\"]}\n").unwrap();
    assert!(next_line(&mut lines).contains("\"hello\":2"));
    peer.write_all(b"{\"offer\":{\"id\":3,\"kind\":\"image/png\"}}\n").unwrap();
    let waited = Instant::now();
    while bridge.incoming.is_none() {
        assert!(waited.elapsed() < Duration::from_secs(3), "the offer never arrived");
        bridge.sync(ui, true);
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(next_line(&mut lines), wire::want_line(3, PNG).trim_end());
    peer.write_all(wire::data_line(3, PNG, CARRIED.len() as u64, &wire::sha256(CARRIED)).as_bytes()).unwrap();
    peer.write_all(CARRIED).unwrap();
    let waited = Instant::now();
    while bridge.incoming.is_some() {
        assert!(waited.elapsed() < Duration::from_secs(3), "the image never arrived");
        bridge.sync(ui, true);
        thread::sleep(Duration::from_millis(5));
    }
    let (mut kind, mut len) = (-1, 0);
    let raw = unsafe { gh_screen_read_item(false, true, false, &mut kind, &mut len) };
    assert!(!raw.is_null() && kind == 1);
    let png = unsafe { std::slice::from_raw_parts(raw, len) }.to_vec();
    unsafe { libc::free(raw.cast()) };
    assert!(CARRIED.windows(4).any(|chunk| chunk == b"tEXt"));
    assert!(!png.windows(4).any(|chunk| chunk == b"tEXt") && png != CARRIED);
    assert_eq!(png_from_guest(&png).as_deref(), png_from_guest(CARRIED).as_deref());
}

#[cfg(private_drag_board)]
mod offers;
