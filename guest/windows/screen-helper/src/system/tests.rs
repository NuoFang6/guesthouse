//! The relay without a session: what starts in it is a program that waits, with a pipe for its input that the test reads.

use super::*;
use guesthouse_frames_core::wire::Packet;
use std::fs::File;
use std::io::{Read, pipe};
use std::os::windows::io::{IntoRawHandle, OwnedHandle};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::thread::JoinHandle;
use std::time::Instant;

/// What was started, with what it was given, and how many starts fail before that.
static STARTED: Mutex<Vec<(JoinHandle<Vec<u8>>, Child)>> = Mutex::new(Vec::new());
static FAILS: Mutex<u32> = Mutex::new(0);
/// One test at a time has the two above.
static ALONE: Mutex<()> = Mutex::new(());

pub fn session_now() -> u32 {
    1
}

/// Takes its time, as on a slow guest.
pub fn start(_session: u32) -> Result<(HANDLE, File), String> {
    std::thread::sleep(Duration::from_millis(200));
    let mut fails = FAILS.lock().unwrap();
    if *fails > 0 {
        *fails -= 1;
        return Err("not now".into());
    }
    let (mut reads, writes) = pipe().unwrap();
    let mut child =
        Command::new("findstr").arg("x").stdin(Stdio::piped()).stdout(Stdio::null()).spawn().unwrap();
    let waits_for = child.stdin.take();
    let given = std::thread::spawn(move || {
        let mut given = Vec::new();
        reads.read_to_end(&mut given).unwrap();
        // The program ends with this, as the helper does once its input is over.
        drop(waits_for);
        given
    });
    let process = std::os::windows::io::AsHandle::as_handle(&child).try_clone_to_owned().unwrap();
    STARTED.lock().unwrap().push((given, child));
    Ok((process.into_raw_handle().cast(), File::from(OwnedHandle::from(writes))))
}

/// A viewer that has sent it all before anybody reads.
struct Early {
    sent: std::io::Cursor<Vec<u8>>,
    /// It stays until something has started, or for 30 seconds.
    stays: bool,
    /// How many had started when it was first read.
    found: Option<usize>,
}

impl Read for Early {
    fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
        self.found.get_or_insert_with(|| STARTED.lock().unwrap().len());
        let read = self.sent.read(bytes)?;
        let end = Instant::now() + Duration::from_secs(30);
        while read == 0 && self.stays && STARTED.lock().unwrap().is_empty() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(read)
    }
}

/// The viewer that sent `packets`, what each program that was started was given of them, and what the log says.
fn relayed(packets: &[Packet], fails: u32, stays: bool) -> (Early, Vec<Vec<u8>>, Vec<String>) {
    *FAILS.lock().unwrap() = fails;
    let sent: Vec<u8> = packets.iter().flat_map(Packet::encode).collect();
    let said = Mutex::new(Vec::new());
    let mut viewer = Early { sent: std::io::Cursor::new(sent), stays, found: None };
    relay(&mut viewer, &|line| said.lock().unwrap().push(line.to_owned()));
    let started = std::mem::take(&mut *STARTED.lock().unwrap());
    let given = started.into_iter().map(|(given, mut child)| {
        child.wait().unwrap();
        given.join().unwrap()
    });
    let given = given.collect();
    (viewer, given, said.into_inner().unwrap())
}

#[test]
fn what_came_before_the_helper_in_the_session_was_ready_gets_to_it() {
    let _alone = ALONE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let packets = [Packet::Clipboard("early".into()), Packet::Clipboard("é".repeat(100_000))];
    let sent: Vec<u8> = packets.iter().flat_map(Packet::encode).collect();
    let (viewer, given, said) = relayed(&packets, 0, false);
    // Read before that, it may get there or not.
    assert_eq!(viewer.found, Some(1), "{said:?}");
    assert!(given == [sent], "{said:?}");
}

/// It's tried again, and the viewer is kept meanwhile.
#[test]
fn a_helper_that_does_not_start_at_first_is_started_again_for_the_same_viewer() {
    let _alone = ALONE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (_, given, said) = relayed(&[Packet::Clipboard("early".into())], 2, true);
    assert_eq!(given.len(), 1, "{said:?}");
    assert_eq!(said.iter().filter(|line| line.contains("couldn't start in session 1: not now")).count(), 2);
}
