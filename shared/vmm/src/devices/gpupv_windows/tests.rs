// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A guest's messages through both channels, to processes that run jailed as they do for a real guest. Behind them
//! is the stand-in for Windows' graphics kernel. No test touches a card, but `first_steps` and `screens_copy` if they are told to.

mod first_steps;
mod limits;
mod numbers;
mod processes;
mod refused_copy;
mod screens_copier;
mod screens_copy;
mod starters;
mod starts;
mod tables;
mod taken_over;
mod trial;
mod unruly;
mod wakers;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;

use guesthouse_gpupv::goods::Goods;
use guesthouse_gpupv::process::GPU_PROGRAM;
use guesthouse_gpupv::starter::{GPU_LAUNCHER, GPU_STARTER, run_launcher};
use guesthouse_gpupv::{ProgramId, Vendor};
use guesthouse_messages::wire::{put_u32, put_u64, set_u32, set_u64, u32_at, u64_at};
use guesthouse_messages::{Command, HEADER_SIZE, Status};
use guesthouse_surface_data_core::amd::allocation::sample;
use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows_sys::Win32::System::Threading::{GetProcessId, WaitForSingleObject};

pub(super) use unruly::next as next_program;

use super::starter::Started;
use super::*;
use crate::devices::vmbus::{InMemoryVmbusChannel, VmbusPacket, VmbusPacketKind};
use crate::error::VmmError;

const PATIENCE: Duration = Duration::from_secs(30);
const PAGE: u64 = 0x1000;
/// The guest's address space for graphics memory in these tests, and what of it the guest takes.
const BOUNDS: Range<u64> = 0x100_0000_0000..0x110_0000_0000;
const PLACE: (u64, u64) = (0x100_4000_0000, 0x4000_0000);
/// Before what this test program is to be, in its last argument.
const ROLE: &str = "guesthouse-role=";
/// Between what a starter's programs are to be and what copies the screen, if that isn't the real one.
const AND_COPIER: char = ';';

/// As the VMM's own program does it, but with its arguments between those of the harness.
#[test]
fn the_process_itself() {
    let last = std::env::args().next_back().unwrap_or_default();
    let Some(role) = last.strip_prefix(ROLE) else { return };
    if let Some(order) = role.strip_prefix(screens_copy::COPIER) {
        println!();
        std::process::exit(screens_copy::run(order));
    }
    if let Some(how) = role.strip_prefix(screens_copier::COPIER) {
        println!();
        std::process::exit(screens_copier::run(how).is_err().into());
    }
    // The harness has begun a line, and would complain at its end that nobody reads any more.
    println!();
    // The first two are told what the programs that they start are to be.
    let (role, program) = role.split_once(',').unwrap_or((role, GPU_PROGRAM));
    let done = match role {
        GPU_LAUNCHER => run_launcher(&one_that_starts(GPU_STARTER, program)),
        GPU_STARTER => starters::run(program),
        GPU_PROGRAM => guesthouse_gpupv::process::run(),
        numbers::PROGRAM => {
            numbers::run();
            Ok(())
        }
        other => {
            unruly::run(other);
            Ok(())
        }
    };
    std::process::exit(done.is_err().into());
}

/// What makes this test program one of them.
fn arguments(role: &str) -> Vec<OsString> {
    let test = "devices::gpupv_windows::tests::the_process_itself";
    // The harness takes the last for the name of one more test.
    let role = format!("{ROLE}{role}");
    ["--exact", test, "--nocapture", "--test-threads=1", "--", &role].map(Into::into).into()
}

/// The same for one that starts programs, or has them started.
pub(crate) fn one_that_starts(role: &str, program: &str) -> Vec<OsString> {
    arguments(&format!("{role},{program}"))
}

/// What makes this test program the launcher for the guest that this thread makes next.
pub(super) fn next_launcher() -> Vec<OsString> {
    let ((program, _), copier) = (next_program(), screens_copier::next());
    one_that_starts(GPU_LAUNCHER, &format!("{program}{AND_COPIER}{copier}"))
}

/// What starts this test program as this, in the jail of a guest's programs. They end with it.
fn starter_of(role: &str) -> Starter {
    let which = Which { kernel: Kernel::StandIn, vendor: Vendor::Amd, at: None };
    Starter::launched(which, &one_that_starts(GPU_LAUNCHER, role)).unwrap()
}

/// One such program, and what has started it.
pub(super) fn start_jailed(role: &str) -> (Starter, Started) {
    let starter = starter_of(role);
    let started = starter.start(ProgramId::KERNEL).unwrap();
    (starter, started)
}

/// The same in the jail of what copies a guest's screen.
fn start_as_copier(role: &str) -> (Starter, Started) {
    let starter = starter_of(&format!("{GPU_PROGRAM}{AND_COPIER}{role}"));
    let started = starter.start_copier().unwrap();
    (starter, started)
}

/// A piece of a process' memory, where the guest would see it.
struct Piece {
    process: OwnedHandle,
    address: u64,
    bytes: u64,
    writable: bool,
}

/// In the place of the hypervisor.
#[derive(Default)]
struct Mapped {
    pieces: Mutex<BTreeMap<u64, Piece>>,
    /// What somebody has, from where to where.
    kept: Arc<Mutex<Vec<(u64, u64)>>>,
    /// It puts nothing in any more.
    full: AtomicBool,
    /// It takes nothing out any more, and counts how often it was asked to.
    stuck: AtomicBool,
    refused: AtomicUsize,
    /// It takes its time for each.
    slow: AtomicBool,
    /// How many pieces it took out after their process had ended.
    late: AtomicUsize,
}

/// A part of the guest's addresses that somebody has.
struct Keeps((u64, u64), Arc<Mutex<Vec<(u64, u64)>>>);

impl Drop for Keeps {
    fn drop(&mut self) {
        self.1.lock().unwrap().retain(|other| *other != self.0);
    }
}

impl Mapper for Mapped {
    fn keep(&self, at: u64, bytes: u64) -> Result<Kept, VmmError> {
        let place = (at, at + bytes);
        let mut kept = self.kept.lock().unwrap();
        if kept.iter().any(|other| other.0 < place.1 && place.0 < other.1) {
            return Err(VmmError::Exists);
        }
        kept.push(place);
        Ok(Box::new(Keeps(place, Arc::clone(&self.kept))))
    }

    fn map(
        &self,
        process: BorrowedHandle<'_>,
        address: u64,
        at: u64,
        bytes: u64,
        writable: bool,
    ) -> Result<(), VmmError> {
        if self.full.load(Ordering::Relaxed) {
            return Err(VmmError::NoResources);
        }
        let process = process.try_clone_to_owned().unwrap();
        let before = self.pieces.lock().unwrap().insert(at, Piece { process, address, bytes, writable });
        assert!(before.is_none());
        Ok(())
    }

    fn unmap(&self, at: u64, bytes: u64) -> Result<(), VmmError> {
        if self.stuck.load(Ordering::Relaxed) {
            self.refused.fetch_add(1, Ordering::Relaxed);
            return Err(VmmError::NoResources);
        }
        if self.slow.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(100));
        }
        let piece = self.pieces.lock().unwrap().remove(&at).expect("a piece");
        // SAFETY: the handle is open, and no memory is passed.
        let has_ended =
            unsafe { WaitForSingleObject(piece.process.as_raw_handle().cast(), 0) } == WAIT_OBJECT_0;
        self.late.fetch_add(has_ended.into(), Ordering::Relaxed);
        assert_eq!(piece.bytes, bytes);
        Ok(())
    }
}

impl Mapped {
    fn count(&self) -> usize {
        self.pieces.lock().unwrap().len()
    }

    /// What the guest reads there.
    fn read(&self, at: u64) -> u64 {
        u64::from_le_bytes(self.bytes(at, 8).try_into().unwrap())
    }

    fn bytes(&self, at: u64, bytes: usize) -> Vec<u8> {
        let pieces = self.pieces.lock().unwrap();
        let (start, piece) = pieces.range(..=at).next_back().expect("a piece");
        assert!(at + bytes as u64 <= start + piece.bytes);
        let (mut there, mut read) = (vec![0u8; bytes], 0);
        // SAFETY: Windows checks the address in the other process, and there is room for so many bytes.
        let ok = unsafe {
            let from = (piece.address + at - start) as *const _;
            ReadProcessMemory(
                piece.process.as_raw_handle().cast(),
                from,
                there.as_mut_ptr().cast(),
                bytes,
                &raw mut read,
            )
        };
        assert!(ok != 0 && read == bytes, "{}", std::io::Error::last_os_error());
        there
    }
}

/// A guest's graphics kernel.
struct Guest {
    card: GpuCard,
    mapped: Arc<Mapped>,
    global: Arc<InMemoryVmbusChannel>,
    vgpu: Arc<InMemoryVmbusChannel>,
    next: std::cell::Cell<u64>,
    /// What came while something else was waited for.
    heard: std::cell::RefCell<Vec<VmbusPacket>>,
}

/// One that no guest has yet.
fn card(
    ram: usize,
    which: Which,
    mapped: Arc<Mapped>,
    hold_in: Option<&Path>,
    most_memory: Option<u64>,
) -> GpuCard {
    GpuCard::new(Setup {
        which,
        starter: None,
        mapper: mapped,
        memory: Arc::new(GuestMemory::new_shm(0, ram).unwrap()),
        window: BOUNDS,
        hold_in,
        most_memory,
        bdf: PciBdf::new(0, 7, 0),
    })
    .unwrap()
}

impl Guest {
    fn new(vendor: Vendor) -> Self {
        Self::with(vendor, None)
    }

    fn with(vendor: Vendor, hold_in: Option<&Path>) -> Self {
        Self::made(Kernel::StandIn, vendor, hold_in, None)
    }

    fn made(kernel: Kernel, vendor: Vendor, hold_in: Option<&Path>, most_memory: Option<u64>) -> Self {
        Self::with_ram(1 << 20, kernel, vendor, hold_in, most_memory)
    }

    fn with_ram(
        ram: usize,
        kernel: Kernel,
        vendor: Vendor,
        hold_in: Option<&Path>,
        most_memory: Option<u64>,
    ) -> Self {
        let mapped = Arc::new(Mapped::default());
        let which = Which { kernel, vendor, at: None };
        let card = card(ram, which, Arc::clone(&mapped), hold_in, most_memory);
        card.start().unwrap();
        let [global, vgpu] = [1, 2].map(|relid| InMemoryVmbusChannel::new(relid, 1 << 20));
        let guest = Self {
            card,
            mapped,
            global,
            vgpu,
            next: std::cell::Cell::new(1),
            heard: std::cell::RefCell::default(),
        };
        guest.open();
        guest
    }

    fn open(&self) {
        let [global, vgpu] = &self.card.channels;
        global.on_open(self.global.handle(), &[0; 120]).unwrap();
        vgpu.on_open(self.vgpu.handle(), &[0; 120]).unwrap();
        let place = Message::new(Command::SetIoSpace).u64(0, PLACE.0).u64(8, PLACE.1);
        assert_eq!(self.ask(0, &place), Status::SUCCESS.0.to_le_bytes());
    }

    /// Sends a message, and says by which number its answer comes.
    fn send(&self, process: u32, message: &Message) -> u64 {
        let transaction = self.next.replace(self.next.get() + 1);
        let global = message.command.to_wire() >= Command::CreateProcess.to_wire();
        let (channel, device) = if global {
            (&self.global, &self.card.channels[0])
        } else {
            (&self.vgpu, &self.card.channels[1])
        };
        channel.push_from_guest(VmbusPacket {
            kind: VmbusPacketKind::Inband,
            flags: 1,
            transaction_id: transaction,
            ranges: Vec::new(),
            payload: message.to(process),
        });
        device.on_notify(&channel.handle());
        transaction
    }

    fn wait_for<T>(&self, mut wanted: impl FnMut(&VmbusPacket) -> Option<T>) -> T {
        let until = Instant::now() + PATIENCE;
        loop {
            let mut heard = self.heard.borrow_mut();
            for channel in [&self.global, &self.vgpu] {
                heard.extend(std::iter::from_fn(|| channel.pop_to_guest()));
            }
            if let Some(at) = heard.iter().position(|packet| wanted(packet).is_some()) {
                return wanted(&heard.remove(at)).unwrap();
            }
            drop(heard);
            assert!(Instant::now() < until, "nothing came");
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn answer(&self, transaction: u64) -> Vec<u8> {
        self.wait_for(|packet| {
            let is_it = packet.kind == VmbusPacketKind::Completion && packet.transaction_id == transaction;
            is_it.then(|| packet.payload.clone())
        })
    }

    fn ask(&self, process: u32, message: &Message) -> Vec<u8> {
        self.answer(self.send(process, message))
    }

    fn status(&self, process: u32, message: &Message) -> Status {
        Status(u32_at(&self.ask(process, message), 0).unwrap())
    }

    fn program(&self) -> u32 {
        let number = u32_at(&self.ask(0, &Message::new(Command::CreateProcess)), 0).unwrap();
        assert_ne!(number, 0);
        number
    }

    fn device(&self, process: u32) -> u32 {
        let device = u32_at(&self.ask(process, &Message::new(Command::CreateDevice).u32(0, 0)), 0).unwrap();
        assert_ne!(device, 0);
        device
    }

    /// A fence, by the number that others can open it by, and where the guest reads it.
    fn fence(&self, process: u32, device: u32) -> Fence {
        let answer = self.ask(process, &create_fence(device));
        let [handle, number] = [0, 4].map(|at| u32_at(&answer, at).unwrap());
        assert!(handle != 0 && number != 0);
        Fence { handle, number, at: u64_at(&answer, 16).unwrap() }
    }

    /// Memory for the card, in a resource of its own.
    fn memory(&self, process: u32, device: u32, bytes: u64, flags: u32) -> Result<Resource, Status> {
        const NEW: u32 = 1;
        let surfaces = vec![sample::surface(64, 64, 0)];
        let private = sample::Builder { surfaces, size: bytes, ..Default::default() }.build();
        let mut message = Message::new(Command::CreateAllocation).u32(0, device).u32(16, 1);
        message = message.u32(20, NEW | flags).u64(32, 0);
        message = message.u32(40, 0).u32(44, private.len() as u32).u32(48, 0);
        message.bytes.extend_from_slice(&private);
        let answer = self.ask(process, &message);
        match Status(u32_at(&answer, 0).unwrap()) {
            Status::SUCCESS => Ok(Resource { device, handle: u32_at(&answer, 4).unwrap() }),
            refused => Err(refused),
        }
    }

    fn end(&self, process: u32) {
        assert_eq!(self.status(process, &Message::new(Command::DestroyProcess)), Status::SUCCESS);
    }

    fn windows_number(&self, process: u32) -> u32 {
        self.card.programs.process_number(ProgramId(process)).expect("a process")
    }

    fn starters_number(&self) -> u32 {
        // SAFETY: the handle is open.
        unsafe { GetProcessId(self.card.programs.common().starter.process().as_raw_handle().cast()) }
    }

    /// Nothing of the guest's programs may be left.
    #[track_caller]
    fn is_at_rest(&self) {
        self.card.wait_at_rest(PATIENCE).unwrap();
        let common = self.card.programs.common();
        assert_eq!((self.mapped.count(), common.window.shown(), common.shares.count()), (0, (0, 0), 0));
        assert_eq!(Goods::ALL.map(|goods| common.accounts.all(goods)), [0; Goods::COUNT]);
    }
}

#[derive(Debug)]
struct Resource {
    device: u32,
    handle: u32,
}

struct Fence {
    handle: u32,
    number: u32,
    at: u64,
}

/// A message, with offsets from the end of the header.
struct Message {
    command: Command,
    bytes: Vec<u8>,
}

impl Message {
    fn new(command: Command) -> Self {
        Self { command, bytes: vec![0; HEADER_SIZE] }
    }

    fn room(&mut self, at: usize, bytes: usize) -> usize {
        let at = HEADER_SIZE + at;
        self.bytes.resize(self.bytes.len().max(at + bytes), 0);
        at
    }

    fn u32(mut self, at: usize, value: u32) -> Self {
        let at = self.room(at, 4);
        set_u32(&mut self.bytes, at, value);
        self
    }

    fn u64(mut self, at: usize, value: u64) -> Self {
        let at = self.room(at, 8);
        set_u64(&mut self.bytes, at, value);
        self
    }

    fn room_for(mut self, bytes: usize) -> Self {
        self.room(0, bytes);
        self
    }

    /// As a newer guest sends it, with a small header before the message.
    fn to(&self, process: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        put_u32(&mut bytes, 16);
        put_u32(&mut bytes, 0);
        put_u64(&mut bytes, 0);
        let start = bytes.len();
        bytes.extend_from_slice(&self.bytes);
        set_u32(&mut bytes, start + 8, process);
        set_u32(&mut bytes, start + 16, self.command.to_wire());
        bytes
    }
}

/// One that is shared by a handle.
fn create_fence(device: u32) -> Message {
    const MONITORED: u32 = 5;
    const BY_HANDLE: u32 = 3;
    Message::new(Command::CreateSyncObject).u32(0, device).u32(8, MONITORED).u32(12, BY_HANDLE).u64(88, 0)
}

fn open_fence(device: u32, number: u32) -> Message {
    Message::new(Command::OpenSyncObject).u32(0, device).u32(4, number).u32(8, 0).u32(12, 3)
}

/// The processor raises a fence.
fn raise(device: u32, fence: u32, value: u64) -> Message {
    let message = Message::new(Command::SignalSyncObject).u32(0, 1).u32(24, device).u32(28, 0);
    message.u32(32, fence).u64(36, value)
}

/// The guest's event is set once the fence gets there.
fn wait_on_cpu(device: u32, fence: u32, value: u64, event: u64) -> Message {
    let message = Message::new(Command::WaitOnCpu).u32(0, device).u32(4, 1).u64(16, event).u64(24, 1);
    message.u32(32, fence).u64(36, value)
}

/// Work without commands.
fn submit(context: u32) -> Message {
    let private = [0xAA, 0, 0, 0, 0, 0, 0, 0];
    let message = Message::new(Command::SubmitToContext).u32(24, 1).u32(28, context);
    let mut message = message.u32(296, private.len() as u32).u64(376, 0);
    message.bytes.extend_from_slice(&private);
    message
}
