//! Memory: made by the card's driver, or brought by the guest's kernel.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use guesthouse_messages::address::PAGE_SIZE;
use guesthouse_messages::allocation::{
    AllocationEntry, CACHED_FOR_CPU, CreateAllocation, CreateAllocationAnswer, DestroyAllocation,
    OfferAllocations, OpenResource, PRIMARY, ReclaimAllocations, SetGuestPages, UpdateAllocationProperty,
    lock_answer, locked_allocation,
};
use guesthouse_messages::priority::{self, NORMAL_PRIORITY, PriorityRequest};
use guesthouse_messages::standard::StandardRecord;
use guesthouse_messages::sync::first_handle;
use guesthouse_messages::wire::{U32List, set_u64, u32_at};
use guesthouse_messages::{Command, HEADER_SIZE, Status};

use super::notes::{Described, Flags, wish_in_words};
use super::staging::is_staging;
use super::trail::Happened;
use super::{Answered, Asked, Failure, Handled, INVALID, NOT_SUPPORTED, Session, Sharing};
use crate::driver::{Locked, NewAllocation, NewAllocations, Share, SharedKind};
use crate::goods::{Goods, Taken};
use crate::guest::GuestMemory;
use crate::link::{Behind, Offer, Shown, Use};
use crate::objects::{Allocation, Backed, Device, Holds, Memory, Objects, Piece, lock};
use crate::picture::{Backing, Surface, described};

const NEW_RESOURCE: u32 = 0x1;
/// Shared with other programs: by a number, or by a handle that is asked for later.
const SHARED: u32 = 0x2;
const SHARED_BY_HANDLE: u32 = 0x40;
/// Only the program that makes it, and a few of Windows' own, may open it, like the desktop's images. Windows
/// here knows nothing of the guest's programs and would let no other process of ours open it. So it isn't
/// told: which guest program may is for the guest's kernel to say, and only those get a handle.
const RESTRICTED: u32 = 0x10;
/// Those, and: not secured, for a window, and how the processor sees it.
const KNOWN_FLAGS: u32 =
    NEW_RESOURCE | 0x4 | 0x100 | 0x200 | 0x400 | 0x4000 | SHARED | SHARED_BY_HANDLE | RESTRICTED;

/// For two cards of the guest's, like the pictures of a window that is drawn by one and shown by the other. The guest
/// has the card twice: by itself, and as what draws for its screen. A program that takes the first asks for this. Both
/// are the one card here, for which memory that is shared by handle is enough. So Windows isn't told, and makes it
/// like any other.
const ACROSS_CARDS: u32 = 0x800;

/// The program can do without zeroes in it. Windows isn't told of that.
const NEEDS_NO_ZEROES: u32 = 0x4_0000;

/// An allocation has a priority of its own. The message has no room for which, so it gets the usual one.
const OWN_PRIORITY: u32 = 0x4;

/// The numbers of what the guest's kernel has outside of the card's memory, which Windows knows nothing of. The
/// guest keeps a table by them, so they are small, and apart from Windows' own.
const GUEST_NUMBERS: std::ops::Range<u32> = 0x0200_0000..0x0300_0000;
const NUMBER_STEP: u32 = 0x40;

/// How much of that a program may have, as its process doesn't know how much memory the guest has.
const MOST_IN_GUEST_MEMORY: u64 = 1 << 30;

/// A driver may round an allocation up to the card's larger pages.
pub(super) const LARGE_PAGE: u64 = 0x1_0000;

/// What of an allocation's own flags the host hears. That it is a screen's primary surface isn't passed on: it
/// is for a screen of the guest's, and Windows would look for one of its own.
fn flags_for_the_host(flags: u32) -> u32 {
    flags & OWN_PRIORITY
}

/// The flags of a new resource with a screen's surface in it. The VMM shows that, and so has to get a handle to
/// it, which Windows gives only to what was made to be shared. The guest needn't have asked for that, and isn't told.
fn flags_to_be_shown(flags: u32) -> u32 {
    let new_and_not_shared = flags & (NEW_RESOURCE | SHARED) == NEW_RESOURCE;
    if new_and_not_shared { flags | SHARED | SHARED_BY_HANDLE } else { flags }
}

impl Session {
    pub(super) fn create_allocation(
        &self,
        objects: &mut Objects,
        asked: &Asked<'_>,
        out: &mut Answered,
    ) -> Handled {
        let m = asked.message;
        let ask = CreateAllocation::parse(m)?;
        let entries: Vec<AllocationEntry<'_>> = ask.entries().collect();
        let whole = entries.iter().all(|entry| entry.private.len() == entry.private_size as usize);
        if entries.is_empty() || !whole {
            return Err(Failure::Malformed);
        }
        let device = Arc::clone(objects.device(first_handle(m)?)?);
        if let Some(entry) = entries.iter().find(|entry| entry.flags & !(OWN_PRIORITY | PRIMARY) != 0) {
            self.say(format_args!("an allocation with flags {:#x} was refused", entry.flags));
            return Err(NOT_SUPPORTED);
        }
        if ask.guest_backed() {
            return self.create_in_guest_memory(objects, &device, &entries, out);
        }
        const NEW_AND_SHARED: u32 = NEW_RESOURCE | SHARED | SHARED_BY_HANDLE;
        let across_cards = ask.flags & ACROSS_CARDS != 0;
        if ask.flags & !(KNOWN_FLAGS | ACROSS_CARDS | NEEDS_NO_ZEROES) != 0
            || (across_cards && ask.flags & NEW_AND_SHARED != NEW_AND_SHARED)
        {
            self.say(format_args!("allocations with flags {:#x} were refused", ask.flags));
            return Err(NOT_SUPPORTED);
        }
        if across_cards {
            self.say_once("memory for two cards is made as shared memory".into());
        }
        if is_staging(&entries) {
            let place = (u32_at(m, HEADER_SIZE + 4)?, ask.flags & (SHARED | SHARED_BY_HANDLE | ACROSS_CARDS));
            return self.create_staging(objects, &device, &entries[0], place, out);
        }
        let mut sizes = Vec::with_capacity(entries.len());
        for entry in &entries {
            let odd = |what| self.passed_on(what);
            sizes.push(self.rules.allocation(entry.private, &odd).map_err(|why| {
                self.say(format_args!("an allocation was refused: {why}"));
                INVALID
            })?);
        }
        let new = ask.flags & NEW_RESOURCE != 0;
        let (runtime_data, resource_data) = ask.resource_data()?;
        // Before anything is counted or looked at, as this is what the driver gets.
        let model =
            if new && ask.flags & SHARED == 0 { self.model_for(&entries, runtime_data) } else { None };
        let of_runtime = model.as_ref().map_or(runtime_data.len(), |model| model.data.len());
        // What describes a new resource is there once. Otherwise each allocation has it for itself.
        let of_all = of_runtime + resource_data.len();
        let descriptions = entries
            .iter()
            .enumerate()
            .map(|(index, entry)| entry.private.len() + if index == 0 || !new { of_all } else { 0 });
        let taken = self.room_for(&sizes, descriptions)?;
        let resource = u32_at(m, HEADER_SIZE + 4)?;
        let shared = ask.flags & SHARED != 0;
        // A new resource has no number yet, and only a resource can be shared.
        if (new && resource != 0) || (shared && !new) {
            return Err(INVALID);
        }
        let of_device = |memory: &&Arc<Memory>| memory.device.handle == device.handle;
        let parent = match resource {
            0 => None,
            resource => Some(objects.memory_of(resource).filter(of_device).map(Arc::clone).ok_or(INVALID)?),
        };
        // Others may keep it after this program has given it back, and only what was in it when it was shared
        // would count then.
        if parent.as_ref().is_some_and(|parent| lock(&parent.holds).offer.is_some()) {
            self.say(format_args!(
                "more memory for resource {resource:#x} was refused, as it's shared already"
            ));
            return Err(NOT_SUPPORTED);
        }
        let by_number = shared && ask.flags & SHARED_BY_HANDLE == 0;
        if by_number && asked.number == 0 {
            return Err(Status::NO_MEMORY.into());
        }

        let is_screen = entries.iter().any(|entry| entry.flags & PRIMARY != 0);
        let kind = match (is_screen, new, resource) {
            (true, ..) => "a screen's surface",
            (_, true, _) if shared => "a shared resource",
            (_, true, _) => "a resource",
            (_, _, 0) => "allocations without a resource",
            _ => "more memory for a resource",
        };
        let odd = |what| self.passed_on(format!("{what}, with {kind}"));
        self.rules.resource(resource_data, &odd).map_err(|why| {
            self.say(format_args!("{kind} was refused: {why}"));
            INVALID
        })?;
        let make = |flags, runtime_data| {
            self.driver.create_allocations(NewAllocations {
                device: device.handle,
                resource,
                flags,
                runtime_data,
                resource_data,
                each: entries
                    .iter()
                    .map(|entry| NewAllocation {
                        flags: flags_for_the_host(entry.flags),
                        private_data: entry.private.to_vec(),
                    })
                    .collect(),
            })
        };
        let flags = ask.flags & !(RESTRICTED | ACROSS_CARDS | NEEDS_NO_ZEROES);
        let to_be_shown = if is_screen { flags_to_be_shown(flags) } else { flags };
        let with_model = model.as_ref().map(|model| make(to_be_shown, &model.data));
        if let Some(Err(status)) = &with_model {
            self.say(format_args!("a screen's surface isn't made with that: {:#x}", status.0));
        }
        let (made, rows, is_for_copier) = match (with_model, &model) {
            (Some(Ok(made)), Some(model)) => (Ok(made), model.pitch, true),
            _ => (make(to_be_shown, runtime_data), None, false),
        };
        if is_screen {
            let how = made.as_ref().map_or_else(|status| format!("{:#x}", status.0), |_| "made".into());
            self.say(format_args!("a screen's surface with flags {to_be_shown:#x}: {how}"));
        }
        let (made, passed) = match made {
            // It can be drawn on at least, if not shown.
            Err(_) if to_be_shown != flags => (make(flags, runtime_data)?, flags),
            made => (made?, to_be_shown),
        };
        let flags_of = |entry: &AllocationEntry<'_>| Flags {
            asked: [ask.flags, entry.flags],
            passed: [passed, flags_for_the_host(entry.flags)],
        };
        let stated = sizes;
        let of_each = made.each.iter().zip(&stated);
        let (pieces, sizes): (Vec<Piece>, Vec<Option<u64>>) =
            of_each.map(|(&(handle, _), &size)| self.piece(&device, handle, size, !is_for_copier)).unzip();
        // From here on each piece of memory gives itself back if something fails.
        let mut memories = memories(&device, if new { made.resource } else { 0 }, parent, pieces, taken);
        self.all_known("made", &sizes, made.each.iter().map(|(_, private)| private.len()), None)?;
        self.check_places(objects, memories.iter().flat_map(|memory| &memory.each))?;
        self.take_the_rest(&mut memories, &stated, &sizes)?;
        let mut offered = None;
        if by_number {
            // A new resource is one piece of memory.
            memories[0].shared_by = Some(Use::new(&self.link, asked.number));
            // The number that the guest gets is the VMM's, which finds this by it.
            let share = Share { handle: self.driver.share(made.resource)?, kind: SharedKind::Resource };
            offered = Some((share, self.offer_memory(&memories[0], objects.serial())?));
        }

        CreateAllocationAnswer::begin(entries.len(), &mut out.bytes);
        CreateAllocationAnswer::set_resource(made.resource, &mut out.bytes);
        if by_number {
            CreateAllocationAnswer::set_global_share(asked.number, &mut out.bytes);
        }
        let resource_data: Arc<[u8]> = resource_data.into();
        let runtime_data: Arc<[u8]> = runtime_data.into();
        let places = places(memories);
        for (index, ((handle, private), (memory, place))) in made.each.into_iter().zip(places).enumerate() {
            let locked = memory.each[place].locked;
            let bytes = locked.map_or(sizes[index].unwrap_or(0), |locked| locked.bytes);
            let reach = bytes.max(sizes[index].unwrap_or(0)).next_multiple_of(LARGE_PAGE);
            let primary = entries[index].flags & PRIMARY;
            let cached = if locked.is_some_and(|locked| locked.cached) { CACHED_FOR_CPU } else { 0 };
            self.describe_entry(index, handle, &private, primary | cached, bytes, &mut out.bytes);
            let with = flags_of(&entries[index]);
            let noted = if primary != 0 {
                let is = Described { private: &private, resource: &resource_data, runtime: &runtime_data };
                self.note_made(entries[index].private, &is, locked, with)
            } else {
                None
            };
            if noted.is_none() && !with.are_all_passed() {
                self.pen.once(format!("{kind}, made with {with}"));
            }
            let surface = Surface {
                private_data: private.into(),
                resource_data: Arc::clone(&resource_data),
                runtime_data: Arc::clone(&runtime_data),
                bytes,
                primary: primary != 0,
                rows,
                is_shareable: passed & SHARED != 0,
                backing: Backing::Host { resource: made.resource, allocation: handle },
            };
            let allocation = Allocation {
                device: device.handle,
                resource: made.resource,
                surface,
                reach,
                memory: Backed::Host { memory, place },
                serial: objects.serial(),
                priority: None,
                nowhere: None,
                taken: Vec::new(),
                noted,
            };
            objects.allocations.insert(handle, allocation);
        }
        CreateAllocationAnswer::finish(&mut out.bytes);
        if new {
            objects.resources.insert(made.resource, device.handle);
        }
        if let Some((share, behind)) = offered {
            out.sharing = Sharing::Offered(share, behind);
        }
        Ok(())
    }

    /// Takes what each of these needs from what the guest may have. The VMM's log says so if that is too much.
    fn room_for(
        &self,
        sizes: &[Option<u64>],
        descriptions: impl Iterator<Item = usize>,
    ) -> Result<Vec<[Taken; 3]>, Failure> {
        // Where the driver's data doesn't say how much it is, as with NVIDIA's, there has to be
        // some left before it's made.
        if sizes.contains(&None) && !self.purse.has_left(Goods::Memory) {
            self.say(format_args!(
                "no memory of a size that isn't known: the guest has all that it may have"
            ));
            return Err(Status::NO_MEMORY.into());
        }
        let take = |(size, description): (&Option<u64>, usize)| {
            let one = self.purse.take(Goods::Allocations, 1)?;
            let described = self.purse.take(Goods::Descriptions, description as u64)?;
            Some([self.purse.take(Goods::Memory, size.unwrap_or(0))?, one, described])
        };
        sizes.iter().zip(descriptions).map(take).collect::<Option<_>>().ok_or(Status::NO_MEMORY.into())
    }

    /// The same for what Windows made larger than the driver's data said, or knows the size of alone.
    fn take_the_rest(
        &self,
        memories: &mut [Memory],
        stated: &[Option<u64>],
        sizes: &[Option<u64>],
    ) -> Handled {
        let mut sizes =
            stated.iter().zip(sizes).map(|(stated, size)| (stated.unwrap_or(0), size.unwrap_or(0)));
        for memory in memories {
            let sizes = memory.each.iter().zip(&mut sizes);
            let more = sizes.map(|(piece, (taken, size))| {
                piece.locked.map_or(size, |locked| locked.bytes.max(size)).saturating_sub(taken)
            });
            let more = more.fold(0, u64::saturating_add);
            if more > 0 {
                memory.count([self.purse.take(Goods::Memory, more).ok_or(Status::NO_MEMORY)?]);
            }
        }
        Ok(())
    }

    /// Others can open this from now on. Until it's gone from here, all of it is on this program's account, and so is
    /// what another program made: the VMM can't know that the two are the same.
    pub(super) fn offer_memory(&self, memory: &Memory, serial: u64) -> Result<Behind, Failure> {
        let holds = &mut *lock(&memory.holds);
        if holds.others > 0 {
            holds.taken.push(self.purse.take(Goods::Memory, holds.others).ok_or(Status::NO_MEMORY)?);
            holds.bytes += std::mem::take(&mut holds.others);
        }
        let offer = holds.offer.get_or_insert_with(|| Offer::new(&self.link, serial));
        Ok(Behind { resource: offer.resource(), bytes: holds.bytes })
    }

    /// Fills in an allocation's part of the answer. Its private data follows the whole table.
    pub(super) fn describe_entry(
        &self,
        index: usize,
        handle: u32,
        private: &[u8],
        flags: u32,
        bytes: u64,
        out: &mut Vec<u8>,
    ) {
        CreateAllocationAnswer::set_entry(index, handle, private.len() as u32, flags, bytes, out);
        // Without its shape the guest's kernel fails every flip to it.
        if let Some(surface) = described(self.card.vendor, private) {
            CreateAllocationAnswer::set_surface(index, surface.fields(), out);
        }
        out.extend_from_slice(private);
    }

    /// An allocation that Windows made, with its memory found if the processor can reach it. The lock is kept
    /// for the allocation's life: the guest maps the memory once, and it has to stay there.
    ///
    /// The guest is shown as much of it as the allocation's size says. Where the private data doesn't say that, Windows
    /// is asked. Memory whose size nobody knows stays out of reach, and is refused then. One that the copier opens
    /// isn't locked, as Direct3D doesn't open a locked one everywhere.
    fn piece(
        &self,
        device: &Device,
        handle: u32,
        size: Option<u64>,
        may_be_locked: bool,
    ) -> (Piece, Option<u64>) {
        let locked = may_be_locked.then(|| self.driver.lock(device.handle, handle).ok()).flatten();
        let guess = locked.map_or(0, |locked| locked.bytes);
        let size = size.or_else(|| self.ask_size(device, handle, guess));
        let locked = match (locked, size) {
            (Some(locked), Some(size)) => Some(locked.within(size)),
            (Some(_), None) => {
                let _ = self.driver.unlock(device.handle, handle);
                None
            }
            (None, _) => None,
        };
        (Piece { handle, locked, shown: Mutex::default() }, size)
    }

    /// Memory whose size nobody knows would be on nobody's account, so the guest gets none. The log says why, and how much
    /// private data there was, but not what is in it.
    ///
    /// If Windows has no addresses there for an allocation, not even for its
    /// first page, that is refused too.
    fn all_known(
        &self,
        how: &str,
        sizes: &[Option<u64>],
        private: impl Iterator<Item = usize>,
        why: Option<String>,
    ) -> Handled {
        let Some((_, bytes)) = sizes.iter().zip(private).find(|(size, _)| size.is_none()) else {
            return Ok(());
        };
        let why = why.unwrap_or_else(|| "Windows doesn't say it".into());
        self.say(format_args!(
            "an allocation that was {how} is refused, as nobody knows how long it is: {why}. It has {bytes} bytes of \
             private data"
        ));
        Err(Status::NO_MEMORY.into())
    }

    /// None may lie in another one. Windows says where each is, and the driver's data how long.
    fn check_places<'a>(&self, objects: &Objects, new: impl Iterator<Item = &'a Piece>) -> Handled {
        let mut new: Vec<Locked> = new.filter_map(|piece| piece.locked).collect();
        new.sort_unstable_by_key(|one| one.address);
        let mut there = objects.allocations.values().filter_map(|one| match &one.memory {
            Backed::Host { memory, place } => memory.each[*place].locked,
            Backed::Guest { .. } | Backed::Plain { .. } => None,
        });
        let among_them = new.array_windows().any(|[one, next]| one.is_in_the_way_of(next));
        if among_them || there.any(|old| new.iter().any(|new| new.is_in_the_way_of(&old))) {
            self.say(format_args!("an allocation was refused: it states more than it has"));
            return Err(INVALID);
        }
        Ok(())
    }

    /// Surfaces that the guest's kernel has in the guest's own memory, like the one that the guest's display
    /// reads. The card's driver never hears of them: the picture's part copies to them.
    fn create_in_guest_memory(
        &self,
        objects: &mut Objects,
        device: &Device,
        entries: &[AllocationEntry<'_>],
        out: &mut Answered,
    ) -> Handled {
        // A surface is what the guest's kernel makes to have finished pictures copied to. It may do so in the name
        // of the program whose picture it is. Other memory that a program brings itself isn't supported. It's
        // described as a single row, and is refused.
        let is_surface = |entry: &AllocationEntry<'_>| {
            described(self.card.vendor, entry.private).is_some_and(|surface| surface.height > 1)
        };
        let are_surfaces = || entries.iter().all(is_surface);
        if self.guest.is_none() && !are_surfaces() {
            self.say(format_args!("a program's own memory can't be used by the card yet"));
            return Err(NOT_SUPPORTED);
        }
        self.say(format_args!("a surface in the guest's own pages"));
        let most = self.guest.as_ref().map_or(MOST_IN_GUEST_MEMORY, GuestMemory::bytes);
        let mut sizes = Vec::with_capacity(entries.len());
        for entry in entries {
            let ours = StandardRecord::parse(entry.private).map(|record| record.exact_size());
            let size = match ours {
                Some(size) => Some(size),
                // The card's driver doesn't get to see it, so nothing is passed on.
                None => self.rules.allocation(entry.private, &|_| {}).map_err(|why| {
                    self.say(format_args!("a surface of the guest's kernel was refused: {why}"));
                    INVALID
                })?,
            };
            // It's how much memory the guest locks, so a guess won't do.
            sizes.push(size.filter(|&size| size != 0).ok_or(NOT_SUPPORTED)?);
        }
        let wanted = sizes.iter().try_fold(objects.guest_memory_used(), |sum, &size| sum.checked_add(size));
        if wanted.is_none_or(|wanted| wanted > most) {
            return Err(Status::NO_MEMORY.into());
        }
        // Its list of pages is there twice, once as the guest names them.
        let taken = entries.iter().zip(&sizes).map(|(entry, size)| {
            let pages = size.div_ceil(PAGE_SIZE) as usize;
            let list = pages * (size_of::<Option<u64>>() + size_of::<u64>());
            Ok(vec![
                self.take(Goods::Allocations, 1)?,
                self.take(Goods::Descriptions, entry.private.len() + list)?,
            ])
        });
        let taken: Vec<Vec<Taken>> = taken.collect::<Result<_, Status>>()?;
        let resource = objects.guest_number().ok_or(Status::NO_MEMORY)?;
        objects.resources.insert(resource, device.handle);
        CreateAllocationAnswer::begin(entries.len(), &mut out.bytes);
        CreateAllocationAnswer::set_resource(resource, &mut out.bytes);
        for (index, ((entry, bytes), taken)) in entries.iter().zip(sizes).zip(taken).enumerate() {
            let Some(handle) = objects.guest_number() else {
                objects.allocations.retain(|_, allocation| allocation.resource != resource);
                objects.resources.remove(&resource);
                out.bytes.clear();
                return Err(Status::NO_MEMORY.into());
            };
            let primary = entry.flags & PRIMARY;
            self.describe_entry(
                index,
                handle,
                entry.private,
                primary | CACHED_FOR_CPU,
                bytes,
                &mut out.bytes,
            );
            let surface = Surface {
                private_data: entry.private.into(),
                resource_data: Arc::default(),
                runtime_data: Arc::default(),
                rows: None,
                is_shareable: false,
                bytes,
                primary: primary != 0,
                backing: Backing::Guest { pages: Arc::default() },
            };
            let pages = vec![None; bytes.div_ceil(PAGE_SIZE) as usize];
            let allocation = Allocation {
                device: device.handle,
                resource,
                surface,
                reach: bytes,
                memory: Backed::Guest { pages },
                serial: objects.serial(),
                priority: None,
                nowhere: None,
                taken,
                noted: None,
            };
            objects.allocations.insert(handle, allocation);
        }
        CreateAllocationAnswer::finish(&mut out.bytes);
        Ok(())
    }

    /// Which of the guest's pages such a surface is in. A long list comes in several messages, unless this has to be
    /// all of it.
    pub(super) fn set_guest_pages(
        &self,
        objects: &mut Objects,
        m: &[u8],
        is_all: bool,
        out: &mut Answered,
    ) -> Handled {
        let ask = SetGuestPages::parse(m)?;
        let numbers = ask.pages()?;
        let device = objects.device(first_handle(m)?)?.handle;
        let allocation = objects.allocations.get_mut(&ask.allocation).filter(|one| one.device == device);
        let allocation = allocation.ok_or(INVALID)?;
        let Backed::Guest { pages } = &mut allocation.memory else { return Err(INVALID) };
        if is_all && ask.count != pages.len() {
            return Err(INVALID);
        }
        let end = ask.first.checked_add(ask.count).ok_or(INVALID)?;
        let named = pages.get_mut(ask.first..end).ok_or(INVALID)?;
        let address = |number: u64| {
            let address = number.checked_mul(PAGE_SIZE)?;
            match &self.guest {
                Some(guest) => guest.offset(address, PAGE_SIZE).map(|_| address),
                // This process can't reach the guest's memory, whatever the numbers are.
                None => Some(address),
            }
        };
        let addresses: Option<Vec<u64>> = numbers.iter().map(address).collect();
        let addresses = addresses.ok_or(INVALID)?;
        named.iter_mut().zip(addresses).for_each(|(page, address)| *page = Some(address));
        if let Some(all) = pages.iter().copied().collect::<Option<Vec<u64>>>() {
            allocation.surface.backing = Backing::Guest { pages: all.into() };
        }
        out.set_status(Status::SUCCESS)
    }

    /// The guest may say that the card is through with it, or that it waits until the memory is back. Neither goes to
    /// Windows, which finds out by itself when the card is through.
    pub(super) fn destroy_allocation(&self, objects: &mut Objects, m: &[u8], out: &mut Answered) -> Handled {
        let device = objects.device(first_handle(m)?)?.handle;
        let ask = DestroyAllocation::parse(m)?;
        let resource = ask.resource;
        // For a whole resource the list says nothing new, and may be cut short.
        let named = match ask.with_handles() {
            Ok(ask) => ask.handles,
            Err(_) if resource != 0 => U32List::default(),
            Err(malformed) => return Err(malformed.into()),
        };
        let other_device = |of: Option<u32>| of.is_some_and(|of| of != device);
        let wrong = other_device(objects.resources.get(&resource).copied())
            || named.iter().any(|one| other_device(objects.allocations.get(&one).map(|one| one.device)));
        if wrong {
            return Err(INVALID);
        }
        // Windows' kernel names a resource once and then its allocations, which are gone by then.
        let flags = u32_at(m, HEADER_SIZE + 12)?;
        let of_it = objects.allocations.iter().filter(|(_, one)| resource != 0 && one.resource == resource);
        let mut all: BTreeSet<u32> = of_it.map(|(&handle, _)| handle).collect();
        all.extend(named.iter().filter(|one| objects.allocations.contains_key(one)));
        all.iter().for_each(|&allocation| objects.trail.add(Happened::Destroyed { allocation, flags }));
        // What nobody else has goes with the last of these.
        let mut gone: Vec<Allocation> =
            named.iter().filter_map(|one| objects.allocations.remove(&one)).collect();
        if objects.resources.remove(&resource).is_some() {
            gone.extend(objects.take_allocations(resource));
        }
        drop(gone);
        out.set_status(Status::SUCCESS)
    }

    pub(super) fn lock_for_cpu(&self, objects: &mut Objects, m: &[u8], out: &mut Answered) -> Handled {
        let device = objects.device(first_handle(m)?)?.handle;
        let allocation = locked_allocation(m)?;
        if let Some(plain) = objects.plain(allocation, device) {
            let mut shown = lock(&plain.shown);
            if shown.is_none() {
                let bytes = usize::try_from(plain.bytes).map_err(|_| INVALID)?;
                let first = plain.view.at(0, bytes).ok_or(INVALID)?;
                *shown = Shown::new(&self.link, first.expose_provenance(), plain.bytes, true);
            }
            let at = shown.as_ref().ok_or(Status::NO_MEMORY)?.at();
            lock_answer(Status::SUCCESS, at, &mut out.bytes);
            return Ok(());
        }
        let (_, memory, place) = objects.host_allocation(allocation, device)?;
        let piece = &memory.each[place];
        let Some(locked) = piece.locked else {
            self.say_once("the guest's processor asks for a surface that it can't reach".into());
            return Err(INVALID);
        };
        let mut shown = lock(&piece.shown);
        if shown.is_none() {
            *shown = Shown::new(&self.link, locked.address, locked.bytes, true);
        }
        let at = shown.as_ref().ok_or(Status::NO_MEMORY)?.at();
        lock_answer(Status::SUCCESS, at, &mut out.bytes);
        Ok(())
    }

    /// The guest could do without this memory for now. The host doesn't take it, so there is nothing to do.
    pub(super) fn offer(&self, objects: &mut Objects, m: &[u8], out: &mut Answered) -> Handled {
        let ask = OfferAllocations::parse(m)?;
        objects.device(ask.device)?;
        out.set_status(Status::SUCCESS)
    }

    pub(super) fn reclaim(&self, objects: &mut Objects, m: &[u8], out: &mut Answered) -> Handled {
        let ask = ReclaimAllocations::parse(m)?;
        // One of the two is named, by the kind of call the program made.
        let known = objects.devices.contains_key(&ask.device)
            || objects.paging_queues.contains_key(&ask.paging_queue);
        if !known {
            return Err(INVALID);
        }
        ask.answer(&mut out.bytes);
        if let Ok(queue) = objects.paging_queue(ask.paging_queue) {
            let value = self.value_for(queue, Command::ReclaimAllocations, Status::SUCCESS, None);
            set_u64(&mut out.bytes, 0, value);
        }
        Ok(())
    }

    /// Priorities are kept for the guest and go no further: on the host its programs are equal.
    pub(super) fn set_priority(&self, objects: &mut Objects, m: &[u8], out: &mut Answered) -> Handled {
        let ask = PriorityRequest::parse(m)?;
        let priorities = ask.priorities()?;
        let device = objects.device(first_handle(m)?)?.handle;
        let of = |allocation: &mut Allocation, priority| {
            if allocation.device == device {
                allocation.priority = Some(priority);
            }
        };
        if ask.handles.is_empty() {
            let priority = priorities.iter().next();
            let of_resource = objects.allocations.values_mut().filter(|one| one.resource == ask.resource);
            of_resource.for_each(|one| of(one, priority.unwrap_or(NORMAL_PRIORITY)));
        }
        for (handle, priority) in ask.handles.iter().zip(priorities.iter()) {
            of(objects.allocations.get_mut(&handle).ok_or(INVALID)?, priority);
        }
        out.set_status(Status::SUCCESS)
    }

    pub(super) fn priority(&self, objects: &mut Objects, m: &[u8], out: &mut Answered) -> Handled {
        let ask = PriorityRequest::parse(m)?;
        let of = |one: Option<&Allocation>| one.and_then(|one| one.priority).unwrap_or(NORMAL_PRIORITY);
        if ask.handles.is_empty() {
            let first = objects.allocations.values().find(|one| one.resource == ask.resource);
            priority::answer(std::iter::once(of(first)), &mut out.bytes);
        } else {
            let each = ask.handles.iter().map(|handle| of(objects.allocations.get(&handle)));
            priority::answer(each, &mut out.bytes);
        }
        Ok(())
    }

    /// Where on the card it would like to be. That's the host's to decide, so Windows isn't told, but the log is.
    pub(super) fn update_property(&self, objects: &mut Objects, m: &[u8], out: &mut Answered) -> Handled {
        let ask = UpdateAllocationProperty::parse(m)?;
        let queue = objects.paging_queue(ask.paging_queue)?;
        let allocation = objects.allocations.get(&ask.allocation).ok_or(INVALID)?;
        match &allocation.noted {
            Some(noted) => noted.wished(wish_in_words(&ask)),
            None => self.pen.once(format!("an allocation {}", wish_in_words(&ask))),
        }
        UpdateAllocationProperty::answer(Status::SUCCESS, &mut out.bytes);
        let value = self.value_for(queue, Command::UpdateAllocationProperty, Status::SUCCESS, None);
        set_u64(&mut out.bytes, 0, value);
        Ok(())
    }

    /// Opens a resource of another program's, or once more one of this one's. The guest kept its private data
    /// from when it was made and wants only the new handles.
    pub(super) fn open_resource(
        &self,
        objects: &mut Objects,
        asked: &Asked<'_>,
        out: &mut Answered,
    ) -> Handled {
        let ask = OpenResource::parse(asked.message)?;
        let device = Arc::clone(objects.device(first_handle(asked.message)?)?);
        let taken = self.take(Goods::Allocations, ask.count)?;
        let opened = self.driver.open_resource(device.handle, asked.given.ok_or(INVALID)?, ask.count)?;
        // From the driver, and not for it.
        let mut unread = None;
        let mut size = |private: &[u8]| {
            self.rules.allocation(private, &|_| {}).unwrap_or_else(|why| {
                unread.get_or_insert(why);
                None
            })
        };
        let sizes: Vec<Option<u64>> = opened.each.iter().map(|(_, private)| size(private)).collect();
        let of_each = opened.each.iter().zip(&sizes);
        let (pieces, sizes): (_, Vec<_>) =
            of_each.map(|(&(handle, _), &size)| self.piece(&device, handle, size, true)).unzip();
        let memory = Arc::new(Memory {
            resource: opened.resource,
            each: pieces,
            shared_by: Some(Use::new(&self.link, ask.shared)),
            holds: Mutex::new(Holds { taken: vec![taken], ..Holds::default() }),
            runs: Mutex::default(),
            parent: None,
            device: Arc::clone(&device),
        });
        let unread = unread.map(|why| why.to_string());
        self.all_known("opened", &sizes, opened.each.iter().map(|(_, private)| private.len()), unread)?;
        self.check_places(objects, memory.each.iter())?;
        // Windows says how long these are only as it opens it. If there's no room, it's closed again right here.
        let of_each = opened.each.iter().map(|(_, private)| private.len()).sum::<usize>();
        let described = opened.resource_data.len() + opened.runtime_data.len() + of_each;
        lock(&memory.holds).taken.push(self.take(Goods::Descriptions, described)?);
        let handles: Vec<u32> = opened.each.iter().map(|&(handle, _)| handle).collect();
        ask.answer(opened.resource, &handles, &mut out.bytes);
        let resource_data: Arc<[u8]> = opened.resource_data.into();
        let runtime_data: Arc<[u8]> = opened.runtime_data.into();
        let mut others = 0u64;
        for (place, (handle, private)) in opened.each.into_iter().enumerate() {
            let said = sizes[place].unwrap_or(0);
            let bytes = memory.each[place].locked.map_or(said, |locked| locked.bytes);
            others = others.saturating_add(bytes);
            let is = Described { private: &private, resource: &resource_data, runtime: &runtime_data };
            let noted = self.note_opened(objects, &is);
            let surface = Surface {
                private_data: private.into(),
                resource_data: Arc::clone(&resource_data),
                runtime_data: Arc::clone(&runtime_data),
                bytes,
                primary: false,
                rows: None,
                is_shareable: true,
                backing: Backing::Host { resource: opened.resource, allocation: handle },
            };
            let allocation = Allocation {
                device: device.handle,
                resource: opened.resource,
                surface,
                reach: bytes.max(said).next_multiple_of(LARGE_PAGE),
                memory: Backed::Host { memory: Arc::clone(&memory), place },
                serial: objects.serial(),
                priority: None,
                nowhere: None,
                taken: Vec::new(),
                noted,
            };
            objects.allocations.insert(handle, allocation);
        }
        lock(&memory.holds).others = others;
        objects.resources.insert(opened.resource, device.handle);
        out.sharing = Sharing::Opened;
        Ok(())
    }
}

/// What is destroyed in one piece: a new resource as a whole, and anything else by itself.
fn memories(
    device: &Arc<Device>,
    resource: u32,
    parent: Option<Arc<Memory>>,
    pieces: Vec<Piece>,
    taken: Vec<[Taken; 3]>,
) -> Vec<Memory> {
    let memory = |each, taken: Vec<[Taken; 3]>| {
        let mut memory = Memory {
            resource,
            each,
            shared_by: None,
            holds: Mutex::default(),
            runs: Mutex::default(),
            parent: parent.clone(),
            device: Arc::clone(device),
        };
        memory.count(taken.into_iter().flatten());
        memory
    };
    if resource != 0 {
        vec![memory(pieces, taken)]
    } else {
        pieces.into_iter().zip(taken).map(|(one, taken)| memory(vec![one], vec![taken])).collect()
    }
}

/// Each allocation's memory and its place in there, in order.
fn places(memories: Vec<Memory>) -> Vec<(Arc<Memory>, usize)> {
    let each = memories.into_iter().map(Arc::new);
    each.flat_map(|memory| (0..memory.each.len()).map(move |place| (Arc::clone(&memory), place))).collect()
}

impl Allocation {
    /// `None` if Windows' graphics know nothing of it.
    pub fn host_memory(&self) -> Option<&Arc<Memory>> {
        match &self.memory {
            Backed::Host { memory, .. } => Some(memory),
            Backed::Guest { .. } | Backed::Plain { .. } => None,
        }
    }
}

impl Objects {
    /// The memory of a resource, as long as the guest still knows any of its allocations. The one that it knows may
    /// have been added later.
    pub(super) fn memory_of(&self, resource: u32) -> Option<&Arc<Memory>> {
        self.resources.get(&resource)?;
        let mut of_it = self.allocations.values().filter(|one| one.resource == resource);
        of_it.find_map(|one| {
            let memory = one.host_memory()?;
            if memory.resource == resource { Some(memory) } else { memory.parent.as_ref() }
        })
    }

    fn take_allocations(&mut self, resource: u32) -> Vec<Allocation> {
        self.allocations.extract_if(|_, one| one.resource == resource).map(|(_, one)| one).collect()
    }

    fn guest_memory_used(&self) -> u64 {
        let in_guest = self.allocations.values().filter(|one| matches!(one.memory, Backed::Guest { .. }));
        in_guest.map(|one| one.surface.bytes).fold(0, u64::saturating_add)
    }

    /// A number that nothing else has now.
    pub(super) fn guest_number(&mut self) -> Option<u32> {
        let count = (GUEST_NUMBERS.end - GUEST_NUMBERS.start) / NUMBER_STEP;
        let from = self.next_guest_backed;
        let place = (0..count).map(|step| (from + step) % count).find(|place| {
            let number = GUEST_NUMBERS.start + place * NUMBER_STEP;
            !self.allocations.contains_key(&number) && !self.resources.contains_key(&number)
        })?;
        self.next_guest_backed = (place + 1) % count;
        Some(GUEST_NUMBERS.start + place * NUMBER_STEP)
    }
}
