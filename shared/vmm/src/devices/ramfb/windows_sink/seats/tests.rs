// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! With the pictures in memory, for which no test needs a graphics card.

use std::ffi::OsString;
use std::os::windows::io::OwnedHandle;
use std::sync::Arc;
use std::time::{Duration, Instant};

use guesthouse_frames_core::memory::{PLACE, PLACES};
use guesthouse_frames_core::wire::Mode;

use super::super::tests::memory::{Window, section};
use super::super::tests::viewer::{LIMIT, Seen, Viewer};
use super::*;
use crate::devices::fw_cfg::FwCfg;
use crate::devices::ramfb::{DRM_FORMAT_XRGB8888, PointerShape, RamFb, RamFbPublisher};
use crate::os::pipe_tests::{Client, new_name};

const MODE: RamFbConfig = RamFbConfig {
    addr: 0x10_0000,
    fourcc: DRM_FORMAT_XRGB8888,
    flags: 0,
    width: 320,
    height: 200,
    stride: 320 * 4,
};

struct Guest {
    mem: Arc<GuestMemory>,
    name: OsString,
    section: OwnedHandle,
    sink: Arc<FramePipeSeats<Processor>>,
    ramfb: Arc<RamFb>,
    _publisher: RamFbPublisher,
}

impl Guest {
    fn new() -> Self {
        let (name, section) = (new_name(), section());
        let mem = Arc::new(GuestMemory::new_shm(0, 16 << 20).unwrap());
        let sink = FramePipeSeats::bind_in_memory(&name, FrameMemory::map(&section).unwrap()).unwrap();
        let sink = Arc::new(sink);
        let ramfb =
            RamFb::install(&FwCfg::new(1, Arc::clone(&mem)), Arc::clone(&mem), Arc::clone(&sink) as _);
        let _publisher = ramfb.start_publisher(120);
        ramfb.apply_wire_config(&MODE.encode());
        Self { mem, name, section, sink, ramfb, _publisher }
    }

    /// Fills the screen with one colour.
    fn draw(&self, colour: u32) -> Seen {
        let pixels = vec![colour; (MODE.width * MODE.height) as usize];
        let bytes: Vec<u8> = pixels.iter().flat_map(|pixel| pixel.to_le_bytes()).collect();
        self.mem.write_bytes(MODE.addr, &bytes).unwrap();
        Seen { width: MODE.width, height: MODE.height, pixels }
    }

    fn viewer(&self) -> Viewer {
        Viewer::connect_with(&self.name, Window::of(&self.section))
    }
}

/// It sees that picture before long, and may see some before it.
fn wait_for(viewer: &mut Viewer, wanted: &Seen) {
    let started = Instant::now();
    while viewer.show() != *wanted {
        assert!(started.elapsed() < LIMIT, "it never comes");
    }
}

#[test]
fn all_viewers_see_the_guest_and_each_has_places_of_its_own() {
    let guest = Guest::new();
    let mut viewers: Vec<Viewer> = (0..VIEWERS).map(|_| guest.viewer()).collect();
    for colour in 1..10 {
        let drawn = guest.draw(colour);
        viewers.iter_mut().for_each(|viewer| wait_for(viewer, &drawn));
    }
    let mut seats: Vec<u64> = Vec::new();
    for viewer in &viewers {
        let seat = viewer.handles[0] / (PLACES * PLACE) as u64;
        assert!(viewer.handles.iter().all(|place| place / (PLACES * PLACE) as u64 == seat));
        seats.push(seat);
    }
    seats.sort_unstable();
    assert_eq!(seats, (0..VIEWERS as u64).collect::<Vec<_>>());

    // There is no room for more, and none of them goes for another.
    assert!(Client::try_connect(&guest.name).is_err());
    let drawn = guest.draw(20);
    viewers.iter_mut().for_each(|viewer| wait_for(viewer, &drawn));
    // Once one goes there is room again.
    drop(viewers.pop());
    let mut next = guest.viewer();
    wait_for(&mut next, &drawn);
    viewers.push(next);
    let drawn = guest.draw(21);
    viewers.iter_mut().for_each(|viewer| wait_for(viewer, &drawn));
}

#[test]
fn viewers_that_hang_hold_no_other_up() {
    let guest = Guest::new();
    guest.draw(1);
    // They say what they take, and then neither read nor give anything back.
    let hung: Vec<Viewer> = (1..VIEWERS).map(|_| guest.viewer()).collect();
    let mut viewer = guest.viewer();
    for colour in 2..60 {
        let drawn = guest.draw(colour);
        wait_for(&mut viewer, &drawn);
    }
    // They have yet to read of their first picture.
    let lacks = |seat: &FramePipeRamFbSink<Processor>| seat.lacks_a_picture() && !seat.has_viewers();
    assert_eq!(guest.sink.0.iter().filter(|seat| lacks(seat)).count(), hung.len());
    // A paused guest is looked at until the other has its picture, and no longer for them: this is what the
    // publisher goes by, and it then waits for as long as it takes.
    guest.ramfb.set_paused(true);
    while viewer.show_within(Duration::from_millis(200)).is_ok() {}
    assert!(!guest.sink.lacks_a_picture());
    // What is drawn now nobody gets.
    guest.draw(100);
    assert!(viewer.show_within(Duration::from_millis(200)).is_err());
    guest.ramfb.set_paused(false);
    let drawn = guest.draw(101);
    wait_for(&mut viewer, &drawn);
    drop(hung);
}

#[test]
fn every_viewer_has_the_guests_pointer_and_the_last_to_say_a_size_counts() {
    let guest = Guest::new();
    let drawn = guest.draw(1);
    let mut viewers = [guest.viewer(), guest.viewer()];
    viewers.iter_mut().for_each(|viewer| wait_for(viewer, &drawn));
    let shape = PointerShape { width: 2, height: 1, hot_x: 1, hot_y: 0, pixels: vec![7; 8] };
    guest.ramfb.set_pointer(&Pointer { shape: Some(Arc::new(shape)), ..Pointer::default() });
    for viewer in &mut viewers {
        assert_eq!(viewer.pointer(LIMIT).unwrap().pixels, [7; 8]);
    }
    for (at, size) in [(0, (800, 600)), (1, (1024, 768)), (0, (640, 480))] {
        let viewer = &mut viewers[at];
        viewer.view.resize(Mode { width: size.0, height: size.1, refresh_millihertz: 60_000 });
        viewer.answer();
        let started = Instant::now();
        while guest.sink.wanted_size() != Some(size) {
            assert!(started.elapsed() < LIMIT, "it never hears of {size:?}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}
