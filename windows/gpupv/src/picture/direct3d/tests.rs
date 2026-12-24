//! The screen's picture for a program that duplicates it, on Windows' own program in the place of a card. The
//! test draws and looks with Direct3D 11, as DWM and such a program do.

use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use guesthouse_messages::Status;
use guesthouse_messages::queue::{CopyToStaging, Rectangle};
use windows::Win32::Graphics::Direct3D11::*;

use super::super::pages::View;
use super::super::standin::painter::{BGRA, Canvas, Painter};
use super::super::standin::*;
use super::super::{Backing, ScreensCopies, Surface};
use super::keeper::{PATIENCE, REST};
use super::*;
use crate::Vendor;

/// What the screen is copied to. The primaries are 1 and 2.
const DUPLICATE: u32 = 12;

struct Desktop {
    painter: Painter,
    guest: Guest,
    primaries: [Canvas; 2],
    duplicate: Canvas,
}

/// The number that the stand-in has a host's allocation under.
fn at(number: u32) -> u32 {
    0x2000 + number
}

fn of_direct3d(number: u32, size: (u32, u32)) -> Surface {
    Surface { primary: false, runtime_data: [1; 8].into(), ..primary(Vendor::Amd, number, size) }
}

impl Desktop {
    /// Its graphics driver copies nothing, and the card is through with everything.
    fn new() -> Self {
        let painter = Painter::new();
        let guest = Guest::on(painter.luid, Vendor::Amd);
        guest.device.reach(u64::MAX);
        let primaries = [1, 2].map(|_| painter.canvas(SCREEN));
        let duplicate = painter.canvas(SCREEN);
        let desktop = Self { painter, guest, primaries, duplicate };
        for (number, canvas) in [(1, &desktop.primaries[0]), (2, &desktop.primaries[1])] {
            desktop.guest.device.card().handles.insert(at(number), Arc::clone(&canvas.handle));
        }
        desktop.put(DUPLICATE, &desktop.duplicate);
        desktop
    }

    /// Something that Direct3D made to be shared.
    fn put(&self, number: u32, canvas: &Canvas) -> Arc<()> {
        self.guest.device.card().handles.insert(at(number), Arc::clone(&canvas.handle));
        self.guest.device.put(number, of_direct3d(number, canvas.size))
    }

    fn copy(&mut self, copy: CopyToStaging) -> Status {
        let status = self.guest.send(copy).recv_timeout(LIMIT).unwrap().unwrap();
        if status != Status::SUCCESS {
            // A busy PC may be too slow for a copy, and that has the same status as a fault.
            eprintln!("a copy got {:#x}: {:#?}", status.0, self.guest.device.notes.lock().unwrap());
        }
        status
    }
}

impl Desktop {
    /// A flip as the guest's kernel does it, from the message to the answer.
    fn flip(&mut self, copy: CopyToStaging) -> Status {
        self.guest.send(copy).recv_timeout(LIMIT).unwrap().unwrap()
    }

    /// What is in the pages of a surface as large as the screen. Its rows are 3328 bytes long.
    fn in_pages(&self) -> Vec<u32> {
        let pages = match staging(Vendor::Amd, SCREEN).backing {
            Backing::Guest { pages } => pages,
            Backing::Host { .. } => unreachable!(),
        };
        let view = View::of(self.guest.device.guest_memory().unwrap()).unwrap();
        let pixel = |at: usize| {
            let from = view.at(pages[at / 4096] + (at % 4096) as u64, 4).unwrap();
            // SAFETY: a pixel in the view.
            unsafe { from.cast::<u32>().read() }
        };
        let (width, height) = (SCREEN.0 as usize, SCREEN.1 as usize);
        (0..height).flat_map(|y| (0..width).map(move |x| y * 3328 + x * 4)).map(pixel).collect()
    }

    /// That no copy gets as far as the card any more, of whichever kind.
    fn is_spent(&mut self) {
        let began = Instant::now();
        while !self.guest.device.has_note("gets no more copies from this process")
            && !self.guest.device.has_note("a copy doesn't end")
        {
            assert!(began.elapsed() < LIMIT, "nothing says why");
            std::thread::sleep(Duration::from_millis(1));
        }
        let asked = self.guest.device.card().work.asked;
        for copy in [copy_of(1, SCREEN), duplicate(1), copy_of(2, SCREEN)] {
            assert_eq!(refused(&self.guest.send(copy)), Status::UNSUCCESSFUL);
        }
        assert_eq!(self.guest.device.card().work.asked, asked, "nothing more of the card");
    }
}

fn duplicate(source: u32) -> CopyToStaging {
    CopyToStaging { target: DUPLICATE, ..copy_of(source, SCREEN) }
}

#[test]
fn a_program_that_duplicates_the_screen_gets_every_picture() {
    let mut desktop = Desktop::new();
    for (seed, source) in [(1, 1), (2, 2), (3, 1), (4, 2), (5, 2)] {
        let drawn = desktop.painter.draw(&desktop.primaries[source as usize - 1], seed);
        assert_eq!(desktop.copy(duplicate(source)), Status::SUCCESS);
        assert!(desktop.painter.look(&desktop.duplicate) == drawn, "picture {seed}");
    }
    assert!(desktop.guest.device.has_note("Direct3D copies it"));
    assert_eq!(desktop.guest.device.card().shares, 3, "each surface is opened once");
}

#[test]
fn a_part_goes_where_it_belongs_and_nowhere_else() {
    let mut desktop = Desktop::new();
    let drawn = desktop.painter.draw(&desktop.primaries[0], 7);
    let before = desktop.painter.draw(&desktop.duplicate, 8);
    let part = CopyToStaging {
        source_rectangle: Rectangle { left: 100, top: 50, right: 333, bottom: 61 },
        target_left: 567,
        target_top: 589,
        ..duplicate(1)
    };
    assert_eq!(desktop.copy(part), Status::SUCCESS);
    let place = |x: usize, y: usize| y * SCREEN.0 as usize + x;
    let mut expected = before;
    for y in 0..11 {
        let row = &drawn[place(100, 50 + y)..place(333, 50 + y)];
        expected[place(567, 589 + y)..place(800, 589 + y)].copy_from_slice(row);
    }
    assert!(desktop.painter.look(&desktop.duplicate) == expected);
}

#[test]
fn the_screen_gets_to_the_guests_own_pages() {
    let mut desktop = Desktop::new();
    for (seed, source) in [(1, 1), (2, 2), (3, 1)] {
        let drawn = desktop.painter.draw(&desktop.primaries[source as usize - 1], seed);
        assert_eq!(desktop.flip(copy_of(source, SCREEN)), Status::SUCCESS);
        assert!(desktop.in_pages() == drawn, "picture {seed}");
    }
    // And then a part of it.
    let mut expected = desktop.in_pages();
    let drawn = desktop.painter.draw(&desktop.primaries[1], 4);
    let part = CopyToStaging {
        source_rectangle: Rectangle { left: 100, top: 50, right: 333, bottom: 61 },
        target_left: 567,
        target_top: 589,
        ..copy_of(2, SCREEN)
    };
    assert_eq!(desktop.flip(part), Status::SUCCESS);
    let place = |x: usize, y: usize| y * SCREEN.0 as usize + x;
    for y in 0..11 {
        let row = &drawn[place(100, 50 + y)..place(333, 50 + y)];
        expected[place(567, 589 + y)..place(800, 589 + y)].copy_from_slice(row);
    }
    assert!(desktop.in_pages() == expected);
}

#[test]
fn the_screens_pixels_are_blue_first_in_the_pages_whatever_the_surface_has() {
    let mut desktop = Desktop::new();
    let of_format =
        |format| desktop.painter.canvas_of(&Painter::desc(SCREEN, format, D3D11_RESOURCE_MISC_SHARED));
    let (red_first, no_screens) =
        (of_format(DXGI_FORMAT_R8G8B8A8_UNORM), of_format(DXGI_FORMAT_R10G10B10A2_UNORM));
    let drawn = {
        let pixels: Vec<u32> = (0..SCREEN.0 * SCREEN.1).map(|at| at.wrapping_mul(0x9e37_79b9)).collect();
        // SAFETY: as many rows of as many pixels as the texture has.
        unsafe {
            let context = &desktop.painter.context;
            context.UpdateSubresource(&red_first.texture, 0, None, pixels.as_ptr().cast(), SCREEN.0 * 4, 0);
            context.Flush();
        }
        pixels
    };
    for (number, canvas) in [(20, &red_first), (21, &no_screens)] {
        desktop.guest.device.card().handles.insert(at(number), Arc::clone(&canvas.handle));
        desktop.guest.device.put(number, primary(Vendor::Amd, number, SCREEN));
    }
    std::thread::sleep(A_MOMENT);
    assert_eq!(desktop.flip(copy_of(20, SCREEN)), Status::SUCCESS);
    let swapped = |pixel: &u32| {
        let [red, green, blue, rest] = pixel.to_le_bytes();
        u32::from_le_bytes([blue, green, red, rest])
    };
    assert!(desktop.in_pages() == drawn.iter().map(swapped).collect::<Vec<_>>());
    // Pixels that would be wrong are refused, and that is no failure of the card's.
    assert_eq!(desktop.flip(copy_of(21, SCREEN)), Status::NOT_SUPPORTED);
    assert!(desktop.guest.device.has_note("its pixels are of format 24"));
    assert_eq!(desktop.flip(copy_of(20, SCREEN)), Status::SUCCESS);
}

/// The guest destroys the picture and its own surface, and names the pages again, while the card is at work.
#[test]
fn what_goes_during_the_screens_copy_is_held_until_its_end() {
    let mut desktop = Desktop::new();
    let drawn = desktop.painter.draw(&desktop.primaries[0], 5);
    let alive = desktop.guest.device.put(3, primary(Vendor::Amd, 3, SCREEN));
    desktop.guest.device.card().handles.insert(at(3), Arc::clone(&desktop.primaries[0].handle));
    *desktop.guest.device.screens_copies.lock().unwrap() = ScreensCopies::Made;
    // The card isn't through with what is asked for from here on.
    let next = desktop.guest.device.card().work.asked + 1;
    desktop.guest.device.card().refuse_to_wake = true;
    assert_eq!(refused(&desktop.guest.send(copy_of(3, SCREEN))), Status::NO_MEMORY);
    desktop.guest.device.card().refuse_to_wake = false;
    assert_eq!(desktop.guest.device.card().work.asked, next, "and that is no failure either");
    let answer = desktop.guest.send(copy_of(3, SCREEN));
    desktop.guest.device.card().allocations.retain(|number, _| ![3, STAGING].contains(number));
    assert_eq!(answer.recv_timeout(LIMIT), Ok(Some(Status::SUCCESS)));
    assert!(desktop.in_pages() == drawn);
    drop(desktop.guest.screen);
    let began = Instant::now();
    while Arc::strong_count(&alive) > 1 {
        assert!(began.elapsed() < LIMIT, "it's held for good");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// As when the size of the screen changes.
#[test]
fn a_screens_surface_that_the_guest_destroyed_is_let_go_while_others_are_copied() {
    let mut desktop = Desktop::new();
    desktop.guest.device.card().handles.insert(at(3), Arc::clone(&desktop.primaries[0].handle));
    let alive = Arc::downgrade(&desktop.guest.device.put(3, primary(Vendor::Amd, 3, SCREEN)));
    assert_eq!(desktop.flip(copy_of(3, SCREEN)), Status::SUCCESS);
    desktop.guest.device.card().allocations.remove(&3);
    let began = Instant::now();
    while alive.strong_count() > 0 {
        assert!(began.elapsed() < REST / 2, "it's held until there is nothing to copy");
        assert_eq!(desktop.flip(copy_of(1, SCREEN)), Status::SUCCESS);
    }
}

#[test]
fn after_a_copy_of_the_screen_that_does_not_end_the_card_gets_no_other() {
    let mut desktop = Desktop::new();
    let drawn = desktop.painter.draw(&desktop.primaries[0], 6);
    assert_eq!(desktop.flip(copy_of(1, SCREEN)), Status::SUCCESS);
    desktop.painter.draw(&desktop.primaries[1], 7);
    *desktop.guest.device.screens_copies.lock().unwrap() = ScreensCopies::Endless;
    let began = Instant::now();
    // The second is waiting when the first takes too long.
    let answers = [2, 1].map(|source| desktop.guest.flip(source));
    for answer in answers {
        assert_eq!(answer.recv_timeout(LIMIT), Ok(Some(Status::UNSUCCESSFUL)));
    }
    let took = began.elapsed();
    assert!(took >= crate::copier::PATIENCE && took < 2 * PATIENCE, "{took:?}");
    assert!(desktop.in_pages() == drawn, "nothing is written after that");
    // Nobody waits for good, not even where the guest doesn't see it.
    while !desktop.guest.device.has_note("the card doesn't get to its end") {
        assert!(began.elapsed() < 2 * crate::copier::UNTIL_THE_END, "the card is still waited for");
        std::thread::sleep(Duration::from_millis(1));
    }
    *desktop.guest.device.screens_copies.lock().unwrap() = ScreensCopies::Made;
    desktop.is_spent();
}

/// The guest may use its pages for something else by then.
#[test]
fn a_copy_of_the_screen_that_comes_too_late_is_written_nowhere() {
    let mut desktop = Desktop::new();
    let drawn = desktop.painter.draw(&desktop.primaries[0], 9);
    assert_eq!(desktop.flip(copy_of(1, SCREEN)), Status::SUCCESS);
    let later = desktop.painter.draw(&desktop.primaries[1], 10);
    let alive = Arc::downgrade(&desktop.guest.device.put(3, primary(Vendor::Amd, 3, SCREEN)));
    desktop.guest.device.card().handles.insert(at(3), Arc::clone(&desktop.primaries[1].handle));
    *desktop.guest.device.screens_copies.lock().unwrap() = ScreensCopies::Late;
    assert_eq!(desktop.flip(copy_of(3, SCREEN)), Status::UNSUCCESSFUL);
    *desktop.guest.device.screens_copies.lock().unwrap() = ScreensCopies::Made;
    // The card gets there after all. Then the surface is let go, as after any other copy.
    desktop.guest.device.card().allocations.remove(&3);
    let began = Instant::now();
    while alive.strong_count() > 0 {
        assert!(began.elapsed() < LIMIT, "it's held for good");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(desktop.guest.device.has_note("it took too long"));
    assert!(desktop.in_pages() == drawn);
    // The card did it, so there are others.
    assert_eq!(desktop.flip(copy_of(2, SCREEN)), Status::SUCCESS);
    assert!(desktop.in_pages() == later);
}

/// The guest's screen would only stand still again and again.
#[test]
fn after_two_copies_of_the_screen_in_a_row_that_come_too_late_there_is_no_other() {
    let mut desktop = Desktop::new();
    assert_eq!(desktop.flip(copy_of(1, SCREEN)), Status::SUCCESS);
    *desktop.guest.device.screens_copies.lock().unwrap() = ScreensCopies::Late;
    let began = Instant::now();
    while !desktop.guest.device.has_note("gets no more copies from this process") {
        assert!(began.elapsed() < LIMIT, "there are more and more of them");
        assert_eq!(desktop.flip(copy_of(1, SCREEN)), Status::UNSUCCESSFUL);
        std::thread::sleep(Duration::from_millis(50));
    }
    *desktop.guest.device.screens_copies.lock().unwrap() = ScreensCopies::Made;
    desktop.is_spent();
}

#[test]
fn after_a_surface_of_the_screens_that_does_not_open_the_card_gets_no_copy() {
    let mut desktop = Desktop::new();
    assert_eq!(desktop.copy(duplicate(1)), Status::SUCCESS);
    // Its handle is to something else.
    desktop.guest.device.put(20, primary(Vendor::Amd, 20, SCREEN));
    assert_eq!(desktop.flip(copy_of(20, SCREEN)), Status::UNSUCCESSFUL);
    assert!(desktop.guest.device.has_note("the surface doesn't open"));
    desktop.is_spent();
}

#[test]
fn a_copy_that_waits_when_one_before_it_fails_is_not_made_either() {
    let mut desktop = Desktop::new();
    desktop.painter.draw(&desktop.primaries[0], 11);
    desktop.guest.device.put(20, primary(Vendor::Amd, 20, SCREEN));
    desktop.guest.device.card().work.stop();
    let answers = [20, 1].map(|source| desktop.guest.flip(source));
    assert!(answers.iter().all(|answer| answer.recv_timeout(A_MOMENT).is_err()));
    desktop.guest.device.reach(u64::MAX);
    for answer in answers {
        assert_eq!(answer.recv_timeout(LIMIT), Ok(Some(Status::UNSUCCESSFUL)));
    }
    assert!(desktop.in_pages().iter().all(|&pixel| pixel == 0));
    desktop.is_spent();
}

/// Direct3D goes by what the surface is, and not by what the guest says of it.
#[test]
fn a_screen_that_is_smaller_than_it_says_is_refused() {
    let mut desktop = Desktop::new();
    let small = desktop.painter.canvas((400, 300));
    desktop.guest.device.card().handles.insert(at(20), Arc::clone(&small.handle));
    desktop.guest.device.put(20, primary(Vendor::Amd, 20, SCREEN));
    assert_eq!(desktop.flip(copy_of(20, SCREEN)), Status::NOT_SUPPORTED);
    assert!(desktop.guest.device.has_note("to Direct3D it is 400x300"));
    assert!(desktop.in_pages().iter().all(|&pixel| pixel == 0));
    assert_eq!(desktop.flip(copy_of(1, SCREEN)), Status::SUCCESS);
}

/// What the graphics driver's data says is one thing, and what Direct3D opens another.
#[test]
fn a_surface_that_is_not_what_it_was_said_to_be_is_refused() {
    let mut desktop = Desktop::new();
    let drawn = desktop.painter.draw(&desktop.primaries[0], 9);
    let shared = D3D11_RESOURCE_MISC_SHARED;
    let small = desktop.painter.canvas((400, 300));
    let of_format = |format| desktop.painter.canvas_of(&Painter::desc(SCREEN, format, shared));
    let other_pixels = of_format(DXGI_FORMAT_R8G8B8A8_UNORM);
    let no_screens = of_format(DXGI_FORMAT_R32_FLOAT);
    let several = D3D11_TEXTURE2D_DESC { ArraySize: 2, ..Painter::desc(SCREEN, BGRA, shared) };
    let several = desktop.painter.canvas_of(&several);
    for (number, canvas, says) in [
        (20, &small, "800x600 and 400x300"),
        (21, &other_pixels, "format 87 doesn't go to 28"),
        (22, &no_screens, "format 87 doesn't go to 41"),
        (23, &several, "no plain picture"),
    ] {
        desktop.put(number, canvas);
        desktop.guest.device.put(number, of_direct3d(number, SCREEN));
        let copy = CopyToStaging { target: number, ..duplicate(1) };
        assert_eq!(desktop.copy(copy), Status::NOT_SUPPORTED, "{says}");
        assert!(desktop.guest.device.has_note(says), "{says}");
    }
    // A handle to something else.
    desktop.guest.device.put(24, of_direct3d(24, SCREEN));
    assert_eq!(desktop.copy(CopyToStaging { target: 24, ..duplicate(1) }), Status::NOT_SUPPORTED);
    assert!(desktop.guest.device.has_note("the target doesn't open"));
    desktop.guest.device.card().refuse_to_share = true;
    desktop.guest.device.put(25, of_direct3d(25, SCREEN));
    assert_eq!(desktop.copy(CopyToStaging { target: 25, ..duplicate(1) }), Status::NOT_SUPPORTED);
    assert!(desktop.guest.device.has_note("no handle"));
    desktop.guest.device.card().refuse_to_share = false;

    assert_eq!(desktop.copy(duplicate(1)), Status::SUCCESS);
    assert!(desktop.painter.look(&desktop.duplicate) == drawn, "the card is still there");
}

#[test]
fn a_surface_that_is_the_programs_own_needs_no_primary() {
    let mut desktop = Desktop::new();
    let window = desktop.painter.canvas((320, 200));
    let target = desktop.painter.canvas((320, 200));
    let drawn = desktop.painter.draw(&window, 10);
    desktop.put(20, &window);
    desktop.put(21, &target);
    let present = CopyToStaging { target: 21, private_size: 64, ..copy_of(20, (320, 200)) };
    assert_eq!(desktop.copy(present), Status::SUCCESS);
    assert!(desktop.painter.look(&target) == drawn);
}

#[test]
fn only_some_surfaces_stay_open_and_none_after_a_rest() {
    let mut desktop = Desktop::new();
    let drawn = desktop.painter.draw(&desktop.primaries[0], 11);
    let targets: Vec<_> = (0..MOST_OPEN as u32 + 2)
        .map(|index| {
            let canvas = desktop.painter.canvas(SCREEN);
            let alive = desktop.put(30 + index, &canvas);
            (30 + index, canvas, alive)
        })
        .collect();
    for (number, canvas, _) in &targets {
        assert_eq!(desktop.copy(CopyToStaging { target: *number, ..duplicate(1) }), Status::SUCCESS);
        assert!(desktop.painter.look(canvas) == drawn);
    }
    // The guest destroys them all. Those that are open are held, and one place is the primary's.
    desktop.guest.device.card().allocations.retain(|number, _| *number < 30);
    let held = || targets.iter().filter(|(_, _, alive)| Arc::strong_count(alive) > 1).count();
    assert_eq!(held(), MOST_OPEN - 1);
    let began = Instant::now();
    while held() > 0 {
        assert!(began.elapsed() < LIMIT, "they stay open");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(began.elapsed() + Duration::from_millis(500) > REST, "that was no rest");
    assert_eq!(desktop.copy(duplicate(1)), Status::SUCCESS);
    assert!(desktop.painter.look(&desktop.duplicate) == drawn, "after the rest");
}

/// The surfaces that Windows makes for a program that duplicates the screen are guarded by such a mutex. In the
/// guest its own kernel holds that during the copy.
#[test]
fn a_mutex_on_the_target_is_not_in_the_way() {
    let mut desktop = Desktop::new();
    let drawn = desktop.painter.draw(&desktop.primaries[0], 12);
    let guarded = Painter::desc(SCREEN, BGRA, D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX);
    let guarded = desktop.painter.canvas_of(&guarded);
    desktop.put(20, &guarded);
    assert_eq!(desktop.copy(CopyToStaging { target: 20, ..duplicate(1) }), Status::SUCCESS);
    let mutex: windows::Win32::Graphics::Dxgi::IDXGIKeyedMutex = guarded.texture.cast().unwrap();
    // SAFETY: no memory is passed.
    unsafe { mutex.AcquireSync(0, 1000) }.unwrap();
    assert!(desktop.painter.look(&guarded) == drawn);
}

const LOSS: &str = "picture::direct3d::tests::the_loss_of_the_card";

/// In a process of its own, as all of a process loses that card at once.
#[test]
fn a_card_that_is_lost_comes_back_for_windows_pictures() {
    let tests = std::env::current_exe().unwrap();
    let ran = Command::new(tests).args(["--exact", LOSS, "--ignored", "--nocapture"]).output().unwrap();
    let said = String::from_utf8_lossy(&ran.stdout).into_owned() + &String::from_utf8_lossy(&ran.stderr);
    assert!(ran.status.success() && said.contains("1 passed"), "{said}");
}

#[test]
#[ignore = "a_card_that_is_lost_comes_back_for_windows_pictures runs it"]
fn the_loss_of_the_card() {
    let mut desktop = Desktop::new();
    assert_eq!(desktop.copy(duplicate(1)), Status::SUCCESS);
    let began = Instant::now();
    let device: ID3D12Device5 = Direct3D::on(desktop.painter.luid).unwrap().device.cast().unwrap();
    // SAFETY: no memory is passed.
    unsafe { device.RemoveDevice() };
    // A process has one device for each card, so there is no new one for as long as somebody holds the lost one.
    drop(device);
    assert_eq!(desktop.copy(duplicate(1)), Status::NOT_SUPPORTED);
    assert!(desktop.guest.device.has_note("the card was lost"));
    // The surfaces went with it, and the guest makes new ones.
    let painter = Painter::new();
    let [from, to] = [20, 21].map(|number| {
        let canvas = painter.canvas(SCREEN);
        desktop.put(number, &canvas);
        canvas
    });
    let drawn = painter.draw(&from, 5);
    let present = CopyToStaging { target: 21, private_size: 64, ..copy_of(20, SCREEN) };
    loop {
        match desktop.copy(present) {
            Status::SUCCESS => break,
            Status::NOT_SUPPORTED if began.elapsed() < LIMIT => std::thread::sleep(A_MOMENT),
            status => panic!("{:#x}", status.0),
        }
    }
    assert!(painter.look(&to) == drawn);
    assert!(began.elapsed() >= Duration::from_secs(1), "it was tried again at once");
    // The screen's own gets no more.
    assert_eq!(refused(&desktop.guest.flip(1)), Status::UNSUCCESSFUL);
}
