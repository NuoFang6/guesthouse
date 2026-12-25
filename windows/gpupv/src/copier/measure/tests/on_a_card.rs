//! Whether a screen's surface that no Direct3D made comes out right if it's made with what the copier's own Direct3D
//! writes about such a picture.
//!
//! In a usual run of the tests Windows' own renderer does it. With `GUESTHOUSE_GPU_CARD=nvidia` it's the PC's own
//! card, `GUESTHOUSE_GPU_STEP` is `screen`, and `GUESTHOUSE_GPU_LOG` names a file that isn't there yet.
//! Each line is on the disk before what it announces is done.

use std::fs::{File, OpenOptions};
use std::io::Write;

use super::*;
use crate::copier::wire::Screen;
use crate::copier::{Started, has_room, not_read, open, start};

const SCREEN: Size = (800, 600);

struct Log(Option<File>);

impl Log {
    fn note(&mut self, what: impl std::fmt::Display) {
        if let Some(file) = &mut self.0 {
            writeln!(file, "{what}").unwrap();
            file.sync_all().unwrap();
        }
        println!("{what}");
    }
}

/// How many bytes of the copy aren't as in the picture.
fn wrong_bytes(copier: &Copier, picture: &[u8]) -> usize {
    let there = copier.buffer.as_ref().unwrap().at(0, picture.len()).unwrap();
    // SAFETY: in the buffer, which nobody writes to now.
    let is = unsafe { std::slice::from_raw_parts(there, picture.len()) };
    is.iter().zip(picture).filter(|(is, wanted)| is != wanted).count()
}

fn run(card: Option<Vendor>, mut log: Log) {
    log.note("to do: open the card, with Direct3D 12");
    let screen = card.map_or(Screen::Warp, |vendor| Screen::Card(vendor, None));
    let Started { direct3d, mut measure, name } = start(screen).unwrap();
    measure.is_alone = true;
    log.note(format_args!("  {name}"));
    let (luid, bytes) = (direct3d.luid(), SCREEN.0 as usize * SCREEN.1 as usize * PIXEL);
    let buffer = Some(View::of(section(bytes as u64).unwrap().as_handle()).unwrap());
    let mut copier = Copier { direct3d, measure, told: 0, surfaces: Default::default(), buffer };
    log.note("to do: ask what Direct3D writes about such a picture");
    let model = copier.model(&Model { number: 1, size: SCREEN, pitch: None }).unwrap();
    log.note(format_args!("  {} bytes", model.len()));
    let mut drawing = Drawing::on(luid, SCREEN).unwrap();

    // One with the data that our own Direct3D's driver has for it, and one as a guest's kernel makes it.
    let mut datas = Vec::new();
    let like = Share { handle: drawing.handle.try_clone().unwrap(), kind: SharedKind::Resource };
    let like = copier.measure.driver.open_resource(copier.measure.device, &like, 1).unwrap();
    datas.push(("its driver's own data", like.each[0].1.clone(), like.resource_data));
    if card == Some(Vendor::Nvidia) {
        let (refresh, source) = ((60, 1), 0);
        let (width, height) = SCREEN;
        let kernels = StandardSurface { kind: 1, width, height, format: 21, pitch: 0, refresh, source };
        let data = nvidia::standard::data(&nvidia::ALLOCATION_617, &kernels).unwrap();
        datas.push(("the data of a guest's kernel", data, Vec::new()));
    }
    let mut wrong = 0;
    for (number, (what, private_data, resource_data)) in (0..).zip(datas) {
        log.note(format_args!("to do: make a surface with {what}, and the model"));
        let driver = &copier.measure.driver;
        let made = driver.create_allocations(NewAllocations {
            device: copier.measure.device,
            resource: 0,
            flags: 0x43,
            runtime_data: &model,
            resource_data: &resource_data,
            each: vec![NewAllocation { flags: 0, private_data }],
        });
        let surface = match made {
            Ok(made) => driver.share(made.resource).unwrap(),
            Err(status) => {
                log.note(format_args!("  WRONG: refused with {:#x}", status.0));
                wrong += 1;
                continue;
            }
        };
        log.note("  to do: measure it");
        let measured = copier.measure.check(surface.as_handle(), SCREEN, None, Instant::now() + PATIENCE);
        log.note(format_args!("  {measured:x?}, tries {}", copier.measure.tries()));
        let Ok(measured) = measured else {
            wrong += 1;
            continue;
        };
        log.note("  to do: open it with Direct3D 12");
        let opened = open(&copier.direct3d, surface.as_handle(), &order(number, SCREEN));
        let fits = opened.and_then(|(_, taken)| {
            if card.is_some() { has_room(measured.there, taken).map(|()| taken) } else { Ok(taken) }
        });
        match fits {
            Ok(taken) => log.note(format_args!("  Direct3D would take {taken:#x} bytes")),
            Err(why) => {
                log.note(format_args!("  WRONG: {}", not_read(why).1));
                wrong += 1;
                continue;
            }
        }
        log.note("  to do: draw on it");
        if let Err(why) = drawing.turn_to(surface.as_handle()) {
            log.note(format_args!("  WRONG: {why}"));
            wrong += 1;
            continue;
        }
        copier.surfaces.insert(number, Given::new(surface));
        for round in 1..=3 {
            let picture = crate::picture::alone::picture(SCREEN, round);
            drawing.draw(&picture).unwrap();
            log.note(format_args!("  to do: copy {round}"));
            let part = Rectangle { left: 0, top: 0, right: SCREEN.0 as i32, bottom: SCREEN.1 as i32 };
            let made = copier.copy(&Order { part, ..order(number, SCREEN) }, |_| {});
            let made = made.map_err(|(kind, why)| format!("{kind:?}: {why}")).unwrap();
            let bytes = wrong_bytes(&copier, &picture);
            log.note(format_args!(
                "  format {}, {} us by the card, {bytes} wrong bytes",
                made.format, made.by_card
            ));
            wrong += usize::from(bytes != 0);
        }
    }
    log.note(format_args!("{wrong} things are wrong"));
    log.note("this step is done");
    assert_eq!(wrong, 0);
}

#[test]
fn a_screens_surface_with_the_copiers_model_comes_right() {
    let given = |name: &str| std::env::var(name).ok();
    match given("GUESTHOUSE_GPU_CARD").as_deref() {
        None => {
            if is_alone("on_a_card::a_screens_surface_with_the_copiers_model_comes_right") {
                run(None, Log(None));
            }
        }
        Some("nvidia") => {
            assert_eq!(given("GUESTHOUSE_GPU_STEP").as_deref(), Some("screen"));
            let log = given("GUESTHOUSE_GPU_LOG").expect("GUESTHOUSE_GPU_LOG: a file that isn't there yet");
            let log = OpenOptions::new().write(true).create_new(true).open(log).unwrap();
            run(Some(Vendor::Nvidia), Log(Some(log)));
        }
        Some(other) => panic!("this isn't asked of {other}"),
    }
}
