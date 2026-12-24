//! The relay without a session: what starts in it is a program that waits, with a pipe for its input that the test reads.

use super::*;
use guesthouse_frames_core::wire::Packet;
use std::fs::File;
use std::io::{Read, pipe};
use std::os::windows::io::{IntoRawHandle, OwnedHandle};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::thread::JoinHandle;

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
    let given = std::thread::spawn(move || {
        let mut given = Vec::new();
        reads.read_to_end(&mut given).unwrap();
        given
    });
    // It ends once its input does.
    let child = Command::new("findstr").arg("x").stdin(Stdio::piped()).stdout(Stdio::null()).spawn().unwrap();
    let process = std::os::windows::io::AsHandle::as_handle(&child).try_clone_to_owned().unwrap();
    STARTED.lock().unwrap().push((given, child));
    Ok((process.into_raw_handle().cast(), File::from(OwnedHandle::from(writes))))
}

/// A viewer that has sent it all before anybody reads, and stays for a while.
struct Early {
    sent: std::io::Cursor<Vec<u8>>,
    stays: Duration,
}

impl Read for Early {
    fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
        let read = self.sent.read(bytes)?;
        if read == 0 {
            std::thread::sleep(self.stays);
        }
        Ok(read)
    }
}

/// What the program in the session was given of `packets`, for each that was started, and what the log says.
fn relayed(packets: &[Packet], fails: u32, stays: Duration) -> (Vec<Vec<u8>>, Vec<String>) {
    *FAILS.lock().unwrap() = fails;
    let sent: Vec<u8> = packets.iter().flat_map(Packet::encode).collect();
    let said = Mutex::new(Vec::new());
    relay(Early { sent: std::io::Cursor::new(sent), stays }, &|line| {
        said.lock().unwrap().push(line.to_owned())
    });
    let started = std::mem::take(&mut *STARTED.lock().unwrap());
    let given = started.into_iter().map(|(given, mut child)| {
        child.wait().unwrap();
        given.join().unwrap()
    });
    let given = given.collect();
    (given, said.into_inner().unwrap())
}

#[test]
fn what_came_before_the_helper_in_the_session_was_ready_gets_to_it() {
    let _alone = ALONE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let packets = [Packet::Clipboard("early".into()), Packet::Clipboard("é".repeat(100_000))];
    let sent: Vec<u8> = packets.iter().flat_map(Packet::encode).collect();
    let (given, said) = relayed(&packets, 0, Duration::ZERO);
    assert!(given == [sent], "{said:?}");
}

/// It's tried again, and the viewer is kept meanwhile. What it had sent by then is lost.
#[test]
fn a_helper_that_does_not_start_at_first_is_started_again_for_the_same_viewer() {
    let _alone = ALONE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (given, said) = relayed(&[Packet::Clipboard("early".into())], 2, Duration::from_secs(3));
    assert_eq!(given, [b""], "{said:?}");
    assert_eq!(said.iter().filter(|line| line.contains("couldn't start in session 1: not now")).count(), 2);
}
