//! The mirror's socket end to end, with this test playing QEMU, the viewer and the mirror over real
//! sockets, and the pretend RM playing the card. This proves who gets which frame and that nobody
//! waits on the mirror. It proves nothing about a real card or how long anything takes.

#![cfg(target_os = "linux")]

use guesthouse_backend::Backend;
use guesthouse_backend_nvidia::NvidiaBackend;
use guesthouse_backend_nvidia::fake_guest::{
    copy_to_staging, create_surfaces, fake_backend, lock_surface, set_io_space, surface_handles,
};
use guesthouse_backend_nvidia::rm::fake::{Call, FakeRm};
use guesthouse_backend_standin::SparseMemory;
use guesthouse_core::{Config, MemoryLimits, Session};
use guesthouse_daemon::router::{Channel, Router};
use guesthouse_daemon::server::Server;
use guesthouse_frame_socket::{
    Format, Frame, FrameSocket, Hello, MIRROR_SOCKET_NAME, Message, Packet, Release, Ring, SOCKET_NAME,
};
use guesthouse_messages::Status;
use guesthouse_transport::{FrameFlags, FrameHeader, FrameKind, HEADER_SIZE as FRAME_HEADER_SIZE};
use std::fs::{self, File};
use std::io::{ErrorKind, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::fs::{FileExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;
use std::{env, process};

const WINDOW: u64 = 1 << 40;
const WINDOW_END: u64 = WINDOW + (1 << 30);
const WIDTH: u32 = 100;
const HEIGHT: u32 = 40;
/// The viewer's five, and the one the mirror may hold.
const MIRRORED_SLOTS: u32 = 6;
const STEP: Option<Duration> = Some(Duration::from_millis(2));
/// Far more turns of the loop than anything here needs, so a failure ends instead of hanging.
const MOST_STEPS: usize = 500;
const WANTS_COMPLETION: FrameFlags = FrameFlags(1);
const XRGB8888: Format = Format { fourcc: u32::from_le_bytes(*b"XR24"), modifier: 0 };
const SUCCESS: [u8; 4] = Status::SUCCESS.0.to_le_bytes();
const OWNER_ONLY: u32 = 0o600;

type TestServer = Server<NvidiaBackend<FakeRm>, SparseMemory>;

static NEXT_FOLDER: AtomicU32 = AtomicU32::new(0);

/// A daemon serving a mirror, with a guest that has a screen, in a run folder of its own.
struct Rig {
    folder: PathBuf,
    server: TestServer,
    qemu: UnixStream,
    surfaces: (u32, u32),
    transaction: u64,
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.folder);
    }
}

fn new_server(folder: &Path) -> TestServer {
    let mut rm = FakeRm::new();
    rm.engine.running = true;
    let backend = fake_backend(rm);
    let limits = MemoryLimits::new(backend.facts(), None, 16 << 30);
    let mut config = Config::new(limits);
    config.frame_wait = Duration::ZERO;
    let session = Session::new(backend, SparseMemory::new(WINDOW_END), config);
    Server::bind(folder, Router::new(session)).unwrap()
}

fn new_folder() -> PathBuf {
    let serial = NEXT_FOLDER.fetch_add(1, Ordering::Relaxed);
    env::temp_dir().join(format!("guesthouse-mirror-{}-{serial}", process::id()))
}

impl Rig {
    fn new() -> Self {
        let folder = new_folder();
        let mut server = new_server(&folder);
        server.serve_mirror().unwrap();
        let qemu = UnixStream::connect(folder.join(Channel::Vgpu.socket_name())).unwrap();
        server.step(STEP).unwrap();
        qemu.set_nonblocking(true).unwrap();
        let mut rig = Self { folder, server, qemu, surfaces: (0, 0), transaction: 0 };
        rig.call(&set_io_space(WINDOW));
        rig.surfaces = surface_handles(&rig.call(&create_surfaces(WIDTH, HEIGHT)));
        rig.call(&lock_surface(rig.surfaces.1));
        rig
    }

    fn step(&mut self) {
        self.server.step(STEP).unwrap();
    }

    fn call(&mut self, payload: &[u8]) -> Vec<u8> {
        self.transaction += 1;
        let header = FrameHeader {
            payload_len: payload.len() as u32,
            kind: FrameKind::Inband,
            flags: WANTS_COMPLETION,
            transaction: self.transaction,
        };
        self.qemu.write_all(&header.encode()).unwrap();
        self.qemu.write_all(payload).unwrap();
        for _ in 0..MOST_STEPS {
            self.step();
            let mut header = [0; FRAME_HEADER_SIZE];
            match self.qemu.read_exact(&mut header) {
                Ok(()) => {}
                Err(error) if error.kind() == ErrorKind::WouldBlock => continue,
                Err(error) => panic!("{error}"),
            }
            let mut reply = vec![0; FrameHeader::parse(&header).payload_len as usize];
            self.qemu.read_exact(&mut reply).unwrap();
            return reply;
        }
        panic!("the guest got no reply");
    }

    /// One frame from the guest, which must always get its answer.
    fn present(&mut self) {
        let (image, staging) = self.surfaces;
        assert_eq!(self.call(&copy_to_staging(image, staging, WIDTH, HEIGHT)), SUCCESS);
    }

    /// The ring buffers exported and not yet freed.
    fn live_exports(&mut self) -> usize {
        let calls = &self.server.router_mut().session_mut().backend_mut().device_mut().rm.calls;
        let exported = calls.iter().filter_map(|call| match call {
            Call::ExportDmabuf { memory, .. } => Some(*memory),
            _ => None,
        });
        let freed = |memory: &u32| {
            calls.iter().any(|call| matches!(call, Call::Free { handle, .. } if handle == memory))
        };
        exported.filter(|memory| !freed(memory)).count()
    }

    /// Connects to `socket` and says hello.
    fn greet(&mut self, socket: &str) -> Peer {
        self.greet_with_memory(socket, false)
    }

    fn greet_with_memory(&mut self, socket: &str, wants_memory: bool) -> Peer {
        let socket = FrameSocket::connect(&self.folder.join(socket)).unwrap();
        socket.set_nonblocking(true).unwrap();
        let hello = Hello { formats: vec![XRGB8888], refresh_millihertz: 60_000, peak_nits: 0, wants_memory };
        socket.send(&Message::Hello(hello), &[]).unwrap();
        self.step();
        Peer {
            socket,
            ring: Ring { generation: 0, slots: 0, size: 0 },
            buffers: Vec::new(),
            frames: Vec::new(),
        }
    }

    /// Turns the loop until `peer` has had what it waits for.
    fn until(&mut self, peer: &mut Peer, done: impl Fn(&Peer) -> bool) {
        for _ in 0..MOST_STEPS {
            self.step();
            peer.read();
            if done(peer) {
                return;
            }
        }
        panic!("it never came");
    }
}

struct Peer {
    socket: FrameSocket,
    ring: Ring,
    buffers: Vec<File>,
    frames: Vec<Frame>,
}

impl Peer {
    /// Takes in whatever has come.
    fn read(&mut self) {
        while let Some(packet) = self.socket.receive().unwrap() {
            match packet {
                Packet { message: Message::Ring(ring), fds } => {
                    self.ring = ring;
                    self.buffers = fds.into_iter().map(OwnedFd::into).collect();
                }
                Packet { message: Message::Frame(frame), .. } => self.frames.push(frame),
                other => panic!("unexpected {other:?}"),
            }
        }
    }

    fn newest(&self) -> Frame {
        *self.frames.last().expect("a frame")
    }

    fn pixels(&self, frame: &Frame) -> Vec<u8> {
        assert_eq!(frame.generation, self.ring.generation);
        assert!(frame.descriptor.fits(self.ring.size));
        let mut pixels = vec![0; (frame.descriptor.stride * frame.descriptor.height) as usize];
        self.buffers[frame.slot as usize].read_exact_at(&mut pixels, frame.descriptor.offset).unwrap();
        pixels
    }

    fn release(&self, frame: &Frame) {
        let release = Release { generation: frame.generation, slot: frame.slot };
        self.socket.send(&Message::Release(release), &[]).unwrap();
    }
}

#[test]
fn the_mirror_sees_what_the_viewer_sees_through_buffers_of_its_own() {
    let mut rig = Rig::new();
    rig.present();
    let mut viewer = rig.greet(SOCKET_NAME);
    rig.until(&mut viewer, |viewer| !viewer.frames.is_empty());
    let mut mirror = rig.greet(MIRROR_SOCKET_NAME);
    rig.until(&mut mirror, |mirror| !mirror.frames.is_empty());
    viewer.read();
    assert_eq!(mirror.ring, viewer.ring, "the viewer's ring was made again for both");
    assert_eq!(mirror.ring.slots, MIRRORED_SLOTS);
    for _ in 0..3 {
        let (shown, mirrored) = (viewer.newest(), mirror.newest());
        mirror.release(&mirrored);
        rig.present();
        rig.until(&mut mirror, |mirror| mirror.newest().sequence > mirrored.sequence);
        rig.until(&mut viewer, |viewer| viewer.newest().sequence > shown.sequence);
        viewer.release(&shown);
        let (shown, mirrored) = (viewer.newest(), mirror.newest());
        assert_eq!((shown.slot, shown.sequence), (mirrored.slot, mirrored.sequence));
        assert_eq!(viewer.pixels(&shown), mirror.pixels(&mirrored), "the same memory");
    }
}

#[test]
fn a_mirror_that_stops_reading_never_holds_the_viewer_or_the_guest_up() {
    let mut rig = Rig::new();
    rig.present();
    let mut viewer = rig.greet(SOCKET_NAME);
    let _mirror = rig.greet(MIRROR_SOCKET_NAME);
    rig.until(&mut viewer, |viewer| !viewer.frames.is_empty());
    for _ in 0..200 {
        let shown = viewer.newest();
        rig.present();
        rig.until(&mut viewer, |viewer| viewer.newest().sequence > shown.sequence);
        viewer.release(&shown);
    }
    let counts = rig.server.router().session().frame_counts();
    assert_eq!(counts.skipped, 0);
    assert_eq!(counts.mirrored, 1, "it holds the one it was sent");
}

#[test]
fn a_mirror_alone_gets_the_screen_and_takes_its_memory_with_it() {
    let mut rig = Rig::new();
    rig.present();
    let mut mirror = rig.greet(MIRROR_SOCKET_NAME);
    rig.until(&mut mirror, |mirror| !mirror.frames.is_empty());
    assert_eq!(mirror.ring.slots, MIRRORED_SLOTS);
    let first = mirror.newest();
    assert!(mirror.pixels(&first).iter().any(|byte| *byte != 0), "a picture");
    mirror.release(&first);
    rig.present();
    rig.until(&mut mirror, |mirror| mirror.frames.len() == 2);
    drop(mirror);
    rig.step();
    rig.present();
    assert_eq!(rig.server.router().session().frame_counts().mirrored, 2);
    assert_eq!(rig.live_exports(), 0, "nobody watches, so the ring has gone");
}

#[test]
fn a_mirror_talking_nonsense_is_dropped_and_the_viewer_keeps_its_frames() {
    let mut rig = Rig::new();
    rig.present();
    let mut viewer = rig.greet(SOCKET_NAME);
    rig.until(&mut viewer, |viewer| !viewer.frames.is_empty());
    let mirror = rig.greet(MIRROR_SOCKET_NAME);
    mirror.socket.send(&Message::Ring(Ring { generation: 1, slots: 1, size: 1 }), &[]).unwrap();
    let ended = (0..MOST_STEPS).find_map(|_| {
        rig.step();
        match mirror.socket.receive() {
            Ok(_) => None,
            Err(error) => Some(error.kind()),
        }
    });
    assert_eq!(ended, Some(ErrorKind::UnexpectedEof));
    let shown = viewer.newest();
    rig.present();
    rig.until(&mut viewer, |viewer| viewer.newest().sequence > shown.sequence);
}

#[test]
fn the_mirrors_socket_is_its_owners_alone_and_only_there_when_asked_for() {
    let rig = Rig::new();
    let mode = fs::metadata(rig.folder.join(MIRROR_SOCKET_NAME)).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, OWNER_ONLY);

    let folder = new_folder();
    let _server = new_server(&folder);
    assert!(folder.join(SOCKET_NAME).exists());
    assert!(!folder.join(MIRROR_SOCKET_NAME).exists());
    let _ = fs::remove_dir_all(folder);
}

#[test]
fn host_memory_mirrors_disconnect_in_both_orders_and_a_gpu_mirror_can_follow() {
    for mirror_first in [false, true] {
        let mut rig = Rig::new();
        rig.present();
        let mut early = mirror_first.then(|| rig.greet_with_memory(MIRROR_SOCKET_NAME, true));
        if let Some(mirror) = early.as_mut() {
            rig.until(mirror, |peer| !peer.frames.is_empty());
        }
        let mut viewer = rig.greet(SOCKET_NAME);
        rig.until(&mut viewer, |peer| !peer.frames.is_empty());
        let generation = viewer.ring.generation;
        let shown = viewer.newest();
        let mirror = early.unwrap_or_else(|| rig.greet_with_memory(MIRROR_SOCKET_NAME, true));
        let end = (0..MOST_STEPS).find_map(|_| {
            rig.step();
            mirror.socket.receive().err().map(|err| err.kind())
        });
        assert_eq!(end, Some(ErrorKind::UnexpectedEof));
        assert!(rig.live_exports() > 0);
        viewer.release(&shown);
        rig.present();
        rig.until(&mut viewer, |peer| peer.newest().sequence > shown.sequence);
        assert_eq!(viewer.ring.generation, generation);
        let mut next = rig.greet(MIRROR_SOCKET_NAME);
        rig.until(&mut next, |peer| !peer.frames.is_empty());
        viewer.read();
        assert_eq!(viewer.ring, next.ring);
        assert_eq!(viewer.pixels(&viewer.newest()), next.pixels(&next.newest()));
    }
}
