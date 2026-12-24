// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The same pipe with the pictures in memory, for which no test needs a graphics card.

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::null;

use guesthouse_frames_core::Descriptor;
use guesthouse_frames_core::memory::{PLACE, SIZE, bytes_of};
use windows_sys::Win32::Foundation::{DuplicateHandle, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MEM_COMMIT, MEMORY_BASIC_INFORMATION, MapViewOfFile,
    PAGE_READWRITE, SEC_RESERVE, VirtualQuery,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use super::*;
use crate::devices::ramfb::memory::{FrameMemory, Processor};

/// As whoever starts a VMM makes it.
pub(crate) fn section() -> OwnedHandle {
    let (high, low) = ((SIZE as u64 >> 32) as u32, SIZE as u32);
    // SAFETY: no file, no attributes and no name.
    let raw = unsafe {
        CreateFileMappingW(INVALID_HANDLE_VALUE, null(), PAGE_READWRITE | SEC_RESERVE, high, low, null())
    };
    assert!(!raw.is_null(), "{}", io::Error::last_os_error());
    // SAFETY: a new handle that nothing else owns.
    unsafe { OwnedHandle::from_raw_handle(raw) }
}

/// The memory as a viewer has it, by a handle that only reads.
pub(crate) struct Window {
    handle: OwnedHandle,
    first: usize,
}

impl Window {
    pub(crate) fn of(section: &OwnedHandle) -> Self {
        let mut raw = std::ptr::null_mut();
        // SAFETY: a place for the handle, and Windows checks the others. The view stays for as long as the test.
        unsafe {
            let this = GetCurrentProcess();
            let from = section.as_raw_handle();
            assert_ne!(DuplicateHandle(this, from, this, &raw mut raw, FILE_MAP_READ, 0, 0), 0);
            let first = MapViewOfFile(raw, FILE_MAP_READ, 0, 0, SIZE).Value as usize;
            assert_ne!(first, 0);
            Self { handle: OwnedHandle::from_raw_handle(raw), first }
        }
    }

    pub(crate) fn look(&self, slot: u64, picture: &Descriptor) -> Seen {
        let bytes = bytes_of(slot, picture).unwrap();
        assert_eq!(picture.stride, picture.width * 4);
        // SAFETY: in the view, and there is something behind it, as the VMM says that it put a picture there.
        let pixels = unsafe {
            std::slice::from_raw_parts((self.first + bytes.start) as *const u32, bytes.len() / 4).to_vec()
        };
        Seen { width: picture.width, height: picture.height, pixels }
    }

    /// How much of a place has something behind it.
    fn taken(&self, at: usize) -> usize {
        let mut info = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: a place for the answer.
        let len = unsafe { VirtualQuery((self.first + at) as _, &raw mut info, size_of_val(&info)) };
        assert_ne!(len, 0);
        if info.State == MEM_COMMIT { info.RegionSize } else { 0 }
    }
}

fn guest() -> (Guest<Processor>, OwnedHandle) {
    let section = section();
    let cards = Processor::new(FrameMemory::map(&section).unwrap()).unwrap();
    (Guest::with_cards(cards), section)
}

#[test]
fn a_viewer_reads_what_the_guest_draws_from_memory_that_it_can_not_change() {
    let (guest, section) = guest();
    let window = Window::of(&section);
    assert_eq!(window.taken(0), 0, "nobody looks yet");
    // SAFETY: Windows is asked for what it has to refuse.
    let writable = unsafe { MapViewOfFile(window.handle.as_raw_handle(), FILE_MAP_WRITE, 0, 0, SIZE) };
    assert!(writable.Value.is_null(), "a viewer could draw there");

    let first = guest.draw(&ODD, 1);
    guest.set_mode(&ODD);
    let mut viewer = Viewer::connect_with(&guest.name, window);
    assert!(viewer.show() == first);
    assert_eq!(viewer.handles, [0, PLACE as u64, 2 * PLACE as u64]);
    // No more than the picture takes, and nothing for a ring that there was no need for.
    let taken: Vec<_> = (0..6).map(|place| viewer.memory.as_ref().unwrap().taken(place * PLACE)).collect();
    let picture = (801usize * 4 * 599).next_multiple_of(4096);
    assert_eq!(taken, [picture, picture, picture, 0, 0, 0]);

    // Nothing is sent of a picture that stays as it is.
    guest.settle(&mut viewer);
    let sent = guest.frames();
    thread::sleep(Duration::from_millis(200));
    assert_eq!(guest.frames(), sent);
    for seed in 2..12 {
        let drawn = guest.draw(&ODD, seed);
        while viewer.show() != drawn {}
    }
}

#[test]
fn a_new_ring_leaves_the_picture_alone_that_the_viewer_still_shows() {
    let (guest, section) = guest();
    guest.set_mode(&ODD);
    let mut viewer = Viewer::connect_with(&guest.name, Window::of(&section));
    let modes =
        [mode(0x200_0000, 1024, 768, 4096), mode(0x30_0000, 640, 480, 2560), ODD, mode(0x1_0000, 1, 1, 4)];
    for round in 0..3 {
        for (cfg, seed) in modes.iter().zip(20 + round * modes.len() as u32..) {
            let drawn = guest.draw(cfg, seed);
            guest.set_mode(cfg);
            // It has the last one on its screen until the next is there.
            let last = viewer.shown_from_memory();
            while viewer.show() != drawn {}
            if let Some((seen, slot, frame)) = last {
                let now = viewer.memory.as_ref().unwrap().look(slot, &frame.descriptor);
                assert!(now == seen, "{cfg:?} was drawn over what was on the screen");
            }
        }
    }
}

#[test]
fn one_viewer_after_the_other_gets_the_same_three_places() {
    let (guest, section) = guest();
    guest.set_mode(&ODD);
    for seed in 0..3 {
        let drawn = guest.draw(&ODD, seed);
        let mut viewer = Viewer::connect_with(&guest.name, Window::of(&section));
        while viewer.show() != drawn {}
        assert_eq!(viewer.handles, [0, PLACE as u64, 2 * PLACE as u64]);
    }
    let window = Window::of(&section);
    assert!((3..6).all(|place| window.taken(place * PLACE) == 0), "more memory than one ring takes");
}

#[test]
fn a_viewer_in_memory_that_hangs_gets_no_more_than_two_rings() {
    let (guest, section) = guest();
    guest.draw(&ODD, 1);
    guest.set_mode(&ODD);
    let mut hung = Viewer::connect_with(&guest.name, Window::of(&section));
    wait_until("no picture for it", || guest.frames() > 0);
    for seed in 0..50 {
        let cfg = mode(0x100_0000, 640 + seed * 4, 480, 4096);
        guest.draw(&cfg, seed);
        guest.set_mode(&cfg);
        thread::sleep(Duration::from_millis(5));
    }
    assert!(guest.sink.sink().rings <= 2);
    // The next one is served at once, and the old one is sent away.
    let drawn = guest.draw(&ODD, 60);
    guest.set_mode(&ODD);
    let mut next = Viewer::connect_with(&guest.name, Window::of(&section));
    while next.show() != drawn {}
    while hung.wait(LIMIT).is_ok() {}
}

#[test]
fn memory_that_is_too_small_is_refused() {
    // SAFETY: no file, no attributes and no name.
    let small = unsafe {
        let raw = CreateFileMappingW(INVALID_HANDLE_VALUE, null(), PAGE_READWRITE, 0, 0x1_0000, null());
        OwnedHandle::from_raw_handle(raw)
    };
    assert!(FrameMemory::map(&small).is_err());
}
