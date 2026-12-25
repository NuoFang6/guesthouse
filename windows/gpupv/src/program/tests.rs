//! A guest's messages against the stand-in for Windows' graphics kernel.

mod ends;
mod faults;
mod leftovers;
mod limits;
mod memory;
mod names;
mod next;
mod paging;
mod pending;
mod picture;
mod refusals;
mod rows;
mod seen;
mod sharing;
mod staging;
mod stands;
mod start;
mod work;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use guesthouse_messages::notice::Notice;
use guesthouse_messages::wire::{put_u32, put_u64, set_u32, set_u64, u32_at, u64_at};
use guesthouse_messages::{Command, HEADER_SIZE, Status};
use guesthouse_surface_data_core::amd;
use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_NOACCESS, VirtualQuery};

use super::{Answered, Asked, Card, Limits, Program, Setup, Sharing};
use crate::driver::{Driver, Share};
use crate::goods::Goods;
use crate::guest::GuestMemory;
use crate::link::Link;
use crate::objects::lock;
use crate::picture::{Copier, wire};
use crate::standin::Standin;
use crate::{ProgramId, Vendor};

const PAGE: u64 = 0x1000;
/// The guest's address where the window starts in these tests.
const WINDOW: u64 = 0x80_0000_0000;
/// More than any of these tests needs, of anything.
const PLENTY: u64 = 1 << 40;

/// What the VMM would do.
struct Window {
    shown: Mutex<HashMap<u64, (usize, u64, bool)>>,
    next: AtomicU64,
    notices: Mutex<Sender<Notice>>,
    rang: Mutex<Sender<u32>>,
    let_go: Mutex<Vec<u32>>,
    unmade: Mutex<Vec<u64>>,
    held: Mutex<Vec<Vec<u8>>>,
    failures: AtomicU64,
    gave_up: AtomicU64,
    stuck: AtomicU64,
    /// Whatever a program did in the wrong order.
    wrong: Mutex<Vec<String>>,
    full: std::sync::atomic::AtomicBool,
    /// What it still has of each of the goods.
    left: [AtomicU64; Goods::COUNT],
    /// Most tests have none, and take each of the screen's copies for made.
    copier: OnceLock<Arc<dyn Copier>>,
    /// There is none, and that is what the test is about.
    lacks_copier: std::sync::atomic::AtomicBool,
}

/// Whether all of this is memory that can be used.
fn is_memory(address: usize, bytes: u64) -> bool {
    let mut at = address;
    while at < address + bytes as usize {
        let mut region = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: asks about an address without touching it, with room for the answer.
        unsafe {
            VirtualQuery(
                std::ptr::with_exposed_provenance(at),
                &mut region,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if region.State != MEM_COMMIT || region.Protect == PAGE_NOACCESS {
            return false;
        }
        at = region.BaseAddress.addr() + region.RegionSize;
    }
    true
}

impl Link for Window {
    fn show(&self, address: usize, bytes: u64, writable: bool) -> Option<u64> {
        if self.full.load(Ordering::Relaxed) {
            return None;
        }
        if !(address as u64).is_multiple_of(PAGE) || bytes == 0 || !is_memory(address, bytes) {
            lock(&self.wrong).push(format!("{bytes:#x} bytes at {address:#x} were shown"));
        }
        let at = self.next.fetch_add(bytes.next_multiple_of(PAGE), Ordering::Relaxed);
        lock(&self.shown).insert(at, (address, bytes, writable));
        Some(at)
    }

    fn hide(&self, at: u64) {
        match lock(&self.shown).remove(&at) {
            Some((address, bytes, _)) if is_memory(address, bytes) => {}
            Some(_) => lock(&self.wrong).push(format!("{at:#x} was gone before it was hidden")),
            None => lock(&self.wrong).push(format!("{at:#x} was hidden and wasn't shown")),
        }
    }

    fn notice(&self, notice: Notice) {
        let _ = lock(&self.notices).send(notice);
    }

    fn rang(&self, object: u32) {
        let _ = lock(&self.rang).send(object);
    }

    fn let_go(&self, number: u32) {
        lock(&self.let_go).push(number);
    }

    fn unmade(&self, resource: u64) {
        lock(&self.unmade).push(resource);
    }

    fn take(&self, goods: Goods, amount: u64) -> Option<u64> {
        let left = &self.left[goods as usize];
        left.try_update(Ordering::Relaxed, Ordering::Relaxed, |left| left.checked_sub(amount)).ok()?;
        Some(amount)
    }

    fn left(&self, goods: Goods) -> u64 {
        self.left[goods as usize].load(Ordering::Relaxed)
    }

    fn give_back(&self, goods: Goods, amount: u64) {
        self.left[goods as usize].fetch_add(amount, Ordering::Relaxed);
    }

    fn held(&self, record: &[u8]) {
        lock(&self.held).push(record.to_vec());
    }

    fn work_failed(&self) {
        self.failures.fetch_add(1, Ordering::Relaxed);
    }

    fn gave_up(&self) {
        self.gave_up.fetch_add(1, Ordering::Relaxed);
    }

    fn stuck(&self, _why: &str) {
        self.stuck.fetch_add(1, Ordering::Relaxed);
    }

    fn tell(&self, bytes: &[u8]) {
        let heard = wire::FromProgram::parse(bytes).expect("a line");
        eprintln!("the log hears: {heard:?}");
    }

    fn copier(&self) -> Option<Arc<dyn Copier>> {
        self.copier.get().cloned()
    }

    fn takes_copies_for_made(&self) -> bool {
        self.copier.get().is_none() && !self.lacks_copier.load(Ordering::Relaxed)
    }
}

/// A guest program, with the driver and the window behind it.
struct Guest {
    program: Program,
    standin: Arc<Standin>,
    window: Arc<Window>,
    notices: Receiver<Notice>,
    /// The sync objects that were signaled and wake an event.
    rung: Receiver<u32>,
    process: u32,
    linux: bool,
    next_number: u32,
}

impl Guest {
    fn new(vendor: Vendor) -> Self {
        Self::numbered(vendor, 0x40)
    }

    fn numbered(vendor: Vendor, process: u32) -> Self {
        Self::with_memory(vendor, process, None)
    }

    fn with_memory(vendor: Vendor, process: u32, memory: Option<GuestMemory>) -> Self {
        Self::made(vendor, process, memory, Limits::default())
    }

    fn made(vendor: Vendor, process: u32, memory: Option<GuestMemory>, limits: Limits) -> Self {
        Self::on(Standin::new(vendor), vendor, process, false, memory, limits)
    }

    /// A 32-bit program.
    fn of_32_bits(vendor: Vendor) -> Self {
        Self::on(Standin::new(vendor), vendor, 0x40, true, None, Limits::default())
    }

    /// With an AMD card of this family.
    fn of_family(family: u32) -> Self {
        let standin = Standin::new(Vendor::Amd);
        standin.be_of_family(family);
        Self::on(standin, Vendor::Amd, 0x40, false, None, Limits::default())
    }

    fn on(
        standin: Standin,
        vendor: Vendor,
        process: u32,
        is_32_bit: bool,
        memory: Option<GuestMemory>,
        limits: Limits,
    ) -> Self {
        let standin = Arc::new(standin);
        let driver = Driver::new(Arc::clone(&standin) as _);
        let card = Card::find(&driver, vendor, None).unwrap();
        let (notices, heard) = mpsc::channel();
        let (rang, rung) = mpsc::channel();
        let window = Arc::new(Window {
            shown: Mutex::default(),
            next: AtomicU64::new(WINDOW),
            notices: Mutex::new(notices),
            rang: Mutex::new(rang),
            let_go: Mutex::default(),
            unmade: Mutex::default(),
            held: Mutex::default(),
            failures: AtomicU64::new(0),
            gave_up: AtomicU64::new(0),
            stuck: AtomicU64::new(0),
            wrong: Mutex::default(),
            full: false.into(),
            left: [const { AtomicU64::new(PLENTY) }; Goods::COUNT],
            copier: OnceLock::new(),
            lacks_copier: Default::default(),
        });
        let link = Arc::clone(&window) as Arc<dyn Link>;
        let setup =
            Setup { driver, card, program: ProgramId(process), is_32_bit, link, guest: memory, limits };
        let program = Program::new(setup, crate::picture::start);
        let next_number = 0x0100_0000 + process * 0x1000;
        Self { program, standin, window, notices: heard, rung, process, linux: false, next_number }
    }

    /// Sends a message, and gives what comes back.
    fn send(&mut self, message: &[u8], given: Option<&Share>) -> Answered {
        self.next_number += 0x40;
        let asked = Asked { message, linux: self.linux, number: self.next_number, given };
        let (give, got) = mpsc::channel();
        self.program.answer(&asked, move |answered| give.send(answered).unwrap());
        got.recv_timeout(Duration::from_secs(20)).expect("an answer")
    }

    fn ask(&mut self, message: &Message) -> Vec<u8> {
        self.send(&message.to(self.process), None).bytes
    }

    /// For answers that start with their status.
    fn status(&mut self, message: &Message) -> Status {
        status_at(&self.ask(message), 0)
    }

    fn device(&mut self) -> u32 {
        let device = u32_at(&self.ask(&Message::new(Command::CreateDevice).u32(0, 0)), 0).unwrap();
        assert_ne!(device, 0);
        device
    }

    fn context(&mut self, device: u32) -> u32 {
        let answer = self.ask(&create_context(device, &self.context_data()));
        let context = u32_at(&answer, HEADER_SIZE).unwrap();
        assert_ne!(context, 0);
        context
    }

    /// As the vendor's driver would have it.
    fn context_data(&self) -> Vec<u8> {
        match self.program.session.card.vendor {
            Vendor::Amd => context_data(),
            Vendor::Nvidia => names::nvidias_context(0x10000, 3204),
        }
    }

    /// What the log has once for each kind, without the lines that each context has.
    fn odd(&self) -> Vec<String> {
        let odd = lock(&self.program.session.odd);
        odd.iter().filter(|line| !line.starts_with("a context on engine ")).cloned().collect()
    }

    /// An allocation without a resource.
    fn allocation(&mut self, device: u32, bytes: u64) -> u32 {
        let answer = self.ask(&create_allocations(device, 0, 0, &[&self.private_data(bytes)]));
        assert_eq!(status_at(&answer, 0), Status::SUCCESS);
        entry(&answer, 0).handle
    }

    /// Private data for so much memory, as the vendor's driver would have it.
    fn private_data(&self, bytes: u64) -> Vec<u8> {
        if self.program.session.card.vendor == Vendor::Nvidia {
            return bytes.to_le_bytes().to_vec();
        }
        let surfaces = vec![amd::allocation::sample::surface(64, 64, 0)];
        amd::allocation::sample::Builder { surfaces, size: bytes, ..Default::default() }.build()
    }

    fn fence(&mut self, device: u32) -> Fence {
        let answer = self.ask(&create_fence(device, 0, 0));
        Fence { handle: u32_at(&answer, 0).unwrap(), at: u64_at(&answer, 16).unwrap() }
    }

    /// What the guest reads at an address of the window.
    fn read(&self, at: u64) -> u64 {
        let shown = lock(&self.window.shown);
        let (address, ..) = shown[&(at & !(PAGE - 1))];
        // SAFETY: shown memory stays until it's hidden, which needs the lock that is held here. The stand-in
        // writes whole numbers there.
        unsafe {
            let place = address + (at & (PAGE - 1)) as usize;
            std::ptr::with_exposed_provenance::<u64>(place).read_volatile()
        }
    }

    fn heard(&self) -> Notice {
        self.notices.recv_timeout(Duration::from_secs(20)).expect("a notice")
    }

    /// Ends the program, and says what it let go of. Nothing may be left, and nothing may have gone wrong.
    #[track_caller]
    fn finish(self) -> Vec<u32> {
        self.program.end();
        let purse = Arc::clone(&self.program.session.purse);
        drop(self.program);
        assert_eq!(Goods::ALL.map(|goods| purse.used(goods)), [0; Goods::COUNT], "it's counted as it is");
        assert_eq!(self.standin.left(), [""; 0], "nothing is left on the card");
        assert_eq!(self.standin.wrong(), [""; 0], "nothing wrong got as far as the driver");
        assert_eq!(*lock(&self.window.wrong), [""; 0], "the window was used in the right order");
        assert!(lock(&self.window.shown).is_empty(), "nothing is still shown");
        std::mem::take(&mut *lock(&self.window.let_go))
    }
}

struct Fence {
    handle: u32,
    /// Where the guest reads it.
    at: u64,
}

/// A message, with offsets from the end of the header.
#[derive(Clone)]
struct Message {
    command: Command,
    bytes: Vec<u8>,
}

impl Message {
    fn new(command: Command) -> Self {
        Self { command, bytes: vec![0; HEADER_SIZE] }
    }

    fn room(mut self, at: usize, bytes: usize) -> (Self, usize) {
        let at = HEADER_SIZE + at;
        self.bytes.resize(self.bytes.len().max(at + bytes), 0);
        (self, at)
    }

    fn u32(self, at: usize, value: u32) -> Self {
        let (mut message, at) = self.room(at, 4);
        set_u32(&mut message.bytes, at, value);
        message
    }

    fn u64(self, at: usize, value: u64) -> Self {
        let (mut message, at) = self.room(at, 8);
        set_u64(&mut message.bytes, at, value);
        message
    }

    fn then_u32(mut self, values: &[u32]) -> Self {
        values.iter().for_each(|&value| put_u32(&mut self.bytes, value));
        self
    }

    fn then_u64(mut self, values: &[u64]) -> Self {
        values.iter().for_each(|&value| put_u64(&mut self.bytes, value));
        self
    }

    fn then(mut self, data: &[u8]) -> Self {
        self.bytes.extend_from_slice(data);
        self
    }

    /// Without its last bytes.
    fn cut(mut self, bytes: usize) -> Self {
        self.bytes.truncate(self.bytes.len() - bytes);
        self
    }

    fn to(&self, process: u32) -> Vec<u8> {
        let mut bytes = self.bytes.clone();
        set_u32(&mut bytes, 8, process);
        set_u32(&mut bytes, 16, self.command.to_wire());
        bytes
    }
}

fn status_at(answer: &[u8], at: usize) -> Status {
    Status(u32_at(answer, at).unwrap())
}

/// The smallest private data for an AMD context.
fn context_data() -> Vec<u8> {
    let mut data = vec![0; 0x40];
    set_u32(&mut data, 0, 0x40);
    data
}

fn create_context(device: u32, private: &[u8]) -> Message {
    let size = private.len() as u32;
    Message::new(Command::CreateContext).u32(4, device).u32(12, 1).u32(24, size).then(private)
}

/// A message for allocations in one go, each with this private data.
fn create_allocations(device: u32, resource: u32, flags: u32, each: &[&[u8]]) -> Message {
    let mut message = Message::new(Command::CreateAllocation)
        .u32(0, device)
        .u32(4, resource)
        .u32(16, each.len() as u32)
        .u32(20, flags)
        .u64(32, 0);
    for private in each {
        message = message.then_u32(&[0, private.len() as u32, 0]);
    }
    each.iter().fold(message, |message, private| message.then(private))
}

/// Destroys a resource, or the allocations named.
fn destroy_allocations(device: u32, resource: u32, handles: &[u32]) -> Message {
    Message::new(Command::DestroyAllocation)
        .u32(0, device)
        .u32(4, resource)
        .u32(8, handles.len() as u32)
        .u32(12, 0b11)
        .then_u32(handles)
}

/// One allocation in an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Entry {
    handle: u32,
    flags: u32,
    bytes: u64,
}

fn entry(answer: &[u8], index: usize) -> Entry {
    let at = 0x10 + index * 0x48;
    Entry {
        handle: u32_at(answer, at).unwrap(),
        flags: u32_at(answer, at + 8).unwrap(),
        bytes: u64_at(answer, at + 16).unwrap(),
    }
}

fn create_fence(device: u32, flags: u32, value: u64) -> Message {
    create_sync_object(device, 5, flags, value)
}

fn create_sync_object(device: u32, kind: u32, flags: u32, initial: u64) -> Message {
    Message::new(Command::CreateSyncObject)
        .u32(0, device)
        .u32(8, kind)
        .u32(12, flags)
        .u64(16, initial)
        .u64(88, 0)
}

/// A signal of these objects by these contexts, or by the processor for a device.
fn signal(device: u32, contexts: &[u32], objects: &[u32], values: &[u64]) -> Message {
    Message::new(Command::SignalSyncObject)
        .u32(0, objects.len() as u32)
        .u32(8, contexts.len() as u32)
        .u32(24, device)
        .u32(28, 0)
        .then_u32(objects)
        .then_u32(contexts)
        .then_u64(values)
}

fn wait_on_cpu(device: u32, objects: &[u32], values: &[u64], event: u64) -> Message {
    Message::new(Command::WaitOnCpu)
        .u32(0, device)
        .u32(4, objects.len() as u32)
        .u64(16, event)
        .u64(24, 1)
        .then_u32(objects)
        .then_u64(values)
}

fn wait_on_gpu(queue: u32, objects: &[u32], values: &[u64]) -> Message {
    Message::new(Command::WaitOnGpu)
        .u32(0, queue)
        .u32(4, objects.len() as u32)
        .u64(8, 0)
        .then_u64(values)
        .then_u32(objects)
}

/// AMD's private data for work without commands.
fn empty_work() -> Vec<u8> {
    [0xAAu32.to_le_bytes(), 0u32.to_le_bytes()].concat()
}

fn submit(context: u32, private: &[u8]) -> Message {
    Message::new(Command::SubmitToContext)
        .u32(24, 1)
        .u32(28, context)
        .u32(296, private.len() as u32)
        .u64(376, 0)
        .then(private)
}

/// The share that an answer came with.
fn offered(answered: Answered) -> Share {
    match answered.sharing {
        Sharing::Offered(share, _) => share,
        _ => panic!("nothing was shared"),
    }
}
