// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The picture of a Windows guest's desktop on the basic display, as the program that draws it asks for it: from a
//! surface of the screen's to one that the guest's kernel described, both on the card. It reads the second one next.
//! If it's refused the picture, it gives its device up, which Windows tells of as if the card had failed, and starts
//! over.
//!
//! The surfaces are Windows' own renderer's here, which works in software. Not yet tested on a card.

use guesthouse_gpupv::picture::alone::picture;

use super::super::gave_up::MOST;
use super::*;

const SIZE: (u32, u32) = (800, 600);
const PRIMARY: u32 = 1;
const STAGING: u32 = 3;
/// In the answer to a lock.
const LOCKED_AT: usize = 8;
/// As the guest's driver gives a device up after a copy that failed.
const DRIVER_ERROR: u32 = 0x8000_0006;

/// A program of the guest's, as far as it gets before the copy.
struct Asks<'a> {
    guest: &'a Guest,
    program: u32,
    device: u32,
    context: u32,
}

impl<'a> Asks<'a> {
    fn new(guest: &'a Guest, program: u32) -> Self {
        let device = guest.device(program);
        let mut create = Message::new(Command::CreateContext).u32(4, device).u32(12, 1).u32(24, 0x40);
        let private = create.bytes.len();
        create.bytes.resize(private + 0x40, 0);
        set_u32(&mut create.bytes, private, 0x40);
        let context = u32_at(&guest.ask(program, &create), HEADER_SIZE).unwrap();
        assert_ne!(context, 0);
        Self { guest, program, device, context }
    }

    /// A surface on the card, with nothing of Direct3D's in it, neither for the source nor for the target.
    fn surface(&self, size: (u32, u32), kind: u32, format: u32, of_a_screen: u32) -> u32 {
        const NEW_RESOURCE: u32 = 1;
        let ask = Message::new(Command::DescribeStandardAllocation).u32(0, kind).u32(4, 1024).u32(8, 0);
        let ask = ask.u32(16, size.0).u32(20, size.1).u32(24, format).room_for(40);
        let answer = self.guest.ask(self.program, &ask);
        assert_eq!(u32_at(&answer, 0), Ok(Status::SUCCESS.0));
        let bytes = u32_at(&answer, 4).unwrap() as usize;
        let data = &answer[36..36 + bytes];

        let create = Message::new(Command::CreateAllocation).u32(0, self.device).u32(8, 0).u32(12, 0);
        let create = create.u32(16, 1).u32(20, NEW_RESOURCE).u32(40, of_a_screen);
        let mut create = create.u32(44, data.len() as u32).u32(48, 0);
        create.bytes.extend_from_slice(data);
        let number = u32_at(&self.guest.ask(self.program, &create), 0x10).unwrap();
        assert_ne!(number, 0);
        number
    }

    /// The screen's surface, and the one that the picture goes to.
    fn surfaces(&self, size: (u32, u32)) -> (u32, u32) {
        (self.surface(size, PRIMARY, 21, 1), self.surface(size, STAGING, 22, 0))
    }

    /// Where the program reads it.
    fn lock(&self, surface: u32) -> u64 {
        let lock = Message::new(Command::LockForCpu).u32(0, self.device).u32(4, surface).u64(8, 0);
        let answer = self.guest.ask(self.program, &lock);
        assert_eq!(u32_at(&answer, 0), Ok(Status::SUCCESS.0));
        u64_at(&answer, LOCKED_AT).unwrap()
    }

    fn copy(&self, (source, target): (u32, u32), size: (u32, u32)) -> Status {
        let copy = Message::new(Command::CopyToStaging).u32(4, self.context).u32(8, source).u32(12, target);
        let copy = copy.u32(16, 0).u32(20, 0).u32(24, size.0).u32(28, size.1);
        self.guest.status(self.program, &copy.u32(32, 0).u32(36, 0).u32(52, 0))
    }

    /// The one that is too many. Its process ends, with an answer or without one.
    fn round_until_its_end(&self) {
        let give_up = Message::new(Command::MarkDeviceFailed).u32(0, self.device).u32(4, DRIVER_ERROR);
        self.guest.ask(self.program, &give_up);
        let until = Instant::now() + PATIENCE;
        let create = Message::new(Command::CreateDevice).u32(0, 0);
        while self.guest.ask(self.program, &create) != [0; 4] {
            assert!(Instant::now() < until, "it still has its graphics");
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// The copy, and all that the program does once it hears how that went.
    fn round(&self) -> Status {
        let status = self.copy(self.surfaces(SIZE), SIZE);
        if status != Status::SUCCESS {
            let give_up = Message::new(Command::MarkDeviceFailed).u32(0, self.device).u32(4, DRIVER_ERROR);
            assert_eq!(self.guest.status(self.program, &give_up), Status::SUCCESS);
            self.guest.ask(self.program, &Message::new(Command::DestroyDevice).u32(0, self.device));
        }
        status
    }
}

/// It's only refused where all work is written down and nothing else. The card did nothing at all here, so the guest
/// keeps it. Only a program that never stops loses its graphics.
#[test]
fn a_program_that_is_refused_the_screens_picture_again_and_again_costs_only_itself() {
    let folder = tempfile::tempdir().unwrap();
    let guest = Guest::with(Vendor::Amd, Some(folder.path()));
    let brake = &guest.card.programs.common().brake;
    let (program, other) = (guest.program(), guest.program());
    let device = guest.device(other);
    for round in 1..MOST {
        assert_eq!(Asks::new(&guest, program).round(), Status::NOT_SUPPORTED, "{round}");
    }
    assert_ne!(guest.device(program), 0, "it still has its graphics");
    Asks::new(&guest, program).round_until_its_end();
    assert!(!brake.is_on());
    // The others go on, and there may be new ones.
    assert_ne!(guest.device(other), device);
    assert_ne!(guest.device(guest.program()), 0);
}

/// As often as it asks, and at the place where it reads it.
#[test]
fn a_program_finds_the_screens_picture_on_the_kernels_surface() {
    let guest = Guest::new(Vendor::Amd);
    let brake = &guest.card.programs.common().brake;
    let program = guest.program();
    // The rows of all but the last are longer than the picture is wide.
    for size in [(50, 30), SIZE, (1366, 768), (1920, 1080)] {
        let asks = Asks::new(&guest, program);
        let (line, pitch) = (size.0 as usize * 4, (size.0 as usize * 4).next_multiple_of(256));
        let surfaces = asks.surfaces(size);
        let at = asks.lock(surfaces.1);
        let bytes = pitch * size.1 as usize;
        let before = guest.mapped.bytes(at, bytes);
        // What the stand-in has on such a surface.
        let mut wanted = before.clone();
        for (row, pixels) in wanted.chunks_mut(pitch).zip(picture(size, 1).chunks(line)) {
            row[..line].copy_from_slice(pixels);
        }
        assert!(before != wanted);
        for round in 0..2 {
            assert_eq!(asks.copy(surfaces, size), Status::SUCCESS, "{size:?}, {round}");
            // It reads it as soon as it has the answer, so nothing may come later. Behind the rows nothing changes.
            let there = guest.mapped.bytes(at, bytes);
            let wrong = there.iter().zip(&wanted).position(|(is, wanted)| is != wanted);
            assert_eq!(wrong, None, "the first wrong byte of {size:?}, {round}");
        }
    }
    assert!(!brake.is_on());
    guest.end(program);
    guest.is_at_rest();
}
