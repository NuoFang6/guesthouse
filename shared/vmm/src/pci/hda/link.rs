// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The sound card's way out: packets to `guesthouse-kosm-helper sound-helper`, which has the host's sound.
//! The VMM connects before its jail and never waits for the other end.

#[cfg(windows)]
#[path = "link_windows.rs"]
mod windows;

use super::SoundEnd;
use super::codec::Format;
#[cfg(windows)]
use kosm_bus_host::packet_pipe::PacketPipe;
use std::collections::VecDeque;
#[cfg(unix)]
use std::io;
#[cfg(unix)]
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
#[cfg(unix)]
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const PLAY: u8 = 1;
const RECORD: u8 = 2;
const HEADER: usize = 4;
/// A chunk of a stream in one channel becomes twice as long in two.
const LONGEST_PACKET: usize = HEADER + 2 * super::stream::CHUNK;
/// The helper lets go of the microphone when it isn't asked for half a second.
const ASK_EVERY: Duration = Duration::from_millis(100);
/// A tenth of a second of the microphone, stereo. What is older than that is left out.
const MOST_HEARD: usize = 19_200;
/// And 10 ms, which are waited for before the guest hears it, as it comes in parts of that length.
const SPARE_HEARD: usize = 1920;
/// How many packets are read at once, with the card locked, however many a helper of ill will sends. Ours has
/// no more on the way: Linux' socket holds about 50 of its parts, and Windows' pipe 34.
const MOST_PACKETS: usize = 128;

#[derive(Default)]
struct Microphone {
    asked: Option<Instant>,
    heard: VecDeque<u8>,
    is_flowing: bool,
}

impl Microphone {
    /// Takes what has arrived and keeps the newest of it. `receive` puts the next packet into the buffer and
    /// returns its size, or 0 if there is none.
    fn take(&mut self, mut receive: impl FnMut(&mut [u8]) -> usize) {
        let mut packet = [0; LONGEST_PACKET];
        for _ in 0..MOST_PACKETS {
            let size = receive(&mut packet);
            if size == 0 {
                break;
            }
            self.heard.extend(&packet[..size - size % 4]);
        }
        let late = self.heard.len().saturating_sub(MOST_HEARD);
        let late = late.next_multiple_of(4).min(self.heard.len());
        self.heard.drain(..late);
    }
}

#[cfg(unix)]
type Socket = OwnedFd;
#[cfg(windows)]
type Socket = PacketPipe;

pub struct SoundLink {
    socket: Socket,
    microphone: Mutex<Microphone>,
}

impl SoundLink {
    fn over(socket: Socket) -> Self {
        Self { socket, microphone: Mutex::default() }
    }

    /// Leaves out what was heard so far, also what is still on its way.
    fn forget(&self, microphone: &mut Microphone) {
        microphone.take(|packet| self.receive(packet));
        *microphone = Microphone::default();
    }
}

#[cfg(unix)]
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
            Ok(Self::over(socket))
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
        let to = &mut packet[HEADER..];
        let size = if format.channels == 1 {
            // The other end has two channels.
            for (sample, both) in samples.as_chunks::<2>().0.iter().zip(to.as_chunks_mut::<4>().0) {
                *both = [sample[0], sample[1], sample[0], sample[1]];
            }
            samples.len() * 2
        } else {
            to[..samples.len()].copy_from_slice(samples);
            samples.len()
        };
        self.send(&packet[..HEADER + size]);
    }

    fn begin_recording(&self) {
        self.forget(&mut self.microphone.lock().unwrap_or_else(|e| e.into_inner()));
    }

    fn record(&self, format: Format, samples: &mut [u8]) {
        let mut microphone = self.microphone.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let is_due = |asked: Instant| now.saturating_duration_since(asked) >= ASK_EVERY;
        if microphone.asked.is_none_or(is_due) {
            // After a while without recording, what is left is of then.
            if microphone.asked.is_none_or(|asked| now.saturating_duration_since(asked) > 5 * ASK_EVERY) {
                self.forget(&mut microphone);
            }
            microphone.asked = Some(now);
            self.send(&[RECORD, 0, 0, 0]);
        }
        microphone.take(|packet| self.receive(packet));
        let is_mono = format.channels == 1;
        let wanted = if is_mono { samples.len() * 2 } else { samples.len() };
        let least = if microphone.is_flowing { wanted } else { wanted + SPARE_HEARD };
        microphone.is_flowing = microphone.heard.len() >= least;
        if !microphone.is_flowing {
            return;
        }
        for sample in samples.as_chunks_mut::<2>().0 {
            sample.fill_with(|| microphone.heard.pop_front().unwrap_or(0));
            if is_mono {
                microphone.heard.drain(..2);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MONO: Format = Format { channels: 1 };
    const STEREO: Format = Format { channels: 2 };

    #[cfg(windows)]
    use super::windows::pair;

    /// A link, and the helper's end of it.
    #[cfg(unix)]
    fn pair() -> (SoundLink, SoundLink) {
        let mut ends = [0; 2];
        let kind = if cfg!(target_os = "macos") { libc::SOCK_DGRAM } else { libc::SOCK_SEQPACKET };
        // SAFETY: the call writes two descriptors into `ends`, and each is owned from here on.
        let [link, helper] = unsafe {
            assert_eq!(
                libc::socketpair(libc::AF_UNIX, kind, 0, ends.as_mut_ptr()),
                0,
                "{}",
                io::Error::last_os_error()
            );
            ends.map(|end| OwnedFd::from_raw_fd(end))
        };
        #[cfg(target_os = "macos")]
        for fd in [&link, &helper] {
            let bytes: libc::c_int = 128 * 1024;
            for option in [libc::SO_SNDBUF, libc::SO_RCVBUF] {
                // SAFETY: both descriptors and the option value are valid.
                let rc = unsafe {
                    libc::setsockopt(
                        fd.as_raw_fd(),
                        libc::SOL_SOCKET,
                        option,
                        (&raw const bytes).cast(),
                        std::mem::size_of_val(&bytes) as libc::socklen_t,
                    )
                };
                assert_eq!(rc, 0, "{}", io::Error::last_os_error());
            }
        }
        (SoundLink::over(link), SoundLink::over(helper))
    }

    fn next(end: &SoundLink) -> Vec<u8> {
        let mut packet = [0; LONGEST_PACKET];
        let size = end.receive(&mut packet);
        packet[..size].to_vec()
    }

    #[test]
    fn a_whole_chunk_arrives_and_one_channel_is_heard_on_both() {
        let (link, helper) = pair();
        let chunk: Vec<u8> = (0..super::super::stream::CHUNK).map(|at| (at % 251) as u8).collect();
        link.play(STEREO, &chunk);
        let packet = next(&helper);
        assert_eq!((packet[0], &packet[HEADER..]), (PLAY, &chunk[..]));
        link.play(MONO, &chunk);
        let packet = next(&helper);
        assert_eq!(packet.len(), LONGEST_PACKET);
        for (sample, both) in chunk.as_chunks::<2>().0.iter().zip(packet[HEADER..].as_chunks::<4>().0) {
            assert_eq!((both[..2].as_array(), both[2..].as_array()), (Some(sample), Some(sample)));
        }
    }

    #[test]
    fn a_helper_that_takes_nothing_or_has_gone_holds_nobody_up() {
        let (link, helper) = pair();
        for _ in 0..1000 {
            link.play(STEREO, &[1; 4096]);
        }
        drop(helper);
        link.play(STEREO, &[1; 4096]);
        let mut samples = [0; 960];
        link.record(STEREO, &mut samples);
        assert_eq!(samples, [0; 960]);
    }

    #[test]
    fn the_microphone_is_asked_for_now_and_then_and_only_while_the_guest_records() {
        let (link, helper) = pair();
        assert!(next(&helper).is_empty());
        let mut samples = [0; 960];
        let started = Instant::now();
        while started.elapsed() < ASK_EVERY * 5 / 2 {
            link.record(STEREO, &mut samples);
        }
        let asked: Vec<_> =
            std::iter::repeat_with(|| next(&helper)).take_while(|got| !got.is_empty()).collect();
        assert_eq!(asked, vec![vec![RECORD, 0, 0, 0]; 3]);
    }

    #[test]
    fn a_helper_that_sends_without_end_is_not_read_without_end() {
        let (mut microphone, mut sent) = (Microphone::default(), 0);
        microphone.take(|packet| {
            sent += 1;
            assert!(sent <= 1000, "it goes on and on");
            packet.fill(1);
            packet.len()
        });
        assert_eq!((sent, microphone.heard.len()), (MOST_PACKETS, MOST_HEARD));
    }

    #[test]
    fn a_new_recording_has_nothing_from_before_it() {
        let (link, helper) = pair();
        let mut samples = [0; 960];
        let mut hears = |old: u8, new: u8, begins: bool| {
            for _ in 0..10 {
                helper.send(&[old; 1920]);
            }
            if begins {
                link.begin_recording();
            }
            samples.fill(0);
            link.record(STEREO, &mut samples);
            for _ in 0..2 {
                helper.send(&[new; 1920]);
            }
            link.record(STEREO, &mut samples);
            samples
        };
        // The very first, also where nobody says that it begins.
        assert_eq!(hears(9, 1, false), [1; 960]);
        // The guest, or the next one, starts again before the helper has closed the microphone.
        assert_eq!(hears(9, 2, true), [2; 960]);
        assert_eq!(hears(3, 3, false), [3; 960], "and this one just goes on");
    }

    #[test]
    fn the_guest_gets_whole_parts_of_the_newest_that_was_heard() {
        let (link, helper) = pair();
        let mut samples = [0; 960];
        link.record(STEREO, &mut samples);
        // Not enough for the whole part and a little more: all of it stays silent, and what there is waits.
        helper.send(&[7; 960]);
        link.record(STEREO, &mut samples);
        assert_eq!(samples, [0; 960]);
        helper.send(&[1, 2, 3, 4].repeat(480));
        link.record(STEREO, &mut samples);
        assert_eq!(samples, [7; 960]);
        // One channel is the first of the two.
        let mut mono = [0; 960];
        link.record(MONO, &mut mono);
        assert_eq!(mono[..], [1, 2].repeat(480));
        mono.fill(0);
        link.record(MONO, &mut mono);
        assert_eq!(mono, [0; 960], "nothing is left");
        // Three tenths of a second at once: the last tenth is kept.
        for tenth in 1..=3 {
            for _ in 0..10 {
                helper.send(&[tenth; 1920]);
            }
        }
        link.record(STEREO, &mut samples);
        assert_eq!(samples, [3; 960]);
    }
}
