// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! What outlives this process, so that another can take its place while the guest runs on.
//!
//! QEMU's `pvg-fwd` talks to one connection for the machine's life: when that closes, its device
//! is gone for good. It also says some things once only: the greeting with the guest's memory,
//! the doorbell, and SETUP when the guest's kernel driver starts. So a process that only started
//! again would have neither the connection nor what was said on it.
//!
//! The keeper is this program started with `--keep PATH` by the process that greeted QEMU, as a
//! child that stays when its parent dies. It holds a second reference to the connection, which
//! therefore stays open, and to the files that came over it, and it keeps the messages a later
//! process needs: the greeting, each range of memory, the doorbell, and the last SETUP, CLOCK and
//! EARLY_FB (a RESET takes SETUP and EARLY_FB away). The serving process copies those to it as
//! they come ([`Feed`]). It reads nothing from QEMU's connection itself; twice a second it looks
//! whether QEMU has closed it, and then ends.
//!
//! Its order at the start matters: it takes QEMU's connection from the feed first, then binds its
//! socket, then enters its sandbox ([`crate::jail`]), and takes the rest of the greeting inside
//! it. A process that comes for its place before the greeting is whole waits until it is.
//!
//! A process started with `--resume PATH` connects to the keeper's socket and is handed all of
//! that ([`resume`]), then serves QEMU's connection where the one before it stopped, and feeds
//! the keeper in its turn. It sends no READY: QEMU had one. What it does with the SETUP it is
//! handed is `Bypass::left`.
//!
//! The words between the two are QEMU's own messages, with their files, and two of the keeper's.

use crate::guest_ram::{self, Shared};
use crate::link::{MESSAGE_BYTES, Message, send};
use crate::socket::bind_private;
use std::io;
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Stdio;

// QEMU's kinds that are kept (`wire` and `bypass::transport` have them).
const HELLO: u32 = 1;
const RANGE: u32 = 2;
const RESET: u32 = 5;
const DOORBELL: u32 = 6;
const SETUP: u32 = 7;
const CLOCK: u32 = 8;
const EARLY_FB: u32 = 9;
const HOSTMEM: u32 = 10;
const HOSTMEM_GPA: u32 = 11;
/// The keeper's own: QEMU's connection comes with it.
const CONNECTION: u32 = 0x100;
/// The keeper's own: everything kept has been handed over.
const END: u32 = 0x101;
/// The keeper's socket lies beside the one QEMU connects to, with this in the place of its `sock`.
pub const EXTENSION: &str = "keep";
/// What the keeper is called in a process list, so that it is not taken for the process it keeps for.
const KEEPER_NAME: &str = "guesthouse-pvg-keep";

fn kind(message: &Message) -> u32 {
    u32::from_le_bytes(message[0..4].try_into().expect("four bytes"))
}

fn word(kind: u32) -> Message {
    let mut message = [0; MESSAGE_BYTES];
    message[0..4].copy_from_slice(&kind.to_le_bytes());
    message
}

/// The serving process's line to the keeper. Without a keeper it is nothing, and the process
/// serves as it always did: when it dies, the machine's device is gone.
pub struct Feed(Option<UnixStream>);

impl Feed {
    /// Starts the keeper at `path` and hands it QEMU's connection and what came over it so far.
    pub fn start(path: &Path, qemu: &UnixStream, said: &[(Message, Option<OwnedFd>)]) -> Self {
        let started = || -> io::Result<UnixStream> {
            let (ours, theirs) = UnixStream::pair()?;
            crate::environment::Child::Helper
                .command(std::env::current_exe()?)
                .arg0(KEEPER_NAME)
                .arg("--keep")
                .arg(path)
                .stdin(Stdio::from(OwnedFd::from(theirs)))
                // Its own group: what ends this process's group leaves it.
                .process_group(0)
                .spawn()?;
            send(&ours, &word(CONNECTION), Some(qemu.as_fd_borrowed()))?;
            for (message, file) in said {
                send(&ours, message, file.as_ref().map(|file| borrowed(file.as_raw_fd())))?;
            }
            Ok(ours)
        };
        match started() {
            Ok(feed) => Self(Some(feed)),
            Err(why) => {
                eprintln!("pvg-host: no keeper, so no process can take this one's place: {why}");
                Self(None)
            }
        }
    }

    /// A message of QEMU's as it came: the keeper keeps the ones a later process needs.
    pub fn note(&mut self, message: &Message) {
        if matches!(kind(message), SETUP | CLOCK | EARLY_FB | HOSTMEM_GPA | RESET)
            && let Some(feed) = &self.0
            && send(feed, message, None).is_err()
        {
            eprintln!("pvg-host: the keeper has gone: no process can take this one's place");
            self.0 = None;
        }
    }

    /// A message of QEMU's with an attached file descriptor (such as `HOSTMEM`).
    pub fn note_fd(&mut self, message: &Message, file: Option<OwnedFd>) {
        if kind(message) == HOSTMEM
            && let Some(feed) = &self.0
            && send(feed, message, file.as_ref().map(|file| borrowed(file.as_raw_fd()))).is_err()
        {
            eprintln!("pvg-host: the keeper has gone: no process can take this one's place");
            self.0 = None;
        }
    }
}

fn borrowed<'a>(descriptor: RawFd) -> BorrowedFd<'a> {
    // SAFETY: the callers pass descriptors of files they hold for the call.
    unsafe { BorrowedFd::borrow_raw(descriptor) }
}

trait AsBorrowed {
    fn as_fd_borrowed(&self) -> BorrowedFd<'_>;
}

impl AsBorrowed for UnixStream {
    fn as_fd_borrowed(&self) -> BorrowedFd<'_> {
        borrowed(self.as_raw_fd())
    }
}

/// What a process that takes another's place starts with.
pub struct Resumed {
    pub qemu: UnixStream,
    pub ranges: Vec<Shared>,
    pub doorbell: OwnedFd,
    /// The BAR 2 hostmem descriptor and byte size, if QEMU sent `HOSTMEM`.
    pub hostmem: Option<(OwnedFd, u64)>,
    /// The last SETUP, CLOCK, EARLY_FB and HOSTMEM_GPA QEMU sent the processes before, in their order.
    pub later: Vec<Message>,
    pub feed: Feed,
}

/// Takes from the keeper at `path` what the processes before were handed by QEMU.
pub fn resume(path: &Path) -> io::Result<Resumed> {
    let mut keeper = UnixStream::connect(path)?;
    let (mut qemu, mut doorbell, mut hostmem, mut ranges, mut later) =
        (None, None, None, Vec::new(), Vec::new());
    loop {
        let (message, file) = guest_ram::receive(&mut keeper)?;
        let numbers = |at: usize| u64::from_le_bytes(message[at..at + 8].try_into().expect("eight bytes"));
        match (kind(&message), file) {
            (CONNECTION, Some(file)) => qemu = Some(UnixStream::from(file)),
            (RANGE, Some(file)) => ranges.push(Shared {
                guest_address: numbers(8),
                length: numbers(16),
                file_offset: numbers(24),
                file,
            }),
            (DOORBELL, Some(file)) => doorbell = Some(file),
            (HOSTMEM, Some(file)) => hostmem = Some((file, numbers(8))),
            (HELLO, _) => {}
            (SETUP | CLOCK | EARLY_FB | HOSTMEM_GPA, _) => later.push(message),
            (END, _) => break,
            (other, _) => {
                return Err(io::Error::other(format!("the keeper handed over a message of kind {other:#x}")));
            }
        }
    }
    match (qemu, doorbell, ranges.is_empty()) {
        (Some(qemu), Some(doorbell), false) => {
            Ok(Resumed { qemu, ranges, doorbell, hostmem, later, feed: Feed(Some(keeper)) })
        }
        _ => {
            Err(io::Error::other("the keeper has no connection, no doorbell or no guest memory to hand over"))
        }
    }
}

/// Whether QEMU has closed its end. Nothing is read: the bytes are the serving process's.
fn closed(qemu: RawFd) -> bool {
    let mut byte = 0u8;
    // SAFETY: one byte of room for a look that takes nothing and does not wait.
    let got = unsafe { libc::recv(qemu, (&raw mut byte).cast(), 1, libc::MSG_PEEK | libc::MSG_DONTWAIT) };
    got == 0
        || (got < 0
            && !matches!(
                io::Error::last_os_error().kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
            ))
}

/// Puts a message of the serving process's among the kept ones.
fn keep(kept: &mut Vec<(Message, Option<OwnedFd>)>, message: Message, file: Option<OwnedFd>) {
    match kind(&message) {
        CONNECTION | HELLO | RANGE | DOORBELL => kept.push((message, file)),
        HOSTMEM => {
            kept.retain(|(old, _)| kind(old) != HOSTMEM);
            kept.push((message, file));
        }
        again @ (SETUP | CLOCK | EARLY_FB | HOSTMEM_GPA) => {
            kept.retain(|(old, _)| kind(old) != again);
            kept.push((message, None));
        }
        // The guest starts anew: its kernel's pages and its firmware's picture are no more.
        RESET => kept.retain(|(old, _)| !matches!(kind(old), SETUP | EARLY_FB)),
        _ => {}
    }
}

/// The keeper: runs until QEMU closes the connection it holds. Its standard input is the line
/// from the process that started it.
pub fn run(path: &Path) -> io::Result<()> {
    // SAFETY: the process was started with a socket as its standard input, which nothing else
    // here uses.
    let mut feed = UnixStream::from(unsafe { OwnedFd::from_raw_fd(0) });
    // Hold QEMU's connection before the socket says a replacement can come: macOS shuts a unix
    // socket for reading when it is still queued on the feed and its sender, the only other
    // holder, dies.
    let first = guest_ram::receive(&mut feed);
    let listener = bind_private(path)?;
    let path = crate::jail::keeper(path);
    let Ok((message, file)) = first else {
        let _ = std::fs::remove_file(path);
        return Ok(());
    };
    let mut kept = Vec::new();
    keep(&mut kept, message, file);
    let mut feed = Some(feed);
    // A replacement may already be waiting when the sandbox goes on. Let the greeting
    // queued on the feed reach its doorbell (or EOF) before handing it over.
    let mut greeting = true;
    loop {
        let accept = if greeting && feed.is_some() { -1 } else { listener.as_raw_fd() };
        let mut waiting = [
            libc::pollfd { fd: accept, events: libc::POLLIN, revents: 0 },
            libc::pollfd {
                fd: feed.as_ref().map_or(-1, AsRawFd::as_raw_fd),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: the array holds its entries for the call, and poll skips a descriptor of -1.
        unsafe { libc::poll(waiting.as_mut_ptr(), waiting.len() as _, 500) };
        if waiting[1].revents != 0
            && let Some(stream) = &mut feed
        {
            match guest_ram::receive(stream) {
                Ok((message, file)) => {
                    if kind(&message) == DOORBELL {
                        greeting = false;
                    }
                    keep(&mut kept, message, file);
                }
                // The serving process has ended. The next one connects.
                Err(_) => feed = None,
            }
        }
        if waiting[0].revents != 0
            && let Ok((stream, _)) = listener.accept()
        {
            let handed = kept
                .iter()
                .try_for_each(|(message, file)| {
                    send(&stream, message, file.as_ref().map(|file| borrowed(file.as_raw_fd())))
                })
                .and_then(|()| send(&stream, &word(END), None));
            match handed {
                Ok(()) => feed = Some(stream),
                Err(why) => {
                    eprintln!("pvg-host: keeper: a process that came for QEMU's connection left: {why}")
                }
            }
        }
        let qemu =
            kept.iter().find(|(message, _)| kind(message) == CONNECTION).and_then(|(_, file)| file.as_ref());
        // Nothing to keep: QEMU has gone, or the process that started this died before it said
        // what there is.
        if qemu.map_or(feed.is_none(), |qemu| closed(qemu.as_raw_fd())) {
            let _ = std::fs::remove_file(path);
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn numbered(kind: u32, number: u64) -> Message {
        let mut message = word(kind);
        message[8..16].copy_from_slice(&number.to_le_bytes());
        message
    }

    #[test]
    fn the_keeper_keeps_the_last_of_what_is_said_again_and_a_reset_takes_the_guest_s_away() {
        let mut kept = Vec::new();
        for message in [
            word(CONNECTION),
            numbered(HELLO, 1),
            numbered(RANGE, 0x4000_0000),
            word(DOORBELL),
            numbered(EARLY_FB, 7),
            numbered(SETUP, 1),
            numbered(CLOCK, 1),
            numbered(SETUP, 2),
            numbered(CLOCK, 2),
            numbered(3, 0),
        ] {
            keep(&mut kept, message, None);
        }
        let kinds =
            |kept: &Vec<(Message, Option<OwnedFd>)>| kept.iter().map(|(m, _)| kind(m)).collect::<Vec<_>>();
        assert_eq!(kinds(&kept), [CONNECTION, HELLO, RANGE, DOORBELL, EARLY_FB, SETUP, CLOCK]);
        assert_eq!(kept[5].0, numbered(SETUP, 2));
        keep(&mut kept, word(RESET), None);
        assert_eq!(kinds(&kept), [CONNECTION, HELLO, RANGE, DOORBELL, CLOCK]);
    }

    #[test]
    fn a_message_crosses_with_its_file_and_a_closed_end_is_seen_without_reading() {
        let (near, mut far) = UnixStream::pair().unwrap();
        let (held, other) = UnixStream::pair().unwrap();
        send(&near, &numbered(RANGE, 5), Some(held.as_fd_borrowed())).unwrap();
        let (message, file) = guest_ram::receive(&mut far).unwrap();
        assert_eq!(message, numbered(RANGE, 5));
        let copy = UnixStream::from(file.expect("the file came with it"));
        assert!(!closed(copy.as_raw_fd()));
        drop(other);
        assert!(closed(copy.as_raw_fd()));
        send(&near, &word(END), None).unwrap();
        assert!(guest_ram::receive(&mut far).unwrap().1.is_none());
    }

    #[test]
    fn hostmem_and_latest_hostmem_gpa_are_kept_and_resumed() {
        let mut kept = Vec::new();
        let (hm_fd, _hm_peer) = UnixStream::pair().unwrap();
        keep(&mut kept, word(CONNECTION), None);
        keep(&mut kept, numbered(HELLO, 1), None);
        keep(&mut kept, numbered(RANGE, 0x4000_0000), None);
        keep(&mut kept, word(DOORBELL), None);
        keep(&mut kept, numbered(HOSTMEM, 1 << 31), Some(OwnedFd::from(hm_fd)));
        keep(&mut kept, numbered(HOSTMEM_GPA, 0x80_0000_0000), None);
        keep(&mut kept, numbered(HOSTMEM_GPA, 0x90_0000_0000), None);
        keep(&mut kept, numbered(SETUP, 1), None);

        let kinds =
            |kept: &Vec<(Message, Option<OwnedFd>)>| kept.iter().map(|(m, _)| kind(m)).collect::<Vec<_>>();
        assert_eq!(kinds(&kept), [CONNECTION, HELLO, RANGE, DOORBELL, HOSTMEM, HOSTMEM_GPA, SETUP]);
        assert!(kept[4].1.is_some());
        assert_eq!(kept[5].0, numbered(HOSTMEM_GPA, 0x90_0000_0000));

        // Reset clears SETUP but retains HOSTMEM (with fd) and HOSTMEM_GPA.
        keep(&mut kept, word(RESET), None);
        assert_eq!(kinds(&kept), [CONNECTION, HELLO, RANGE, DOORBELL, HOSTMEM, HOSTMEM_GPA]);
        assert!(kept[4].1.is_some());

        // Round-trip through the resume socket protocol.
        let socket_path =
            std::env::temp_dir().join(format!("gh-keep-hostmem-test-{}.keep", std::process::id()));
        let _ = std::fs::remove_file(&socket_path);
        let listener = bind_private(&socket_path).unwrap();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let (qemu_a, _qemu_b) = UnixStream::pair().unwrap();
            let (ram_a, _ram_b) = UnixStream::pair().unwrap();
            let (db_a, _db_b) = UnixStream::pair().unwrap();
            let (hm_a, _hm_b) = UnixStream::pair().unwrap();
            send(&stream, &word(CONNECTION), Some(qemu_a.as_fd_borrowed())).unwrap();
            send(&stream, &numbered(HELLO, 1), None).unwrap();
            send(&stream, &numbered(RANGE, 0x4000_0000), Some(ram_a.as_fd_borrowed())).unwrap();
            send(&stream, &word(DOORBELL), Some(db_a.as_fd_borrowed())).unwrap();
            send(&stream, &numbered(HOSTMEM, 256 << 20), Some(hm_a.as_fd_borrowed())).unwrap();
            send(&stream, &numbered(HOSTMEM_GPA, 0x80_0000_0000), None).unwrap();
            send(&stream, &word(END), None).unwrap();
        });
        let resumed = resume(&socket_path).unwrap();
        server.join().unwrap();
        let _ = std::fs::remove_file(&socket_path);

        assert_eq!(resumed.ranges.len(), 1);
        let (hm_fd, hm_bytes) = resumed.hostmem.expect("resumed hostmem");
        assert_eq!(hm_bytes, 256 << 20);
        assert!(hm_fd.as_raw_fd() >= 0);
        assert_eq!(resumed.later, vec![numbered(HOSTMEM_GPA, 0x80_0000_0000)]);
    }
}
