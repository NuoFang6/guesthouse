//! The loop's sleep on the descriptor a backend offers, with a stand-in for the card and this test
//! raising the event.

#![cfg(target_os = "linux")]

use guesthouse_backend::Backend;
use guesthouse_backend_standin::{SparseMemory, StandIn};
use guesthouse_core::{Config, MemoryLimits, Session};
use guesthouse_daemon::router::{Channel, Router};
use guesthouse_daemon::server::Server;
use guesthouse_messages::wire::{set_u32, set_u64, u32_at, u64_at};
use guesthouse_messages::{Command, HEADER_SIZE};
use guesthouse_transport::{FrameHeader, HEADER_SIZE as FRAME_HEADER_SIZE};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};
use std::{env, process};

const WINDOW: u64 = 1 << 40;
const WINDOW_END: u64 = WINDOW + (1 << 30);
/// Far longer than anything here takes, so a step that sleeps it out is a failure.
const LONG: Duration = Duration::from_secs(20);
/// How soon a wake has to be seen, with room for a busy PC.
const SOON: Duration = Duration::from_secs(1);
const NO_WAIT: Option<Duration> = Some(Duration::ZERO);
/// How long broken descriptors are watched for, and the most turns of the loop that is worth.
const WATCHED_FOR: Duration = Duration::from_millis(100);
const MOST_TURNS: u32 = 150;
/// How much later than a watch ends the event that ends its last turn comes.
const MARGIN: Duration = Duration::from_millis(20);
/// A number no descriptor in this process has.
const NOT_OPEN: RawFd = 1 << 20;

type TestServer = Server<StandIn, SparseMemory>;

struct Rig {
    folder: PathBuf,
    server: TestServer,
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.folder);
    }
}

impl Rig {
    fn new(name: &str) -> Self {
        let folder = env::temp_dir().join(format!("guesthouse-card-wake-{name}-{}", process::id()));
        let mut backend = StandIn::new();
        backend.run_work = true;
        let limits = MemoryLimits::new(backend.facts(), None, 16 << 30);
        let session = Session::new(backend, SparseMemory::new(WINDOW_END), Config::new(limits));
        let mut rig = Self { server: Server::bind(&folder, Router::new(session)).unwrap(), folder };
        let mut io_space = message(Command::SetIoSpace, HEADER_SIZE + 16);
        set_u64(&mut io_space, HEADER_SIZE, WINDOW);
        set_u64(&mut io_space, HEADER_SIZE + 8, 8 << 30);
        rig.send(&io_space);
        rig
    }

    fn send(&mut self, request: &[u8]) -> Vec<u8> {
        let mut reply = Vec::new();
        let _ = self.server.router_mut().session_mut().handle_message(request, None, &mut reply);
        reply
    }

    fn backend(&mut self) -> &mut StandIn {
        self.server.router_mut().session_mut().backend_mut()
    }

    /// Has the backend offer an eventfd, which it empties when woken. Returns what raises it.
    fn offer(&mut self) -> File {
        let event = eventfd();
        self.backend().wake_descriptor = Some(event.as_raw_fd());
        let raise = event.try_clone().unwrap();
        self.backend().wake_source = Some(event);
        raise
    }

    /// One step that may sleep for long. Returns how long it took.
    fn step(&mut self) -> Duration {
        let start = Instant::now();
        self.server.step(Some(LONG)).unwrap();
        start.elapsed()
    }

    /// Turns the loop as the daemon does for a while. Returns how many turns it took. A turn may
    /// sleep with no end, so one that nothing woke is ended by a connection and is a failure.
    fn turns_in(&mut self, time: Duration) -> u32 {
        let start = Instant::now();
        let backstop = self.folder.join(Channel::Global.socket_name());
        thread::spawn(move || {
            thread::sleep(time + SOON);
            UnixStream::connect(backstop)
        });
        let mut turns = 0;
        while start.elapsed() < time {
            self.server.turn(Instant::now()).unwrap();
            turns += 1;
        }
        assert!(start.elapsed() < time + SOON, "nothing woke the loop for {:?}", start.elapsed());
        turns
    }
}

fn message(command: Command, size: usize) -> Vec<u8> {
    let mut bytes = vec![0; size];
    set_u32(&mut bytes, 8, 0x40);
    set_u32(&mut bytes, 16, command.to_wire());
    bytes
}

fn eventfd() -> File {
    // SAFETY: eventfd takes no pointer, and returns a fresh descriptor or -1.
    let raw = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
    assert!(raw >= 0, "{}", io::Error::last_os_error());
    // SAFETY: the descriptor is fresh and owned by nothing else.
    unsafe { OwnedFd::from_raw_fd(raw) }.into()
}

fn raise(mut event: &File) {
    event.write_all(&1u64.to_ne_bytes()).unwrap();
}

/// Raises `event` after a while, on a thread of its own, and says when.
fn raise_after(event: &File, time: Duration) -> thread::JoinHandle<Instant> {
    let event = event.try_clone().unwrap();
    thread::spawn(move || {
        thread::sleep(time);
        let raised = Instant::now();
        raise(&event);
        raised
    })
}

#[test]
fn a_long_sleep_ends_when_the_card_wakes_it_and_the_backend_is_told_once() {
    let mut rig = Rig::new("sleep");
    let event = rig.offer();
    let raised = raise_after(&event, Duration::from_millis(20));
    rig.step();
    let raised = raised.join().unwrap();
    assert!(raised.elapsed() < SOON, "seen after {:?}", raised.elapsed());
    assert_eq!(rig.backend().wakes, 1);
    rig.server.step(NO_WAIT).unwrap();
    assert_eq!(rig.backend().wakes, 1, "the backend took the event, so nothing is left to see");
}

#[test]
fn work_only_a_wake_finishes_is_answered_in_the_same_step() {
    const EVENT: u64 = 0xE;
    let mut rig = Rig::new("answered");
    let mut global = UnixStream::connect(rig.folder.join(Channel::Global.socket_name())).unwrap();
    rig.step();
    let context = rig.send(&message(Command::CreateContext, 0x34));
    let mut queue = message(Command::CreateHardwareQueue, 0x48);
    set_u32(&mut queue, 0x38, u32_at(&context, 0x18).unwrap());
    set_u32(&mut queue, 0x40, 4);
    let queue = rig.send(&queue);
    let (progress, fence) = (u32_at(&queue, 0x20).unwrap(), u64_at(&queue, 0x28).unwrap());
    let mut wait = message(Command::WaitOnCpu, 0x38);
    set_u32(&mut wait, 0x1C, 1);
    set_u64(&mut wait, 0x28, EVENT);
    wait.extend_from_slice(&progress.to_le_bytes());
    wait.extend_from_slice(&1u64.to_le_bytes());
    rig.send(&wait);

    let event = rig.offer();
    rig.backend().finished_when_woken.push((fence, 1));
    rig.server.step(NO_WAIT).unwrap();
    global.set_nonblocking(true).unwrap();
    let mut header = [0; FRAME_HEADER_SIZE];
    assert!(global.read_exact(&mut header).is_err(), "the guest still waits");
    raise(&event);
    assert!(rig.step() < SOON);
    global.read_exact(&mut header).unwrap();
    let mut notice = vec![0; FrameHeader::parse(&header).payload_len as usize];
    global.read_exact(&mut notice).unwrap();
    assert_eq!(u64_at(&notice, 24), Ok(EVENT));
}

#[test]
fn a_descriptor_offered_late_changed_or_taken_back_is_followed() {
    let mut rig = Rig::new("follows");
    rig.server.step(NO_WAIT).unwrap();
    rig.server.step(NO_WAIT).unwrap();
    let first = rig.offer();
    raise(&first);
    assert!(rig.step() < SOON);
    assert_eq!(rig.backend().wakes, 1);

    let second = rig.offer();
    raise(&first);
    rig.server.step(NO_WAIT).unwrap();
    assert_eq!(rig.backend().wakes, 1, "the first is nobody's now");
    raise(&second);
    assert!(rig.step() < SOON);
    assert_eq!(rig.backend().wakes, 2);

    rig.backend().wake_descriptor = None;
    raise(&second);
    rig.server.step(NO_WAIT).unwrap();
    assert_eq!(rig.backend().wakes, 2, "and now neither is");
}

#[test]
fn with_nothing_offered_a_step_sleeps_its_whole_time() {
    const TIME: Duration = Duration::from_millis(50);
    let mut rig = Rig::new("nothing");
    let start = Instant::now();
    rig.server.step(Some(TIME)).unwrap();
    assert!(start.elapsed() >= TIME, "it slept {:?}", start.elapsed());
    assert_eq!(rig.backend().wakes, 0);
}

#[test]
fn a_broken_descriptor_never_makes_the_loop_spin_and_the_work_is_still_looked_at() {
    let (reader, writer) = io::pipe().unwrap();
    drop(writer);
    for (name, descriptor) in [("pipe", reader.as_raw_fd()), ("closed", NOT_OPEN)] {
        let mut rig = Rig::new(name);
        rig.backend().wake_descriptor = Some(descriptor);
        let turns = rig.turns_in(WATCHED_FOR);
        assert!(turns <= MOST_TURNS, "{name}: {turns} turns");
        let wakes = rig.backend().wakes;
        assert!(wakes > 1 && wakes <= turns, "{name}: looked {wakes} times in {turns} turns");

        let event = rig.offer();
        rig.server.step(NO_WAIT).unwrap();
        let before = rig.backend().wakes;
        rig.server.step(NO_WAIT).unwrap();
        assert_eq!(rig.backend().wakes, before, "{name}: a new one ends the looking");
        raise(&event);
        assert!(rig.step() < SOON);
        assert_eq!(rig.backend().wakes, before + 1, "{name}: and is listened to");
    }
}

#[test]
fn a_paused_machine_sleeps_on_whatever_its_descriptor_is() {
    let sleeps = Duration::from_millis(60);
    let mut rig = Rig::new("paused");
    let event = rig.offer();
    rig.server.step(NO_WAIT).unwrap();
    rig.server.router_mut().session_mut().pause(Instant::now());
    let raised = raise_after(&event, sleeps + MARGIN);
    let turns = rig.turns_in(sleeps);
    raised.join().unwrap();
    assert!(turns <= 2, "{turns} turns while paused");

    let folder = rig.folder.join(Channel::Vgpu.socket_name());
    rig.backend().wake_descriptor = Some(NOT_OPEN);
    rig.server.step(NO_WAIT).unwrap();
    let qemu = thread::spawn(move || {
        thread::sleep(sleeps + MARGIN);
        UnixStream::connect(folder).unwrap()
    });
    let turns = rig.turns_in(sleeps);
    let _qemu = qemu.join().unwrap();
    assert!(turns <= 2, "{turns} turns while paused with a broken descriptor");
}

#[test]
fn a_wake_is_not_the_guest_speaking() {
    // The note on the guest's video memory falls due within a second of the guest speaking.
    let past_the_note = Duration::from_millis(1200);
    let mut rig = Rig::new("quiet");
    let event = rig.offer();
    raise(&event);
    rig.step();
    let raised = raise_after(&event, past_the_note + MARGIN);
    assert_eq!(rig.turns_in(past_the_note), 1);
    raised.join().unwrap();
    assert_eq!(rig.backend().wakes, 2, "the loop slept until the next wake, with no note to tell");
}
