use std::cell::Cell;
use std::os::windows::io::{AsHandle, OwnedHandle};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

use guesthouse_messages::queue::Rectangle;
use guesthouse_messages::standard::StandardSurface;
use guesthouse_surface_data_core::amd::allocation::Surface;
use guesthouse_surface_data_core::amd::allocation::sample::{Builder, surface};

use super::*;
use crate::copier::wire::{Model, NotMade, Order};
use crate::copier::{Copier, Surface as Given};
use crate::driver::{NewAllocation, NewAllocations};
use crate::kernel::{Call, Graphics, Windows};
use crate::picture::alone::{Drawing, warp};
use crate::picture::direct3d::Direct3D;
use crate::picture::pages::{View, section};

mod on_a_card;

const REAL: Size = (208, 112);
const SAID: Size = (208 * 16, 112 * 16);

/// The surface again, with this instead of each word of Direct3D's data.
fn made_with(
    driver: &Driver,
    device: u32,
    like: BorrowedHandle<'_>,
    change: impl Fn(u32) -> u32,
) -> OwnedHandle {
    let words = |data: &[u8]| {
        let words = data.chunks(4).map(|word| match word.try_into() {
            Ok(word) => change(u32::from_le_bytes(word)).to_le_bytes().to_vec(),
            Err(_) => word.to_vec(),
        });
        words.flatten().collect()
    };
    made_of(driver, device, like, words)
}

/// The surface again, with other data of Direct3D's.
fn made_of(
    driver: &Driver,
    device: u32,
    like: BorrowedHandle<'_>,
    data: impl Fn(&[u8]) -> Vec<u8>,
) -> OwnedHandle {
    let like = Share { handle: like.try_clone_to_owned().unwrap(), kind: SharedKind::Resource };
    let real = driver.open_resource(device, &like, 1).unwrap();
    let runtime_data = data(&real.runtime_data);
    let private_data = real.each[0].1.clone();
    let new = NewAllocations {
        device,
        resource: 0,
        flags: 0x43,
        runtime_data: &runtime_data,
        resource_data: &real.resource_data,
        each: vec![NewAllocation { flags: 0, private_data }],
    };
    let made = driver.create_allocations(new).unwrap();
    driver.share(made.resource).unwrap()
}

/// Windows counts a process' memory, and the other tests here use the renderer too. So this one has a process of its
/// own, which is this program again.
const ALONE: &str = "GUESTHOUSE_TEST_MEASURES_ALONE";

/// Whether this is that process. If it isn't, it has run the test there.
fn is_alone(test: &str) -> bool {
    if std::env::var_os(ALONE).is_some() {
        return true;
    }
    let name = format!("copier::measure::tests::{test}");
    let mut again = std::process::Command::new(std::env::current_exe().unwrap());
    let ended = again.args(["--exact", &name, "--nocapture"]).env(ALONE, "1").output().unwrap();
    let said = String::from_utf8_lossy(&ended.stdout) + String::from_utf8_lossy(&ended.stderr);
    assert!(ended.status.success() && said.contains("1 passed"), "{said}");
    println!("{said}");
    false
}

fn check(measure: &mut Measure, surface: BorrowedHandle<'_>, size: Size) -> Result<Measured, Not> {
    measure.check(surface, size, None, Instant::now() + PATIENCE)
}

#[test]
fn a_surface_with_less_memory_than_direct3d_takes_is_refused() {
    let has_room = |there, taken| crate::copier::has_room(there, taken).is_ok();
    assert!(has_room(0x20_0000, 0x20_0000) && has_room(0x20_0000, 0x1e_7800));
    assert!(!has_room(0x1f_4000, 0x20_0000) && !has_room(0x1f_0000, 0x20_0000));
}

/// Its data says a larger size than its memory has.
#[test]
fn a_surface_that_says_it_is_larger_than_its_memory_is_refused() {
    if !is_alone("a_surface_that_says_it_is_larger_than_its_memory_is_refused") {
        return;
    }
    let card = warp().unwrap();
    let drawing = Drawing::on(card, REAL).unwrap();
    let (driver, adapter) = software(warp().unwrap()).unwrap();
    let device = driver.create_device(adapter, 0).unwrap();
    let same = made_with(&driver, device, drawing.handle.as_handle(), |word| word);
    let larger = made_with(&driver, device, drawing.handle.as_handle(), |word| match word {
        208 | 112 => word * 16,
        word => word,
    });
    let zeros = made_of(&driver, device, drawing.handle.as_handle(), |data| vec![0; data.len()]);
    let direct3d = Direct3D::on(card).unwrap();
    assert_eq!(direct3d.open_handle(same.as_handle()).unwrap().size, REAL);
    assert_eq!(direct3d.open_handle(larger.as_handle()).unwrap().size, SAID, "it doesn't say so");

    let (driver, adapter) = software(warp().unwrap()).unwrap();
    let mut measure = Measure::new(driver, adapter, None).unwrap();
    measure.is_alone = true;
    let right = Ok(Measured { there: 0x20000, needed: 208 * 112 * 4, by_pixels: 0 });
    assert_eq!(check(&mut measure, drawing.handle.as_handle(), REAL), right);
    assert_eq!(check(&mut measure, same.as_handle(), REAL), right);
    let refused = check(&mut measure, larger.as_handle(), SAID).unwrap_err();
    let why = "the surface isn't what it's said to be: it has 0x20000 bytes of memory and needs 0x16c0000";
    assert_eq!(refused, Not::Ever(why.into()));
    assert!(check(&mut measure, drawing.handle.as_handle(), (208, 112 * 4)).is_err());
    let refused = check(&mut measure, zeros.as_handle(), REAL).unwrap_err();
    let why = "the surface isn't what it's said to be: its data isn't Direct3D's";
    assert_eq!(refused, Not::Ever(why.into()));
    // Others that come and go meanwhile make it look neither larger nor smaller.
    let over = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let other = Drawing::on(card, (1024, 768)).unwrap();
            let other = Share { handle: other.handle.try_clone().unwrap(), kind: SharedKind::Resource };
            let (driver, adapter) = software(card).unwrap();
            let device = driver.create_device(adapter, 0).unwrap();
            let paging = driver.create_paging_queue(device, 0).unwrap();
            while !over.load(std::sync::atomic::Ordering::Relaxed) {
                let opened = driver.open_resource(device, &other, 1).unwrap();
                let _ = driver.make_resident(paging.handle, &[opened.each[0].0], 0);
                driver.destroy_allocations(device, opened.resource, &[]).unwrap();
            }
        });
        let (mut measured, mut wrong) = (0, 0);
        for round in 0..100 {
            match check(&mut measure, same.as_handle(), REAL) {
                Ok(it) => {
                    if it.there == 0x20000 {
                        measured += 1
                    } else {
                        wrong += 1
                    }
                }
                Err(Not::Now(_)) => {}
                Err(not) => panic!("{not:?}"),
            }
            // It goes by the same number.
            assert!(round % 4 > 0 || check(&mut measure, larger.as_handle(), SAID).is_err());
        }
        over.store(true, std::sync::atomic::Ordering::Relaxed);
        println!("{measured} of 100 could be measured, {wrong} wrong");
        assert_eq!(wrong, 0);
    });
    // Hardly any can be while the other one is at it all the time, and each can after that.
    assert_eq!(check(&mut measure, same.as_handle(), REAL), right);
}

/// A copier with these surfaces, which have the numbers from 0 on.
fn copier_with(mut measure: Measure, surfaces: Vec<OwnedHandle>) -> Copier {
    measure.is_alone = true;
    let direct3d = Direct3D::on(warp().unwrap()).unwrap();
    let surfaces = (0..).zip(surfaces.into_iter().map(Given::new)).collect();
    let buffer = View::of(section(0x1000).unwrap().as_handle()).unwrap();
    Copier { direct3d, measure, told: 0, surfaces, buffer: Some(buffer) }
}

fn order(surface: u64, size: Size) -> Order {
    let part = Rectangle { left: 0, top: 0, right: 4, bottom: 4 };
    Order { number: 1, surface, size, part, pitch: None, within: 2000 }
}

#[test]
fn a_surface_is_only_good_for_the_size_it_was_measured_for() {
    if !is_alone("a_surface_is_only_good_for_the_size_it_was_measured_for") {
        return;
    }
    let drawing = Drawing::on(warp().unwrap(), REAL).unwrap();
    let (driver, adapter) = software(warp().unwrap()).unwrap();
    let device = driver.create_device(adapter, 0).unwrap();
    let larger = made_with(&driver, device, drawing.handle.as_handle(), |word| match word {
        208 | 112 => word * 16,
        word => word,
    });
    let same = made_with(&driver, device, drawing.handle.as_handle(), |word| word);
    let mut copier = copier_with(Measure::of_warp(warp().unwrap()).unwrap(), vec![larger, same]);
    let copies = Cell::new(0);
    let mut copy = |surface, size| {
        let before = copies.get();
        let made = copier.copy(&order(surface, size), |_| copies.set(copies.get() + 1));
        // The card gets nothing of one that is refused.
        assert_eq!(copies.get() - before, u32::from(made.is_ok()), "{made:?}");
        made.map(drop)
    };
    let refused = |why: &str| Err((NotMade::Refused, why.to_owned()));
    let too_small =
        "the surface isn't what it's said to be: it has 0x20000 bytes of memory and needs 0x16c0000";
    for _ in 0..2 {
        assert_eq!(copy(0, REAL), refused("to Direct3D it is 3328x1792"));
        assert_eq!(copy(0, SAID), refused(too_small));
        assert_eq!(copy(0, SAID), refused(too_small));
    }
    // An order that is wrong about a surface costs that copy and no other.
    assert_eq!(copy(1, SAID), refused(too_small));
    assert_eq!(copy(1, REAL), Ok(()));
    assert_eq!(copy(1, SAID), refused("to Direct3D it is 208x112"));
    assert_eq!(copy(1, REAL), Ok(()));
}

/// The guest's kernel can have a screen's surface without Direct3D's data.
#[test]
fn a_surface_that_direct3d_doesnt_know_costs_no_other_its_copies() {
    if !is_alone("a_surface_that_direct3d_doesnt_know_costs_no_other_its_copies") {
        return;
    }
    let drawing = Drawing::on(warp().unwrap(), REAL).unwrap();
    let (driver, adapter) = software(warp().unwrap()).unwrap();
    let device = driver.create_device(adapter, 0).unwrap();
    let unknown = made_of(&driver, device, drawing.handle.as_handle(), |_| Vec::new());
    let same = made_with(&driver, device, drawing.handle.as_handle(), |word| word);
    let mut copier = copier_with(Measure::of_warp(warp().unwrap()).unwrap(), vec![unknown, same]);
    for _ in 0..3 {
        let (kind, why) = copier.copy(&order(0, REAL), |_| {}).map(drop).unwrap_err();
        assert_eq!(kind, NotMade::Refused, "{why}");
        assert_eq!(why, "the surface doesn't open: Direct3D didn't make it");
        copier.copy(&order(1, REAL), |_| {}).unwrap();
    }
}

/// A card that takes its time, and gives memory back only after a while.
#[derive(Default)]
struct Slow {
    /// How long each surface takes, in ms.
    each: AtomicU64,
    /// How many times nothing is given back yet, and what is still to be given back.
    late: AtomicU32,
    owed: AtomicU32,
}

struct SlowCard(Windows, Arc<Slow>);

impl Graphics for SlowCard {
    unsafe fn call(&self, call: Call, block: *mut std::ffi::c_void) -> i32 {
        let Slow { each, late, owed } = &*self.1;
        if call == Call::MakeResident {
            std::thread::sleep(Duration::from_millis(each.load(Relaxed)));
        }
        if call == Call::Evict {
            if late.load(Relaxed) > 0 {
                late.fetch_sub(1, Relaxed);
                owed.fetch_add(1, Relaxed);
                return 0;
            }
            for _ in 0..owed.swap(0, Relaxed) {
                // SAFETY: as below. Windows counts how often a surface was asked for.
                unsafe { self.0.call(call, block) };
            }
        }
        // SAFETY: the caller's promise.
        unsafe { self.0.call(call, block) }
    }
}

fn slow_copier() -> (Copier, Arc<Slow>) {
    let slow = Arc::new(Slow::default());
    let drawing = Drawing::on(warp().unwrap(), REAL).unwrap();
    let (_, adapter) = software(warp().unwrap()).unwrap();
    let driver = Driver::new(Arc::new(SlowCard(Windows::load().unwrap(), slow.clone())));
    let measure = Measure::new(driver, adapter, None).unwrap();
    (copier_with(measure, vec![drawing.handle.try_clone().unwrap()]), slow)
}

#[test]
fn a_slow_moment_costs_one_copy() {
    if !is_alone("a_slow_moment_costs_one_copy") {
        return;
    }
    let (mut copier, slow) = slow_copier();
    let order = order(0, REAL);
    for each in [300, 400, 490] {
        slow.each.store(each, Relaxed);
        let begun = Instant::now();
        let (kind, why) = copier.copy(&order, |_| {}).unwrap_err();
        assert_eq!(kind, NotMade::Refused, "{why}");
        // Before a try, or in the middle of one.
        assert!(why.starts_with("the card takes too long to "), "{why}");
        assert!(begun.elapsed() < crate::copier::PATIENCE, "{:?}", begun.elapsed());
    }
    slow.each.store(0, Relaxed);
    let (kind, why) =
        copier.copy(&order, |_| std::thread::sleep(crate::copier::PATIENCE)).map(drop).unwrap_err();
    assert_eq!((kind, &*why), (NotMade::Refused, "the calls before the copy took too long"));
    // It's measured by now, so this is only the copy.
    slow.each.store(490, Relaxed);
    copier.copy(&order, |_| {}).unwrap();
}

#[test]
fn memory_that_goes_late_is_no_sign_of_a_small_surface() {
    if !is_alone("memory_that_goes_late_is_no_sign_of_a_small_surface") {
        return;
    }
    let (mut copier, slow) = slow_copier();
    // Never, for as long as it's looked at.
    slow.late.store(TRIES, Relaxed);
    let (kind, why) = copier.copy(&order(0, REAL), |_| {}).map(drop).unwrap_err();
    assert_eq!(kind, NotMade::Refused, "{why}");
    assert!(why.contains("can't be told"), "{why}");
    let tries = copier.measure.tries();
    assert!(tries.starts_with("0x20000/0x0, 0x0/0x0, 0x0/0x0"), "{tries}");
    // Then after a few times. The surface was closed since, and what it had is gone with that.
    slow.owed.store(0, Relaxed);
    slow.late.store(10, Relaxed);
    copier.copy(&order(0, REAL), |_| {}).unwrap();
    let tries = copier.measure.tries();
    assert!(tries.ends_with(&["0x20000/0x20000"; ENOUGH as usize].join(", ")), "{tries}");
}

#[test]
fn what_is_no_surface_is_a_failure() {
    let (driver, adapter) = software(warp().unwrap()).unwrap();
    let mut measure = Measure::new(driver, adapter, None).unwrap();
    let section = crate::picture::pages::section(0x1000).unwrap();
    assert!(check(&mut measure, section.as_handle(), REAL).is_err_and(|not| matches!(not, Not::Failed(_))));
}

#[test]
fn the_drivers_data_has_to_say_the_same_size() {
    let primary = StandardSurface {
        kind: 1,
        width: 1024,
        height: 768,
        format: 21,
        pitch: 4096,
        refresh: (60, 1),
        source: 0,
    };
    let data = crate::picture::describe::describe(Vendor::Amd, &primary).unwrap();
    assert_eq!(needed(Some(Vendor::Amd), &data, (1024, 768)), Ok(4096 * 768));
    for size in [(1024, 769), (1025, 768), (512, 768)] {
        assert!(needed(Some(Vendor::Amd), &data, size).unwrap_err().contains("says 1024x768"));
    }
    assert!(needed(Some(Vendor::Amd), &data[..100], (1024, 768)).is_err());
    assert_eq!(needed(None, &[], (10, 10)), Ok(400));
}

#[test]
fn the_drivers_data_has_to_have_room_for_its_own_layout() {
    let data = |size, pitch| {
        let surface = Surface { pitch, ..surface(1000, 500, 0) };
        Builder { surfaces: vec![surface], size, ..Builder::default() }.build()
    };
    let needed = |size, pitch| needed(Some(Vendor::Amd), &data(size, pitch), (1000, 500));
    // Rows as long as the picture is wide, then longer ones.
    for pitch in [4000, 4096] {
        assert_eq!(needed(pitch * 500, pitch as u32), Ok(pitch * 500));
        assert!(needed(pitch * 500 - 1, pitch as u32).unwrap_err().contains("for one of"), "{pitch}");
    }
    // It counts bytes, and no row is so short.
    for pitch in [1, 1000, 3999] {
        assert!(needed(0xffff_ffff, pitch).unwrap_err().contains("for a row of 0xfa0"), "{pitch}");
    }
    assert!(needed(0xffff_ffff, u32::MAX).unwrap_err().contains("for one of"));
}

#[test]
fn nvidias_data_has_to_have_room_for_its_own_layout_too() {
    use guesthouse_surface_data_core::nvidia::ALLOCATION_617 as AT;
    let surface = StandardSurface {
        kind: 1,
        width: 1920,
        height: 1080,
        format: 21,
        pitch: 7680,
        refresh: (60, 1),
        source: 0,
    };
    let data = crate::picture::describe::describe(Vendor::Nvidia, &surface).unwrap();
    let needed = |data: &[u8]| needed(Some(Vendor::Nvidia), data, (1920, 1080));
    let changed = |mut data: Vec<u8>, at: usize, value: u32| {
        data[at..at + 4].copy_from_slice(&value.to_le_bytes());
        data
    };
    let with = |at, value| changed(data.clone(), at, value);
    assert_eq!(needed(&data), Ok(7680 * 1152), "whole blocks");
    let no_blocks = with(AT.columns, 0);
    assert!(needed(&no_blocks).unwrap_err().contains("isn't known"), "tiled, and without blocks");
    assert_eq!(needed(&changed(no_blocks, AT.depth_bits, 4)), Ok(7680 * 1080), "rows in order");
    assert!(needed(&with(AT.pitch, 7000)).unwrap_err().contains("for a row of"));
    assert!(needed(&with(AT.rows, 8)).unwrap_err().contains("too few"));
    assert!(needed(&with(AT.tiling, 6)).unwrap_err().contains("aren't known"));
    assert!(needed(&with(AT.width, 1921)).unwrap_err().contains("says 1921x1080"));
    // A newer driver's data may be longer, and its numbers in other places.
    assert!(needed(&[&data[..], &[0; 8]].concat()).unwrap_err().contains("isn't known"));
}

#[test]
fn a_tiled_picture_has_whole_tiles() {
    let needed = |size: Size, pitch, tiling| {
        let surface = Surface { pitch, ..surface(size.0, size.1, tiling) };
        let data = Builder { surfaces: vec![surface], size: 0x100_0000, ..Builder::default() }.build();
        needed(Some(Vendor::Amd), &data, size)
    };
    // Sizes with whole tiles below the picture.
    assert_eq!(needed((800, 600), 3584, 27), Ok(0x230000));
    assert_eq!(needed((800, 600), 3584, 0), Ok(3584 * 600));
    assert_eq!(needed((1024, 768), 4096, 27), Ok(0x300000));
    assert_eq!(needed((64, 64), 256, 0), Ok(0x4000));
    for (tiling, rows) in [(1, 600), (2, 608), (3, 640), (4, 768), (6, 608), (10, 640), (22, 608), (31, 768)]
    {
        assert_eq!(needed((800, 600), 3584, tiling), Ok(3584 * rows), "{tiling}");
    }
    for tiling in [8, 12, 13, 15, 16, 19, 20, 24, 28, 32, u32::MAX] {
        assert!(needed((800, 600), 3584, tiling).unwrap_err().contains("isn't known"), "{tiling}");
    }
}

#[test]
fn rows_have_to_be_as_the_driver_says_too() {
    let data = |change: fn(&mut Surface), size| {
        let mut one = Surface { pitch: 3328, format: 21, ..surface(800, 600, 0) };
        change(&mut one);
        Builder { surfaces: vec![one], size, ..Builder::default() }.build()
    };
    let needed = |data: &[u8], size, pitch| needed_in_rows(Some(Vendor::Amd), data, size, pitch);
    // With more memory than the rows need, as a program's driver makes one.
    let good = data(|_| {}, 0x20_0000);
    assert_eq!(needed(&good, (800, 600), 3328), Ok(3328 * 600));
    for (size, pitch) in [((800, 599), 3328), ((799, 600), 3328), ((800, 600), 3584), ((800, 600), 0)] {
        assert!(needed(&good, size, pitch).unwrap_err().contains("its driver says"), "{size:?} {pitch}");
    }
    for wrong in [
        data(|it| it.swizzle_mode = 27, 0x20_0000),
        data(|it| it.format = 28, 0x20_0000),
        data(|_| {}, 3328 * 600 - 1),
        Vec::new(),
    ] {
        assert!(needed(&wrong, (800, 600), 3328).unwrap_err().contains("its driver says"));
    }
    // Rows that the driver may have, and no card copies.
    let odd = data(|it| it.pitch = 3204, 0x20_0000);
    assert!(needed(&odd, (800, 600), 3204).unwrap_err().contains("no card copies"));
    assert!(needed_in_rows(Some(Vendor::Nvidia), &good, (800, 600), 3328).is_err());
    assert_eq!(needed_in_rows(None, &[], (800, 600), 3328), Ok(3328 * 600));
    assert!(needed_in_rows(None, &[], (800, 600), 3200).is_err());
}

/// A surface with its rows in order as a program's process makes it: by the copier's own model.
struct Modelled {
    copier: Copier,
    pixels: Vec<u8>,
    _drawing: Drawing,
}

/// Longer than the picture is wide.
const PITCH: u32 = 1024;

/// The surfaces are the one that was drawn on and one that was made with this instead of the model.
fn modelled(data: impl Fn(Vec<u8>) -> Vec<u8>) -> Modelled {
    modelled_as(REAL, PITCH, data)
}

fn modelled_as(size: Size, pitch: u32, data: impl Fn(Vec<u8>) -> Vec<u8>) -> Modelled {
    let mut drawing = Drawing::in_rows(warp().unwrap(), size, pitch).unwrap();
    let pixels = crate::picture::alone::picture(size, 1);
    drawing.draw(&pixels).unwrap();
    let mut copier = copier_with(Measure::of_warp(warp().unwrap()).unwrap(), Vec::new());
    let model = copier.model(&Model { number: 1, size, pitch: Some(pitch) }).unwrap();
    let (driver, adapter) = software(warp().unwrap()).unwrap();
    let device = driver.create_device(adapter, 0).unwrap();
    let made = made_of(&driver, device, drawing.handle.as_handle(), |_| data(model.clone()));
    let surfaces = [drawing.handle.try_clone().unwrap(), made];
    copier.surfaces = (0..).zip(surfaces.into_iter().map(Given::new)).collect();
    let bytes = pixels.len().max(0x10_0000) as u64;
    copier.buffer = Some(View::of(section(bytes).unwrap().as_handle()).unwrap());
    Modelled { copier, pixels, _drawing: drawing }
}

#[test]
fn a_part_of_a_surface_in_rows_comes_right() {
    if !is_alone("a_part_of_a_surface_in_rows_comes_right") {
        return;
    }
    let Modelled { mut copier, pixels, _drawing } = modelled(|data| data);
    for part in [[0, 0, 208, 112], [3, 5, 100, 112], [207, 111, 208, 112]] {
        let [left, top, right, bottom] = part;
        let part = Rectangle { left, top, right, bottom };
        let order = Order { part, pitch: Some(PITCH), ..order(0, REAL) };
        let made = copier.copy(&order, |_| {}).unwrap();
        assert_eq!((made.format, made.has_red_first), (87, false));
        let row = (right - left) as usize * PIXEL;
        let there = copier.buffer.as_ref().unwrap().at(0, row * (bottom - top) as usize).unwrap();
        for y in 0..(bottom - top) as usize {
            // SAFETY: in the buffer, which nobody writes to now.
            let is = unsafe { std::slice::from_raw_parts(there.wrapping_add(y * row), row) };
            let from = ((top as usize + y) * REAL.0 as usize + left as usize) * PIXEL;
            assert_eq!(is, &pixels[from..from + row], "row {y} of {part:?}");
        }
    }
    // The other one is as good, though nothing was drawn on it.
    copier.copy(&Order { pitch: Some(PITCH), ..order(1, REAL) }, |_| {}).unwrap();
}

/// The sizes that most guests have. Also the first copy, with all that is looked at before it, has to come within the
/// time that the guest waits, or it's refused. How long each took is in the test's output.
#[test]
fn a_whole_screen_comes_right_and_in_time() {
    if !is_alone("a_whole_screen_comes_right_and_in_time") {
        return;
    }
    for (width, height) in [(1920, 1080), (2560, 1440)] {
        let (size, pitch) = ((width, height), width * PIXEL as u32);
        let Modelled { mut copier, pixels, _drawing } = modelled_as(size, pitch, |data| data);
        let part = Rectangle { left: 0, top: 0, right: width as i32, bottom: height as i32 };
        let order = Order { part, pitch: Some(pitch), within: 2000, ..order(0, size) };
        let mut took = Vec::new();
        for _ in 0..50 {
            let begun = Instant::now();
            let made = copier.copy(&order, |_| {}).unwrap();
            took.push((begun.elapsed().as_micros(), made.by_card, made.by_processor));
            let there = copier.buffer.as_ref().unwrap().at(0, pixels.len()).unwrap();
            // SAFETY: in the buffer, which nobody writes to now.
            let is = unsafe { std::slice::from_raw_parts_mut(there, pixels.len()) };
            assert!(*is == *pixels, "{width}x{height}");
            is.fill(0);
        }
        let first = took.remove(0);
        took.sort_unstable();
        let (half, last) = (took[took.len() / 2], took[took.len() - 1]);
        println!("{width}x{height}, in all, by the card and by the processor, in microseconds:");
        println!("  the first {first:?}, half of the others up to {half:?}, all up to {last:?}");
    }
}

#[test]
fn a_surface_in_rows_is_only_good_for_these_rows() {
    if !is_alone("a_surface_in_rows_is_only_good_for_these_rows") {
        return;
    }
    // The second says that it's a buffer of another length.
    let length = PITCH * REAL.1;
    let Modelled { mut copier, _drawing, .. } = modelled(|data| {
        let word = |word: &[u8]| {
            if word == length.to_le_bytes() { (length * 16).to_le_bytes().to_vec() } else { word.to_vec() }
        };
        data.chunks(4).flat_map(word).collect()
    });
    let mut refused = |surface, size, pitch| {
        let order = Order { pitch, ..order(surface, size) };
        let (kind, why) = copier.copy(&order, |_| panic!("the card got it")).map(drop).unwrap_err();
        assert_eq!(kind, NotMade::Refused, "{why}");
        why
    };
    for _ in 0..2 {
        assert!(refused(1, REAL, Some(PITCH)).contains("not a buffer of 0x1c000 bytes"));
        assert!(refused(0, REAL, None).contains("no plain picture"));
        assert!(refused(0, REAL, Some(PITCH * 2)).contains("0x38000"));
        assert!(refused(0, (208, 111), Some(PITCH)).contains("not a buffer of"));
    }
    let right = Order { pitch: Some(PITCH), ..order(0, REAL) };
    copier.copy(&right, |_| {}).unwrap();
    // And once it's known.
    for (size, pitch) in [(REAL, None), (REAL, Some(PITCH * 2)), ((208, 111), Some(PITCH))] {
        let (kind, why) = copier.copy(&Order { size, pitch, ..right }, |_| {}).map(drop).unwrap_err();
        assert_eq!((kind, &*why), (NotMade::Refused, "the surface isn't one with such rows"));
    }
    copier.copy(&right, |_| {}).unwrap();
}

#[test]
fn a_copy_that_would_come_too_late_isnt_begun() {
    if !is_alone("a_copy_that_would_come_too_late_isnt_begun") {
        return;
    }
    let Modelled { mut copier, _drawing, .. } = modelled(|data| data);
    let order = Order { pitch: Some(PITCH), ..order(0, REAL) };
    for within in [0, 1, 400] {
        let (kind, why) = copier.copy(&Order { within, ..order }, |_| {}).map(drop).unwrap_err();
        assert_eq!(kind, NotMade::Refused, "{why}");
        assert!(why.contains("too long"), "{why}");
    }
    // The last of these had the time to measure it, or this one does.
    copier.copy(&Order { within: 1900, ..order }, |_| {}).unwrap();
}
