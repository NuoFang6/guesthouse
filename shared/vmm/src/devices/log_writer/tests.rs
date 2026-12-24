// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
use super::*;

/// A disk that can be held up, or broken.
#[derive(Clone, Default)]
struct Disk(Arc<(Mutex<State>, Condvar)>);

#[derive(Default)]
struct State {
    written: Vec<u8>,
    held: bool,
    /// Somebody is waiting for it.
    asked: bool,
    broken: bool,
}

impl Disk {
    fn set(&self, change: impl FnOnce(&mut State)) {
        change(&mut self.0.0.lock().unwrap());
        self.0.1.notify_all();
    }

    fn written(&self) -> Vec<u8> {
        self.0.0.lock().unwrap().written.clone()
    }

    fn wait_until_asked(&self) {
        let mut state = self.0.0.lock().unwrap();
        while !state.asked {
            state = self.0.1.wait(state).unwrap();
        }
    }
}

impl Write for Disk {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut state = self.0.0.lock().unwrap();
        state.asked = true;
        self.0.1.notify_all();
        while state.held {
            state = self.0.1.wait(state).unwrap();
        }
        if state.broken {
            return Err(io::ErrorKind::StorageFull.into());
        }
        state.written.extend(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn say(log: &LogWriter<Disk>, text: &[u8]) {
    text.iter().for_each(|&byte| log.say(byte));
}

fn started(disk: &Disk) -> LogWriter<Disk> {
    let log = LogWriter::new(disk.clone());
    log.start().unwrap();
    log
}

#[test]
fn all_that_was_said_is_written_in_its_order() {
    let disk = Disk::default();
    let log = started(&disk);
    let mut said: Vec<u8> = Vec::new();
    for n in 0..20_000 {
        let line = format!("line {n}\n");
        say(&log, line.as_bytes());
        said.extend(line.as_bytes());
        // Never more than fits, however slow this PC is.
        if n % 1000 == 0 {
            assert!(log.flush());
        }
    }
    say(&log, b"login: ");
    said.extend(b"login: ");
    assert!(log.flush());
    assert!(disk.written() == said);
}

#[test]
fn a_whole_line_is_written_without_being_asked_for() {
    let disk = Disk::default();
    let log = started(&disk);
    say(&log, b"a line\n");
    let deadline = Instant::now() + Duration::from_secs(30);
    while disk.written() != b"a line\n" {
        assert!(Instant::now() < deadline, "{:?}", disk.written());
        thread::sleep(Duration::from_millis(1));
    }
}

/// `say` would never come back here if it waited for the disk.
#[test]
fn a_disk_that_stands_still_holds_nobody_up_and_the_log_says_what_is_left_out() {
    let disk = Disk::default();
    disk.set(|state| state.held = true);
    let log = started(&disk);
    say(&log, b"first\n");
    disk.wait_until_asked();
    let too_much = vec![b'x'; 3 * MOST_WAITING];
    say(&log, &too_much);
    assert!(log.shared.lock().waiting.capacity() <= 2 * MOST_WAITING);
    assert!(!log.flush_within(Duration::from_millis(20)));

    disk.set(|state| state.held = false);
    assert!(log.flush());
    say(&log, b"last\n");
    assert!(log.flush());
    let written = String::from_utf8(disk.written()).unwrap();
    let rest = written.strip_prefix("first\n").unwrap().trim_start_matches('x');
    let kept = written.bytes().filter(|&byte| byte == b'x').count();
    assert_eq!(kept, MOST_WAITING);
    let left_out = too_much.len() - kept;
    assert_eq!(
        rest,
        format!(
            "\n[Guesthouse: the disk was too slow for this log, {left_out} bytes were left out here.]\nlast\n"
        )
    );
}

#[test]
fn a_log_that_ends_writes_what_still_waits() {
    let disk = Disk::default();
    let log = started(&disk);
    say(&log, b"a line\nand half of one");
    drop(log);
    assert_eq!(disk.written(), b"a line\nand half of one");
}

#[test]
fn a_broken_disk_ends_the_log_and_keeps_nothing() {
    let disk = Disk::default();
    disk.set(|state| state.broken = true);
    let log = started(&disk);
    say(&log, b"a line\n");
    assert!(!log.flush());
    say(&log, b"another\n");
    assert!(log.shared.lock().waiting.is_empty());
    assert!(!log.flush());
}

#[test]
fn without_its_thread_only_a_flush_writes() {
    let disk = Disk::default();
    let log = LogWriter::new(disk.clone());
    say(&log, b"a line\n");
    assert_eq!(disk.written(), b"");
    assert!(log.flush());
    assert_eq!(disk.written(), b"a line\n");
    say(&log, b"another\n");
    log.start().unwrap();
    assert!(log.flush());
    assert_eq!(disk.written(), b"a line\nanother\n");
}
