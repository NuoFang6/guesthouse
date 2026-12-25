//! Where the card finds a program's memory: paging queues, residency and addresses.

use std::collections::HashSet;
use std::os::windows::io::AsHandle;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use guesthouse_messages::address::{
    MapRequest, PAGE_SIZE, ReserveRequest, UpdateOperation, UpdateRequest, two_values_and_status,
};
use guesthouse_messages::sync::{first_handle, paging_queue_answer};
use guesthouse_messages::wire::{Malformed, U32List, declared_count, i32_at, put_u64, u32_at, u64_at};
use guesthouse_messages::{Command, HEADER_SIZE, Status};
use windows_sys::Wdk::Graphics::Direct3D::D3DDDIGPUVIRTUALADDRESS_RESERVE_NO_ACCESS;

use super::allocations::LARGE_PAGE;
use super::notes::{Mapped, Noted};
use super::paging::done_at;
use super::trail::Happened;
use super::updates::protection_of;
use super::{Answered, Change, Cost, Failure, Handled, INVALID, NOT_SUPPORTED, Session};
use crate::driver::{MapAddresses, Reserve};
use crate::fences::at_page_start;
use crate::goods::{Goods, Taken};
use crate::objects::{Allocation, Backlog, Changer, Device, Engine, Objects, PagingQueue, lock};
use crate::picture::Reply;
use crate::vendor::Vendor;
use crate::waits::Event;

/// Where a program's addresses end. No card of today reaches further.
const END: u64 = 1 << 48;

/// Where a message about residency or a mapping names its queue, and its device. The second one's device comes
/// after the block that Windows has for the call.
const RESIDENT_QUEUE: usize = HEADER_SIZE + 4;
const RESIDENT_DEVICE: usize = HEADER_SIZE;
const MAP_QUEUE: usize = HEADER_SIZE;
const MAP_DEVICE: usize = HEADER_SIZE + 0x68;

/// A fence says when it's done.
pub(super) const PENDING: Status = Status(0x103);
/// The card didn't get there in time.
const TOO_LATE: Status = Status(0xC000_00B5);
/// How long the card may take for what a guest's kernel waits for. Windows resets one that has hung for two
/// seconds, and after that nobody has to wait any more. So this is only for what nobody has thought of, and it's long:
/// a card whose memory is full first moves some of it away, a busy PC takes its time for that, and a guest's Windows
/// that hears no gives the card up.
const PAGING_LIMIT: Duration = Duration::from_secs(if cfg!(test) { 5 } else { 60 });

/// What came of a call that a paging queue does.
struct Paged {
    status: Status,
    /// The queue's fence has this value once it's done, see [`done_at`].
    fence_value: u64,
    /// How many bytes the program should give up, or where the addresses are.
    result: u64,
    /// Windows never heard of it.
    is_ours: bool,
}

impl Paged {
    /// There was nothing to do for a paging queue.
    fn at_once(result: u64) -> Self {
        Self { status: Status::SUCCESS, fence_value: 0, result, is_ours: true }
    }
}

/// Whether it's a message for a paging queue and there is none in it. A guest's Windows sends such for what its
/// kernel itself has on the card, like the screen's surface.
pub(super) fn names_no_queue(command: Command, m: &[u8]) -> bool {
    let at = match command {
        Command::MakeResident => RESIDENT_QUEUE,
        Command::MapGpuAddresses => MAP_QUEUE,
        _ => return false,
    };
    u32_at(m, at) == Ok(0)
}

/// A run of whole pages below the end, or nothing.
pub(super) fn check_run(base: u64, bytes: u64) -> Handled {
    let whole = base.is_multiple_of(PAGE_SIZE) && bytes.is_multiple_of(PAGE_SIZE) && bytes != 0;
    let inside = base.checked_add(bytes).is_some_and(|end| end <= END);
    if whole && inside { Ok(()) } else { Err(INVALID) }
}

/// Whether the program itself has set aside any of this. A driver may ask for the same place for each of its devices.
pub(super) fn is_set_aside(objects: &Objects, base: u64, bytes: u64) -> bool {
    let before = objects.reserved.range(..base.saturating_add(bytes)).next_back();
    base != 0 && before.is_some_and(|(&start, &(long, _))| base < start + long)
}

/// Where Windows may choose a run of `bytes`.
fn check_choice(base: u64, lowest: u64, limit: u64, bytes: u64) -> Handled {
    check_run(base, bytes)?;
    check_run(lowest, bytes)?;
    let room = limit == 0 || (limit <= END && lowest.checked_add(bytes).is_some_and(|end| end <= limit));
    if room { Ok(()) } else { Err(INVALID) }
}

/// Whether `bytes` from `offset` are in an allocation of `whole`. One of unknown size is for Windows to check.
pub(super) fn check_part(offset: u64, bytes: u64, whole: u64) -> Handled {
    let end = offset.checked_add(bytes).ok_or(INVALID)?;
    if whole == 0 || end <= whole.next_multiple_of(PAGE_SIZE) { Ok(()) } else { Err(INVALID) }
}

/// A message's list of handles, whose count is at `at` and which follows it.
fn handles(m: &[u8], at: usize) -> Result<U32List<'_>, Malformed> {
    U32List::at(m, at + 4, declared_count(m, at, 4)?)
}

impl Session {
    pub(super) fn create_paging_queue(&self, objects: &mut Objects, m: &[u8], out: &mut Answered) -> Handled {
        let device = Arc::clone(objects.device(first_handle(m)?)?);
        let priority = i32_at(m, HEADER_SIZE + 4)?;
        // Below normal, normal and above it.
        if !(-1..=1).contains(&priority) {
            return Err(INVALID);
        }
        let taken = self.take(Goods::Queues, 1)?;
        let driver = &self.driver;
        let (queue, address, fillers) = at_page_start(
            &device,
            &self.purse,
            0,
            || driver.create_paging_queue(device.handle, priority).map(|queue| (queue, queue.fence_address)),
            |queue| {
                if let Err(why) = driver.destroy_paging_queue(queue.handle) {
                    device.keep("a paging queue", why, self.purse.take(Goods::Queues, 1));
                }
            },
        )?;
        let mut made = PagingQueue {
            handle: queue.handle,
            serial: objects.serial(),
            sync_object: queue.sync_object,
            fence_address: queue.fence_address,
            backlog: Mutex::default(),
            told: Mutex::default(),
            shown: None,
            fillers,
            device,
            taken,
        };
        let shown = self.show_fence(address)?;
        let at = shown.at();
        made.shown = Some(shown);
        paging_queue_answer(queue.handle, queue.sync_object, at, &mut out.bytes);
        objects.queue_fences.insert(queue.sync_object, made.device.handle);
        objects.paging_queues.insert(queue.handle, Arc::new(made));
        Ok(())
    }

    pub(super) fn destroy_paging_queue(
        &self,
        objects: &mut Objects,
        m: &[u8],
        out: &mut Answered,
    ) -> Handled {
        let queue = Arc::clone(objects.paging_queue(first_handle(m)?)?);
        self.let_change(objects, vec![Changer::Queue(Arc::clone(&queue))]);
        self.let_page(&queue);
        let gone = objects.paging_queues.remove(&first_handle(m)?).ok_or(INVALID)?;
        objects.queue_fences.remove(&gone.sync_object);
        out.set_status(Status::SUCCESS)
    }

    /// Those of a list that Windows made. The rest no card reaches, and they are always there.
    fn of_the_cards(&self, objects: &Objects, named: U32List<'_>, device: u32) -> Result<Vec<u32>, Failure> {
        let is_the_cards = |handle: &u32| !objects.is_not_the_cards(*handle, device);
        Ok(objects.host_allocations(named.iter().filter(is_the_cards), device)?)
    }

    /// Does what a message without a queue is for, by a queue of ours. There's no fence that the guest could look
    /// at, so it takes the answer to mean that it's done, and gets it only then. Until then nothing is locked:
    /// other messages go on, and one of them may be what the card waits for.
    pub(super) fn page_by_own_queue(
        self: &Arc<Self>,
        command: Command,
        m: &[u8],
        give: impl FnOnce(Answered) + Send + 'static,
    ) {
        let (answered, event) = match self.start_paging(command, m) {
            Ok((answered, Some(event))) => (answered, event),
            Ok((answered, None)) => return give(answered),
            Err(failure) => return give(self.refused(command, m, failure)),
        };
        let (session, message) = (Arc::clone(self), m.to_vec());
        let reply = Reply::new(move |in_time: Option<bool>| {
            give(match in_time {
                Some(true) => answered,
                Some(false) => session.refused(command, &message, TOO_LATE.into()),
                None => session.refused(command, &message, Status::NO_MEMORY.into()),
            });
        });
        // If this fails, the reply goes with it, and says so.
        let _ = self.waits.when_set_within(PAGING_LIMIT, event, move |in_time| reply.send(in_time));
    }

    /// Gives the answer for when it's done, and an event for that if it isn't yet.
    fn start_paging(&self, command: Command, m: &[u8]) -> Result<(Answered, Option<Event>), Failure> {
        let objects = &mut *lock(&self.objects);
        let is_residency = command == Command::MakeResident;
        let device = u32_at(m, if is_residency { RESIDENT_DEVICE } else { MAP_DEVICE })?;
        let device = Arc::clone(objects.device(device)?);
        if !self.waits.has_room() {
            return Err(Status::NO_MEMORY.into());
        }
        let (queue, fence) = self.own_queue(&device)?;
        let paged = if is_residency {
            self.page_in(objects, m, queue, device.handle)
        } else {
            let mut ask = MapRequest::parse(m)?;
            if ask.pages == 0 && ask.allocation != 0 {
                // A guest's Windows has this for its screen's surface. It's taken to mean all of it.
                let allocation = objects.allocations.get(&ask.allocation);
                let allocation = allocation.filter(|one| one.device == device.handle).ok_or(INVALID)?;
                let bytes = allocation.surface.bytes;
                ask.pages = bytes.div_ceil(PAGE_SIZE).saturating_sub(ask.first_page);
            }
            let change = Change::new(0);
            let paged = self.map(objects, m, &ask, queue, device.handle, &change);
            queue_change(&device.own_backlog, paged.as_ref().ok(), change);
            Changer::Device(Arc::clone(&device)).settle();
            paged
        }?;
        if (paged.status.0 as i32) < 0 {
            return Err(paged.status.into());
        }
        let mut answered = Answered::default();
        let (first, second) = if is_residency { (0, paged.result) } else { (paged.result, 0) };
        two_values_and_status(first, second, Status::SUCCESS, &mut answered.bytes);
        let Some(value) = done_at(command, paged.status, paged.fence_value) else {
            return Ok((answered, None));
        };
        let event = Event::new().map_err(|_| Status::NO_MEMORY)?;
        self.driver.wait_on_cpu(device.handle, &[fence], &[value], false, event.as_handle())?;
        Ok((answered, Some(event)))
    }

    /// The device's queue of ours and that queue's fence.
    pub(super) fn own_queue(&self, device: &Device) -> Result<(u32, u32), Failure> {
        let own = &mut *lock(&device.own_queue);
        let queue = match *own {
            Some(queue) => queue,
            None => *own.insert(self.driver.create_paging_queue(device.handle, 0)?),
        };
        Ok((queue.handle, queue.sync_object))
    }

    pub(super) fn make_resident(&self, objects: &mut Objects, m: &[u8], out: &mut Answered) -> Handled {
        // A Linux guest leaves the device before it at zero, so the queue's counts.
        let queue = Arc::clone(objects.paging_queue(u32_at(m, RESIDENT_QUEUE)?)?);
        let paged = self.page_in(objects, m, queue.handle, queue.device.handle)?;
        let value = self.value_of(&queue, Command::MakeResident, &paged);
        two_values_and_status(value, paged.result, paged.status, &mut out.bytes);
        Ok(())
    }

    /// The fence's value that goes back to the guest.
    fn value_of(&self, queue: &PagingQueue, command: Command, paged: &Paged) -> u64 {
        if (paged.status.0 as i32) < 0 {
            return paged.fence_value;
        }
        let of_windows = (!paged.is_ours).then_some(paged.fence_value);
        self.value_for(queue, command, paged.status, of_windows)
    }

    fn page_in(&self, objects: &mut Objects, m: &[u8], queue: u32, device: u32) -> Result<Paged, Failure> {
        /// Whether it can give up less than asked, and whether it can go on without.
        const FLAGS: u32 = 0b11;
        let flags = u32_at(m, HEADER_SIZE + 8)?;
        let named = handles(m, HEADER_SIZE + 12)?;
        if flags & !FLAGS != 0 || named.is_empty() {
            return Err(INVALID);
        }
        let list = self.of_the_cards(objects, named, device)?;
        if list.is_empty() {
            return Ok(Paged::at_once(0));
        }
        let (status, fence_value, to_trim) = self.driver.make_resident(queue, &list, flags);
        if status.0 as i32 >= 0 {
            objects.noted(&list).for_each(|noted| noted.made_resident(status != PENDING));
            let after = (status == PENDING).then_some((queue, fence_value));
            list.iter().for_each(|&allocation| objects.trail.add(Happened::Resident { allocation, after }));
        }
        Ok(Paged { status, fence_value, result: to_trim, is_ours: false })
    }

    pub(super) fn evict(&self, objects: &mut Objects, m: &[u8], out: &mut Answered) -> Handled {
        /// Only if there is need, and what was written isn't kept.
        const FLAGS: u32 = 0b11;
        let device = objects.device(first_handle(m)?)?.handle;
        let flags = u32_at(m, HEADER_SIZE + 4)?;
        let named = handles(m, HEADER_SIZE + 8)?;
        if flags & !FLAGS != 0 || named.is_empty() {
            return Err(INVALID);
        }
        let list = self.of_the_cards(objects, named, device)?;
        // Memory that the guest sees stays where it is, so the guest hears that nothing was freed.
        if list.iter().any(|&handle| objects.is_shown(handle)) {
            self.say(format_args!("memory that the guest sees stays on the card"));
            return Err(NOT_SUPPORTED);
        }
        let to_trim = if list.is_empty() { 0 } else { self.driver.evict(device, &list, flags)? };
        objects.noted(&list).for_each(Noted::evicted);
        list.iter().for_each(|&allocation| objects.trail.add(Happened::Evicted { allocation }));
        put_u64(&mut out.bytes, to_trim);
        Ok(())
    }

    pub(super) fn reserve_addresses(&self, objects: &mut Objects, m: &[u8], out: &mut Answered) -> Handled {
        /// No access, zeroes, or nothing said yet.
        const LAST_KIND: u64 = 2;
        /// Whose addresses they are to be: the adapter's handle, by Microsoft's public headers.
        const HANDLE: usize = HEADER_SIZE;
        /// With an NVIDIA card the log has the first ones of a program, also those that work. All programs share its
        /// room.
        const MOST_TOLD: u32 = 8;
        let ask = ReserveRequest::parse(m)?;
        let handle = u32_at(m, HANDLE)?;
        let (kind, driver_protection) = ReserveRequest::protections(m).ok_or(Malformed)?;
        // The upper half of that field is padding.
        let kind = kind & u64::from(u32::MAX);
        check_choice(ask.base, ask.lowest, ask.limit, ask.size)?;
        if kind > LAST_KIND {
            return Err(INVALID);
        }
        self.rules.driver_protection(driver_protection, &|what| self.passed_on(what));
        let reserve = Reserve {
            base: ask.base,
            lowest: ask.lowest,
            limit: ask.limit,
            bytes: ask.size,
            kind: kind as i32,
            driver_protection,
        };
        let taken = self.room_to_set_aside(ask.size)?;
        let reserved = self.driver.reserve_addresses(self.card.adapter, &reserve);
        if self.card.vendor == Vendor::Nvidia && objects.reservations_told < MOST_TOLD {
            objects.reservations_told += 1;
            let status = reserved.err().unwrap_or(Status::SUCCESS);
            self.say(format_args!("{}", reservation_in_words(&ask, kind, handle, status)));
        }
        let address = reserved.inspect_err(|_| {
            let has = if is_set_aside(objects, ask.base, ask.size) {
                ", which it has set aside already"
            } else {
                ""
            };
            self.say(format_args!(
                "no {:#x} bytes of addresses of kind {kind} at {:#x} or from {:#x} to {:#x}{has}",
                ask.size, ask.base, ask.lowest, ask.limit
            ));
        })?;
        objects.reserved.insert(address, (ask.size, taken));
        put_u64(&mut out.bytes, address);
        put_u64(&mut out.bytes, 0);
        Ok(())
    }

    fn room_to_set_aside(&self, bytes: u64) -> Result<Vec<Taken>, Status> {
        Ok(vec![self.take(Goods::Addresses, 1)?, self.take(Goods::SetAside, bytes as usize)?])
    }

    pub(super) fn map_addresses(&self, objects: &mut Objects, m: &[u8], out: &mut Answered) -> Handled {
        let queue = Arc::clone(objects.paging_queue(u32_at(m, MAP_QUEUE)?)?);
        let change = Change::new(queue.serial);
        let ask = MapRequest::parse(m)?;
        let paged = self.map(objects, m, &ask, queue.handle, queue.device.handle, &change)?;
        queue_change(&queue.backlog, Some(&paged), change);
        let value = self.value_of(&queue, Command::MapGpuAddresses, &paged);
        Changer::Queue(queue).settle();
        two_values_and_status(paged.result, value, paged.status, &mut out.bytes);
        Ok(())
    }

    /// These addresses go with their allocation, so nobody has to give them back.
    ///
    /// `ask` is what `m` asks for, with nothing left open.
    fn map(
        &self,
        objects: &mut Objects,
        m: &[u8],
        ask: &MapRequest,
        queue: u32,
        device: u32,
        change: &Arc<Change>,
    ) -> Result<Paged, Failure> {
        let (protection, driver_protection) = MapRequest::protections(m).ok_or(Malformed)?;
        let bytes = ask.pages.checked_mul(PAGE_SIZE).ok_or(INVALID)?;
        check_choice(ask.address, ask.lowest, ask.limit, bytes)?;
        self.check_protection(protection)?;
        if objects.is_not_the_cards(ask.allocation, device) {
            return self.map_nowhere(objects, ask, bytes, queue);
        }
        self.rules.driver_protection(driver_protection, &|what| self.passed_on(what));
        if ask.allocation != 0 {
            let (allocation, ..) = objects.host_allocation(ask.allocation, device)?;
            let offset = ask.first_page.checked_mul(PAGE_SIZE).ok_or(INVALID)?;
            check_part(offset, bytes, allocation.reach)?;
        }
        // What others have mapped there goes only if they are seen to be through with it before this is given.
        objects.changers().iter().for_each(Changer::settle);
        let cost = self.cost_of_run(bytes)?;
        let spare = self.take(Goods::Addresses, 1)?;
        let (status, address, fence_value) = self.driver.map_addresses(&MapAddresses {
            paging_queue: queue,
            base: ask.address,
            lowest: ask.lowest,
            limit: ask.limit,
            allocation: ask.allocation,
            first_page: ask.first_page,
            pages: ask.pages,
            protection,
            driver_protection,
        });
        self.note_mapped(objects, address, ask.allocation, ask.first_page, bytes);
        if status.0 as i32 >= 0 {
            let who = if ask.address == 0 { "Windows" } else { "the guest" };
            let protection = Some((protection, driver_protection));
            objects.trail.add(Happened::Mapped { at: address, bytes, allocation: Some(ask.allocation) });
            let mapped = Mapped { address, first_page: ask.first_page, bytes, who, protection };
            self.note_place(objects, ask.allocation, &mapped);
            let memory = objects.allocations.get(&ask.allocation).and_then(Allocation::host_memory);
            let memory = memory.map(|memory| (memory, ask.allocation));
            objects.runs.add(address, bytes, memory, cost, spare, change);
        }
        Ok(Paged { status, fence_value, result: address, is_ours: false })
    }

    /// For a surface in the guest's own pages or for its processor alone, of which the card's driver knows nothing. The
    /// picture's part copies to it, so the card never has to, but the guest's kernel wants an address and gives up
    /// without. Nothing can be reached by this one.
    fn map_nowhere(
        &self,
        objects: &mut Objects,
        ask: &MapRequest,
        bytes: u64,
        queue: u32,
    ) -> Result<Paged, Failure> {
        // At an address of the guest's choice there's something of the guest's already.
        if ask.address != 0 {
            return Err(NOT_SUPPORTED);
        }
        let allocation = objects.allocations.get(&ask.allocation).ok_or(INVALID)?;
        let offset = ask.first_page.checked_mul(PAGE_SIZE).ok_or(INVALID)?;
        check_part(offset, bytes, allocation.reach)?;
        let run = match allocation.nowhere {
            Some(base) => Paged::at_once(base),
            None => {
                let whole = allocation.reach.next_multiple_of(LARGE_PAGE);
                let run = self.find_nowhere(objects, ask, whole, queue)?;
                objects.allocations.get_mut(&ask.allocation).ok_or(INVALID)?.nowhere = Some(run.result);
                run
            }
        };
        self.say(format_args!("a surface that the card doesn't see got an address with nothing behind it"));
        Ok(Paged { result: run.result + offset, ..run })
    }

    /// The smallest run that a surface has left behind and that will do, or else a new one.
    fn find_nowhere(
        &self,
        objects: &mut Objects,
        ask: &MapRequest,
        bytes: u64,
        queue: u32,
    ) -> Result<Paged, Failure> {
        /// Far more than a guest has screens and sizes of them.
        const MOST: usize = 1024;
        /// Reads give zeroes there, and writes are dropped.
        const ZERO: u64 = 1 << 2;
        check_choice(0, ask.lowest, ask.limit, bytes)?;
        // Windows wants whole units here, where for a mapping it takes any page.
        let lowest = ask.lowest.next_multiple_of(LARGE_PAGE);
        let limit = ask.limit - ask.limit % LARGE_PAGE;
        check_choice(0, lowest, limit, bytes)?;
        let used: HashSet<u64> = objects.allocations.values().filter_map(|one| one.nowhere).collect();
        let fits =
            |base: u64, long: u64| long >= bytes && base >= lowest && (limit == 0 || base + long <= limit);
        let left = objects.nowhere.iter().map(|(&base, &(long, _))| (base, long));
        let left = left.filter(|&(base, long)| !used.contains(&base) && fits(base, long));
        if let Some((base, _)) = left.min_by_key(|&(_, long)| long) {
            return Ok(Paged::at_once(base));
        }
        if objects.nowhere.len() >= MOST {
            return Err(Status::NO_MEMORY.into());
        }
        let mut taken = self.room_to_set_aside(bytes)?;
        taken.push(self.room_for_tables(bytes)?);
        // Windows' header has a kind that reads as zeroes, but its documentation says to leave the field at zero,
        // which is this one.
        let kind = D3DDDIGPUVIRTUALADDRESS_RESERVE_NO_ACCESS;
        let reserve = Reserve { base: 0, lowest, limit, bytes, kind, driver_protection: 0 };
        let base = self.driver.reserve_addresses(self.card.adapter, &reserve).inspect_err(|status| {
            self.say(format_args!(
                "no {bytes:#x} bytes of addresses with nothing behind them: {:#x}",
                status.0
            ));
        })?;
        objects.nowhere.insert(base, (bytes, taken));
        // Zeroes are mapped there, for work that comes after its surface is gone.
        let (status, _, fence_value) = self.driver.map_addresses(&MapAddresses {
            paging_queue: queue,
            base,
            lowest: 0,
            limit: 0,
            allocation: 0,
            first_page: 0,
            pages: bytes / PAGE_SIZE,
            protection: ZERO,
            driver_protection: 0,
        });
        if (status.0 as i32) < 0 {
            self.say(format_args!("the card doesn't read zeroes there: {:#x}", status.0));
            return Ok(Paged::at_once(base));
        }
        Ok(Paged { status, fence_value, result: base, is_ours: false })
    }

    pub(super) fn update_addresses(&self, objects: &mut Objects, m: &[u8], out: &mut Answered) -> Handled {
        const DEVICE: usize = HEADER_SIZE + 8;
        const CONTEXT: usize = HEADER_SIZE + 12;
        let ask = UpdateRequest::parse(m)?;
        if !ask.is_complete() || ask.count == 0 {
            return Err(Failure::Malformed);
        }
        let device = objects.device(u32_at(m, DEVICE)?)?.handle;
        let context = Arc::clone(objects.context(u32_at(m, CONTEXT)?)?);
        if context.device.handle != device {
            return Err(INVALID);
        }
        let fence = objects.sync_object_on(ask.fence, device)?;
        // The context raises it once it has done this.
        self.are_the_guests(objects, &[fence])?;
        let operations = self.checked_updates(objects, device, &ask, m)?;
        let raw = ask.raw_operations().as_chunks::<{ UpdateRequest::OPERATION_SIZE }>().0;
        let changes = raw.iter().map(|change| UpdateOperation::parse(change));
        let changes: Vec<UpdateOperation> = changes.collect::<Result<_, _>>()?;
        self.settle_if_short(objects, 2 * changes.len() as u64);
        // All of it before anything is done. A copy is one more run that leads to the same memory. And each change
        // may cut a run in two.
        let costs = changes.iter().map(|change| {
            let cost = match *change {
                UpdateOperation::Map { size, .. } | UpdateOperation::Copy { size, .. } => {
                    Some(self.cost_of_run(size)?)
                }
                UpdateOperation::Unmap { .. } | UpdateOperation::Unknown(_) => None,
            };
            Ok((cost, self.take(Goods::Addresses, 1)?))
        });
        let costs: Vec<(Option<Cost>, Taken)> = costs.collect::<Result<_, Status>>()?;
        // Another context's mappings go only if that is through with them before this is given.
        objects.changers().iter().for_each(Changer::settle);
        let all = Change::new(context.serial);
        let of = (device, context.handle, fence);
        let status = self.driver.update_addresses(of, ask.fence_value, ask.no_wait, &operations)?;
        for ((change, raw), (cost, spare)) in changes.into_iter().zip(raw).zip(costs) {
            match (change, cost) {
                (
                    UpdateOperation::Map { address, size, allocation, offset, driver_protection },
                    Some(cost),
                ) => {
                    let first_page = offset / PAGE_SIZE;
                    self.note_mapped(objects, address, allocation, first_page, size);
                    let who = "the guest, by a change of addresses,";
                    let protection = driver_protection.zip(protection_of(raw).ok());
                    let protection = protection.map(|(of_driver, protection)| (protection, of_driver));
                    objects.trail.add(Happened::Mapped {
                        at: address,
                        bytes: size,
                        allocation: Some(allocation),
                    });
                    let mapped = Mapped { address, first_page, bytes: size, who, protection };
                    self.note_place(objects, allocation, &mapped);
                    let memory = objects.allocations.get(&allocation).and_then(Allocation::host_memory);
                    let memory = memory.map(|memory| (memory, allocation));
                    objects.runs.add(address, size, memory, cost, spare, &all);
                }
                // Nobody says what it leads to, so it counts until something else is there.
                (UpdateOperation::Copy { source, destination, size }, Some(cost)) => {
                    self.pen.note_copied(source, destination, size);
                    objects.trail.add(Happened::Mapped { at: destination, bytes: size, allocation: None });
                    objects.runs.add(destination, size, None, cost, spare, &all);
                }
                (UpdateOperation::Unmap { address, size, .. }, _) => {
                    self.pen.note_unmapped(address, size);
                    let by = "a change of addresses";
                    objects.trail.add(Happened::Unmapped { at: address, bytes: size, by });
                    objects.runs.free(address, size, Some(spare), &all);
                }
                _ => {}
            }
        }
        // The context may wait for a fence before it does this. It's asked at once to say when it has, as others may
        // want to know that. If it can't, this goes on counting until somebody asks again.
        lock(&context.backlog).add_change(all);
        let _ = self.raise_point(objects, &Engine::Context(context));
        out.set_status(status)
    }

    /// What was unmapped may be done by now, and nobody has looked.
    fn settle_if_short(&self, objects: &Objects, runs: u64) {
        if !self.purse.has_room(Goods::Addresses, runs) {
            objects.changers().iter().for_each(Changer::settle);
        }
    }

    pub(super) fn free_addresses(&self, objects: &mut Objects, m: &[u8], out: &mut Answered) -> Handled {
        let (base, bytes) = (u64_at(m, HEADER_SIZE + 8)?, u64_at(m, HEADER_SIZE + 16)?);
        check_run(base, bytes)?;
        let mut runs = objects.nowhere.iter().map(|(&start, &(long, _))| start..start + long);
        if let Some(run) = runs.find(|run| base < run.end && run.start < base + bytes) {
            // It goes with the program.
            let inside = run.start <= base && base + bytes <= run.end;
            return if inside { out.set_status(Status::SUCCESS) } else { Err(INVALID) };
        }
        let change = Change::new(0);
        self.let_map(objects, base, bytes, &change);
        let status = self.driver.free_addresses(self.card.adapter, base, bytes)?;
        // The rest of it is still set aside otherwise.
        if objects.reserved.get(&base).is_some_and(|&(long, _)| long <= bytes) {
            objects.reserved.remove(&base);
        }
        if status.0 as i32 >= 0 {
            self.pen.note_unmapped(base, bytes);
            objects.trail.add(Happened::Unmapped { at: base, bytes, by: "the guest's freeing them" });
        }
        objects.runs.free(base, bytes, self.purse.take(Goods::Addresses, 1), &change);
        out.set_status(status)
    }
}

/// Where the addresses are to be, as it was asked for, and not where they came to be.
fn reservation_in_words(ask: &ReserveRequest, kind: u64, handle: u32, status: Status) -> String {
    format!(
        "asks for {:#x} bytes of addresses of kind {kind} at {:#x} or from {:#x} to {:#x}, with the handle \
         {handle:#x}: {:#x}",
        ask.size, ask.base, ask.lowest, ask.limit, status.0
    )
}

/// A paging queue has this mapping to do, unless it did it at once or not at all.
fn queue_change(backlog: &Mutex<Backlog>, paged: Option<&Paged>, change: Arc<Change>) {
    let paged = paged.filter(|paged| paged.status.0 as i32 >= 0);
    let value = paged.and_then(|paged| done_at(Command::MapGpuAddresses, paged.status, paged.fence_value));
    if let Some(value) = value {
        let mut backlog = lock(backlog);
        backlog.add_change(change);
        backlog.close(value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reservation_in_the_log_says_what_was_asked_for() {
        let ask = ReserveRequest { base: 0x2_0000_0000, lowest: 0, limit: 0, size: 1 << 32 };
        assert_eq!(
            reservation_in_words(&ask, 0, 0x4000_0000, Status::INVALID_PARAMETER),
            "asks for 0x100000000 bytes of addresses of kind 0 at 0x200000000 or from 0x0 to 0x0, with the \
             handle 0x40000000: 0xc000000d"
        );
    }
}
