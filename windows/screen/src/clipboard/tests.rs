//! The test is the guest's helper, at the other end of a pipe of its own, and this PC's clipboard is a pretended
//! one: the real one is never touched here.

use std::cell::RefCell;
use std::fs::File;
use std::io::{BufReader, Write};
use std::rc::Rc;
use std::thread;

use guesthouse_basics::capped_line::read_capped_line;
use guesthouse_clipboard_core::MOST_CLIPBOARD_TEXT;
use guesthouse_hcs::serial::Server;
use serde_json::{Value, json};

use super::pc::{Read, allows, text};
use super::share::Copied;
use super::*;
use crate::link::tests::{LIMIT, Served};

struct Pretended {
    in_front: bool,
    sequence: u32,
    holds: Read,
    /// How often it was read.
    reads: u32,
}

/// The test keeps one end of it.
#[derive(Clone)]
struct Pc(Rc<RefCell<Pretended>>);

impl Pc {
    fn new() -> Self {
        Self(Rc::new(RefCell::new(Pretended { in_front: true, sequence: 1, holds: Read::Nothing, reads: 0 })))
    }

    fn copy(&self, holds: Read) {
        let mut pc = self.0.borrow_mut();
        pc.sequence += 1;
        pc.holds = holds;
    }

    fn copy_text(&self, text: &str) {
        self.copy(Read::Text(text.into()));
    }

    fn set_in_front(&self, in_front: bool) {
        self.0.borrow_mut().in_front = in_front;
    }

    fn holds(&self, text: &str) -> bool {
        self.0.borrow().holds == Read::Text(text.into())
    }

    fn reads(&self) -> u32 {
        self.0.borrow().reads
    }
}

impl PcClipboard for Pc {
    fn in_front(&self) -> bool {
        self.0.borrow().in_front
    }

    fn sequence(&self) -> u32 {
        self.0.borrow().sequence
    }

    fn read(&mut self) -> Read {
        let mut pc = self.0.borrow_mut();
        pc.reads += 1;
        pc.holds.clone()
    }

    fn write(&mut self, text: &str) -> bool {
        self.copy_text(text);
        true
    }
}

fn copied(text: &str) -> Copied {
    Copied { text: text.into(), helper: 1, is_old: false }
}

#[test]
fn the_keys_that_copy_and_paste_are_known_by_this_pcs_layout() {
    let [ctrl, shift, alt, windows] = [29, 54, 56, 125];
    let qwerty = |key| match key {
        45 => Some('X'),
        46 => Some('C'),
        47 => Some('V'),
        _ => None,
    };
    assert_eq!(chord(47, &[ctrl], qwerty), Some(Chord::Paste));
    assert_eq!(chord(47, &[97, shift], qwerty), Some(Chord::Paste));
    assert_eq!(chord(110, &[shift], qwerty), Some(Chord::Paste));
    assert_eq!(chord(110, &[ctrl], qwerty), Some(Chord::Copy));
    assert_eq!([45, 46].map(|key| chord(key, &[ctrl], qwerty)), [Some(Chord::Copy); 2]);
    for held in [&[][..], &[shift], &[ctrl, alt], &[ctrl, 100], &[ctrl, windows]] {
        assert_eq!(chord(47, held, qwerty), None, "{held:?}");
    }
    for held in [&[][..], &[ctrl, shift], &[shift, alt]] {
        assert_eq!(chord(110, held, qwerty), None, "{held:?}");
    }
    // Where V is on Dvorak.
    let dvorak = |key| (key == 52).then_some('V');
    assert_eq!((chord(52, &[ctrl], dvorak), chord(47, &[ctrl], dvorak)), (Some(Chord::Paste), None));
}

#[test]
fn a_guest_gets_a_text_once_and_only_with_its_window_in_front() {
    let pc = Pc::new();
    let mut share = Share::new(false);
    let mut give = |helper| share.for_guest(helper, &mut pc.clone());
    pc.copy_text("one\r\ntwo");
    pc.set_in_front(false);
    assert_eq!((give(1), pc.reads()), (None, 0), "it isn't even read");
    pc.set_in_front(true);
    assert_eq!(give(1).as_deref(), Some("one\ntwo"));
    assert_eq!((give(1), pc.reads()), (None, 1));
    // One that has restarted has lost it.
    assert_eq!(give(2).as_deref(), Some("one\ntwo"));
    // Copied again, it's a new one.
    pc.copy_text("one");
    assert_eq!(give(2).as_deref(), Some("one"));

    // While another program has the clipboard, nothing is known of what is there.
    pc.copy(Read::Busy);
    assert_eq!(give(2), None);
    pc.0.borrow_mut().holds = Read::Text("later".into());
    assert_eq!(give(2).as_deref(), Some("later"));
}

#[test]
fn a_guest_never_gets_what_is_secret_too_long_or_no_text() {
    let pc = Pc::new();
    for shares in [false, true] {
        let mut share = Share::new(shares);
        let long = "x".repeat(MOST_CLIPBOARD_TEXT + 1);
        let (long, zero) = (Read::Text(long), Read::Text("a\0b".into()));
        for holds in [Read::Secret, Read::TooLong, Read::Nothing, long, zero] {
            pc.copy(holds);
            assert_eq!(share.for_guest(1, &mut pc.clone()), None);
        }
        let most = "x".repeat(MOST_CLIPBOARD_TEXT);
        pc.copy_text(&most);
        assert_eq!(share.for_guest(1, &mut pc.clone()), Some(most));
    }
}

#[test]
fn a_guests_text_gets_here_right_after_a_copy_or_when_shared() {
    let pc = Pc::new();
    let now = Instant::now();
    let later = |seconds| now + Duration::from_secs(seconds);
    let mut share = Share::new(false);
    let tell = |share: &mut Share, text: &str, at| {
        let is_here = share.guest_copied(copied(text), &mut pc.clone(), at);
        assert_eq!(is_here, pc.holds(text));
        is_here
    };
    assert!(!tell(&mut share, "nobody copied", now));
    share.copies(now);
    assert!(tell(&mut share, "right after", later(1)));
    assert!(!tell(&mut share, "one more", later(1)), "the keys were pressed once");
    share.copies(later(2));
    assert!(!tell(&mut share, "much later", later(9)));
    share.copies(later(10));
    pc.set_in_front(false);
    assert!(!tell(&mut share, "the person has left", later(10)));
    pc.set_in_front(true);
    assert!(!tell(&mut share, "", later(10)));

    share.set_shares(true);
    assert!(tell(&mut share, "shared", later(20)));
    pc.set_in_front(false);
    assert!(!tell(&mut share, "in the back", later(20)));
    pc.set_in_front(true);
    // What the guest had before its helper came isn't a copy that somebody made now.
    let old = Copied { is_old: true, ..copied("old") };
    assert!(!share.guest_copied(old.clone(), &mut pc.clone(), later(30)));
    assert!(pc.holds("shared"));
    share.copies(later(30));
    assert!(share.guest_copied(old, &mut pc.clone(), later(30)));
    assert!(pc.holds("old"));
}

#[test]
fn a_copy_in_the_guest_is_over_when_the_window_leaves_the_front() {
    for shares in [false, true] {
        let pc = Pc::new();
        let now = Instant::now();
        let mut share = Share::new(shares);
        share.copies(now);
        share.leaves();
        pc.copy_text("later, from this PC");
        // Back within the time that the guest has for its answer. What it had before isn't shared as a new copy.
        let late = Copied { is_old: shares, ..copied("from the guest") };
        assert!(!share.guest_copied(late, &mut pc.clone(), now + Duration::from_secs(1)));
        assert!(pc.holds("later, from this PC"));
    }
}

#[test]
fn of_many_shared_texts_the_last_gets_here_once_a_second() {
    let pc = Pc::new();
    let mut there = pc.clone();
    let now = Instant::now();
    let at = |milliseconds| now + Duration::from_millis(milliseconds);
    let mut share = Share::new(true);
    assert!(share.guest_copied(copied("first"), &mut there, now));
    let before = pc.sequence();
    for text in ["second", "third"] {
        assert!(!share.guest_copied(copied(text), &mut there, at(100)));
    }
    assert_eq!(share.next_look(), Some(at(1000)));
    assert!(!share.look_again(&mut there, at(999)));
    assert!(share.look_again(&mut there, at(1000)));
    assert!(pc.holds("third"));
    assert_eq!((pc.sequence(), share.next_look()), (before + 1, None));

    // The person's own copy doesn't wait.
    share.copies(at(1100));
    assert!(share.guest_copied(copied("by keys"), &mut there, at(1100)));

    // What waits is dropped once something is copied here, and when the window leaves the front.
    share.guest_copied(copied("too late"), &mut there, at(1200));
    pc.copy_text("here");
    assert!(!share.look_again(&mut there, at(9000)));
    assert!(share.guest_copied(copied("on time"), &mut there, at(9000)));
    share.guest_copied(copied("in the back"), &mut there, at(9100));
    share.leaves();
    assert!(!share.look_again(&mut there, at(20_000)));
    share.guest_copied(copied("before the switch"), &mut there, at(20_000));
    share.guest_copied(copied("not shared any more"), &mut there, at(20_100));
    share.set_shares(false);
    assert!(!share.look_again(&mut there, at(30_000)));
    assert!(pc.holds("before the switch"));
}

#[test]
fn a_guests_text_is_plain_text_with_this_pcs_line_ends() {
    let pc = Pc::new();
    let mut share = Share::new(true);
    let now = Instant::now();
    let mut tell = |text: &str, at| share.guest_copied(copied(text), &mut pc.clone(), at);
    assert!(tell("one\ntwo\r\nthree\rfour\t\u{1b}[31mred\u{7}\u{9b}\u{7f}", now));
    assert!(pc.holds("one\r\ntwo\r\nthree\r\nfour\t[31mred"), "{:?}", pc.0.borrow().holds);
    // Nothing is left of this one, and what is there stays.
    assert!(!tell("\u{1b}\u{7}", now + Duration::from_secs(9)));
    assert!(pc.holds("one\r\ntwo\r\nthree\r\nfour\t[31mred"));
}

#[test]
fn the_last_copy_counts_wherever_it_was_made() {
    let pc = Pc::new();
    let mut share = Share::new(false);
    let now = Instant::now();
    let mut there = pc.clone();
    // What it was given comes back from it, and doesn't replace what is here in more formats than text.
    pc.copy_text("here");
    assert_eq!(share.for_guest(1, &mut there).as_deref(), Some("here"));
    share.copies(now);
    let before = pc.sequence();
    share.guest_copied(copied("here"), &mut there, now);
    assert_eq!(pc.sequence(), before);

    // Copied there, it isn't given back.
    share.guest_copied(copied("there"), &mut there, now);
    assert!(pc.holds("there"));
    assert_eq!(share.for_guest(1, &mut there), None);

    // Copied there with the mouse, it doesn't get here, and yet it's later than this one.
    pc.copy_text("older");
    share.guest_copied(copied("newer"), &mut there, now + Duration::from_secs(9));
    assert!(pc.holds("older"));
    assert_eq!(share.for_guest(1, &mut there), None);
    pc.copy_text("newest");
    assert_eq!(share.for_guest(1, &mut there).as_deref(), Some("newest"));
}

#[test]
fn a_format_that_permits_something_has_a_number_that_is_not_zero() {
    assert!(allows(&1u32.to_le_bytes()));
    assert!(!allows(&0u32.to_le_bytes()));
    assert!(!allows(&[1, 0]) && !allows(&[]), "it's cut short");
}

#[test]
fn text_ends_at_its_zero() {
    let bytes = |text: &str| -> Vec<u8> { text.encode_utf16().flat_map(u16::to_le_bytes).collect() };
    assert_eq!(text(&bytes("zażółć 🙂\0rest"), false), Read::Text("zażółć 🙂".into()));
    assert_eq!(text(&bytes("no zero"), false), Read::Text("no zero".into()));
    assert_eq!(text(&bytes("no zero"), true), Read::TooLong);
    assert_eq!(text(&bytes("a zero\0"), true), Read::Text("a zero".into()));
    assert_eq!((text(&bytes("\0"), false), text(&[], false)), (Read::Nothing, Read::Nothing));
}

#[test]
fn the_setting_is_one_machines_alone_and_off_unless_it_says_otherwise() {
    let folder = std::env::temp_dir().join(format!("guesthouse-clipboard-test-{}", std::process::id()));
    let shares = |machine| read_shared(&folder, "my machine", machine);
    assert!(!shares(Some(7)));
    write_shared(&folder, "my machine", Some(7), true).unwrap();
    assert!(shares(Some(7)));
    // A later machine of the same name, one whose name makes the same file, and one that says no ID.
    assert!(!shares(Some(8)) && !read_shared(&folder, "my_machine", Some(9)) && !shares(None));
    write_shared(&folder, "my machine", Some(7), false).unwrap();
    assert!(!shares(Some(7)));
    write_shared(&folder, "my machine", None, true).unwrap();
    assert!(!shares(None) && !shares(Some(0)));
    std::fs::remove_file(folder.join("viewer-my_machine.clipboard")).unwrap();
    std::fs::remove_dir(&folder).unwrap();
}

/// The guest's helper, with a machine's port before it.
struct Helper {
    pipe: File,
    lines: BufReader<File>,
}

impl Helper {
    /// With the window's side of it, whose clipboard has read this one's hello.
    fn with(pc: &Pc, shares: bool) -> (Self, Clipboard) {
        let (pipe, port) = vmms_pipe();
        let mut clipboard = Clipboard::new(port, Box::new(pc.clone()), shares).unwrap();
        (Self::greets(pipe, &mut clipboard, Instant::now()), clipboard)
    }

    /// That of the machine's next VMM, which the window goes on with. It's looked at `later` than now.
    fn of_the_next_vmm(clipboard: &mut Clipboard, later: Duration) -> Self {
        let (pipe, port) = vmms_pipe();
        clipboard.go_on(port).unwrap();
        Self::greets(pipe, clipboard, Instant::now() + later)
    }

    fn greets(pipe: File, clipboard: &mut Clipboard, looks_at: Instant) -> Self {
        let mut helper = Self { lines: BufReader::new(pipe.try_clone().unwrap()), pipe };
        assert_eq!(helper.hears(), json!({"hello": 1}));
        assert_eq!(clipboard.pressed(Chord::Paste, Instant::now()), None, "nobody is there yet");
        // As it does after an earlier one that was cut short.
        helper.says("{\"te\n{\"hello\":1}\n");
        wait_until(|| clipboard.guest.helper().is_some());
        clipboard.look(true, looks_at);
        helper
    }

    fn says(&mut self, line: &str) {
        self.pipe.write_all(line.as_bytes()).unwrap();
    }

    fn hears(&mut self) -> Value {
        let line = read_capped_line(&mut self.lines, 1 << 23).unwrap().unwrap();
        serde_json::from_str(&line).unwrap()
    }
}

/// The guest's end of a pipe, and the window's.
fn vmms_pipe() -> (File, SerialPort) {
    let served = Served::new();
    let port = SerialPort::open(&served.name, &[Server::Process(std::process::id())]).unwrap();
    (served.client(), port)
}

fn wait_until(mut is_so: impl FnMut() -> bool) {
    let started = Instant::now();
    while !is_so() {
        assert!(started.elapsed() < LIMIT, "it never happened");
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn a_paste_tells_the_guest_first_and_a_copy_comes_back() {
    let pc = Pc::new();
    pc.copy_text("from this PC");
    let (mut helper, mut clipboard) = Helper::with(&pc, false);
    assert_eq!(pc.reads(), 0, "nobody pasted yet");
    let wait = Wait { length: PASTE_PAUSE, answer: None };
    assert_eq!(clipboard.pressed(Chord::Paste, Instant::now()), Some(wait), "it's an older helper");
    assert_eq!(helper.hears(), json!({"text": "from this PC"}));
    assert_eq!(clipboard.pressed(Chord::Paste, Instant::now()), None, "it has that");

    clipboard.pressed(Chord::Copy, Instant::now());
    helper.says("{\"text\":\"from the guest\"}\n");
    wait_until(|| {
        clipboard.look(true, Instant::now());
        pc.holds("from the guest")
    });
}

#[test]
fn a_paste_waits_until_the_guest_has_the_text() {
    let pc = Pc::new();
    let (mut helper, mut clipboard) = Helper::with(&pc, false);
    let first = clipboard.guest.helper();
    helper.says("{\"hello\":1,\"kinds\":[\"text\",\"took\"]}\n");
    wait_until(|| clipboard.guest.helper() != first);
    let now = Instant::now();
    let after = |milliseconds| now + Duration::from_millis(milliseconds);
    let answer = |clipboard: &mut Clipboard, helper: &mut Helper, line: &str, at| {
        helper.says(&format!("{line}\n"));
        let mut answer = None;
        wait_until(|| {
            clipboard.look(true, at);
            answer = clipboard.take_answer();
            answer.is_some()
        });
        answer
    };
    pc.copy_text("one");
    let wait = |length, answer| Some(Wait { length, answer: Some(answer) });
    assert_eq!(clipboard.pressed(Chord::Paste, now), wait(ANSWER_PATIENCE, 1));
    assert_eq!(helper.hears(), json!({"text": "one", "id": 1}));
    assert_eq!(clipboard.pressed(Chord::Paste, now), None, "it's behind the one that waits");
    // One that was never given says nothing.
    let took = "{\"took\":9}\n{\"took\":1}";
    assert_eq!(
        answer(&mut clipboard, &mut helper, took, after(20)),
        Some((1, now + PASTE_PAUSE)),
        "never earlier"
    );
    assert_eq!(clipboard.pressed(Chord::Paste, after(20)), None, "it has that");

    // The guest couldn't take it, so it's given once more.
    pc.copy_text("two");
    assert_eq!(clipboard.pressed(Chord::Paste, now), wait(ANSWER_PATIENCE, 2));
    assert_eq!(helper.hears(), json!({"text": "two", "id": 2}));
    let refused = r#"{"refuse":{"id":2,"why":"no"}}"#;
    assert_eq!(answer(&mut clipboard, &mut helper, refused, after(20)), Some((2, after(20))));
    assert_eq!(clipboard.pressed(Chord::Paste, now), wait(ANSWER_PATIENCE, 3));
    assert_eq!(helper.hears(), json!({"text": "two", "id": 3}));
    // A guest that is slow to answer is slow to do the rest too.
    let took = |number| format!("{{\"took\":{number}}}");
    assert_eq!(answer(&mut clipboard, &mut helper, &took(3), after(400)), Some((3, after(800))));

    // Given as the window got the keyboard, with the keys pressed right after.
    clipboard.set_shares(true);
    clipboard.look(false, now);
    pc.copy_text("three");
    clipboard.look(true, now);
    assert_eq!(helper.hears(), json!({"text": "three", "id": 4}));
    let half = ANSWER_PATIENCE / 2;
    assert_eq!(clipboard.pressed(Chord::Paste, now + half), wait(half, 4));
    clipboard.look(false, now);
    pc.copy_text("four");
    clipboard.look(true, now);
    assert_eq!(clipboard.pressed(Chord::Paste, now + 2 * ANSWER_PATIENCE), None, "it won't come any more");
    assert_eq!(helper.hears(), json!({"text": "four", "id": 5}));
    assert_eq!(
        answer(&mut clipboard, &mut helper, &took(5), after(1900)),
        Some((5, after(2400))),
        "not for ever"
    );

    // The answer is here, and the keys are pressed before it's time.
    clipboard.look(false, now);
    pc.copy_text("five");
    clipboard.look(true, now);
    assert_eq!(helper.hears(), json!({"text": "five", "id": 6}));
    answer(&mut clipboard, &mut helper, &took(6), after(100));
    let rest = Some(Wait { length: PASTE_PAUSE - Duration::from_millis(100), answer: None });
    assert_eq!(clipboard.pressed(Chord::Paste, after(100)), rest);
}

#[test]
fn a_text_that_was_refused_does_not_replace_what_was_copied_there_since() {
    let pc = Pc::new();
    let now = Instant::now();
    let mut share = Share::new(false);
    pc.copy_text("refused");
    for copies in [false, true] {
        assert_eq!(share.for_guest(1, &mut pc.clone()).as_deref(), Some("refused"));
        if copies {
            share.guest_copied(copied("with the mouse"), &mut pc.clone(), now);
        }
        share.was_refused();
    }
    assert_eq!(share.for_guest(1, &mut pc.clone()), None);
}

#[test]
fn a_shared_clipboard_goes_along_with_the_focus() {
    let pc = Pc::new();
    pc.copy_text("first");
    let (mut helper, mut clipboard) = Helper::with(&pc, true);
    assert_eq!(helper.hears(), json!({"text": "first"}));
    clipboard.look(false, Instant::now());
    pc.copy_text("second");
    clipboard.look(false, Instant::now());
    clipboard.look(true, Instant::now());
    assert_eq!(helper.hears(), json!({"text": "second"}));
    clipboard.set_shares(false);
    clipboard.look(false, Instant::now());
    pc.copy_text("third");
    clipboard.look(true, Instant::now());
    clipboard.set_shares(true);
    assert_eq!(helper.hears(), json!({"text": "third"}));
}

#[test]
fn a_helper_that_starts_again_gets_what_was_shared_and_nothing_later() {
    let pc = Pc::new();
    pc.copy_text("shared");
    let (mut helper, mut clipboard) = Helper::with(&pc, true);
    assert_eq!(helper.hears(), json!({"text": "shared"}));
    let started = Instant::now();
    let mut hello = |helper: &mut Helper, after| {
        let last = clipboard.guest.helper();
        helper.says("{\"hello\":1}\n");
        wait_until(|| clipboard.guest.helper() != last);
        clipboard.look(true, started + Duration::from_secs(after));
    };
    hello(&mut helper, 10);
    assert_eq!(helper.hears(), json!({"text": "shared"}));
    let reads = pc.reads();
    hello(&mut helper, 10);
    assert_eq!(pc.reads(), reads, "it asks too often");
    pc.copy_text("later");
    hello(&mut helper, 20);
    assert_eq!(pc.reads(), reads, "the window had the keyboard all along");
    clipboard.look(false, Instant::now());
    clipboard.look(true, Instant::now());
    assert_eq!(helper.hears(), json!({"text": "later"}));
}

#[test]
fn a_shared_clipboard_goes_on_with_the_machines_next_vmm() {
    let pc = Pc::new();
    pc.copy_text("shared");
    let (mut helper, mut clipboard) = Helper::with(&pc, true);
    assert_eq!(helper.hears(), json!({"text": "shared"}));
    drop(helper);
    wait_until(|| clipboard.is_over());
    let mut helper = Helper::of_the_next_vmm(&mut clipboard, 5 * BETWEEN_HELPERS);
    assert_eq!(helper.hears(), json!({"text": "shared"}), "the guest has lost it");

    // Its last VMM's end needn't have been seen.
    let reads = pc.reads();
    pc.copy_text("later");
    // Long after the last hello, as a helper that says so again at once gets nothing either way.
    let mut helper = Helper::of_the_next_vmm(&mut clipboard, 10 * BETWEEN_HELPERS);
    assert_eq!(pc.reads(), reads, "the window had the keyboard all along");
    clipboard.pressed(Chord::Paste, Instant::now());
    assert_eq!(helper.hears(), json!({"text": "later"}));

    clipboard.pressed(Chord::Copy, Instant::now());
    helper.says("{\"text\":\"from the guest\"}\n");
    wait_until(|| {
        clipboard.look(true, Instant::now());
        pc.holds("from the guest")
    });
}

#[test]
fn a_clipboard_that_is_not_shared_stays_so_with_the_next_vmm() {
    let pc = Pc::new();
    let (_helper, mut clipboard) = Helper::with(&pc, true);
    clipboard.set_shares(false);
    pc.copy_text("this PC's");
    let reads = pc.reads();
    let mut helper = Helper::of_the_next_vmm(&mut clipboard, 5 * BETWEEN_HELPERS);
    clipboard.look(false, Instant::now());
    clipboard.look(true, Instant::now());
    assert!(!clipboard.shares());
    assert_eq!(pc.reads(), reads, "it isn't even read");
    clipboard.pressed(Chord::Paste, Instant::now());
    assert_eq!(helper.hears(), json!({"text": "this PC's"}), "nothing came before it");
}

#[test]
fn a_text_that_was_taken_back_is_given_again() {
    let pc = Pc::new();
    let (mut helper, mut clipboard) = Helper::with(&pc, true);
    let long = "x".repeat(MOST_CLIPBOARD_TEXT);
    pc.copy_text(&long);
    clipboard.pressed(Chord::Paste, Instant::now());
    wait_until(|| clipboard.guest.is_idle());
    // That one is under way, and this one waits for it until the window leaves the front.
    pc.copy_text("last");
    assert!(clipboard.pressed(Chord::Paste, Instant::now()).is_some());
    clipboard.look(false, Instant::now());
    assert!(clipboard.guest.is_idle());
    clipboard.look(true, Instant::now());
    assert_eq!(helper.hears(), json!({"text": long}));
    assert_eq!(helper.hears(), json!({"text": "last"}));

    pc.copy_text(&long);
    clipboard.pressed(Chord::Paste, Instant::now());
    wait_until(|| clipboard.guest.is_idle());
    pc.copy_text("not shared");
    clipboard.pressed(Chord::Paste, Instant::now());
    clipboard.set_shares(false);
    assert!(clipboard.guest.is_idle(), "sharing is off");
    assert!(clipboard.pressed(Chord::Paste, Instant::now()).is_some(), "but this is a paste");
}

#[test]
fn a_text_that_waits_is_not_for_the_next_helper() {
    let pc = Pc::new();
    let (mut helper, mut clipboard) = Helper::with(&pc, false);
    let long = "x".repeat(MOST_CLIPBOARD_TEXT);
    pc.copy_text(&long);
    clipboard.pressed(Chord::Paste, Instant::now());
    wait_until(|| clipboard.guest.is_idle());
    pc.copy_text("for the first one");
    assert!(clipboard.pressed(Chord::Paste, Instant::now()).is_some());
    assert!(!clipboard.guest.is_idle(), "the long one is still under way");

    let first = clipboard.guest.helper().unwrap();
    helper.says("{\"hello\":1}\n");
    wait_until(|| clipboard.guest.helper() != Some(first));
    assert!(clipboard.guest.is_idle());
    assert_eq!(clipboard.guest.give(first, "too late"), Given::Not);
    assert!(clipboard.guest.is_idle());
    clipboard.look(true, Instant::now());
    assert_eq!(helper.hears(), json!({"text": long}));
    // The next one gets it by a paste of its own.
    pc.copy_text("for the next one");
    assert!(clipboard.pressed(Chord::Paste, Instant::now()).is_some());
    assert_eq!(helper.hears(), json!({"text": "for the next one"}));
}

#[test]
fn a_guest_that_does_not_read_holds_up_nobody_and_gets_the_last_text() {
    let pc = Pc::new();
    let (mut helper, mut clipboard) = Helper::with(&pc, false);
    let long = "x".repeat(MOST_CLIPBOARD_TEXT);
    let started = Instant::now();
    pc.copy_text(&long);
    assert!(clipboard.pressed(Chord::Paste, Instant::now()).unwrap().length > PASTE_PAUSE);
    // Until that one is under way.
    wait_until(|| clipboard.guest.is_idle());
    for text in ["skipped", "last"] {
        pc.copy_text(text);
        assert!(clipboard.pressed(Chord::Paste, Instant::now()).is_some());
    }
    assert!(started.elapsed() < LIMIT, "it waited for the guest");
    assert_eq!(helper.hears(), json!({"text": long}));
    assert_eq!(helper.hears(), json!({"text": "last"}));
    pc.copy_text(&long);
    clipboard.pressed(Chord::Paste, Instant::now());
    drop(clipboard);
    assert!(started.elapsed() < LIMIT, "it can't be closed");
}

#[test]
fn a_guest_that_breaks_the_rules_loses_the_clipboard_alone() {
    let endless = "x".repeat(guesthouse_clipboard_core::MOST_LINE + 1);
    let bytes_follow = r#"{"data":{"id":1,"kind":"image/png","bytes":9,"sha256":"00"}}"#.to_owned() + "\n";
    for said in [endless, bytes_follow] {
        let pc = Pc::new();
        let (helper, mut clipboard) = Helper::with(&pc, true);
        // On a thread, as nobody may read the last of it.
        let mut pipe = helper.pipe.try_clone().unwrap();
        thread::spawn(move || pipe.write_all(said.as_bytes()));
        wait_until(|| clipboard.is_over());
        pc.copy_text("not for this one");
        assert_eq!(clipboard.pressed(Chord::Paste, Instant::now()), None);
        assert_eq!(pc.reads(), 1, "only as its helper came");
    }
}

#[test]
fn what_is_no_text_is_passed_over() {
    let pc = Pc::new();
    let (mut helper, mut clipboard) = Helper::with(&pc, true);
    let too_long = json!({"text": "x".repeat(MOST_CLIPBOARD_TEXT + 1)}).to_string();
    for line in ["", "[]", "nonsense", r#"{"text":7}"#, r#"{"text":"a\u0000b"}"#, too_long.as_str()] {
        helper.says(&format!("{line}\n"));
    }
    helper.pipe.write_all(b"{\"text\":\"\xff\xfe\"}\n\xc3\n").unwrap();
    clipboard.pressed(Chord::Copy, Instant::now());
    helper.says("{\"text\":\"good\"}\n");
    wait_until(|| {
        clipboard.pressed(Chord::Copy, Instant::now());
        clipboard.look(true, Instant::now());
        pc.holds("good")
    });
    assert_eq!(pc.0.borrow().sequence, 2, "only that one got here");
}
