//! The helper is a socket of this PC's loopback here, and the test is the viewer.

use super::*;
use std::fs::File;
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicBool, Ordering};

struct Socket(TcpStream);

impl Read for Socket {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        self.0.read(bytes)
    }
}

impl Write for Socket {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl GuestSocket for Socket {
    fn try_clone(&self) -> io::Result<Box<dyn GuestSocket>> {
        Ok(Box::new(Socket(self.0.try_clone()?)))
    }

    fn close(&self) {
        let _ = self.0.shutdown(Shutdown::Both);
    }
}

/// Nobody answers there until the helper is up.
struct Loopback {
    at: SocketAddr,
    is_up: Arc<AtomicBool>,
}

impl Dial for Loopback {
    fn dial(&self) -> io::Result<Box<dyn GuestSocket>> {
        if !self.is_up.load(Ordering::SeqCst) {
            return Err(io::ErrorKind::ConnectionRefused.into());
        }
        Ok(Box::new(Socket(TcpStream::connect(self.at)?)))
    }
}

/// The viewer's ends, and where the helper listens.
fn started() -> (File, File, TcpListener) {
    started_with(Arc::new(AtomicBool::new(true)))
}

fn started_with(is_up: Arc<AtomicBool>) -> (File, File, TcpListener) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let helper = Loopback { at: listener.local_addr().unwrap(), is_up };
    let given = start(helper, std::process::id()).unwrap();
    // SAFETY: both were put into this process for this alone.
    let [says, texts] = given.map(|handle| unsafe { OwnedHandle::from_raw_handle(handle as _) });
    (says.into(), texts.into(), listener)
}

fn hears(says: &mut File) -> Option<HelperSays> {
    let mut said = [0];
    says.read_exact(&mut said).unwrap();
    HelperSays::of(said[0])
}

fn text(text: &str) -> Vec<u8> {
    Packet::Clipboard(text.into()).encode()
}

fn takes(helper: &mut TcpStream, bytes: &[u8]) {
    let mut got = vec![0; bytes.len()];
    helper.read_exact(&mut got).unwrap();
    assert_eq!(got, bytes);
}

#[test]
fn texts_get_to_the_helper_also_when_it_comes_again() {
    let is_up = Arc::new(AtomicBool::new(false));
    let (mut says, mut texts, listener) = started_with(Arc::clone(&is_up));
    texts.write_all(&text("too early")).unwrap();
    assert_eq!(hears(&mut says), Some(HelperSays::NotPassed));
    is_up.store(true, Ordering::SeqCst);
    let long = "é".repeat(100_000);
    for _ in 0..2 {
        let (mut helper, _) = listener.accept().unwrap();
        assert_eq!(hears(&mut says), Some(HelperSays::There));
        for one in ["first", &long] {
            let sent = text(one);
            let mut writes = texts.try_clone().unwrap();
            let bytes = sent.clone();
            let writer = thread::spawn(move || writes.write_all(&bytes).unwrap());
            takes(&mut helper, &sent);
            writer.join().unwrap();
            assert_eq!(hears(&mut says), Some(HelperSays::Passed));
        }
        drop(helper);
        assert_eq!(hears(&mut says), Some(HelperSays::Gone));
    }
    // The viewer goes, and with it the connection.
    let (mut helper, _) = listener.accept().unwrap();
    drop((says, texts));
    assert_eq!(helper.read(&mut [0]).unwrap(), 0);
}

#[test]
fn a_guest_that_says_something_is_not_the_helper_and_the_viewer_never_hears_it() {
    let (mut says, _texts, listener) = started();
    let (mut guest, _) = listener.accept().unwrap();
    guest.write_all(&[HelperSays::Passed as u8; 100]).unwrap();
    assert_eq!([(); 2].map(|()| hears(&mut says)), [Some(HelperSays::There), Some(HelperSays::Gone)]);
}

#[test]
fn a_viewer_that_says_anything_but_a_text_loses_the_way() {
    let mode = guesthouse_frames_core::wire::Mode { width: 800, height: 600, refresh_millihertz: 60_000 };
    for wrong in [Packet::Mode(mode).encode(), vec![0xff; 64]] {
        let (mut says, mut texts, listener) = started();
        let (mut helper, _) = listener.accept().unwrap();
        assert_eq!(hears(&mut says), Some(HelperSays::There));
        texts.write_all(&wrong).unwrap();
        assert_eq!(helper.read(&mut [0]).unwrap(), 0);
    }
}
