// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use super::super::{DRM_FORMAT_XRGB8888, RamFbFrameSink};
use super::*;
use crate::devices::fw_cfg::FwCfg;

const SCREEN: u64 = 1 << 30;

/// Sees where each picture is, and nothing of it.
#[derive(Default)]
struct Looks {
    last: Mutex<Option<RamFbConfig>>,
    count: AtomicUsize,
    wanted: Mutex<Option<(u32, u32)>>,
}

impl RamFbFrameSink for Looks {
    fn wanted_size(&self) -> Option<(u32, u32)> {
        *self.wanted.lock().unwrap()
    }

    fn publish_frame(&self, _: u32, _: u32, _: u32, _: u32, _: &[u8]) {
        panic!("it takes them where they are");
    }

    fn publish_in_place(&self, mem: &GuestMemory, cfg: &RamFbConfig) -> Option<bool> {
        assert!(mem.checked_offset(cfg.addr, cfg.stride as usize * cfg.height as usize).is_some());
        *self.last.lock().unwrap() = Some(*cfg);
        self.count.fetch_add(1, Ordering::Release);
        Some(true)
    }
}

struct Guest {
    ram: Arc<GuestMemory>,
    video: Arc<GuestMemory>,
    looks: Arc<Looks>,
    ramfb: Arc<RamFb>,
}

fn guest() -> Guest {
    let ram = Arc::new(GuestMemory::new_shm(0, 1 << 20).unwrap());
    let video = Arc::new(GuestMemory::new_shm(SCREEN, 1 << 20).unwrap());
    let looks = Arc::new(Looks::default());
    let ramfb = RamFb::install(&FwCfg::new(1, Arc::clone(&ram)), Arc::clone(&ram), Arc::clone(&looks) as _);
    Guest { ram, video, looks, ramfb }
}

fn mode(addr: u64, width: u32, height: u32) -> RamFbConfig {
    RamFbConfig { addr, fourcc: DRM_FORMAT_XRGB8888, flags: 0, width, height, stride: width * 4 }
}

#[test]
fn a_screen_is_shown_in_place_of_the_firmwares_until_it_goes() {
    let Guest { ram, video, looks, ramfb } = guest();
    let (firmware, small, large) = (mode(4096, 64, 48), mode(SCREEN, 32, 24), mode(SCREEN, 400, 300));
    let seen = || ramfb.capture_once().then(|| looks.last.lock().unwrap().take()).flatten();
    ramfb.apply_wire_config(&firmware.encode());
    assert_eq!(seen(), Some(firmware));
    for screen in [small, large] {
        ramfb.show(&video, Some(&screen)).unwrap();
        assert_eq!((seen(), ramfb.current_config()), (Some(screen), Some(screen)));
    }
    let generation = || ramfb.state.lock().unwrap().generation;
    let before = generation();
    ramfb.show(&video, Some(&large)).unwrap();
    assert_eq!(generation(), before, "it is shown already");
    // What the firmware does meanwhile isn't seen before the screen is gone.
    let later = mode(8192, 80, 60);
    ramfb.apply_wire_config(&later.encode());
    assert_eq!(seen(), Some(large));
    // Off is off.
    ramfb.show(&video, None).unwrap();
    assert_eq!((seen(), ramfb.current_config()), (None, None));
    assert!(ramfb.picture().is_none());
    ramfb.show_firmware();
    assert_eq!(seen(), Some(later));

    // A place in RAM is none in the video memory, and the other way round.
    assert!(ramfb.show(&video, Some(&firmware)).is_err());
    assert!(ramfb.show(&ram, Some(&small)).is_err());
    assert_eq!(seen(), Some(later), "a mistake changes nothing");
    // A restart takes both away.
    ramfb.show(&video, Some(&small)).unwrap();
    ramfb.reset();
    assert_eq!(seen(), None);
    ramfb.apply_wire_config(&firmware.encode());
    assert_eq!(seen(), Some(firmware));
}

#[test]
fn a_picture_for_a_file_comes_from_the_screens_memory() {
    let Guest { video, ramfb, .. } = guest();
    video.write_bytes(SCREEN + 8, &[1, 2, 3, 4, 5, 6, 7, 8]).unwrap();
    ramfb.show(&video, Some(&mode(SCREEN + 8, 2, 1))).unwrap();
    assert_eq!(ramfb.picture().unwrap().pixels, [1, 2, 3, 4, 5, 6, 7, 8]);
}

#[test]
fn a_guest_that_tells_of_changes_is_looked_at_when_it_does() {
    const PERIOD: Duration = Duration::from_millis(1);
    let Guest { video, ramfb, .. } = guest();
    assert_eq!(ramfb.next_look(PERIOD), PERIOD);
    ramfb.show(&video, Some(&mode(SCREEN, 32, 24))).unwrap();
    thread::sleep(LIVELY);
    assert_eq!(ramfb.next_look(PERIOD), PERIOD, "it has told of none so far");
    ramfb.changed();
    assert_eq!(ramfb.next_look(PERIOD), PERIOD);
    thread::sleep(LIVELY);
    assert_eq!(ramfb.next_look(PERIOD), REST);
    // A new size counts as a change.
    ramfb.show(&video, Some(&mode(SCREEN, 64, 48))).unwrap();
    assert_eq!(ramfb.next_look(PERIOD), PERIOD);
}

#[test]
fn a_pointer_counts_as_a_change_too() {
    const PERIOD: Duration = Duration::from_millis(1);
    let Guest { video, ramfb, .. } = guest();
    ramfb.show(&video, Some(&mode(SCREEN, 32, 24))).unwrap();
    ramfb.set_pointer(&Pointer::default());
    thread::sleep(LIVELY);
    assert_eq!(
        ramfb.next_look(PERIOD),
        PERIOD,
        "a guest that tells of pointers only may draw without a word"
    );
    for rests in [false, true] {
        ramfb.changed();
        thread::sleep(LIVELY);
        if rests {
            assert_eq!(ramfb.next_look(PERIOD), REST);
        }
        ramfb.set_pointer(&Pointer::default());
        assert_eq!(ramfb.next_look(PERIOD), PERIOD);
    }
}

#[test]
fn a_viewers_size_is_told_once_and_stays_when_it_goes() {
    let Guest { looks, ramfb, .. } = guest();
    let told = Arc::new(Mutex::new(Vec::new()));
    let hears = Arc::clone(&told);
    ramfb.when_a_size_is_wanted(move |width, height| hears.lock().unwrap().push((width, height)));
    for wanted in [None, Some((800, 600)), Some((800, 600)), None, Some((800, 600)), Some((1024, 768))] {
        *looks.wanted.lock().unwrap() = wanted;
        ramfb.ask_for_size();
    }
    assert_eq!(*told.lock().unwrap(), [(800, 600), (1024, 768)]);
}

#[test]
fn of_several_viewers_the_last_to_say_a_size_counts() {
    let (small, large) = (Some((800, 600)), Some((1920, 1080)));
    let mut wishes = Wishes::default();
    assert_eq!(wishes.now(vec![None, None, None]), None);
    assert_eq!(wishes.now(vec![small, None, None]), small);
    assert_eq!(wishes.now(vec![small, None, large]), large);
    // The first one's is no news, and nothing changes as the other goes.
    assert_eq!(wishes.now(vec![small, None, large]), large);
    assert_eq!(wishes.now(vec![small, None, None]), large);
    // Another one comes in the place of the first and wants what that did.
    assert_eq!(wishes.now(vec![None, None, None]), large);
    assert_eq!(wishes.now(vec![small, None, None]), small);
}

#[test]
fn a_change_wakes_a_publisher_that_rests() {
    let Guest { video, looks, ramfb, .. } = guest();
    let publisher = ramfb.start_publisher(100);
    ramfb.show(&video, Some(&mode(SCREEN, 32, 24))).unwrap();
    ramfb.changed();
    let rests = || ramfb.state.lock().unwrap().screen.as_ref().unwrap().rests;
    let wait_until = |is_so: &dyn Fn() -> bool| {
        let started = Instant::now();
        while !is_so() {
            assert!(started.elapsed() < Duration::from_secs(30));
            thread::sleep(Duration::from_millis(1));
        }
    };
    wait_until(&rests);
    let before = looks.count.load(Ordering::Acquire);
    ramfb.changed();
    // More looks than there are in a rest.
    wait_until(&|| looks.count.load(Ordering::Acquire) >= before + 5);
    drop(publisher);
}
