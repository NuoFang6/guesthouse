//! The screen's picture for the guest's kernel, on a surface of its own on the card: from the program's messages to the
//! pixels that its processor reads. In the copier's place is one that draws by itself.

use std::os::windows::io::{AsHandle, OwnedHandle};

use guesthouse_messages::allocation::PRIMARY;
use guesthouse_messages::standard::StandardSurface;

use super::picture::{NEW_RESOURCE, SHARED_PRIMARY, SIDES, STAGING, copy, description, surface};
use super::*;
use crate::copier::wire::{Made, Model, NotMade, Order};
use crate::kernel::Call;
use crate::picture::pages::{PIXEL, View, section};
use crate::picture::{CopierSays, Gpu, Said};

/// What the copier was asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Heard {
    Prepare,
    Open(u64),
    Forget,
    Copy(Order),
    Model(Model),
}

#[derive(Default)]
pub(super) struct Draws {
    heard: Mutex<Vec<Heard>>,
    /// It says no to these, for this reason.
    refuses: Mutex<Option<NotMade>>,
}

/// Of the picture, by the place in it. The fourth byte is different in each too.
pub(super) fn byte(at: usize) -> u8 {
    (at % 253) as u8 + 1
}

impl Copier for Draws {
    fn prepare(&self) {
        lock(&self.heard).push(Heard::Prepare);
    }

    fn open(&self, surface: u64, _handle: OwnedHandle) {
        lock(&self.heard).push(Heard::Open(surface));
    }

    fn forget(&self, _surface: u64) {
        lock(&self.heard).push(Heard::Forget);
    }

    fn copy(&self, order: Order, mut say: CopierSays) {
        lock(&self.heard).push(Heard::Copy(order));
        if let Some(kind) = *lock(&self.refuses) {
            return say(Said::Not(kind, "it doesn't want to".into()));
        }
        say(Said::Begun);
        let bytes = order.bytes().unwrap();
        let view = View::of(section(bytes).unwrap().as_handle()).unwrap();
        let first = view.at(0, bytes as usize).unwrap();
        for at in 0..bytes as usize {
            // SAFETY: a byte in a view that nobody else has yet.
            unsafe { first.add(at).write(byte(at)) };
        }
        let made = Made { format: 87, has_red_first: false, by_card: 1, by_processor: 1 };
        say(Said::Copied(made, Arc::new(view)));
    }

    fn model(&self, model: Model, mut say: CopierSays) {
        lock(&self.heard).push(Heard::Model(model));
        say(match *lock(&self.refuses) {
            Some(kind) => Said::Not(kind, "it doesn't want to".into()),
            None => Said::Model(vec![5; 100]),
        });
    }
}

pub(super) struct Desktop {
    pub guest: Guest,
    copier: Arc<Draws>,
    pub device: u32,
    pub context: u32,
    /// How many have the program's session before there is a copy.
    users: usize,
}

impl Desktop {
    fn new(limits: Limits) -> Self {
        Self::of(Guest::made(Vendor::Amd, 0x40, None, limits))
    }

    pub fn of(mut guest: Guest) -> Self {
        let copier = Arc::new(Draws::default());
        assert!(guest.window.copier.set(Arc::clone(&copier) as _).is_ok());
        let device = guest.device();
        let context = guest.context(device);
        let users = Arc::strong_count(&guest.program.session);
        Self { guest, copier, device, context, users }
    }

    /// The threads that copy keep the screen's surface for the next picture, and nobody waits for them at the end.
    pub fn finish(mut self) {
        let program = &mut self.guest.program;
        program.picture = crate::picture::start(Arc::clone(&program.session) as _);
        let until = Instant::now() + Duration::from_secs(20);
        while Arc::strong_count(&program.session) > self.users {
            assert!(Instant::now() < until, "a thread stays");
            std::thread::sleep(Duration::from_millis(1));
        }
        self.guest.finish();
    }

    pub fn made(&mut self, kind: u32, flags: u32) -> u32 {
        let private = description(&mut self.guest, kind);
        let answer = self.guest.ask(&surface(self.device, NEW_RESOURCE, flags, &private));
        assert_eq!(status_at(&answer, 0), Status::SUCCESS);
        entry(&answer, 0).handle
    }

    pub fn copy(&mut self, source: u32, target: u32) -> Status {
        self.guest.status(&copy(self.device, self.context, source, target))
    }

    /// All that the processor finds in a surface of so many bytes.
    pub fn reads(&self, surface: u32, bytes: usize) -> Vec<u8> {
        let session = &*self.guest.program.session;
        let mut all = vec![0xEE; bytes];
        assert_eq!(session.read_start(&session.hold(surface).unwrap(), &mut all), bytes);
        all
    }

    pub fn heard(&self) -> Vec<Heard> {
        std::mem::take(&mut lock(&self.copier.heard))
    }
}

#[test]
fn the_kernel_finds_the_screens_picture_on_its_surface_on_the_card() {
    let mut desktop = Desktop::new(Limits::default());
    // Whose rows are longer than its pixels need: 1280 pixels and what the driver adds.
    let private = description(&mut desktop.guest, STAGING);
    let rows = crate::picture::in_rows(Vendor::Amd, &private).unwrap();
    let (line, pitch) = (SIDES.0 as usize * PIXEL, rows.pitch as usize);
    let source = desktop.made(SHARED_PRIMARY, PRIMARY);
    let of_source = crate::picture::in_rows(Vendor::Amd, &description(&mut desktop.guest, SHARED_PRIMARY));
    let of_source = of_source.unwrap();
    let mut heard = desktop.heard();
    // It's asked to be ready again and again, as each question for a surface may be the first.
    heard.dedup();
    let [Heard::Prepare, Heard::Model(model), Heard::Prepare] = heard[..] else { panic!("{heard:?}") };
    assert_eq!((model.size, model.pitch), (SIDES, Some(of_source.pitch)));
    let session = Arc::clone(&desktop.guest.program.session);
    let held = session.hold(source).unwrap();
    assert_eq!(
        (held.rows, held.runtime_data.len()),
        (Some(of_source.pitch), 0),
        "the guest isn't told of it"
    );
    drop((held, session));

    let target = desktop.made(STAGING, 0);
    assert!(!desktop.heard().iter().any(|heard| matches!(heard, Heard::Model(_))), "it's no screen's");
    let bytes = pitch * SIDES.1 as usize;
    let before = desktop.reads(target, bytes);
    for round in 0..2 {
        assert_eq!(desktop.copy(source, target), Status::SUCCESS);
        let there = desktop.reads(target, bytes);
        for (y, row) in there.chunks(pitch).enumerate() {
            let is_right = row[..line].iter().enumerate().all(|(x, &is)| is == byte(y * line + x));
            assert!(is_right, "row {y} of round {round}");
            assert_eq!(row[line..], before[y * pitch..][line..pitch], "behind row {y}");
        }
    }
    let heard = desktop.heard();
    let [Heard::Open(1), Heard::Copy(first), Heard::Copy(second)] = heard[..] else { panic!("{heard:?}") };
    assert_eq!((first.surface, first.size, first.pitch), (1, SIDES, Some(of_source.pitch)));
    assert_eq!(second, Order { number: second.number, ..first });
    assert_ne!(first.number, second.number);
    desktop.finish();
}

/// NVIDIA's lies in blocks, and then the model is for a picture that lies as Direct3D wants it.
#[test]
fn a_screens_surface_in_blocks_has_a_model_without_rows() {
    let mut desktop = Desktop::of(Guest::made(Vendor::Nvidia, 0x40, None, Limits::default()));
    let private = of_a_window(Vendor::Nvidia);
    let answer = desktop.guest.ask(&surface(desktop.device, NEW_RESOURCE, PRIMARY, &private));
    assert_eq!(status_at(&answer, 0), Status::SUCCESS);
    let models: Vec<_> =
        desktop.heard().into_iter().filter(|heard| matches!(heard, Heard::Model(_))).collect();
    let [Heard::Model(model)] = models[..] else { panic!("{models:?}") };
    assert_eq!((model.size, model.pitch), (SIDES, None));
    let session = Arc::clone(&desktop.guest.program.session);
    let held = session.hold(entry(&answer, 0).handle).unwrap();
    assert_eq!((held.rows, held.runtime_data.len()), (None, 0), "the guest isn't told of it");
    drop((held, session));
    desktop.finish();
}

/// It never hears that a picture is there which isn't.
#[test]
fn without_a_copy_the_kernels_surface_stays_as_it_was() {
    let mut desktop = Desktop::new(Limits::default());
    let source = desktop.made(SHARED_PRIMARY, PRIMARY);
    let target = desktop.made(STAGING, 0);
    let before = desktop.reads(target, 0x1000);
    *lock(&desktop.copier.refuses) = Some(NotMade::Refused);
    assert_eq!(desktop.copy(source, target), Status::NOT_SUPPORTED);
    *lock(&desktop.copier.refuses) = Some(NotMade::NotYet);
    assert_eq!(desktop.copy(source, target), Status::UNSUCCESSFUL);
    assert!(desktop.reads(target, 0x1000) == before);
    // Neither was the card's fault.
    *lock(&desktop.copier.refuses) = None;
    assert_eq!(desktop.copy(source, target), Status::SUCCESS);
    assert!(desktop.reads(target, 0x1000) != before);
    *lock(&desktop.copier.refuses) = Some(NotMade::Failed);
    assert_eq!(desktop.copy(source, target), Status::UNSUCCESSFUL);
    *lock(&desktop.copier.refuses) = None;
    desktop.heard();
    assert_eq!(desktop.copy(source, target), Status::UNSUCCESSFUL, "it was the card's, so there is no other");
    assert!(desktop.heard().is_empty());
    desktop.finish();
}

/// And it hears of it, instead of finding nothing there.
#[test]
fn a_surface_that_the_processor_doesnt_reach_gets_no_picture() {
    let mut desktop = Desktop::new(Limits::default());
    let source = desktop.made(SHARED_PRIMARY, PRIMARY);
    desktop.guest.standin.fail_next(Call::Lock, Status::INVALID_PARAMETER);
    let target = desktop.made(STAGING, 0);
    assert_eq!(desktop.copy(source, target), Status::NOT_SUPPORTED);
    let other = desktop.made(STAGING, 0);
    assert_eq!(desktop.copy(source, other), Status::SUCCESS, "the next may go well");
    desktop.finish();
}

#[test]
fn a_surface_that_cant_be_shared_costs_no_other_its_copies() {
    let mut desktop = Desktop::new(Limits::default());
    let sources = [0; 2].map(|_| desktop.made(SHARED_PRIMARY, PRIMARY));
    let target = desktop.made(STAGING, 0);
    // The first copy has a fence shared too.
    assert_eq!(desktop.copy(sources[1], target), Status::SUCCESS);
    desktop.guest.standin.fail_next(Call::ShareObjects, Status::INVALID_PARAMETER);
    assert_eq!(desktop.copy(sources[0], target), Status::NOT_SUPPORTED);
    assert_eq!(desktop.copy(sources[1], target), Status::SUCCESS);
    assert_eq!(desktop.copy(sources[0], target), Status::SUCCESS, "it's tried again");
    desktop.finish();
}

#[test]
fn a_screens_surface_is_made_as_asked_if_there_is_no_model_for_it() {
    let mut desktop = Desktop::new(Limits::default());
    // The driver doesn't take it.
    desktop.guest.standin.fail_next(Call::CreateAllocation, Status::INVALID_PARAMETER);
    let without = desktop.made(SHARED_PRIMARY, PRIMARY);
    let rows = |desktop: &Desktop, surface| desktop.guest.program.session.hold(surface).unwrap().rows;
    assert_eq!(rows(&desktop, without), None);
    desktop.heard();
    // After three in a row that were in vain nobody asks any more, and nobody waits.
    *lock(&desktop.copier.refuses) = Some(NotMade::Refused);
    for asked in [1, 1, 1, 0] {
        let without = desktop.made(SHARED_PRIMARY, PRIMARY);
        assert_eq!(rows(&desktop, without), None);
        let models = desktop.heard().iter().filter(|heard| matches!(heard, Heard::Model(_))).count();
        assert_eq!(models, asked);
    }
    desktop.finish();
}

/// What a program's own driver says of a window, by either maker.
fn of_a_window(vendor: Vendor) -> Vec<u8> {
    let (width, height) = SIDES;
    if vendor == Vendor::Amd {
        let surfaces = vec![amd::allocation::sample::surface(width, height, 0)];
        return amd::allocation::sample::Builder { surfaces, size: 0x40_0000, ..Default::default() }.build();
    }
    let (kind, format, refresh) = (SHARED_PRIMARY, 21, (60, 1));
    let like = StandardSurface { kind, width, height, format, pitch: 0, refresh, source: 0 };
    crate::picture::describe::describe(vendor, &like).unwrap()
}

/// A window's picture is none of the kernel's, and goes to the card by another way than the screen's.
#[test]
fn held_work_has_no_copies_of_windows() {
    for vendor in [Vendor::Amd, Vendor::Nvidia] {
        for hold_work in [false, true] {
            let mut desktop = Desktop::of(Guest::made(vendor, 0x40, None, Limits { hold_work }));
            let private = of_a_window(vendor);
            let [source, target] = [0; 2].map(|_| {
                let answer = desktop.guest.ask(&surface(desktop.device, NEW_RESOURCE, 0, &private));
                assert_eq!(status_at(&answer, 0), Status::SUCCESS, "{vendor:?}");
                entry(&answer, 0).handle
            });
            // Nothing here can really copy it. But that is only found out once the card is asked to say when it's
            // through with the picture.
            let begins = |desktop: &Desktop| {
                let calls = desktop.guest.standin.calls();
                calls.into_iter().filter(|call| *call == Call::SignalFromGpu).count()
            };
            let before = begins(&desktop);
            assert_eq!(desktop.copy(source, target), Status::NOT_SUPPORTED);
            assert_eq!(begins(&desktop) - before, usize::from(!hold_work), "{vendor:?}, held: {hold_work}");
            assert_eq!(desktop.heard(), []);
            desktop.finish();
        }
    }
}

/// Where the guest's work is only written down the card gets no copy either.
#[test]
fn held_work_has_no_copies() {
    let mut desktop = Desktop::new(Limits { hold_work: true });
    let source = desktop.made(SHARED_PRIMARY, PRIMARY);
    let target = desktop.made(STAGING, 0);
    assert_eq!(desktop.copy(source, target), Status::NOT_SUPPORTED);
    assert_eq!(desktop.heard(), []);
    desktop.finish();
}
