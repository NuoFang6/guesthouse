//! Getting a queue's submissions onto the GPU.

use crate::Device;
use crate::channel::{
    AREA_SIZE, Channel, ChannelPlace, Engine, LIST_AREA, LOCAL_MEMORY_ALIGN, LOCAL_MEMORY_BYTES, ListChannel,
    ListFull, Seat, compute_seat_lacks,
};
use crate::list_repair;
use crate::local_window::mirrors_pool;
use crate::pushbuffer::{ENTRY_SIZE, Header, RingEntry, ZERO_EXTENDED_BASE, has_no_extended_base};
use crate::queue_layout::SubchannelUse;
use crate::ring_position::has_ring_position_flag;
use crate::ring_request::RingMove;
use crate::rm::Rm;
use crate::{NvidiaBackend, UNFINISHED_ENTRIES_LIMIT, memory_error};
use guesthouse_backend::{HostServices, SpaceId, Work, WorkSource, WorkStart};
use std::borrow::Cow;
use std::time::{Duration, Instant};

mod listing;
mod migration;

/// A gate can hold earlier doorbells. Only this one publishes the last
/// position on a source ring. The low 32 bits remain the hardware index.
const MOVE_DOORBELL: u64 = 1 << 32;
use listing::{
    command_buffers, patch_copy_semaphores, release_host_semaphores, ring_entries_of,
    sets_zero_extended_base, without_zero_extended_bases,
};

// The fields of a submission's private data.
const LIST_OFFSET: usize = 0x0C;
const ENTRIES: usize = 0x14;
const CONTEXT_LIST_ENTRIES: usize = 0x18;
const LIST_ADDRESS: usize = 0x1C;
const RING_END: usize = 0x78;
const RING_ADDRESS: usize = 0x7C;
/// The handle of the ring the queue moves to, in the submission that ends on the old ring.
const MOVE_HANDLE: usize = 0x84;
const SMALLEST_PRIVATE_DATA: usize = 0x84;

/// How much of a guest's ring is read when standing in for the GPU.
const RING_BYTES: usize = 0x10000;

/// A new ring starts with one entry, the rest of the commands the move was among, and the guest's
/// driver counts on from there.
pub(crate) const FIRST_POSITION_ON_NEW_RING: u32 = 1;

/// How long a queue's later work is held for a move's fence. The core calls a queue stuck when a
/// fence takes this long, so a move that hasn't gone by then never will.
const MOVE_TIMEOUT: Duration = Duration::from_secs(5);

/// What a queue's commands run on.
#[derive(Debug)]
pub(crate) enum QueueChannel {
    /// Making the channel failed once, and it isn't tried twice.
    Unusable,
    Ring {
        channel: Channel,
        ring_address: u64,
    },
    List(ListChannel),
}

impl QueueChannel {
    pub(crate) fn channel(&self) -> Option<&Channel> {
        match self {
            Self::Unusable => None,
            Self::Ring { channel, .. } => Some(channel),
            Self::List(list) => Some(&list.channel),
        }
    }

    pub(crate) fn close<R: Rm>(
        self,
        device: &mut crate::rm::device::Device<R>,
        space: &crate::rm::device::AddressSpace,
    ) -> Result<(), crate::rm::RmError> {
        match self {
            Self::Unusable => Ok(()),
            Self::Ring { channel, .. } => channel.close(device, space),
            Self::List(list) => list.channel.close(device, space),
        }
    }
}

/// A ring the GPU moves to once it has run what the old ring holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PendingMove {
    ring_address: u64,
    ring_entries: u32,
    /// The move submission's fence. It retires with that submission, whose last method is the move.
    fence: u64,
    reached: u64,
    registered: Instant,
}

/// A queue, as far as the GPU goes.
#[derive(Debug)]
pub(crate) struct LiveQueue {
    pub(crate) space: SpaceId,
    pub(crate) channel: QueueChannel,
    /// Making a channel is tried once.
    channel_tried: bool,
    /// Where the last submission ended.
    position: Option<u32>,
    /// The GPU address just past the commands of the last list.
    list_end: Option<u64>,
    /// A registered move waiting for its completion fence.
    pending_move: Option<PendingMove>,
    /// Giving the channel shader local memory is tried once.
    local_memory_tried: bool,
}

impl LiveQueue {
    fn new(space: SpaceId) -> Self {
        Self {
            space,
            channel: QueueChannel::Unusable,
            channel_tried: false,
            position: None,
            list_end: None,
            pending_move: None,
            local_memory_tried: false,
        }
    }
}

/// The slice for a new ring channel whose context has other queues, if it gets one of its own.
///
/// Queues of one context wait on each other: a Direct3D 12 queue is three of them, and each
/// submission comes to all three. Every channel is a channel group of its own, and one that waits
/// for another keeps the GPU until its slice ends. A context with one queue has nobody to wait
/// for, so it keeps the RM's slice, which serves it better. A slice set for every graphics channel
/// is already on the group, and stays.
fn shared_context_timeslice(engine: Engine, context_queues: u32, everyone: u64, shared: u64) -> Option<u64> {
    (engine == Engine::Graphics && context_queues > 1 && everyone == 0 && shared != 0).then_some(shared)
}

/// The context's queues are in more than one group. Its shared group, which may already be running,
/// gets the slice the others have, once; one made later gets it when its channel is made.
fn split_context<R: Rm>(device: &mut Device<R>, context: u32) {
    let (everyone, shared) = (device.graphics_timeslice_micros, device.shared_context_timeslice_micros);
    if !device.context_groups.is_split(context) && everyone == 0 {
        Channel::set_context_group_timeslice(device, context, shared);
    }
    device.context_groups.note_split(context);
}

fn word(data: &[u8], at: usize) -> u32 {
    data.get(at..at + 4).map_or(0, |bytes| u32::from_le_bytes(bytes.try_into().expect("four bytes")))
}

fn long(data: &[u8], at: usize) -> u64 {
    data.get(at..at + 8).map_or(0, |bytes| u64::from_le_bytes(bytes.try_into().expect("eight bytes")))
}

fn entry_at(ring: &[u8], index: u32) -> RingEntry {
    let at = index as usize * ENTRY_SIZE % ring.len();
    let bytes = ring.get(at..at + ENTRY_SIZE).and_then(|entry| entry.try_into().ok());
    RingEntry::parse(bytes.unwrap_or([0; ENTRY_SIZE]))
}

impl<R: Rm> NvidiaBackend<R> {
    /// What runs this work's commands, on a list channel.
    fn engine_for(&self, work: &Work<'_>) -> Engine {
        match self.video_engine(work) {
            Some(video) => Engine::Video(video),
            None if self.answers().node_is_graphics(work.node) => Engine::Graphics,
            None => Engine::Copy,
        }
    }

    /// Whether this work's commands are copies, which a channel here needs changed.
    fn runs_copies(&self, work: &Work<'_>) -> bool {
        self.engine_for(work) == Engine::Copy
    }

    fn take_area(&mut self, host: &mut dyn HostServices, size: usize) -> Option<u64> {
        host.take_gpu_addresses(size as u64, crate::CHANNEL_ADDRESS_ALIGN).ok()
    }

    /// Where a new graphics channel's shader local memory goes, and the window it is reached
    /// through. Nothing until a queue has set the window, as no value is made up for it.
    fn local_memory_place(
        &mut self,
        host: &mut dyn HostServices,
        space: SpaceId,
        engine: Engine,
    ) -> Option<(u64, u64)> {
        if engine != Engine::Graphics {
            return None;
        }
        let Some(window) = self.local_window.window(space) else {
            log::debug!("a graphics channel waits for the shader local window before it has a pool");
            return None;
        };
        match host.take_gpu_addresses(LOCAL_MEMORY_BYTES, LOCAL_MEMORY_ALIGN) {
            Ok(address) => Some((address, window)),
            Err(error) => {
                log::warn!("no address for shader local memory: {error}");
                None
            }
        }
    }

    /// Reads a graphics submission's commands for the shader local window, until a queue sets it.
    fn watch_local_window(&mut self, host: &dyn HostServices, work: &Work<'_>, listing: &[u8]) {
        if self.local_window.window(work.space).is_some() {
            return;
        }
        for words in command_buffers(host, work.space, listing) {
            self.local_window.read(work.space, work.queue, &words);
        }
    }

    /// Reads a compute context's graphics submission for a pool its driver sets itself.
    fn watch_guest_pool(&mut self, host: &dyn HostServices, work: &Work<'_>, listing: &[u8]) {
        if !mirrors_pool(work) || self.engine_for(work) != Engine::Graphics {
            return;
        }
        for words in command_buffers(host, work.space, listing) {
            self.pool_mirror.read((work.space, work.client_hint), work.queue, &words);
        }
    }

    /// Points a queue's graphics channel at the pool its context's driver set on another channel,
    /// ahead of this submission.
    fn give_guest_pool(&mut self, work: &Work<'_>) {
        if !mirrors_pool(work) {
            return;
        }
        let Some(queue) = self.queues.get_mut(&work.queue) else { return };
        let channel = match &mut queue.channel {
            QueueChannel::Ring { channel, .. } => channel,
            QueueChannel::List(list) => &mut list.channel,
            QueueChannel::Unusable => return,
        };
        if channel.engine() != Engine::Graphics {
            return;
        }
        if let Some(pool) = self.pool_mirror.owed((work.space, work.client_hint), work.queue) {
            log::debug!("queue {:#x} gets its context's own shader local pool {pool:x?}", work.queue);
            channel.add_late_pool_methods(&pool);
        }
    }

    /// Notes which subchannels a watched queue's commands use, and logs the first use of each.
    fn watch_queue(&mut self, host: &dyn HostServices, work: &Work<'_>, listing: &[u8], kind: &str) {
        let Some(watch) = &mut self.queue_watch else { return };
        let found = SubchannelUse::of_listing(host, work.space, listing);
        let Some((new, submission)) = watch.entry(work.queue).or_default().add(found) else { return };
        let place = self.queue_places.get(&work.queue).map_or("nothing".to_owned(), ToString::to_string);
        log::info!(
            "queue {:#x} of context {:#x} on node {} ({kind}, placed by {place}): submission {submission} \
             is the first with subchannels {new:#04b}{}",
            work.queue,
            work.context,
            work.node,
            if found.unread { ", and has commands that can't be read" } else { "" }
        );
    }

    /// The entries a submission on a guest's ring adds, read from where the channel runs them.
    fn ring_listing(host: &dyn HostServices, space: SpaceId, ring: u64, entries: u32, end: u32) -> Vec<u8> {
        let Some(span) = host.shared_span(space, ring) else { return Vec::new() };
        let Some(size) = ring_entries_of(span.mapping_length) else { return Vec::new() };
        let mut listing = vec![0; entries.min(size) as usize * ENTRY_SIZE];
        for (index, entry) in listing.chunks_mut(ENTRY_SIZE).enumerate() {
            let position = end.wrapping_sub(entries).wrapping_add(index as u32) % size;
            host.read_guest(span.guest_address + u64::from(position) * ENTRY_SIZE as u64, entry);
        }
        listing
    }

    /// A pool for a queue's graphics channel that was made before the window was known. It runs
    /// ahead of the queue's next submission. A queue that named its own pool keeps it.
    fn give_late_local_memory(&mut self, host: &mut dyn HostServices, queue_id: u32) {
        let Some(queue) = self.queues.get_mut(&queue_id) else { return };
        let Some(window) = self.local_window.window(queue.space) else { return };
        if self.local_window.sets_own_pool(queue_id) {
            return;
        }
        let channel = match &mut queue.channel {
            QueueChannel::Ring { channel, .. } => channel,
            QueueChannel::List(list) => &mut list.channel,
            QueueChannel::Unusable => return,
        };
        if channel.engine() != Engine::Graphics || std::mem::replace(&mut queue.local_memory_tried, true) {
            return;
        }
        let Some(space) = self.spaces.get(&queue.space) else { return };
        let address = match host.take_gpu_addresses(LOCAL_MEMORY_BYTES, LOCAL_MEMORY_ALIGN) {
            Ok(address) => address,
            Err(error) => return log::warn!("no address for shader local memory: {error}"),
        };
        match channel.add_late_local_memory(&mut self.device, space, address, window) {
            Ok(()) => {
                log::debug!("queue {queue_id:#x} gets its shader local memory ahead of this submission")
            }
            Err(error) => log::warn!("no shader local memory: {error}"),
        }
    }

    /// The seat a new ring channel takes in its context's group, where the queue's private data
    /// names one. Only graphics channels of a context the guest named, with the setting on.
    fn seat_for(&self, work: &Work<'_>, engine: Engine) -> Option<Seat> {
        if !self.device.context_groups.enabled || engine != Engine::Graphics || work.context == 0 {
            return None;
        }
        self.queue_places.get(&work.queue)?.seat()
    }

    /// Whether the submission a queue's channel is made for can run on the seat. A compute seat has
    /// no object for drawing or copying, so a queue whose first commands already use one keeps a
    /// group of its own, with every class: Marathon has such a queue on an RTX 3070.
    fn seat_fits(
        &self,
        host: &dyn HostServices,
        work: &Work<'_>,
        seat: Seat,
        ring: u64,
        sent: (u32, u32),
    ) -> bool {
        if seat == Seat::Drawing {
            return true;
        }
        let listing = Self::ring_listing(host, work.space, ring, sent.0, sent.1);
        let found = SubchannelUse::of_listing(host, work.space, &listing);
        let fits = !found.needs(compute_seat_lacks(self.generation));
        if !fits {
            log::info!(
                "queue {:#x} computes, and its first commands use subchannels {:#04b}, so it gets a group of its own",
                work.queue,
                found.used
            );
        }
        fits
    }

    /// The queue's channel on a guest's ring, made the first time. `sent` is how many entries this
    /// submission has and where it ends, and the entry before its first is free for the prelude.
    fn ring_channel(
        &mut self,
        host: &mut dyn HostServices,
        work: &Work<'_>,
        ring_address: u64,
        sent: (u32, u32),
    ) {
        let first = sent.1.saturating_sub(sent.0);
        let queue = self.queues.entry(work.queue).or_insert_with(|| LiveQueue::new(work.space));
        if std::mem::replace(&mut queue.channel_tried, true) {
            return;
        }
        let Some(span) =
            host.shared_span(work.space, ring_address).filter(|span| span.offset_in_mapping == 0)
        else {
            log::warn!("ring {ring_address:#x} is not at the start of a shared allocation");
            return;
        };
        if first == 0 {
            log::warn!("no free ring entry for the prelude");
            return;
        }
        let Some(area_address) = self.take_area(host, AREA_SIZE) else { return };
        let Some(ring_entries) = ring_entries_of(span.mapping_length) else {
            log::warn!("ring {ring_address:#x} is too long for a channel");
            return;
        };
        let place = ChannelPlace { ring_address, ring_entries, area_address, area_size: AREA_SIZE };
        let engine = self.video_engine(work).map_or(Engine::Graphics, Engine::Video);
        let local_memory = self.local_memory_place(host, work.space, engine);
        let Some(space) = self.spaces.get(&work.space) else { return };
        let seat =
            self.seat_for(work, engine).filter(|seat| self.seat_fits(host, work, *seat, ring_address, sent));
        if seat.is_none()
            && self.device.context_groups.enabled
            && engine == Engine::Graphics
            && work.context != 0
            && work.context_queues > 1
        {
            // A graphics queue the layout leaves out has a group of its own, so as with a refused seat the
            // context's queues wait across groups, and the shared group gets the slice the others have.
            split_context(&mut self.device, work.context);
        }
        let (device, generation, sizes) = (&mut self.device, self.generation, self.host_branch);
        let seated = seat.and_then(|seat| {
            match Channel::new_in_context(device, generation, sizes, space, place, work.context, seat) {
                Ok(channel) => {
                    log::info!(
                        "queue {:#x} is channel {} of context {:#x}'s group, on {seat:?}",
                        work.queue,
                        device.context_groups.members(work.context),
                        work.context
                    );
                    Some(channel)
                }
                Err(error) => {
                    log::info!(
                        "queue {:#x} can't sit on {seat:?} in context {:#x}'s group ({error}), so it gets a \
                         group of its own",
                        work.queue,
                        work.context
                    );
                    // The context's queues wait across groups after all, so the shared one gets the
                    // slice the others have.
                    split_context(device, work.context);
                    None
                }
            }
        });
        let made = match seated {
            Some(channel) => Ok(channel),
            None => Channel::new(device, generation, sizes, space, place, engine),
        };
        let (everyone, shared) =
            (self.device.graphics_timeslice_micros, self.device.shared_context_timeslice_micros);
        match made {
            Ok(mut channel) => {
                // A channel in its context's group waits inside the group, on the RM's own slice.
                let split = self.device.context_groups.is_split(work.context);
                let shared = if channel.in_context_group() && !split { 0 } else { shared };
                if let Some(micros) = shared_context_timeslice(engine, work.context_queues, everyone, shared)
                {
                    log::info!(
                        "queue {:#x} shares its context with {} more, so its channel gets a {micros} µs slice",
                        work.queue,
                        work.context_queues - 1
                    );
                    channel.set_timeslice(&mut self.device, micros);
                }
                if let Some((address, window)) = local_memory
                    && let Err(error) = channel.add_local_memory(&mut self.device, space, address, window)
                {
                    log::warn!("no shader local memory: {error}");
                }
                let prelude_at = span.guest_address + u64::from(first - 1) * ENTRY_SIZE as u64;
                if let Err(error) = host.write_u64(prelude_at, channel.prelude_entry()) {
                    // A channel with no prelude would fault, so it never gets to run.
                    log::warn!("the prelude has nowhere to go: {error}");
                    if let Err(error) = channel.close(&mut self.device, space) {
                        log::warn!("closing a channel: {}", memory_error(error));
                    }
                } else if let Some(queue) = self.queues.get_mut(&work.queue) {
                    queue.local_memory_tried = local_memory.is_some();
                    queue.channel = QueueChannel::Ring { channel, ring_address };
                    self.give_sked_page(work.queue);
                    self.count_engine_time(work);
                }
            }
            Err(error) => log::warn!("a channel failed: {error}"),
        }
    }

    /// Looks at the ring entries between the last submission and this one. They belong to no
    /// submission, but the GPU fetches them anyway, and after the ring wraps they can still hold
    /// entries from the last lap, which would run old commands again.
    fn clear_ring_gap(
        host: &mut dyn HostServices,
        space: SpaceId,
        ring_address: u64,
        size: u32,
        previous: u32,
        start: u32,
        clear: bool,
    ) {
        let Some(span) = host.shared_span(space, ring_address) else { return };
        let gap = (start.wrapping_sub(previous)) % size;
        for index in 0..gap {
            let at = span.guest_address + u64::from(previous.wrapping_add(index) % size) * ENTRY_SIZE as u64;
            let mut entry = [0; ENTRY_SIZE];
            host.read_guest(at, &mut entry);
            if clear
                && entry != [0; ENTRY_SIZE]
                && let Err(error) = host.write_u64(at, 0)
            {
                log::warn!("a ring entry can't be cleared: {error}");
            }
        }
    }

    /// Puts an entry in the last free place ahead of a submission. The guest leaves empty entries
    /// there, and the GPU runs them on its way to the submission, once the doorbell has rung, so this
    /// comes after everything the guest's CPU wrote for it. False if there was no place for it.
    fn invalidate_in_gap(
        host: &mut dyn HostServices,
        space: SpaceId,
        ring_address: u64,
        size: u32,
        previous: u32,
        start: u32,
        entry: u64,
    ) -> bool {
        if start.wrapping_sub(previous).is_multiple_of(size) {
            return false;
        }
        let Some(span) = host.shared_span(space, ring_address) else { return false };
        let last_free = start.wrapping_sub(1) % size;
        let at = span.guest_address + u64::from(last_free) * ENTRY_SIZE as u64;
        host.write_u64(at, entry).is_ok()
    }

    fn start_on_ring(
        &mut self,
        host: &mut dyn HostServices,
        work: &Work<'_>,
        ring_address: u64,
        entries: u32,
        end: u32,
    ) -> Result<u32, WorkStart> {
        let now = Instant::now();
        self.settle_move(host, work.queue, now)?;
        // Only one old control block can be pending. A third ring must wait.
        if self
            .queues
            .get(&work.queue)
            .and_then(|q| q.pending_move)
            .is_some_and(|pending| pending.ring_address != ring_address)
        {
            return Err(WorkStart::Busy);
        }
        if self.queue_watch.is_some() {
            let ring = self.queue_ring(work.queue).unwrap_or(ring_address);
            let listing = Self::ring_listing(host, work.space, ring, entries, end);
            self.watch_queue(host, work, &listing, "ring");
        }
        let mirrored = self.engine_for(work) == Engine::Graphics && mirrors_pool(work);
        if self.video_engine(work).is_none() && (self.local_window.window(work.space).is_none() || mirrored) {
            let ring = self.queue_ring(work.queue).unwrap_or(ring_address);
            let listing = Self::ring_listing(host, work.space, ring, entries, end);
            self.watch_local_window(host, work, &listing);
            self.watch_guest_pool(host, work, &listing);
        }
        self.ring_channel(host, work, ring_address, (entries, end));
        self.give_late_local_memory(host, work.queue);
        self.give_guest_pool(work);
        if let Some(old_ring) = self.queue_ring(work.queue).filter(|known| *known != ring_address) {
            // This submission still ends on the old ring. The move goes with its doorbell.
            self.begin_ring_move(host, work, old_ring, ring_address, entries, end)?;
        }
        self.keep_to_bound_subchannels(host, work, entries, end)?;
        let channel_class = self.generation.channel_class;
        let queue = self.queues.get_mut(&work.queue).ok_or(WorkStart::Finished)?;
        let QueueChannel::Ring { channel, ring_address: running } = &mut queue.channel else {
            return Err(WorkStart::Finished);
        };
        // The CPU can be filling the new ring while the GPU is still waiting
        // for the old ring's last doorbell. Each has its own wrap point.
        let size = queue
            .pending_move
            .filter(|m| m.ring_address == *running)
            .map_or_else(|| channel.ring_entries(), |m| m.ring_entries);
        if work.may_run && has_no_extended_base(channel_class) {
            Self::clear_zero_extended_bases(host, work.space, *running, size, entries, end);
        }
        let mut invalidated = true;
        if let Some(previous) = queue.position {
            // A move names the destination, but these indices still belong
            // to the running ring. A wrapped gap can include slot zero,
            // where the guest has already put the new ring's continuation.
            let start = end.wrapping_sub(entries);
            Self::clear_ring_gap(host, work.space, *running, size, previous, start, work.may_run);
            if work.may_run {
                let entry = channel.entry_ahead();
                invalidated =
                    Self::invalidate_in_gap(host, work.space, *running, size, previous, start, entry);
                if invalidated {
                    channel.entry_ahead_placed();
                }
            }
        }
        queue.position = Some(end);
        if !invalidated {
            self.invalidate_and_wait();
        }
        Ok(end)
    }

    /// A channel on a compute seat has no object for drawing or copying, and commands for one
    /// would fault on the card, taking the context's whole group with them. So a submission with any
    /// stops its queue here. The entries are read from the ring the channel runs now, which during
    /// a move is still the old one.
    fn keep_to_bound_subchannels(
        &self,
        host: &dyn HostServices,
        work: &Work<'_>,
        entries: u32,
        end: u32,
    ) -> Result<(), WorkStart> {
        let Some(LiveQueue { channel: QueueChannel::Ring { channel, ring_address }, .. }) =
            self.queues.get(&work.queue)
        else {
            return Ok(());
        };
        let Some(missing) = channel.missing_objects().filter(|_| work.may_run) else { return Ok(()) };
        let listing = Self::ring_listing(host, work.space, *ring_address, entries, end);
        let found = SubchannelUse::of_listing(host, work.space, &listing);
        if found.needs(missing) {
            log::warn!(
                "queue {:#x} stops: its channel only computes, and its commands use subchannels {:#04b}",
                work.queue,
                found.used
            );
            return Err(WorkStart::QueueFailed);
        }
        Ok(())
    }

    /// The ring accepting submissions. A gated doorbell may still refer to its predecessor.
    fn queue_ring(&self, queue: u32) -> Option<u64> {
        match self.queues.get(&queue)?.channel {
            QueueChannel::Ring { ring_address, .. } => Some(ring_address),
            _ => None,
        }
    }

    /// What [`without_zero_extended_bases`] does for a list, for a submission on a ring the GPU
    /// reads from the guest. An entry can't be left out there, so it's zeroed where it lies, before
    /// the doorbell lets the GPU reach it.
    fn clear_zero_extended_bases(
        host: &mut dyn HostServices,
        space: SpaceId,
        ring: u64,
        size: u32,
        entries: u32,
        end: u32,
    ) {
        let Some(span) = host.shared_span(space, ring) else { return };
        for index in 0..entries.min(size) {
            let position = end.wrapping_sub(entries).wrapping_add(index) % size;
            let at = span.guest_address + u64::from(position) * ENTRY_SIZE as u64;
            let mut entry = [0; ENTRY_SIZE];
            if host.read_guest(at, &mut entry) == ENTRY_SIZE
                && sets_zero_extended_base(&entry)
                && let Err(error) = host.write_u64(at, 0)
            {
                log::warn!("a ring entry that sets the extended base can't be cleared: {error}");
            }
        }
    }

    fn list_channel(&mut self, host: &mut dyn HostServices, work: &Work<'_>) -> bool {
        if self.queues.contains_key(&work.queue) {
            return matches!(self.queues[&work.queue].channel, QueueChannel::List(_));
        }
        let mut queue = LiveQueue::new(work.space);
        let engine = self.engine_for(work);
        let local_memory = self.local_memory_place(host, work.space, engine);
        queue.local_memory_tried = local_memory.is_some();
        if let (Some(area_address), Some(space)) =
            (self.take_area(host, LIST_AREA), self.spaces.get(&work.space))
        {
            let place = ChannelPlace {
                ring_address: ListChannel::ring_address(area_address),
                ring_entries: ListChannel::RING_ENTRIES,
                area_address,
                area_size: LIST_AREA,
            };
            match Channel::new(&mut self.device, self.generation, self.host_branch, space, place, engine) {
                Ok(mut channel) => {
                    if let Some((address, window)) = local_memory
                        && let Err(error) = channel.add_local_memory(&mut self.device, space, address, window)
                    {
                        log::warn!("no shader local memory: {error}");
                    }
                    queue.channel = QueueChannel::List(ListChannel::new(channel));
                }
                Err(error) => log::warn!("a channel failed: {error}"),
            }
        }
        let usable = matches!(queue.channel, QueueChannel::List(_));
        self.queues.insert(work.queue, queue);
        self.give_sked_page(work.queue);
        self.count_engine_time(work);
        usable
    }

    fn start_on_list(
        &mut self,
        host: &mut dyn HostServices,
        work: &Work<'_>,
        listing: &[u8],
    ) -> Result<u32, WorkStart> {
        if self.engine_for(work) == Engine::Graphics {
            self.watch_local_window(host, work, listing);
            self.watch_guest_pool(host, work, listing);
        }
        self.watch_queue(host, work, listing, "list");
        if !self.list_channel(host, work) {
            return Err(WorkStart::Finished);
        }
        self.give_late_local_memory(host, work.queue);
        self.give_guest_pool(work);
        let listing = without_zero_extended_bases(self.generation.channel_class, listing);
        // A fence that can't be read counts as nothing finished, which only holds work back.
        let finished = host.fence_value(work.fence).unwrap_or(0);
        let queue = self.queues.get_mut(&work.queue).ok_or(WorkStart::Finished)?;
        let QueueChannel::List(list) = &mut queue.channel else { return Err(WorkStart::Finished) };
        list.add(&listing, work.fence_gpu_address, work.fence_value, finished).map_err(|full| match full {
            ListFull::ForNow => WorkStart::Busy,
            ListFull::TooLong => {
                log::warn!("queue {:#x} sent a list that can't fit", work.queue);
                WorkStart::QueueFailed
            }
        })
    }

    /// Runs the entries a ring position stands for. Whatever can't be read or trusted stops the queue,
    /// and nothing of it reaches a channel.
    fn start_from_ring_position(
        &mut self,
        host: &mut dyn HostServices,
        work: &Work<'_>,
    ) -> Result<u32, WorkStart> {
        let stop = |why: &str| {
            log::warn!("queue {:#x} stops: {why}", work.queue);
            WorkStart::QueueFailed
        };
        let ring = self.guest_rings.get(&work.queue).ok_or_else(|| stop("it named no ring"))?;
        let (count, end) = (word(work.private, ENTRIES), word(work.private, RING_END));
        let listing = ring.entries_before(host, work.space, count, end).map_err(stop)?;
        if self.runs_copies(work) && !patch_copy_semaphores(host, work.space, &listing) {
            return Err(stop("a copy's commands can't be read, so they can't be made safe"));
        }
        self.start_on_list(host, work, &listing)
    }

    /// The list of a submission, where the driver left it. No channel could ever take a list longer
    /// than its ring, so the entry count is judged before any room is made for them.
    fn listing(
        host: &dyn HostServices,
        work: &Work<'_>,
        previous_end: Option<u64>,
    ) -> Result<Vec<u8>, WorkStart> {
        let private = work.private;
        let offset = word(private, LIST_OFFSET) as usize;
        let (entries, address) = match work.source {
            WorkSource::HardwareQueue => (word(private, ENTRIES), long(private, LIST_ADDRESS)),
            WorkSource::Context => (word(private, CONTEXT_LIST_ENTRIES), 0),
        };
        if entries > ListChannel::RING_ENTRIES {
            log::warn!("queue {:#x} sent a list of {entries} entries", work.queue);
            return Err(WorkStart::QueueFailed);
        }
        let size = entries as usize * ENTRY_SIZE;
        let listing = if address == 0 {
            let end = offset.saturating_add(size).min(private.len());
            private.get(offset.min(end)..end).unwrap_or(&[]).to_vec()
        } else {
            let mut listing = vec![0; size];
            let read =
                host.read_at_gpu_address(work.space, address, &mut listing).ok_or(WorkStart::Finished)?;
            listing.truncate(read);
            listing
        };
        if work.source != WorkSource::HardwareQueue {
            return Ok(listing);
        }
        list_repair::repaired(listing, entries, previous_end).ok_or(WorkStart::QueueFailed)
    }

    /// Stands in for the GPU when a hardware queue's work did not run.
    fn stand_in(host: &mut dyn HostServices, space: SpaceId, private: &[u8]) {
        if private.len() < SMALLEST_PRIVATE_DATA {
            return;
        }
        let mut ring = vec![0; RING_BYTES];
        let Some(read) = host.read_at_gpu_address(space, long(private, RING_ADDRESS), &mut ring) else {
            return;
        };
        ring.truncate(read);
        let entries = word(private, ENTRIES);
        if !ring.is_empty() && entries <= ListChannel::RING_ENTRIES {
            release_host_semaphores(host, space, &ring, entries, word(private, RING_END));
        }
    }

    pub(crate) fn start_work_on_gpu(&mut self, host: &mut dyn HostServices, work: &Work<'_>) -> WorkStart {
        let private = work.private;
        let outcome = self.prepare(host, work);
        let start = match outcome {
            Ok(doorbell) if work.may_run => {
                let mut doorbell = u64::from(doorbell);
                let mut count = word(private, ENTRIES);
                if let Some(queue) = self.queues.get_mut(&work.queue)
                    && let Some(next) = queue.pending_move
                    && let QueueChannel::Ring { channel, ring_address } = &mut queue.channel
                    && *ring_address != next.ring_address
                    && channel.has_separate_destination()
                {
                    // Prepare subsequent submissions in the new buffer immediately.
                    // Only the tagged doorbell can change the hardware put slot.
                    *ring_address = next.ring_address;
                    queue.position = Some(FIRST_POSITION_ON_NEW_RING);
                    // The old ring will never receive another submission. Its
                    // backlog must not prevent the guest from submitting work
                    // needed by the move itself. Only slot zero carries over.
                    doorbell |= MOVE_DOORBELL;
                    count = FIRST_POSITION_ON_NEW_RING;
                }
                return WorkStart::Started { doorbell, work: count };
            }
            Ok(_) => WorkStart::Finished,
            Err(start) => start,
        };
        if work.source == WorkSource::HardwareQueue && start != WorkStart::Busy {
            Self::stand_in(host, work.space, private);
        }
        start
    }

    fn prepare(&mut self, host: &mut dyn HostServices, work: &Work<'_>) -> Result<u32, WorkStart> {
        let private = work.private;
        if private.len() < SMALLEST_PRIVATE_DATA || work.queue_failed {
            return Err(WorkStart::Finished);
        }
        let ring_address = long(private, RING_ADDRESS);
        if ring_address != 0 {
            return self.start_on_ring(
                host,
                work,
                ring_address,
                word(private, ENTRIES),
                word(private, RING_END),
            );
        }
        if has_ring_position_flag(private) {
            return self.start_from_ring_position(host, work);
        }
        let previous_end = self.queues.get(&work.queue).and_then(|queue| queue.list_end);
        let listing = Self::listing(host, work, previous_end)?;
        if self.runs_copies(work) {
            patch_copy_semaphores(host, work.space, &listing);
        }
        let started = self.start_on_list(host, work, &listing);
        // Work that has to try again keeps its place, as it'll bring the same list back.
        if started.is_ok()
            && let Some(queue) = self.queues.get_mut(&work.queue)
        {
            queue.list_end = list_repair::end_of(&listing);
        }
        started
    }

    pub(crate) fn ring(&mut self, handle: u32, position: u64) {
        let Some(queue) = self.queues.get_mut(&handle) else { return };
        let publish = position & MOVE_DOORBELL != 0;
        let position = position as u32;
        match &mut queue.channel {
            QueueChannel::Ring { channel, ring_address } => {
                channel.advance(&mut self.device, position);
                if publish
                    && let Some(next) = queue.pending_move.as_mut()
                    && channel.has_separate_destination()
                {
                    channel.publish_destination(next.ring_entries);
                    next.registered = Instant::now();
                    log::info!("queue {handle:#x} can now submit into ring {ring_address:#x}");
                }
            }
            QueueChannel::List(list) => list.channel.advance(&mut self.device, position),
            QueueChannel::Unusable => {}
        }
    }

    /// What a list queue has put on its ring, for tests that play the GPU.
    #[cfg(any(test, feature = "fake-rm"))]
    pub fn ring_of_list_queue(&self, handle: u32) -> Option<Vec<RingEntry>> {
        match &self.queues.get(&handle)?.channel {
            QueueChannel::List(list) => Some(list.entries()),
            _ => None,
        }
    }

    pub(crate) fn close(&mut self, handle: u32) {
        self.guest_rings.remove(&handle);
        self.queue_places.remove(&handle);
        if let Some(watch) = &mut self.queue_watch {
            watch.remove(&handle);
        }
        self.local_window.forget(handle);
        self.pool_mirror.forget(handle);
        let Some(queue) = self.queues.remove(&handle) else { return };
        self.engine_time.disown(queue.channel.channel().and_then(Channel::context_id));
        let Some(space) = self.spaces.get(&queue.space) else { return };
        let page_down = self.sked_pages.queue_closing(&mut self.device, queue.space, space, handle);
        if let Err(error) = queue.channel.close(&mut self.device, space) {
            log::warn!("closing queue {handle:#x}: {}", memory_error(error));
        }
        if page_down {
            let next = self.queues.iter().find(|(_, other)| {
                other.space == queue.space
                    && other.channel.channel().and_then(Channel::compute_object).is_some()
            });
            if let Some((&next, _)) = next {
                self.give_sked_page(next);
            }
        }
    }

    /// Maps the queue's address space's SKED page from the queue's compute object, if the space has
    /// none yet. See [`crate::sked_page`].
    fn give_sked_page(&mut self, handle: u32) {
        let Some(queue) = self.queues.get(&handle) else { return };
        let Some(compute) = queue.channel.channel().and_then(Channel::compute_object) else { return };
        let Some(space) = self.spaces.get(&queue.space) else { return };
        self.sked_pages.give(&mut self.device, queue.space, space, handle, compute);
    }
}

#[cfg(test)]
mod tests;
