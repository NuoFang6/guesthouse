// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The device with a driver that is this test, and no hypervisor.

use std::time::{Duration, Instant};

use super::*;
use crate::devices::fw_cfg::FwCfg;
use crate::devices::ramfb::RamFbFrameSink;
use crate::devices::vmbus::proto::le32;
use crate::devices::vmbus::{InMemoryVmbusChannel, VmbusPacket};
use crate::mem::FakeStage2Mapper;

const GIB: u64 = 1 << 30;
const WINDOW: Range<u64> = 512 * GIB..513 * GIB;
/// The part below 4 GiB has room for no more than the video memory.
const LOW: Range<u64> = 0xf000_0000..0xf800_0000;
const PATIENCE: Duration = Duration::from_secs(30);

#[derive(Default)]
struct Sink(Mutex<Vec<Pointer>>);

impl RamFbFrameSink for Sink {
    fn publish_frame(&self, _: u32, _: u32, _: u32, _: u32, _: &[u8]) {}

    fn publish_in_place(&self, _: &GuestMemory, _: &RamFbConfig) -> Option<bool> {
        Some(true)
    }

    fn pointer(&self, pointer: Pointer) {
        self.0.lock().unwrap().push(pointer);
    }
}

struct Machine {
    video: Arc<HvVideo>,
    screen: Arc<RamFb>,
    sink: Arc<Sink>,
    mapper: Arc<FakeStage2Mapper>,
}

impl Machine {
    fn new() -> Self {
        let ram = Arc::new(GuestMemory::new_shm(0, 1 << 20).unwrap());
        let sink = Arc::new(Sink::default());
        let screen =
            RamFb::install(&FwCfg::new(1, Arc::clone(&ram)), Arc::clone(&ram), Arc::clone(&sink) as _);
        let mapper = Arc::new(FakeStage2Mapper::new());
        let video =
            HvVideo::new(Arc::clone(&screen), &ram, Arc::clone(&mapper) as _, vec![LOW, WINDOW]).unwrap();
        video.start_worker().unwrap();
        Self { video, screen, sink, mapper }
    }

    /// Where the guest has the video memory.
    fn places(&self) -> Vec<(u64, usize)> {
        self.mapper.mappings().iter().map(|&(_, at, size, _)| (at, size)).collect()
    }

    /// The size and the row's length of what is shown.
    fn shown(&self) -> Option<(u32, u32, u32)> {
        self.screen.current_config().map(|cfg| (cfg.width, cfg.height, cfg.stride))
    }
}

struct Driver<'a>(&'a Machine, Arc<InMemoryVmbusChannel>);

impl<'a> Driver<'a> {
    fn open(machine: &'a Machine, room: usize) -> Self {
        let channel = InMemoryVmbusChannel::new(1, room);
        machine.video.on_open(channel.handle(), &[0; 120]).unwrap();
        Self(machine, channel)
    }

    /// One that has agreed on a version.
    fn ready(machine: &'a Machine) -> Self {
        let driver = Self::open(machine, 1 << 16);
        driver.say(1, &[3, 0, 5, 0]);
        assert_eq!(driver.hear(), (2, vec![3, 0, 5, 0, 2, 1]));
        driver
    }

    fn say(&self, kind: u32, body: &[u8]) {
        let mut payload = Vec::new();
        for number in [1, 8 + body.len() as u32, kind, 8 + body.len() as u32] {
            payload.extend(number.to_le_bytes());
        }
        payload.extend(body);
        payload.resize(payload.len().next_multiple_of(8), 0xee);
        self.push(payload);
    }

    fn push(&self, payload: Vec<u8>) {
        let kind = VmbusPacketKind::Inband;
        self.1.push_from_guest(VmbusPacket { kind, flags: 0, transaction_id: 0, ranges: vec![], payload });
        self.0.video.on_notify(&self.1.handle());
    }

    /// The next message, by its kind and its body.
    fn hear(&self) -> (u32, Vec<u8>) {
        let started = Instant::now();
        loop {
            if let Some(packet) = self.1.pop_to_guest() {
                let payload = packet.payload;
                assert_eq!((le32(&payload, 0), le32(&payload, 4) as usize), (1, payload.len() - 8));
                return (le32(&payload, 8), payload[16..].to_vec());
            }
            assert!(started.elapsed() < PATIENCE, "there is no answer");
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Everything that was said before has been read, as this has its answer, and none of it had one.
    fn heard_nothing_else(&self) {
        self.say(11, &[]);
        assert_eq!(self.hear().0, 12);
    }

    fn put_memory(&self, at: u64) {
        self.say(3, &memory_at(at));
    }

    fn show(&self, width: u32, height: u32) {
        self.say(5, &situation(0, 32, width, height, width * 4));
        assert_eq!(self.hear(), (6, vec![7; 8]));
    }
}

fn memory_at(at: u64) -> Vec<u8> {
    [&at.to_le_bytes()[..], &[1], &at.to_le_bytes()].concat()
}

fn situation(offset: u32, depth: u8, width: u32, height: u32, pitch: u32) -> Vec<u8> {
    let mut body = vec![7; 8];
    body.extend([1, 1]);
    body.extend(offset.to_le_bytes());
    body.push(depth);
    for number in [width, height, pitch] {
        body.extend(number.to_le_bytes());
    }
    body
}

fn wait_until(what: &str, is_so: impl Fn() -> bool) {
    let started = Instant::now();
    while !is_so() {
        assert!(started.elapsed() < PATIENCE, "{what}");
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn a_guest_puts_the_memory_where_it_likes_and_changes_its_size() {
    let machine = Machine::new();
    let driver = Driver::ready(&machine);
    let at = WINDOW.start + (3 << 20);
    driver.put_memory(at);
    assert_eq!(driver.hear(), (4, at.to_le_bytes().to_vec()));
    assert_eq!(machine.places(), [(at, memory::SIZE)]);
    assert_eq!(machine.shown(), None, "the guest has yet to say what is there");

    driver.show(1024, 768);
    // Once, it is asked to tell of everything.
    let (kind, asked) = driver.hear();
    assert_eq!((kind, &asked[..4], asked.len()), (9, &[1; 4][..], 4 + 128));
    assert_eq!(machine.shown(), Some((1024, 768, 4096)));
    // One that is on no list, and the largest.
    for (width, height) in [(1111, 777), (7680, 4320)] {
        driver.show(width, height);
        assert_eq!(machine.shown(), Some((width, height, width * 4)));
    }
    // Moved, with the picture that it has.
    let other = WINDOW.end - memory::SIZE as u64;
    driver.put_memory(other);
    assert_eq!(driver.hear().0, 4);
    assert_eq!(machine.places(), [(other, memory::SIZE)]);
    assert_eq!(machine.shown(), Some((7680, 4320, 30720)));
    // Turned off, and the memory given back.
    driver.say(5, &[7, 7, 7, 7, 7, 7, 7, 7, 0]);
    assert_eq!(driver.hear().0, 6);
    assert_eq!(machine.shown(), None);
    driver.show(800, 600);
    driver.say(3, &[0; 17]);
    assert_eq!(driver.hear().0, 4);
    assert_eq!((machine.places(), machine.shown()), (vec![], None));
}

#[test]
fn what_the_driver_had_goes_with_it() {
    let machine = Machine::new();
    for close in [HvVideo::on_close, HvVideo::on_reset, HvVideo::shutdown] {
        let driver = Driver::ready(&machine);
        driver.put_memory(WINDOW.start);
        assert_eq!(driver.hear().0, 4);
        driver.show(640, 480);
        assert!(machine.shown().is_some());
        close(&machine.video);
        assert_eq!((machine.places(), machine.shown()), (vec![], None));
    }
    let channel = InMemoryVmbusChannel::new(1, 4096);
    assert_eq!(machine.video.on_open(channel.handle(), &[0; 120]), Err(VmmError::NoDevice));
}

#[test]
fn a_restart_begins_with_empty_memory() {
    let machine = Machine::new();
    let places = [memory::BASE, memory::BASE + memory::SIZE as u64 - 4];
    let read = || {
        let state = machine.video.service.state();
        places.map(|at| {
            let mut bytes = [9; 4];
            state.memory.memory().read_bytes(at, &mut bytes).unwrap();
            bytes
        })
    };
    let driver = Driver::ready(&machine);
    driver.put_memory(WINDOW.start);
    assert_eq!(driver.hear().0, 4);
    for at in places {
        machine.video.service.state().memory.memory().write_bytes(at, &[5; 4]).unwrap();
    }
    // Another driver of the same system finds what is there.
    machine.video.on_close();
    assert_eq!(read(), [[5; 4]; 2]);
    machine.video.on_reset();
    assert_eq!(read(), [[0; 4]; 2]);
}

#[test]
fn the_log_has_each_size_once_and_not_without_end() {
    let machine = Machine::new();
    let driver = Driver::ready(&machine);
    let logged = || machine.video.service.state().logged;
    driver.put_memory(WINDOW.start);
    assert_eq!(driver.hear().0, 4);
    assert_eq!(logged(), (None, 0));
    driver.show(1920, 1080);
    assert_eq!(driver.hear().0, 9);
    driver.show(1920, 1080);
    assert_eq!(logged(), (Some((1920, 1080)), 1));
    machine.video.on_close();
    assert_eq!(logged(), (None, 2));
    let driver = Driver::ready(&machine);
    driver.put_memory(WINDOW.start);
    assert_eq!(driver.hear().0, 4);
    driver.show(640, 1);
    assert_eq!(driver.hear().0, 9);
    for height in 2..=MOST_SIZES_TOLD {
        driver.show(640, height);
    }
    assert_eq!(logged().1, MOST_SIZES_TOLD);
}

#[test]
fn a_driver_that_begins_anew_is_asked_for_changes_anew() {
    let machine = Machine::new();
    let driver = Driver::ready(&machine);
    for _ in 0..2 {
        driver.put_memory(WINDOW.start);
        assert_eq!(driver.hear().0, 4);
        driver.show(640, 480);
        assert_eq!(driver.hear().0, 9);
        driver.show(800, 600);
        driver.heard_nothing_else();
        driver.say(1, &[3, 0, 5, 0]);
        assert_eq!(driver.hear().0, 2);
    }
}

#[test]
fn a_guest_begins_with_a_viewers_size_and_is_not_told_of_another_until_it_starts_again() {
    let machine = Machine::new();
    let want = |width, height| machine.video.service.want(width, height);
    // The size that the monitor of a message likes best.
    let size = |(kind, body): (u32, Vec<u8>)| {
        assert_eq!((kind, body.len()), (9, 4 + 128));
        let side = |low: usize| u16::from(body[4 + 54 + low]) | u16::from(body[4 + 56 + low] >> 4) << 8;
        (side(2), side(5))
    };
    let start = |first: (u32, u32)| {
        let driver = Driver::ready(&machine);
        driver.say(13, &[64]);
        let (kind, list) = driver.hear();
        assert_eq!((kind, le32(&list, 131)), (14, first.0 | first.1 << 16));
        driver.put_memory(WINDOW.start);
        assert_eq!(driver.hear().0, 4);
        driver
    };
    want(1000, 700);
    let driver = start((1000, 700));
    // The monitor that comes later is the same one.
    want(1200, 800);
    driver.show(1000, 700);
    assert_eq!(size(driver.hear()), (1000, 700));
    want(1600, 900);
    driver.heard_nothing_else();
    assert_eq!(machine.shown(), Some((1000, 700, 4000)));
    machine.video.on_reset();
    let driver = start((1600, 900));
    driver.show(640, 480);
    assert_eq!(size(driver.hear()), (1600, 900));
    driver.heard_nothing_else();
}

#[test]
fn memory_goes_nowhere_but_on_the_bus() {
    let machine = Machine::new();
    let driver = Driver::ready(&machine);
    let size = memory::SIZE as u64;
    driver.put_memory(WINDOW.start);
    assert_eq!(driver.hear().0, 4);
    let wrong = [
        0,
        4096,
        LOW.start - 4096,
        LOW.start + 4096,
        LOW.end,
        WINDOW.start - 4096,
        WINDOW.start + 1,
        WINDOW.end - size + 4096,
        WINDOW.end,
        u64::MAX - 4095,
    ];
    for at in wrong {
        driver.put_memory(at);
        driver.heard_nothing_else();
        assert_eq!(machine.places(), [(WINDOW.start, memory::SIZE)], "{at:#x}");
    }
    driver.put_memory(LOW.start);
    assert_eq!(driver.hear().0, 4);
    assert_eq!(machine.places(), [(LOW.start, memory::SIZE)]);
}

#[test]
fn a_picture_that_is_not_all_in_the_memory_is_not_shown() {
    let machine = Machine::new();
    let driver = Driver::ready(&machine);
    driver.put_memory(WINDOW.start);
    assert_eq!(driver.hear().0, 4);
    driver.show(640, 480);
    assert_eq!(driver.hear().0, 9);
    let size = memory::SIZE as u32;
    let row = 640 * 4;
    for (offset, depth, width, height, pitch) in [
        (0, 16, 640, 480, row),
        (0, 24, 640, 480, row),
        (2, 32, 640, 480, row),
        (size, 32, 640, 480, row),
        (size - row * 480 + 4, 32, 640, 480, row),
        (u32::MAX - 3, 32, 640, 480, row),
        (0, 32, 0, 480, row),
        (0, 32, 640, 0, row),
        (0, 32, 7684, 480, 7684 * 4),
        (0, 32, 640, 4321, row),
        (0, 32, 640, 480, row - 4),
        (0, 32, 640, 480, row + 2),
        (0, 32, 7680, 4320, size / 4320 + 1024),
        (0, 32, u32::MAX, u32::MAX, u32::MAX),
    ] {
        driver.show(640, 480);
        assert!(machine.shown().is_some());
        driver.say(5, &situation(offset, depth, width, height, pitch));
        // The driver gets its answer all the same, as some wait for it.
        assert_eq!(driver.hear().0, 6);
        assert_eq!(machine.shown(), None, "{width}x{height} at {offset}, {pitch} a row");
    }
    // The last place where it fits.
    driver.say(5, &situation(size - row * 480, 32, 640, 480, row));
    assert_eq!(driver.hear().0, 6);
    assert_eq!(machine.shown(), Some((640, 480, row)));
}

#[test]
fn before_the_version_nothing_counts_and_an_unknown_one_is_refused() {
    let machine = Machine::new();
    let driver = Driver::open(&machine, 1 << 16);
    driver.put_memory(WINDOW.start);
    for (version, accepted) in [([4, 0, 0, 0], 0), ([3, 0, 6, 0], 2), ([2, 0, 5, 0], 0), ([3, 0, 2, 1], 2)] {
        driver.say(1, &version);
        assert_eq!(driver.hear(), (2, [&version[..], &[accepted, 1]].concat()));
        assert_eq!(machine.places(), []);
    }
    driver.put_memory(WINDOW.start);
    assert_eq!(driver.hear().0, 4);
    driver.show(640, 480);
    // It doesn't know of the monitor's block.
    assert_eq!(driver.hear(), (9, vec![1; 4]));
}

#[test]
fn what_makes_no_sense_is_passed_over() {
    let machine = Machine::new();
    let driver = Driver::ready(&machine);
    let good = |kind: u32, length: u32| [1, length, kind, 0].map(u32::to_le_bytes).concat();
    // Too short for the headers, longer than its packet, of no known kind, and shorter than what it is about.
    for payload in [vec![], vec![1; 8], good(1, u32::MAX), good(1, 9), good(99, 8), good(1, 7)] {
        driver.push(payload);
    }
    for kind in [1, 3, 5, 7, 8, 10, 13] {
        driver.push(good(kind, 8));
    }
    // More rectangles than there are.
    driver.say(10, &[0, 255, 0, 0]);
    driver.heard_nothing_else();
}

#[test]
fn a_guest_that_reads_no_answers_is_not_heard_on() {
    let machine = Machine::new();
    // Room for a single answer of this kind.
    let driver = Driver::open(&machine, 40);
    driver.say(1, &[3, 0, 5, 0]);
    for _ in 0..100 {
        driver.say(1, &[3, 0, 5, 0]);
    }
    wait_until("it doesn't stop", || {
        let state = machine.video.service.state();
        let session = state.session.as_ref().unwrap();
        !session.has_more && session.replies.len() == 1
    });
    for _ in 0..101 {
        assert_eq!(driver.hear().0, 2);
        machine.video.on_notify(&driver.1.handle());
    }
}

#[test]
fn a_pointer_reaches_the_sink_with_its_shape_and_place() {
    let machine = Machine::new();
    let publisher = machine.screen.start_publisher(60);
    let driver = Driver::ready(&machine);
    let mut shape = vec![0xff, 1];
    for number in [1u32, 1, 0, 0] {
        shape.extend(number.to_le_bytes());
    }
    driver.say(8, &[&shape[..], &[1, 2, 3, 4]].concat());
    let place = [&[0u8, 0][..], &(-5i32).to_le_bytes(), &9i32.to_le_bytes()].concat();
    driver.say(7, &place);
    wait_until("it never comes", || {
        machine.sink.0.lock().unwrap().last().is_some_and(|pointer| {
            let pixels = pointer.shape.as_ref().map(|shape| shape.pixels.clone());
            (pointer.x, pointer.y, pointer.visible, pixels) == (-5, 9, false, Some(vec![1, 2, 3, 4]))
        })
    });
    drop(publisher);
}

#[test]
fn the_offer_says_how_large_the_memory_is() {
    let machine = Machine::new();
    let offer = machine.video.config();
    assert_eq!(offer.class_id, VmbusGuid::parse("da0a7802-e377-4aac-8e77-0558eb1073f8").unwrap());
    assert_eq!(offer.instance_id, VmbusGuid::parse("5620e0c7-8062-4dce-aeb7-520c7ef76171").unwrap());
    assert_eq!(offer.mmio_size_mb, 128);
    // A pipe of messages, and nothing else.
    assert_eq!((offer.channel_flags, le32(&offer.user_data, 0)), (0x10, 4));
}
