// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The sound card's way out: packets to `guesthouse-kosm-helper sound-helper`, which has the host's sound.
//! The VMM connects before its jail and never waits for the other end.

use super::SoundEnd;
use super::codec::Format;
use std::collections::VecDeque;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const PLAY: u8 = 1;
const RECORD: u8 = 2;
const HEADER: usize = 4;
const LONGEST_PACKET: usize = 8192;
/// The helper lets go of the microphone when it isn't asked for half a second.
const ASK_EVERY: Duration = Duration::from_millis(100);
/// A tenth of a second of the microphone, stereo. What is older than that is left out.
const MOST_HEARD: usize = 19_200;

#[derive(Default)]
struct Microphone {
    asked: Option<Instant>,
    heard: VecDeque<u8>,
}

pub struct SoundLink {
    socket: OwnedFd,
    microphone: Mutex<Microphone>,
}

impl SoundLink {
    pub fn connect(path: &Path) -> io::Result<Self> {
        // SAFETY: an address of zeroes is a valid one of no family, and it is filled in below.
        let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
        address.sun_family = libc::AF_UNIX as libc::sa_family_t;
        let name = path.as_os_str().as_bytes();
        if name.len() >= address.sun_path.len() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "the socket's path is too long"));
        }
        for (to, from) in address.sun_path.iter_mut().zip(name) {
            *to = *from as libc::c_char;
        }
        // SAFETY: plain calls on a descriptor that is owned from here on, with an address of the size given.
        unsafe {
            let fd = libc::socket(libc::AF_UNIX, libc::SOCK_SEQPACKET, 0);
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            let socket = OwnedFd::from_raw_fd(fd);
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            let size = size_of_val(&address) as libc::socklen_t;
            if libc::connect(fd, (&raw const address).cast(), size) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Self { socket, microphone: Mutex::default() })
        }
    }

    /// What the helper has no room for is lost, as the guest's clock goes on.
    fn send(&self, packet: &[u8]) {
        // SAFETY: the packet's own length is given.
        unsafe {
            libc::send(
                self.socket.as_raw_fd(),
                packet.as_ptr().cast(),
                packet.len(),
                libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
            );
        }
    }

    fn receive(&self, packet: &mut [u8]) -> usize {
        // SAFETY: the packet's own length bounds what is written to it.
        let size = unsafe {
            libc::recv(self.socket.as_raw_fd(), packet.as_mut_ptr().cast(), packet.len(), libc::MSG_DONTWAIT)
        };
        usize::try_from(size).unwrap_or(0)
    }
}

impl SoundEnd for SoundLink {
    fn play(&self, format: Format, samples: &[u8]) {
        let mut packet = [0; LONGEST_PACKET];
        packet[0] = PLAY;
        // The other end has two channels, and a chunk is at most half a packet.
        let mut size = HEADER;
        for sample in samples.chunks_exact(2) {
            for _ in 0..if format.channels == 1 { 2 } else { 1 } {
                if let Some(to) = packet.get_mut(size..size + 2) {
                    to.copy_from_slice(sample);
                    size += 2;
                }
            }
        }
        self.send(&packet[..size]);
    }

    fn record(&self, format: Format, samples: &mut [u8]) {
        let mut microphone = self.microphone.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let is_due = |asked: Instant| now.saturating_duration_since(asked) >= ASK_EVERY;
        if microphone.asked.is_none_or(is_due) {
            // After a while without recording, what is left is of then.
            if microphone.asked.is_none_or(|asked| now.saturating_duration_since(asked) > 5 * ASK_EVERY) {
                microphone.heard.clear();
            }
            microphone.asked = Some(now);
            self.send(&[RECORD, 0, 0, 0]);
        }
        let mut packet = [0; LONGEST_PACKET];
        loop {
            let size = self.receive(&mut packet);
            if size == 0 {
                break;
            }
            microphone.heard.extend(&packet[..size - size % 4]);
        }
        let late = microphone.heard.len().saturating_sub(MOST_HEARD);
        let late = late.next_multiple_of(4).min(microphone.heard.len());
        microphone.heard.drain(..late);
        let is_mono = format.channels == 1;
        let wanted = if is_mono { samples.len() * 2 } else { samples.len() };
        if microphone.heard.len() < wanted {
            return;
        }
        for sample in samples.chunks_exact_mut(2) {
            sample.fill_with(|| microphone.heard.pop_front().unwrap_or(0));
            if is_mono {
                microphone.heard.drain(..2);
            }
        }
    }
}
