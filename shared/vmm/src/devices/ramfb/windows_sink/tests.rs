// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1

use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use guesthouse_frames_core::wire::Mode;

use windows::Win32::Graphics::Dxgi::DXGI_SHARED_RESOURCE_WRITE;

use self::viewer::{Card, LIMIT, OtherProcess, Seen, Viewer};
use super::super::cards::{Card as _, Progress};
use super::super::gpu::Gpu;
use super::super::view::View;
use super::super::{RamFb, RamFbPublisher};
use super::*;
use crate::devices::fw_cfg::FwCfg;
use crate::os::pipe_tests::{Client, new_name};

pub(crate) mod memory;
pub(crate) mod stand_in;
pub(crate) mod trouble;
pub(crate) mod viewer;

const RAM: usize = 64 << 20;

/// A guest's RAM and framebuffer, with nobody but the test to draw.
struct Guest<C: Cards = Direct3D> {
    mem: Arc<GuestMemory>,
    sink: Arc<FramePipeRamFbSink<C>>,
    name: std::ffi::OsString,
    publisher: RamFbPublisher,
    ramfb: Arc<RamFb>,
}

impl Guest {
    fn new() -> Self {
        Self::with_cards(Direct3D)
    }
}

impl<C: Cards> Guest<C> {
    fn with_cards(cards: C) -> Self {
        let name = new_name();
        let mem = Arc::new(GuestMemory::new_shm(0, RAM).unwrap());
        let sink = Arc::new(FramePipeRamFbSink::with_cards(&name, cards).unwrap());
        let ramfb =
            RamFb::install(&FwCfg::new(1, Arc::clone(&mem)), Arc::clone(&mem), Arc::clone(&sink) as _);
        let publisher = ramfb.start_publisher(120);
        Self { mem, sink, name, publisher, ramfb }
    }

    fn set_mode(&self, cfg: &RamFbConfig) {
        self.ramfb.apply_wire_config(&cfg.encode());
        assert_eq!(self.ramfb.current_config(), Some(*cfg));
    }

    /// Draw something that has another colour in every place, and the next time in all of them again.
    fn draw(&self, cfg: &RamFbConfig, seed: u32) -> Seen {
        draw(&self.mem, cfg, seed)
    }

    fn frames(&self) -> u64 {
        self.sink.sink().frames
    }

    /// Whether the viewer has all that there is to see, and nothing more is sent.
    fn is_settled(&self) -> bool {
        let sink = self.sink.sink();
        sink.viewer.as_ref().is_some_and(|viewer| viewer.settled && viewer.is_up_to_date())
    }

    /// Have the viewer show pictures until that is so.
    fn settle(&self, viewer: &mut Viewer) {
        wait_until("it doesn't settle", || {
            let _ = viewer.show_within(Duration::from_millis(10));
            self.is_settled()
        });
    }

    /// How often something was complained of to the viewer that is there.
    fn complaints(&self) -> usize {
        self.sink.sink().complaints.said.len()
    }
}

fn draw(mem: &GuestMemory, cfg: &RamFbConfig, seed: u32) -> Seen {
    let color = |x: u32, y: u32| (x | y << 12).wrapping_add(seed).wrapping_mul(0x9e37_79b9);
    let mut pixels = Vec::new();
    for y in 0..cfg.height {
        let row: Vec<u32> = (0..cfg.width).map(|x| color(x, y)).collect();
        let bytes: Vec<u8> = row.iter().flat_map(|pixel| pixel.to_le_bytes()).collect();
        mem.write_bytes(cfg.addr + u64::from(y) * u64::from(cfg.stride), &bytes).unwrap();
        pixels.extend(row);
    }
    Seen { width: cfg.width, height: cfg.height, pixels }
}

const fn mode(addr: u64, width: u32, height: u32, stride: u32) -> RamFbConfig {
    RamFbConfig { addr, fourcc: DRM_FORMAT_XRGB8888, flags: 0, width, height, stride }
}

/// In the middle of a granule and of what a copy is aligned to, with rows that are longer than the picture.
const ODD: RamFbConfig = mode(0x123_5004, 801, 599, 3300);

fn wait_until(what: &str, mut is_so: impl FnMut() -> bool) {
    let started = Instant::now();
    while !is_so() {
        assert!(started.elapsed() < LIMIT, "{what}");
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn a_viewer_in_another_process_sees_what_the_guest_draws_and_gets_none_of_its_ram() {
    let guest = Guest::new();
    let first = guest.draw(&ODD, 1);
    guest.set_mode(&ODD);
    let mut viewer = OtherProcess::start(&guest.name);
    assert_eq!(viewer.ask("show"), first.text());
    assert_eq!(viewer.ask("memory"), "false");
    // Its handles don't let it draw on the textures, unless it asks Windows for more than it was given.
    let rights: Vec<u32> = serde_json::from_str(&viewer.ask("rights")).unwrap();
    assert_eq!(rights.len(), RING_SLOTS);
    assert!(rights.iter().all(|rights| rights & DXGI_SHARED_RESOURCE_WRITE.0 == 0), "{rights:x?}");

    // Nothing is sent of a picture that stays as it is, and all else is, down to a single pixel. It comes a
    // second time once it stays.
    assert_eq!(viewer.last_for(Duration::from_millis(200)), first.text());
    wait_until("it doesn't settle", || guest.is_settled());
    let sent = guest.frames();
    thread::sleep(Duration::from_millis(200));
    assert_eq!(guest.frames(), sent);
    let mut other = first.clone();
    let (x, y) = (800, 598);
    other.pixels[y * 801 + x] ^= 1;
    let last = ODD.addr + y as u64 * 3300 + x as u64 * 4;
    guest.mem.write_bytes(last, &other.pixels[y * 801 + x].to_le_bytes()).unwrap();
    viewer.wait_for(&other);
    for seed in 2..12 {
        viewer.wait_for(&guest.draw(&ODD, seed));
    }

    // Another size, and after a restart one more.
    for (cfg, seed) in [(mode(0x200_0000, 1024, 768, 4096), 20), (mode(0x30_0000, 640, 480, 2560), 21)] {
        let drawn = guest.draw(&cfg, seed);
        guest.set_mode(&cfg);
        viewer.wait_for(&drawn);
        guest.ramfb.reset();
    }
}

#[test]
fn a_viewer_that_hangs_holds_nothing_up_and_the_next_one_takes_its_place() {
    let mut guest = Guest::new();
    guest.draw(&ODD, 1);
    guest.set_mode(&ODD);
    // It says what it takes, and then neither reads nor gives anything back.
    let mut hung = Viewer::connect(&guest.name);
    wait_until("no picture for it", || guest.frames() > 0);
    // The guest doesn't wait for it. On a busy PC it may wait for its turn, but not for good.
    thread::scope(|scope| {
        let changes = scope.spawn(|| {
            for seed in 0..50 {
                let cfg = mode(0x100_0000, 640 + seed * 4, 480, 4096);
                guest.draw(&cfg, seed);
                guest.set_mode(&cfg);
                thread::sleep(Duration::from_millis(5));
            }
        });
        wait_until("the guest has to wait", || changes.is_finished());
    });
    assert!(guest.sink.sink().rings <= 2, "each ring is memory in the viewer's process");
    assert!(guest.frames() <= 2 * RING_SLOTS as u64);

    // A new one is served at once, and the old one is sent away.
    let drawn = guest.draw(&ODD, 60);
    guest.set_mode(&ODD);
    let mut next = OtherProcess::start(&guest.name);
    next.wait_for(&drawn);
    while hung.wait(LIMIT).is_ok() {}
    // That one crashes. Its place is free again, and nothing is kept for it once the copy under way is over.
    drop(next);
    wait_until("it still counts", || guest.sink.sink().viewer.is_none());
    wait_until("something is kept", || guest.sink.sink().studio.is_empty());
    guest.draw(&ODD, 61);
    let mut last = Viewer::connect(&guest.name);
    let drawn = guest.draw(&ODD, 62);
    while last.show() != drawn {}
    assert!(guest.publisher.stop_within(Some(LIMIT)));
    assert!(guest.sink.sink().studio.is_empty());
}

#[test]
fn a_paused_guest_is_shown_to_a_viewer_that_comes_then() {
    let guest = Guest::new();
    guest.set_mode(&ODD);
    guest.ramfb.set_paused(true);
    let drawn = guest.draw(&ODD, 7);
    let mut viewer = Viewer::connect(&guest.name);
    assert!(viewer.show() == drawn);
    // And nothing more until it goes on.
    guest.settle(&mut viewer);
    let sent = guest.frames();
    let drawn = guest.draw(&ODD, 8);
    thread::sleep(Duration::from_millis(100));
    assert_eq!(guest.frames(), sent);
    guest.ramfb.set_paused(false);
    while viewer.show() != drawn {}
}

#[test]
fn what_a_viewer_says_besides_is_passed_over_and_nonsense_ends_it() {
    let guest = Guest::new();
    guest.draw(&ODD, 1);
    guest.set_mode(&ODD);
    let mut viewer = Viewer::connect(&guest.name);
    viewer.view.resize(Mode { width: 1, height: 1, refresh_millihertz: 0 });
    viewer.view.clipboard("text".into());
    viewer.answer();
    viewer.show();

    // One that doesn't know the guest's format stays, and is shown the next one that it knows.
    let green = Format { fourcc: DRM_FORMAT_ABGR8888, modifier: LINEAR };
    let mut picky = Viewer::with_formats(&guest.name, &[green]);
    wait_until("it is served", || guest.complaints() == 1);
    let cfg = RamFbConfig { fourcc: DRM_FORMAT_XBGR8888, ..ODD };
    guest.set_mode(&cfg);
    assert!(picky.show() == guest.draw(&ODD, 1));

    for words in [&b"GET / HTTP/1.1\r\n\r\n"[..], &Packet::NoPicture.encode()] {
        let mut stranger = Client::connect(&guest.name);
        stranger.pipe.write_all(words).unwrap();
        assert_eq!(stranger.hear(1), None);
    }
    guest.set_mode(&ODD);
    Viewer::connect(&guest.name).show();
}

/// Each that can do it, that is. Windows' own program in the place of a card can.
#[test]
fn every_card_copies_the_same() {
    let mem = GuestMemory::new_shm(0, RAM).unwrap();
    let modes = [ODD, mode(0, 1, 1, 4), mode(RAM as u64 - 4096 * 768, 1024, 768, 4096)];
    let cards = Direct3D.list().unwrap();
    let last = cards.len() - 1;
    for (index, (name, adapter)) in cards.iter().enumerate() {
        let mut gpu = match Direct3D.open(adapter) {
            Err(e) if index < last => {
                println!("not tried: {name} can't do it: {e}");
                continue;
            }
            gpu => gpu.unwrap(),
        };
        let viewer = Card::on(adapter);
        for cfg in &modes {
            for fourcc in [DRM_FORMAT_XRGB8888, DRM_FORMAT_ABGR8888] {
                let cfg = RamFbConfig { fourcc, ..*cfg };
                // SAFETY: the RAM is alive, and a multiple of 64 KiB long, and the picture in it.
                let view = unsafe { View::new(mem.as_raw_object(), cfg.addr as usize, &cfg) }.unwrap();
                // SAFETY: the view is there until after it.
                let picture = match unsafe { gpu.picture(&view) } {
                    Err(e) if index < last => {
                        println!("not tried: {name} can't read the PC's memory: {e}");
                        continue;
                    }
                    picture => picture.unwrap(),
                };
                let texture = gpu.texture(cfg.width, cfg.height, fourcc).unwrap();
                let opened = viewer.open(Gpu::handle(&texture) as u64);
                static SEED: AtomicU32 = AtomicU32::new(100);
                let drawn = draw(&mem, &cfg, SEED.fetch_add(1, Ordering::Relaxed));
                // SAFETY: it is the only copy, and is over before anything goes.
                unsafe { gpu.copy(&view, &picture, &texture) }.unwrap();
                wait_until("it doesn't end", || gpu.progress() != Progress::UnderWay);
                assert_eq!(gpu.progress(), Progress::Over);
                assert!(viewer.look(&opened) == drawn, "{name}: {cfg:?}");
            }
        }
    }
}
