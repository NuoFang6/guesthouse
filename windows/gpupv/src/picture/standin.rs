//! A guest program for the tests, with a stand-in for the device and for the graphics driver under it.

use std::collections::BTreeMap;
use std::os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle, OwnedHandle};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use guesthouse_messages::Status;
use guesthouse_messages::queue::{CopyToStaging, Rectangle};
use guesthouse_messages::standard::StandardSurface;

use super::describe::{describe, row_length};
use super::events::{Event, wait_for_any};
use super::pages::section;
use super::screen;
use super::wire::FromProgram;
use super::{Backing, Copier, Gpu, Held, Part, Picture, Point, Reply, ScreensCopies, Stand, Surface};
use crate::copier::host::State;
use crate::copier::local::{Holds, Local};
use crate::copier::wire::Screen;
use crate::{Luid, ProgramId, Vendor};

pub mod painter;

pub const LIMIT: Duration = Duration::from_secs(30);
/// Long enough for the thread to do what it shouldn't.
pub const A_MOMENT: Duration = Duration::from_millis(100);
pub const CONTEXT: u32 = 1;
pub const STAGING: u32 = 50;
/// The fence of the guest's work, and the one of the driver's copies.
const WORK: u32 = 1;
const COPIES: u32 = 2;
/// What a context of the guest's waits for, by the number that others know it by.
pub const FENCE: u32 = 0x100_0040;
/// There is no such card on any PC.
pub const CARD: Luid = Luid { low: 0x1234, high: 5 };
/// The guest's memory.
pub const MEMORY: u64 = 32 << 20;
const PAGE: u64 = 0x1000;

/// A fence of the card's.
#[derive(Default)]
pub struct Timeline {
    /// Events that wait for it, by the value that it has to get to.
    pub wakes: Vec<(u64, OwnedHandle)>,
    pub asked: u64,
    done: u64,
}

impl Timeline {
    fn next(&mut self, fence: u32) -> Point {
        self.asked += 1;
        Point { fence, shared: Arc::new(event()), value: self.asked }
    }

    /// It isn't through with anything that is asked for from here on.
    pub fn stop(&mut self) {
        self.done = self.asked;
    }

    fn reach(&mut self, value: u64) {
        self.done = self.done.max(value);
        let done = self.done;
        for (_, event) in self.wakes.extract_if(.., |(at, _)| *at <= done) {
            signal(&event);
        }
    }
}

/// A copy that the driver was asked for: from which allocation to which, and the part.
pub type Asked = ([u32; 2], [i32; 6]);

#[derive(Default)]
pub struct Card {
    pub allocations: BTreeMap<u32, Held>,
    pub work: Timeline,
    pub copies: Timeline,
    /// What there is to open by a handle, by the allocation.
    pub handles: BTreeMap<u32, Arc<OwnedHandle>>,
    /// Says no to the next ones.
    pub refuse_to_share: bool,
    pub refuse_to_wake: bool,
    pub shares: usize,
    /// The driver takes copies.
    pub can_copy: bool,
    /// Its call doesn't return before this is signaled.
    pub gate: Option<Arc<Event>>,
    pub asked_for: Vec<Asked>,
}

pub struct StandIn {
    vendor: Vendor,
    luid: Luid,
    card: Mutex<Card>,
    pub notes: Arc<Mutex<Vec<String>>>,
    memory: OwnedHandle,
    pub screens_copies: Arc<Mutex<ScreensCopies>>,
    /// Windows' renderer copies the screen, on threads of this process.
    copier: Arc<Local>,
}

pub fn event() -> OwnedHandle {
    Event::new().unwrap().handle().try_clone_to_owned().unwrap()
}

impl StandIn {
    pub fn card(&self) -> MutexGuard<'_, Card> {
        self.card.lock().unwrap()
    }

    /// The card gets to this point.
    pub fn reach(&self, value: u64) {
        self.card().work.reach(value);
    }

    /// The driver's copies are over up to this one.
    pub fn end_copies(&self, value: u64) {
        self.card().copies.reach(value);
    }

    pub fn put(&self, number: u32, surface: Surface) -> Arc<()> {
        let alive = Arc::new(());
        self.card().allocations.insert(number, Held::new(surface, alive.clone()));
        alive
    }

    /// Some come right after the answer.
    pub fn waits_for_note(&self, text: &str) {
        let began = std::time::Instant::now();
        while !self.has_note(text) {
            assert!(began.elapsed() < LIMIT, "nothing says {text:?}: {:#?}", self.notes.lock().unwrap());
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    pub fn has_note(&self, text: &str) -> bool {
        self.notes.lock().unwrap().iter().any(|note| note.contains(text))
    }
}

pub fn signal(event: &OwnedHandle) {
    // SAFETY: a live event of the tests.
    unsafe { windows_sys::Win32::System::Threading::SetEvent(event.as_raw_handle()) };
}

impl Gpu for StandIn {
    fn vendor(&self) -> Vendor {
        self.vendor
    }

    fn luid(&self) -> Luid {
        self.luid
    }

    fn program(&self) -> ProgramId {
        ProgramId::KERNEL
    }

    fn hold(&self, allocation: u32) -> Option<Held> {
        self.card().allocations.get(&allocation).cloned()
    }

    fn allocations(&self) -> Vec<u32> {
        self.card().allocations.keys().copied().collect()
    }

    fn read_start(&self, _held: &Held, _into: &mut [u8]) -> usize {
        0
    }

    fn share(&self, held: &Held) -> Result<OwnedHandle, Status> {
        assert!(matches!(held.backing, Backing::Host { .. }), "a surface in the guest's pages");
        let mut card = self.card();
        if card.refuse_to_share {
            return Err(Status::NOT_SUPPORTED);
        }
        card.shares += 1;
        let Backing::Host { allocation, .. } = held.backing else { unreachable!() };
        Ok(card.handles.get(&allocation).map_or_else(event, |handle| handle.try_clone().unwrap()))
    }

    fn point_after(&self, queue: u32) -> Result<Point, Status> {
        if queue != CONTEXT {
            return Err(Status::INVALID_PARAMETER);
        }
        Ok(self.card().work.next(WORK))
    }

    fn wake_at(&self, point: &Point, event: BorrowedHandle<'_>) -> Result<(), Status> {
        let mut card = self.card();
        if card.refuse_to_wake {
            return Err(Status::NO_MEMORY);
        }
        let event = event.try_clone_to_owned().unwrap();
        let fence = if point.fence == COPIES { &mut card.copies } else { &mut card.work };
        if point.value <= fence.done {
            signal(&event);
        } else {
            fence.wakes.push((point.value, event));
        }
        Ok(())
    }

    fn stand_of(&self, queue: u32) -> Option<Stand> {
        Some(Stand { text: format!("context {queue}"), fence: Some(FENCE) })
    }

    fn copy(&self, part: &Part) -> Result<Point, Status> {
        let gate = self.card().gate.clone();
        if let Some(gate) = gate {
            wait_for_any([&*gate].into_iter(), None).unwrap();
        }
        let mut card = self.card();
        if !card.can_copy {
            return Err(Status::NOT_SUPPORTED);
        }
        let number = |held: &Held| match held.backing {
            Backing::Host { allocation, .. } => allocation,
            Backing::Guest { .. } | Backing::Plain { .. } => panic!("it isn't on the card"),
        };
        let Rectangle { left, top, right, bottom } = part.from;
        let area = [left, top, right, bottom, part.to.0, part.to.1];
        card.asked_for.push(([&part.source, &part.target].map(number), area));
        Ok(card.copies.next(COPIES))
    }

    fn copier(&self) -> Option<Arc<dyn Copier>> {
        Some(Arc::clone(&self.copier) as _)
    }

    fn screens_copies(&self) -> ScreensCopies {
        *self.screens_copies.lock().unwrap()
    }

    fn guest_memory(&self) -> Option<BorrowedHandle<'_>> {
        Some(self.memory.as_handle())
    }

    fn guest_offset(&self, address: u64, bytes: usize) -> Option<u64> {
        (address.checked_add(bytes as u64)? <= MEMORY).then_some(address)
    }

    fn tell(&self, bytes: &[u8]) {
        let note = match FromProgram::parse(bytes).unwrap() {
            FromProgram::Note(text) => text.into(),
            FromProgram::Stands { fence, text } => format!("{text}, fence {fence:?}"),
        };
        self.notes.lock().unwrap().push(note);
    }
}

pub struct Guest {
    pub device: Arc<StandIn>,
    pub screen: screen::Screen,
}

pub type Answer = Receiver<Option<Status>>;

fn data(vendor: Vendor, kind: u32, (width, height): (u32, u32)) -> Arc<[u8]> {
    // As the messages have it.
    let pitch = (width * 4).next_multiple_of(256);
    let surface = StandardSurface { kind, width, height, format: 21, pitch, refresh: (60, 1), source: 0 };
    describe(vendor, &surface).unwrap().into()
}

pub fn primary(vendor: Vendor, number: u32, size: (u32, u32)) -> Surface {
    Surface {
        private_data: data(vendor, 1, size),
        resource_data: Arc::new([]),
        runtime_data: Arc::new([]),
        bytes: u64::from(size.0) * u64::from(size.1) * 4,
        primary: true,
        rows: None,
        is_shareable: false,
        backing: Backing::Host { resource: 0x1000 + number, allocation: 0x2000 + number },
    }
}

/// In every second page of the guest's memory, from the last one down.
pub fn staging(vendor: Vendor, size: (u32, u32)) -> Surface {
    let private_data = data(vendor, 3, size);
    let bytes = u64::from(row_length(vendor, &private_data).unwrap()) * u64::from(size.1);
    let pages = (1..=bytes.div_ceil(PAGE)).map(|page| MEMORY - 2 * page * PAGE).collect();
    let backing = Backing::Guest { pages };
    Surface { private_data, bytes, primary: false, backing, ..primary(vendor, 0, size) }
}

pub fn copy_of(source: u32, (width, height): (u32, u32)) -> CopyToStaging {
    CopyToStaging {
        context: CONTEXT,
        source,
        target: STAGING,
        source_rectangle: Rectangle { left: 0, top: 0, right: width as i32, bottom: height as i32 },
        target_left: 0,
        target_top: 0,
        private_size: 0,
    }
}

pub const SCREEN: (u32, u32) = (800, 600);

impl Guest {
    /// Two primaries, 1 and 2, and a staging surface.
    pub fn with(vendor: Vendor) -> Self {
        Self::on(CARD, vendor)
    }

    pub fn on(luid: Luid, vendor: Vendor) -> Self {
        let (card, notes) = (Mutex::default(), Arc::new(Mutex::new(Vec::new())));
        // Direct3D doesn't know the card that there isn't.
        let copies = if luid == CARD { ScreensCopies::TakenForMade } else { ScreensCopies::Made };
        let screens_copies = Arc::new(Mutex::new(copies));
        let memory = section(MEMORY).unwrap();
        let (next, log) = (Arc::clone(&screens_copies), Arc::clone(&notes));
        let holds: Holds = Arc::new(move || *next.lock().unwrap());
        let copier = Local::new(Screen::Warp, holds, move |state| {
            if let State::Ended { why, .. } = state {
                log.lock().unwrap().push(why.clone());
            }
        });
        let copier = copier.unwrap();
        let copier = Arc::new(copier);
        let device = Arc::new(StandIn { vendor, luid, card, notes, memory, screens_copies, copier });
        for number in [1, 2] {
            device.put(number, primary(vendor, number, SCREEN));
        }
        device.put(STAGING, staging(vendor, SCREEN));
        let screen = screen::Screen::new(device.clone());
        Self { device, screen }
    }

    pub fn new() -> Self {
        Self::with(Vendor::Amd)
    }

    pub fn send(&mut self, copy: CopyToStaging) -> Answer {
        let (gives, answer) = channel();
        self.screen.finished(copy, Reply::new(move |status| gives.send(status).unwrap_or(())));
        answer
    }

    pub fn flip(&mut self, source: u32) -> Answer {
        self.send(copy_of(source, SCREEN))
    }

    /// A picture from the flip to the answer.
    pub fn whole(&mut self, source: u32) {
        let answer = self.flip(source);
        self.device.reach(u64::MAX);
        assert_eq!(answer.recv_timeout(LIMIT), Ok(Some(Status::SUCCESS)));
    }
}

pub fn refused(answer: &Answer) -> Status {
    answer.try_recv().expect("an answer at once").expect("a status")
}
