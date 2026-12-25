//! What a guest program has on the card. Each object gives itself back when the last hold of it goes, in the
//! order that Windows needs: out of the guest first, then unlocked, then destroyed, and the device last.

use std::any::Any;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::os::windows::io::OwnedHandle;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Instant;

use guesthouse_messages::Status;

use crate::driver::{self, Driver, Locked};
use crate::fences::Fillers;
use crate::goods::Taken;
use crate::link::{Offer, Shown, Use};
use crate::picture::Surface;
use crate::picture::pages::View;
use crate::program::{Change, Cost, Mapped, Noted, Order, Runs, Told, Trail};
use crate::waits::Bell;

/// Locks, also after another thread panicked: the tables are whole between any two statements that matter.
pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub struct Device {
    pub driver: Driver,
    pub handle: u32,
    /// A paging queue of ours, once a message has come that needs one and names none. The guest can't name it.
    pub own_queue: Mutex<Option<driver::PagingQueue>>,
    pub own_backlog: Mutex<Backlog>,
    /// Its work has failed, and the VMM knows.
    pub failed: AtomicBool,
    /// The guest's driver gave it up when all its work was done. Windows says from then on that it had a fault.
    pub given_up: AtomicBool,
    /// When the last context or queue was destroyed that the card had got work for.
    pub worked_until: Mutex<Option<Instant>>,
    pub taken: Taken,
    /// What those things count for that Windows wouldn't destroy.
    pub left_over: Mutex<Vec<Box<dyn Any + Send>>>,
}

impl Device {
    /// Windows hasn't destroyed something of this device's, so that is still there. It frees all of a device's things
    /// with the device, and until then this goes on counting.
    pub fn keep(&self, what: &str, why: Status, counts: impl Any + Send) {
        let mut left_over = lock(&self.left_over);
        if left_over.is_empty() {
            log(format_args!("{what} wasn't destroyed, and counts until its device is gone: {:#x}", why.0));
        }
        left_over.push(Box::new(counts));
    }

    /// Takes what our paging queue is through with off its backlog.
    fn settle(&self) {
        let queue = lock(&self.own_queue);
        if let Some(queue) = &*queue {
            // SAFETY: Windows gave this address with the queue, which is there as long as it's in here.
            lock(&self.own_backlog).settle(unsafe { read_fence(queue.fence_address) });
        }
    }
}

fn log(what: std::fmt::Arguments<'_>) {
    eprintln!("guesthouse-gpu-program: {what}");
}

/// Windows hasn't destroyed something that no device's end frees, so this counts until the process ends.
fn keep_for_good(what: &str, why: Status, counts: impl Any + Send) {
    log(format_args!("{what} wasn't destroyed, and counts until the program ends: {:#x}", why.0));
    std::mem::forget(counts);
}

impl Drop for Device {
    fn drop(&mut self) {
        if let Some(queue) = lock(&self.own_queue).take() {
            // It counts for nothing, and goes with the device if not now.
            let _ = self.driver.destroy_paging_queue(queue.handle);
        }
        if let Err(why) = self.driver.destroy_device(self.handle) {
            let left_over = std::mem::take(&mut *lock(&self.left_over));
            keep_for_good("a device", why, (left_over, self.taken.move_out()));
        }
    }
}

pub struct Context {
    pub device: Arc<Device>,
    pub handle: u32,
    /// Windows gives handles again, but nothing else ever has this number.
    pub serial: u64,
    /// The card got work for it.
    pub has_worked: AtomicBool,
    pub order: Mutex<Order>,
    pub points: Mutex<Option<Points>>,
    pub backlog: Mutex<Backlog>,
    pub taken: Taken,
}

impl Drop for Context {
    fn drop(&mut self) {
        if let Err(why) = self.device.driver.destroy_context(self.handle) {
            let backlog = std::mem::take(&mut *lock(&self.backlog));
            self.device.keep("a context", why, (backlog, self.taken.move_out()));
        }
    }
}

/// A fence of ours that a context or a queue raises to say how far it is.
pub struct Points {
    pub fence: Arc<SyncObject>,
    /// Where the fence's value is.
    pub address: usize,
    pub shared: Arc<OwnedHandle>,
    pub last: u64,
}

impl Points {
    /// How far it has got. More than was asked for counts as all of it.
    pub fn reached(&self) -> u64 {
        // SAFETY: Windows gave this address with the fence, which `self.fence` keeps.
        unsafe { read_fence(self.address) }
    }
}

/// A fence's value. Nothing has got anywhere if there's no address.
///
/// # Safety
/// Any other address is one that Windows gave with a fence that is still there.
unsafe fn read_fence(address: usize) -> u64 {
    if address == 0 {
        return 0;
    }
    // SAFETY: the caller's word. The card and Windows write whole numbers there.
    unsafe { std::ptr::with_exposed_provenance::<u64>(address).read_volatile() }
}

/// Something that was queued.
enum Queued {
    /// The room it takes.
    Room(Arc<Taken>),
    Change(Arc<Change>),
}

/// What a context or a queue was given to do and hasn't been seen to be through with.
#[derive(Default)]
pub struct Backlog {
    /// Since its last point.
    open: Vec<Queued>,
    /// Before that, each with the point that comes behind it.
    closed: VecDeque<(u64, Vec<Queued>)>,
}

impl Backlog {
    /// One more thing. Says whether it's time for a point.
    pub fn add(&mut self, room: Arc<Taken>) -> bool {
        const MOST_OPEN: usize = 64;
        const MOST_BYTES: u64 = 1 << 20;
        self.open.push(Queued::Room(room));
        let bytes = |one: &Queued| if let Queued::Room(room) = one { room.amount() } else { 0 };
        self.open.len() >= MOST_OPEN || self.open.iter().map(bytes).sum::<u64>() >= MOST_BYTES
    }

    pub fn add_change(&mut self, change: Arc<Change>) {
        self.open.push(Queued::Change(change));
    }

    pub fn is_open(&self) -> bool {
        !self.open.is_empty()
    }

    /// The changes of addresses that it still has to do.
    pub fn changes(&self) -> impl Iterator<Item = &Arc<Change>> {
        let each = self.closed.iter().flat_map(|(_, each)| each).chain(&self.open);
        each.filter_map(|one| if let Queued::Change(change) = one { Some(change) } else { None })
    }

    /// This point comes behind all that there is.
    pub fn close(&mut self, point: u64) {
        if self.is_open() {
            self.closed.push_back((point, std::mem::take(&mut self.open)));
        }
    }

    fn settle(&mut self, reached: u64) {
        while self.closed.front().is_some_and(|&(point, _)| point <= reached) {
            self.closed.pop_front();
        }
    }
}

pub struct HardwareQueue {
    pub context: Arc<Context>,
    pub handle: u32,
    /// The fence that says how far it is. Windows made it with the queue, and it goes with it.
    pub sync_object: u32,
    pub shown: Option<Shown>,
    /// As for a context.
    pub has_worked: AtomicBool,
    pub order: Mutex<Order>,
    pub points: Mutex<Option<Points>>,
    pub backlog: Mutex<Backlog>,
    /// They go after the queue, as fields do.
    pub fillers: Fillers,
    pub taken: Taken,
}

impl Drop for HardwareQueue {
    fn drop(&mut self) {
        self.shown = None;
        let device = &self.context.device;
        if let Err(why) = device.driver.destroy_hardware_queue(self.handle) {
            let backlog = std::mem::take(&mut *lock(&self.backlog));
            device.keep("a hardware queue", why, (backlog, self.taken.move_out()));
        }
    }
}

pub struct PagingQueue {
    pub device: Arc<Device>,
    pub handle: u32,
    pub serial: u64,
    /// Its fence says how far it is, and where that is.
    pub sync_object: u32,
    pub fence_address: usize,
    pub backlog: Mutex<Backlog>,
    pub told: Mutex<Told>,
    pub shown: Option<Shown>,
    /// They go after the queue, as fields do.
    pub fillers: Fillers,
    pub taken: Taken,
}

impl PagingQueue {
    /// How far its fence is.
    pub fn reached(&self) -> u64 {
        // SAFETY: Windows gave this address with the queue, which goes only with this.
        unsafe { read_fence(self.fence_address) }
    }

    pub fn has_reached(&self, value: u64) -> bool {
        self.reached() >= value
    }

    /// Takes what it is through with off its backlog.
    fn settle(&self) {
        lock(&self.backlog).settle(self.reached());
    }
}

impl Drop for PagingQueue {
    fn drop(&mut self) {
        self.shown = None;
        if let Err(why) = self.device.driver.destroy_paging_queue(self.handle) {
            self.device.keep("a paging queue", why, self.taken.move_out());
        }
    }
}

pub struct SyncObject {
    pub device: Arc<Device>,
    pub handle: u32,
    pub monitored_fence: bool,
    /// It was opened by a number, and so for all devices. Any other is for its own device alone.
    pub on_all_devices: bool,
    pub shown: Option<Shown>,
    /// For a kind that has no value and sets an event instead.
    pub bell: Option<Bell>,
    /// Where a monitored fence's value is, or zero.
    pub address: usize,
    /// The last number that it got to be shared by, or was opened by. Zero if there's none.
    pub shared_as: AtomicU32,
    /// The numbers it is shared by.
    pub uses: Mutex<Vec<Use>>,
    pub taken: Taken,
}

impl SyncObject {
    /// How far a monitored fence is.
    pub fn reached(&self) -> u64 {
        // SAFETY: Windows gave this address with the fence, which goes only with this.
        unsafe { read_fence(self.address) }
    }

    pub fn shared_as(&self) -> Option<u32> {
        Some(self.shared_as.load(Ordering::Relaxed)).filter(|&number| number != 0)
    }
}

impl Drop for SyncObject {
    fn drop(&mut self) {
        self.shown = None;
        let Err(why) = self.device.driver.destroy_sync_object(self.handle) else { return };
        // It's still there, so Windows may set the event too. But the guest's own is gone by the time that it hears of this.
        let event = self.bell.take().map(Bell::quiet);
        let counts = (std::mem::take(&mut *lock(&self.uses)), event, self.taken.move_out());
        if self.on_all_devices {
            keep_for_good("a sync object", why, counts);
        } else {
            self.device.keep("a sync object", why, counts);
        }
    }
}

/// The memory behind one allocation or a whole resource, which Windows destroys in one piece.
pub struct Memory {
    pub device: Arc<Device>,
    /// Destroys them all together. Zero if each stands for itself.
    pub resource: u32,
    pub each: Vec<Piece>,
    pub shared_by: Option<Use>,
    pub holds: Mutex<Holds>,
    /// What the runs of addresses count for that it's mapped at, by numbers that [`Runs`] has for them.
    pub runs: Mutex<BTreeMap<u64, Cost>>,
    /// The resource that these were added to, which goes after them.
    pub parent: Option<Arc<Self>>,
}

/// What memory counts for.
#[derive(Default)]
pub struct Holds {
    /// Others can open it. This goes before what was taken for it, so that the VMM counts it as nobody's before it's off
    /// this program's account.
    pub offer: Option<Offer>,
    /// How much it is, with all that was added to it, whether the guest still knows that by name or not.
    pub bytes: u64,
    /// How much it is if another program made it. It's on that one's account, until this one shares it too.
    pub others: u64,
    pub taken: Vec<Taken>,
}

pub struct Piece {
    pub handle: u32,
    /// `None` if the processor can't reach it.
    pub locked: Option<Locked>,
    pub shown: Mutex<Option<Shown>>,
}

impl Memory {
    /// So much more was taken for it.
    pub fn count(&mut self, taken: impl IntoIterator<Item = Taken>) {
        let holds = self.holds.get_mut().unwrap_or_else(PoisonError::into_inner);
        for one in taken {
            holds.bytes += one.bytes();
            if let Some(parent) = &self.parent {
                lock(&parent.holds).bytes += one.bytes();
            }
            holds.taken.push(one);
        }
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        let driver = &self.device.driver;
        for piece in &self.each {
            *lock(&piece.shown) = None;
            if piece.locked.is_some() {
                let _ = driver.unlock(self.device.handle, piece.handle);
            }
        }
        let handles: Vec<u32> = self.each.iter().map(|piece| piece.handle).collect();
        let named: &[u32] = if self.resource == 0 { &handles } else { &[] };
        let failed = driver.destroy_allocations(self.device.handle, self.resource, named).err();
        let mine = self.holds.get_mut().unwrap_or_else(PoisonError::into_inner);
        if let Some(why) = failed {
            let runs = std::mem::take(self.runs.get_mut().unwrap_or_else(PoisonError::into_inner));
            // If it's part of a resource, what it holds goes to that below.
            let holds = if self.parent.is_none() { std::mem::take(mine) } else { Holds::default() };
            self.device.keep("memory", why, (self.shared_by.take(), runs, holds));
        }
        if let Some(parent) = &self.parent {
            let its = &mut *lock(&parent.holds);
            // Whoever else has the resource has this too, and it's still in there if it wasn't destroyed.
            if its.offer.is_some() || failed.is_some() {
                its.taken.append(&mut mine.taken);
            } else {
                its.bytes -= mine.bytes;
            }
        }
    }
}

/// An allocation, as the guest knows it.
pub struct Allocation {
    pub device: u32,
    pub resource: u32,
    pub surface: Surface,
    /// How far into it the card may be sent. Zero if that isn't known.
    pub reach: u64,
    pub memory: Backed,
    /// Counts up, so that the newest can be told.
    pub serial: u64,
    pub priority: Option<u32>,
    /// Where the card is sent for memory that it can't reach, once the guest has asked. One of [`Objects::nowhere`].
    pub nowhere: Option<u64>,
    /// What it counts for, if the guest brought its memory. Otherwise its [`Memory`] has that.
    pub taken: Vec<Taken>,
    /// For the log, if it goes from one program to another.
    pub noted: Option<Noted>,
}

/// What is behind an allocation.
#[derive(Clone)]
pub enum Backed {
    Host {
        memory: Arc<Memory>,
        place: usize,
    },
    /// Memory that the guest brings. Windows knows nothing of it. Each page is `None` until the guest has said
    /// which it is.
    Guest {
        pages: Vec<Option<u64>>,
    },
    /// Memory of this process, for the guest's processor. Windows' graphics know nothing of it either.
    Plain {
        memory: Arc<Plain>,
    },
}

pub struct Plain {
    /// The guest's, which goes before the memory does.
    pub shown: Mutex<Option<Shown>>,
    pub view: View,
    /// Whole pages, all of them in the view.
    pub bytes: u64,
    /// Its place on the program's account. A copy may keep the memory longer than the surface is there.
    pub taken: Taken,
}

/// Why something isn't done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Refused(pub Status);

/// All that a program has, by the numbers that the guest knows it by.
#[derive(Default)]
pub struct Objects {
    pub devices: HashMap<u32, Arc<Device>>,
    pub contexts: HashMap<u32, Arc<Context>>,
    pub queues: HashMap<u32, Arc<HardwareQueue>>,
    pub paging_queues: HashMap<u32, Arc<PagingQueue>>,
    pub sync_objects: HashMap<u32, Arc<SyncObject>>,
    /// The fences of queues, which aren't objects of their own.
    pub queue_fences: HashMap<u32, u32>,
    /// What this program shares, by the number it is shared by, which the guest may use as a handle.
    pub by_number: HashMap<u32, u32>,
    /// Shared fences that were opened to signal them, by number and device.
    pub opened: HashMap<(u32, u32), Arc<SyncObject>>,
    /// The fences of [`Points`], which go with their context or queue.
    pub points: HashMap<u32, Weak<SyncObject>>,
    pub allocations: HashMap<u32, Allocation>,
    /// Resources and the device of each.
    pub resources: HashMap<u32, u32>,
    /// What is at which address, while work is held back.
    pub mapped: BTreeMap<u64, Mapped>,
    /// How much work was held back.
    pub held: usize,
    /// Addresses that are set aside, which outlive the device they were made with.
    pub reserved: BTreeMap<u64, (u64, Vec<Taken>)>,
    /// How many wishes for such addresses the log has.
    pub reservations_told: u32,
    /// Runs of addresses with nothing behind them, and how long each is: the card reads zeros there, and what it
    /// writes is dropped. They stay until the program ends, as the card may still have work that names one when its
    /// surface is gone. Nothing but another such surface gets it then.
    pub nowhere: BTreeMap<u64, (u64, Vec<Taken>)>,
    /// Those that something is mapped at.
    pub runs: Runs,
    /// What happened to addresses, for the log.
    pub trail: Trail,
    /// Changes of addresses that a context or a queue hadn't done when it was destroyed.
    pub never_done: Vec<Arc<Change>>,
    /// A device for what the guest makes for the card and not for one of its own devices.
    pub own_device: Option<Arc<Device>>,
    pub next_serial: u64,
    pub next_guest_backed: u32,
}

/// A number that isn't one of this program's, or is one of something else.
const NOT_OURS: Refused = Refused(Status::INVALID_PARAMETER);

/// Tells the kinds of objects that can be named by the same field apart.
#[derive(Clone)]
pub enum Engine {
    Context(Arc<Context>),
    Queue(Arc<HardwareQueue>),
}

impl Engine {
    pub fn handle(&self) -> u32 {
        match self {
            Self::Context(context) => context.handle,
            Self::Queue(queue) => queue.handle,
        }
    }

    pub fn is_queue(&self) -> bool {
        matches!(self, Self::Queue(_))
    }

    pub fn device(&self) -> &Arc<Device> {
        match self {
            Self::Context(context) => &context.device,
            Self::Queue(queue) => &queue.context.device,
        }
    }

    pub fn order(&self) -> &Mutex<Order> {
        match self {
            Self::Context(context) => &context.order,
            Self::Queue(queue) => &queue.order,
        }
    }

    pub fn points(&self) -> &Mutex<Option<Points>> {
        match self {
            Self::Context(context) => &context.points,
            Self::Queue(queue) => &queue.points,
        }
    }

    pub fn backlog(&self) -> &Mutex<Backlog> {
        match self {
            Self::Context(context) => &context.backlog,
            Self::Queue(queue) => &queue.backlog,
        }
    }

    /// Takes what it is through with off its backlog.
    pub fn settle(&self) {
        if let Some(points) = &*lock(self.points()) {
            lock(self.backlog()).settle(points.reached());
        }
    }
}

/// What changes addresses.
#[derive(Clone)]
pub enum Changer {
    Context(Arc<Context>),
    Queue(Arc<PagingQueue>),
    /// By the paging queue of ours.
    Device(Arc<Device>),
}

impl Changer {
    pub fn backlog(&self) -> &Mutex<Backlog> {
        match self {
            Self::Context(context) => &context.backlog,
            Self::Queue(queue) => &queue.backlog,
            Self::Device(device) => &device.own_backlog,
        }
    }

    pub fn settle(&self) {
        match self {
            Self::Context(context) => Engine::Context(Arc::clone(context)).settle(),
            Self::Queue(queue) => queue.settle(),
            Self::Device(device) => device.settle(),
        }
    }

    pub fn device(&self) -> u32 {
        match self {
            Self::Context(context) => context.device.handle,
            Self::Queue(queue) => queue.device.handle,
            Self::Device(device) => device.handle,
        }
    }
}

impl Objects {
    pub fn changers(&self) -> Vec<Changer> {
        let contexts = self.contexts.values().map(|context| Changer::Context(Arc::clone(context)));
        let queues = self.paging_queues.values().map(|queue| Changer::Queue(Arc::clone(queue)));
        let devices = self.devices.values().map(|device| Changer::Device(Arc::clone(device)));
        contexts.chain(queues).chain(devices).collect()
    }

    pub fn device(&self, handle: u32) -> Result<&Arc<Device>, Refused> {
        self.devices.get(&handle).ok_or(NOT_OURS)
    }

    pub fn context(&self, handle: u32) -> Result<&Arc<Context>, Refused> {
        self.contexts.get(&handle).ok_or(NOT_OURS)
    }

    pub fn paging_queue(&self, handle: u32) -> Result<&Arc<PagingQueue>, Refused> {
        self.paging_queues.get(&handle).ok_or(NOT_OURS)
    }

    /// A context or a hardware queue. Many messages name one where another would name the other.
    pub fn engine(&self, handle: u32) -> Result<Engine, Refused> {
        let queue = self.queues.get(&handle).map(|queue| Engine::Queue(Arc::clone(queue)));
        let context = || self.contexts.get(&handle).map(|context| Engine::Context(Arc::clone(context)));
        queue.or_else(context).ok_or(NOT_OURS)
    }

    /// Windows' handle of a sync object that the guest names by that, by the number it is shared by, or as a
    /// queue's fence.
    pub fn sync_object(&self, handle: u32) -> Result<u32, Refused> {
        let handle = self.by_number.get(&handle).copied().unwrap_or(handle);
        let known = self.sync_objects.contains_key(&handle) || self.queue_fences.contains_key(&handle);
        if known { Ok(handle) } else { Err(NOT_OURS) }
    }

    /// The same for one that has to work on this device.
    pub fn sync_object_on(&self, handle: u32, device: u32) -> Result<u32, Refused> {
        let handle = self.sync_object(handle)?;
        let object = self.sync_objects.get(&handle);
        let fits = object.is_some_and(|object| object.on_all_devices || object.device.handle == device)
            || self.queue_fences.get(&handle) == Some(&device);
        if fits { Ok(handle) } else { Err(NOT_OURS) }
    }

    /// Whether one of them is a monitored fence, by Windows' handle of it. A queue's own fence is.
    pub fn is_monitored(&self, sync_object: u32) -> bool {
        self.sync_objects.get(&sync_object).is_none_or(|object| object.monitored_fence)
    }

    pub fn sync_object_list(
        &self,
        handles: impl Iterator<Item = u32>,
        device: u32,
    ) -> Result<Vec<u32>, Refused> {
        handles.map(|handle| self.sync_object_on(handle, device)).collect()
    }

    /// The device that a sync object was made on.
    pub fn device_of(&self, sync_object: u32) -> Result<&Arc<Device>, Refused> {
        let handle = self.sync_object(sync_object)?;
        match self.sync_objects.get(&handle) {
            Some(object) => Ok(&object.device),
            None => self.device(self.queue_fences[&handle]),
        }
    }

    /// An allocation that Windows has made, on this device.
    pub fn host_allocation(
        &self,
        handle: u32,
        device: u32,
    ) -> Result<(&Allocation, &Arc<Memory>, usize), Refused> {
        let allocation = self.allocations.get(&handle).filter(|one| one.device == device).ok_or(NOT_OURS)?;
        match &allocation.memory {
            Backed::Host { memory, place } => Ok((allocation, memory, *place)),
            Backed::Guest { .. } | Backed::Plain { .. } => Err(Refused(Status::NOT_SUPPORTED)),
        }
    }

    /// Whether it's an allocation on this device that Windows' graphics know nothing of.
    pub fn is_not_the_cards(&self, handle: u32, device: u32) -> bool {
        let allocation = self.allocations.get(&handle).filter(|one| one.device == device);
        allocation.is_some_and(|one| one.host_memory().is_none())
    }

    /// One that is this process's own memory, on this device.
    pub fn plain(&self, handle: u32, device: u32) -> Option<&Plain> {
        let allocation = self.allocations.get(&handle).filter(|one| one.device == device)?;
        if let Backed::Plain { memory } = &allocation.memory { Some(memory) } else { None }
    }

    /// Whether the guest has this allocation's memory in its own.
    pub fn is_shown(&self, handle: u32) -> bool {
        let Some(Backed::Host { memory, place }) = self.allocations.get(&handle).map(|one| &one.memory)
        else {
            return false;
        };
        lock(&memory.each[*place].shown).is_some()
    }

    /// A list of such allocations.
    pub fn host_allocations(
        &self,
        handles: impl Iterator<Item = u32>,
        device: u32,
    ) -> Result<Vec<u32>, Refused> {
        handles.map(|handle| self.host_allocation(handle, device).map(|_| handle)).collect()
    }

    pub fn serial(&mut self) -> u64 {
        self.next_serial += 1;
        self.next_serial
    }

    /// Takes a device and all that is on it out of the tables. What nobody else holds is destroyed by that.
    pub fn forget_device(&mut self, device: u32) -> Option<Arc<Device>> {
        let gone = self.devices.remove(&device)?;
        self.forget_what_is_on(device);
        Some(gone)
    }

    pub fn forget_what_is_on(&mut self, device: u32) {
        self.queues.retain(|_, queue| queue.context.device.handle != device);
        self.contexts.retain(|_, context| context.device.handle != device);
        self.queue_fences.retain(|_, of| *of != device);
        self.points.retain(|_, fence| fence.strong_count() > 0);
        self.opened.retain(|&(_, of), _| of != device);
        self.sync_objects.retain(|_, object| object.device.handle != device);
        let left = &self.sync_objects;
        self.by_number.retain(|_, object| left.contains_key(object));
        self.paging_queues.retain(|_, queue| queue.device.handle != device);
        self.allocations.retain(|_, allocation| allocation.device != device);
        self.resources.retain(|_, of| *of != device);
    }
}
