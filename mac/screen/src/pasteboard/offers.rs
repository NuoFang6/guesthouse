// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
use super::*;
use guesthouse_core::clipboard::wire;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::ptr::null_mut;

fn board(kind: i32) {
    unsafe extern "C" {
        fn gh_test_board_kind(kind: i32);
    }
    unsafe { gh_test_board_kind(kind) };
}

struct Viewer {
    bridge: Bridge,
    peer: BufReader<UnixStream>,
    _tmp: tempfile::TempDir,
    serial: u32,
}

impl Viewer {
    fn open() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let settings = tmp.path().join("machine.json");
        std::fs::write(&settings, r#"{"clipboard":true}"#).unwrap();
        let socket = tmp.path().join("clip");
        let listener = UnixListener::bind(&socket).unwrap();
        let bridge = Bridge::open(socket.to_str().unwrap(), settings);
        let (mut peer, _) = listener.accept().unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        peer.write_all(wire::extended_hello().as_bytes()).unwrap();
        let mut peer = BufReader::new(peer);
        assert!(next_line(&mut peer).contains("mac-offer"));
        Self { bridge, peer, _tmp: tmp, serial: 0 }
    }

    fn set(&self, mode: &str, plain: bool) {
        let value = json!({"clipboard":true, "clipboard_to_guest":mode, "clipboard_plain_text":plain});
        std::fs::write(&self.bridge.settings, value.to_string()).unwrap();
    }

    fn focus(&mut self, focused: bool) {
        self.bridge.sync(null_mut(), focused);
    }

    fn offer(&mut self, kinds: &[&str]) -> u64 {
        let value: Value = serde_json::from_str(&next_line(&mut self.peer)).unwrap();
        let id = value["offer"]["id"].as_u64().unwrap();
        assert_eq!(value, json!({"offer":{"id":id,"kinds":kinds}}));
        id
    }

    fn request(&mut self, id: u64, kind: &str) -> Option<Job> {
        self.serial += 1;
        // A text behind the request is a reader barrier. Consume it before the UI sees it.
        let line = format!("{}{}\n", wire::want_line(id, kind), json!({"text":self.serial.to_string()}));
        self.peer.get_mut().write_all(line.as_bytes()).unwrap();
        let start = Instant::now();
        while !self.bridge.port.text_waiting() {
            assert!(start.elapsed() < Duration::from_secs(2));
            thread::sleep(Duration::from_millis(2));
        }
        self.bridge.port.take().unwrap();
        self.bridge.requested(null_mut()).unwrap()
    }

    fn quiet(&mut self) {
        self.peer.get_ref().set_read_timeout(Some(Duration::from_millis(50))).unwrap();
        assert!(matches!(
            self.peer.fill_buf().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
        ));
        self.peer.get_ref().set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    }
}

#[test]
fn automatic_offers_follow_only_this_viewers_focus_and_expire_on_change() {
    let _turn = PRIVATE_BOARD.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (mut a, mut b) = (Viewer::open(), Viewer::open());
    board(0);
    assert!(a.bridge.send_mac(null_mut()).is_err());
    a.bridge.update_offer();
    a.quiet();
    a.focus(true);
    b.focus(false);
    let first = a.offer(&["text", RICH]);
    a.focus(true);
    a.quiet();
    b.quiet();
    assert!(b.request(first, "text").is_none());
    board(0);
    assert!(a.request(first, "text").is_none());
    a.focus(true);
    let second = a.offer(&["text", RICH]);
    assert_ne!(first, second);
    assert!(a.request(first, "text").is_none());
    a.focus(false);
    assert!(a.request(second, "text").is_none());
    a.quiet();
    b.focus(true);
    let current = b.offer(&["text", RICH]);
    assert!(b.request(second, "text").is_none());
    let job = b.request(current, "text").unwrap();
    (job.run)().unwrap();
    let value: Value = serde_json::from_str(&next_line(&mut b.peer)).unwrap();
    assert_eq!(value, json!({"text":"test copy\nsecond", "reply":current}));
    assert!(b.request(current, "text").is_none());
    b.quiet();
    // A copy received from this guest cannot become the other guest's automatic offer.
    unsafe { gh_screen_pasteboard_set_string(cstr("guest copy").as_ptr()) };
    b.focus(false);
    a.focus(true);
    a.quiet();
    assert!(a.bridge.send_mac(null_mut()).unwrap().is_some());
}

#[test]
fn live_modes_filter_markers_and_require_confirmation_even_for_a_want() {
    let _turn = PRIVATE_BOARD.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut v = Viewer::open();
    for mode in ["off", "command", "automatic"] {
        v.set(mode, false);
        board(0);
        v.focus(false);
        assert!(v.bridge.send_mac(null_mut()).is_err());
        for marker in 1..=3 {
            board(marker);
            v.focus(true);
            assert!(v.bridge.send_mac(null_mut()).is_err());
        }
        board(4);
        v.focus(true);
        if mode == "automatic" {
            let id = v.offer(&[FILES]);
            assert!(v.request(id, FILES).is_none());
        } else if mode == "command" {
            assert!(v.bridge.send_mac(null_mut()).unwrap().is_none());
        } else {
            assert!(v.bridge.send_mac(null_mut()).is_err());
        }
        assert_eq!(v.bridge.pending_copy.is_some(), mode != "off");
        v.bridge.cancel();
        v.quiet();
    }
    board(0);
    v.set("automatic", true);
    v.focus(true);
    let id = v.offer(&["text"]);
    v.set("command", false);
    assert!(v.request(id, "text").is_none());
    v.focus(true);
    let job = v.bridge.send_mac(null_mut()).unwrap().unwrap();
    v.set("off", false);
    assert!((job.run)().is_err());
    v.focus(true);
    assert!(v.bridge.send_mac(null_mut()).is_err());
    v.quiet();
}

#[test]
fn the_right_half_is_not_a_drag_out_of_the_window() {
    unsafe extern "C" {
        fn gh_screen_test_drag_boundary() -> bool;
    }
    assert!(unsafe { gh_screen_test_drag_boundary() });
}

impl Viewer {
    fn incoming(&mut self, id: u64, kind: &str, body: &[u8]) {
        let line = json!({"offer":{"id":id, "kind":kind}});
        writeln!(self.peer.get_mut(), "{line}").unwrap();
        let start = Instant::now();
        while self.bridge.incoming.is_none() {
            assert!(start.elapsed() < Duration::from_secs(3));
            self.focus(true);
            thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(next_line(&mut self.peer), wire::want_line(id, kind).trim_end());
        let header = wire::data_line(id, kind, body.len() as u64, &wire::sha256(body));
        self.peer.get_mut().write_all(header.as_bytes()).unwrap();
        self.peer.get_mut().write_all(body).unwrap();
        while self.bridge.incoming.is_some() {
            assert!(start.elapsed() < Duration::from_secs(3));
            self.focus(true);
            thread::sleep(Duration::from_millis(2));
        }
    }
}

#[test]
fn refused_fetch_pauses_and_keeps_only_the_latest_offer() {
    let _turn = PRIVATE_BOARD.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut v = Viewer::open();
    v.set("command", false);
    let start = Instant::now();
    v.incoming(10, FILES, b"invalid");
    assert!(v.bridge.next_fetch >= start + Duration::from_secs(1));
    assert_eq!(v.bridge.take_notice(), Some(REFUSED));
    assert_eq!(v.bridge.take_notice(), None);
    writeln!(v.peer.get_mut(), "{}", json!({"offer":{"id":11,"kind":FILES}})).unwrap();
    v.focus(false);
    v.focus(true);
    v.quiet();
    assert!(v.bridge.incoming.is_none());
    v.incoming(12, RICH, b"last\0{\\rtf1 last}");
    assert!(start.elapsed() >= Duration::from_secs(1));
    assert_eq!(private_board_text().as_deref(), Some("last"));
    assert_eq!(v.bridge.take_notice(), Some(REPLACED));
}

#[test]
fn the_first_ticker_before_focus_cannot_publish_either_clipboard() {
    let _turn = PRIVATE_BOARD.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut v = Viewer::open();
    board(0);
    let original = change();
    writeln!(v.peer.get_mut(), "{}", json!({"text":"waiting"})).unwrap();
    let start = Instant::now();
    while !v.bridge.port.text_waiting() {
        assert!(start.elapsed() < Duration::from_secs(2));
        thread::sleep(Duration::from_millis(2));
    }
    let folder = v._tmp.path().to_str().unwrap();
    let mut input = crate::input_bridge::InputState { clipboard: Some(v.bridge), ..Default::default() };
    input.sync_clipboard(null_mut(), folder, Some("unused"));
    assert_eq!(change(), original);
    assert!(!input.clipboard.as_ref().unwrap().focused);
    assert!(input.clipboard.as_ref().unwrap().announced.is_none());
    input.key_window = true;
    input.sync_clipboard(null_mut(), folder, Some("unused"));
    assert_eq!(private_board_text().as_deref(), Some("waiting"));
    assert!(input.transfers.clear_at.is_some());
}

#[test]
fn rich_copy_drops_the_previous_file_tree_immediately() {
    let _turn = PRIVATE_BOARD.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut v = Viewer::open();
    v.set("command", false);
    let file = v._tmp.path().join("sample");
    std::fs::write(&file, b"example").unwrap();
    v.incoming(10, FILES, &bundle::pack(&[file]).unwrap());
    let staged = v.bridge.clipboard_files.as_ref().unwrap().roots[0].clone();
    assert!(staged.exists());
    assert_eq!(v.bridge.take_notice(), Some(REPLACED));
    assert_eq!(unsafe { gh_screen_board_formats() }, 0, "no automatic file relay");
    v.incoming(11, RICH, b"next\0{\\rtf1 next}");
    assert_eq!(private_board_text().as_deref(), Some("next"));
    assert!(v.bridge.clipboard_files.is_none());
    assert!(!staged.parent().unwrap().exists());
}

#[test]
fn losing_focus_revokes_prepared_command_and_automatic_jobs() {
    let _turn = PRIVATE_BOARD.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut v = Viewer::open();
    board(0);
    v.set("command", false);
    v.focus(true);
    let command = v.bridge.send_mac(null_mut()).unwrap().unwrap();
    v.focus(false);
    v.focus(true);
    assert!((command.run)().is_err());
    v.set("automatic", false);
    v.focus(true);
    let id = v.offer(&["text", RICH]);
    let auto = v.request(id, RICH).unwrap();
    v.focus(false);
    assert!((auto.run)().is_err());
    v.quiet();
}

#[test]
fn delayed_rich_copy_uses_the_offered_id_and_waits_for_receipt() {
    use std::io::Read;
    let _turn = PRIVATE_BOARD.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut v = Viewer::open();
    board(0);
    v.focus(true);
    let id = v.offer(&["text", RICH]);
    let job = v.request(id, RICH).unwrap();
    let worker = thread::spawn(job.run);
    let header = next_line(&mut v.peer);
    let wire::Word::Data { id: reply, kind, bytes, sha256 } = wire::word(&header) else { panic!("{header}") };
    assert_eq!((reply, kind.as_str()), (id, RICH));
    let mut data = vec![0; bytes as usize];
    v.peer.read_exact(&mut data).unwrap();
    assert_eq!(wire::sha256(&data), sha256);
    assert!(data.starts_with(b"test copy\nsecond\0{\\rtf"));
    writeln!(v.peer.get_mut(), "{}", json!({"took":id})).unwrap();
    worker.join().unwrap().unwrap();
}

#[test]
fn manual_viewer_fixture_uses_only_the_private_board_and_isolated_support() {
    unsafe extern "C" {
        fn gh_test_seed_board(name: *const libc::c_char, directory: *const libc::c_char) -> bool;
    }
    let _turn = PRIVATE_BOARD.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let root = tempfile::Builder::new().prefix("GH-Drag-").tempdir().unwrap();
    let seed = |name: &str| unsafe {
        gh_test_seed_board(cstr(name).as_ptr(), cstr(root.path().to_str().unwrap()).as_ptr())
    };
    assert!(!unsafe { gh_test_seed_board(c"text".as_ptr(), c"/tmp".as_ptr()) });
    assert!(!seed("other"));
    assert!(seed("text"));
    assert_eq!(private_board_text().as_deref(), Some("test copy"));
    assert!(seed("rich"));
    assert_eq!(unsafe { gh_screen_board_formats() }, 5);
    for marker in ["concealed", "transient", "generated"] {
        assert!(seed(marker));
        assert_eq!(unsafe { gh_screen_board_formats() }, 0);
    }
    assert!(!seed("files"));
    std::fs::write(root.path().join("probe.txt"), "test copy").unwrap();
    assert!(seed("files"));
    assert_eq!(unsafe { gh_screen_board_formats() }, 8);
}
