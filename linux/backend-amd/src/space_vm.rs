//! A GPU address space of its own for each space the core makes.
//!
//! amdgpu gives each open render node one VM. Guest processes place their own reservations, and two
//! processes often place them at the same addresses, so each space opens the node again and gets a
//! VM of its own. Memory is made on the backend's first open and taken into a space's open with a
//! dma-buf before it is mapped there. amdgpu won't hand out adopted host pages that way, so a space
//! adopts those pages itself, unless they reached the first open as a dma-buf of the guest's memory
//! file: see [`crate::udmabuf`]. A buffer taken in is kept while any of its mappings in the space
//! are, and let go after the last.

use crate::buffer_list::BufferList;
use crate::device::Device;
use crate::fault::{self, Fault};
use crate::fence_ib::{FenceIbs, Writer};
use crate::info::{self, HW_IP_VCN_ENC};
use crate::memory::{self, GemHandle, MapFlags};
use crate::reset::{self, ContextCalls, Contexts};
use crate::run_wait::{self, Patience, Waited};
use crate::share::{RunTimes, Share};
use crate::submit::{self, Context, Ib, Syncobj};
use crate::video_ib::{self, VideoIb};
use crate::video_runs::{Retired, VideoRuns};
use guesthouse_backend::AddressRanges;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs::File;
use std::io;
use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

/// Every run sent to the card from this process, in every space, counted in the order they went, so
/// that one count covers them all.
static RUNS_SENT: AtomicU64 = AtomicU64::new(0);

/// How many runs this process has sent to the card.
pub fn runs_sent() -> u64 {
    RUNS_SENT.load(Ordering::Relaxed)
}

/// The number of the run about to be sent.
fn next_run() -> u64 {
    RUNS_SENT.fetch_add(1, Ordering::Relaxed) + 1
}

/// Which buffers a space has taken in, and its mappings of them. Kept apart from the files so the
/// counting can be tested without a card.
#[derive(Debug, Default)]
pub struct Books {
    /// By the buffer's handle on the first open: its handle here, and how many mappings use it.
    taken_in: HashMap<GemHandle, (GemHandle, u32)>,
    /// By address: the buffer's handle on the first open, and the mapping's place in it.
    mappings: BTreeMap<u64, Placed>,
}

/// Where in its buffer a mapping starts, and how long it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Placed {
    buffer: GemHandle,
    offset: u64,
    length: u64,
}

/// A mapping on its way out, and whether the buffer's handle here must be let go after it.
#[derive(Debug, PartialEq, Eq)]
pub struct Unmapping {
    pub handle: GemHandle,
    pub address: u64,
    pub length: u64,
    pub last_use: bool,
}

impl Books {
    /// The handle here for `buffer`, if it was taken in.
    pub fn handle_of(&self, buffer: GemHandle) -> Option<GemHandle> {
        self.taken_in.get(&buffer).map(|&(handle, _)| handle)
    }

    /// Notes `length` bytes of `buffer` from `offset`, mapped at `address` through `handle`.
    pub fn add(&mut self, buffer: GemHandle, handle: GemHandle, address: u64, offset: u64, length: u64) {
        self.taken_in.entry(buffer).or_insert((handle, 0)).1 += 1;
        self.mappings.insert(address, Placed { buffer, offset, length });
    }

    pub fn remove(&mut self, address: u64) -> Option<Unmapping> {
        let Placed { buffer, length, .. } = self.mappings.remove(&address)?;
        let (handle, uses) = self.taken_in.get_mut(&buffer)?;
        let handle = *handle;
        *uses -= 1;
        let last_use = *uses == 0;
        if last_use {
            self.taken_in.remove(&buffer);
        }
        Some(Unmapping { handle, address, length, last_use })
    }

    /// The handles here of every buffer taken in.
    pub fn handles(&self) -> Vec<GemHandle> {
        self.taken_in.values().map(|&(handle, _)| handle).collect()
    }

    /// Every mapping of `buffer` here, with its place in the buffer and its length.
    pub fn placed_of(&self, buffer: GemHandle) -> Vec<(u64, u64, u64)> {
        let of_buffer = self.mappings.iter().filter(|(_, placed)| placed.buffer == buffer);
        of_buffer.map(|(&address, placed)| (address, placed.offset, placed.length)).collect()
    }

    /// Every mapping of `buffer` here.
    pub fn addresses_of(&self, buffer: GemHandle) -> Vec<u64> {
        let of_buffer = self.mappings.iter().filter(|(_, placed)| placed.buffer == buffer);
        of_buffer.map(|(&address, _)| address).collect()
    }

    /// The buffer behind an address, by its handle on the first open, and how far into it the
    /// address is.
    pub fn locate(&self, address: u64) -> Option<(GemHandle, u64)> {
        let (&start, placed) = self.mappings.range(..=address).next_back()?;
        (address - start < placed.length).then_some((placed.buffer, placed.offset + (address - start)))
    }

    /// Whether `bytes` from `address` lie inside one mapping here.
    pub fn holds(&self, address: u64, bytes: u64) -> bool {
        let Some((&start, placed)) = self.mappings.range(..=address).next_back() else {
            return false;
        };
        let end = start.saturating_add(placed.length);
        address.checked_add(bytes).is_some_and(|wanted| wanted <= end)
    }

    /// Whether every byte of `bytes` from `address` is mapped here, in one mapping or in several that
    /// follow one another, as a guest may lay two buffers end to end.
    #[cfg(test)]
    pub fn covers(&self, address: u64, bytes: u64) -> bool {
        zero::covers(self, &AddressRanges::default(), address, bytes)
    }

    /// Where the mapping holding `address` ends, if one does.
    fn mapped_to(&self, address: u64) -> Option<u64> {
        let (&start, placed) = self.mappings.range(..=address).next_back()?;
        Some(start.saturating_add(placed.length)).filter(|&end| end > address)
    }
}

/// Where a buffer on the backend's first open came from, which says how a space takes it in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// Made on the card, and handed over as a dma-buf.
    Made,
    /// Host pages at this address, of this size. A space adopts them again by the address, or takes
    /// them in as it does memory made on the card when the first open has them as a dma-buf.
    HostPages { address: u64, size: u64, as_dma_buf: bool },
    /// Made always valid on one space's own open, never on the first. The buffer's key
    /// is [`always_valid_key`] of its handle there; it is mapped only in that space and never named
    /// on a submission's list.
    AlwaysValid,
}

/// The bit that keeps an always-valid buffer's key apart from handles on the first open,
/// which the kernel numbers from one up.
const ALWAYS_VALID_BIT: u32 = 1 << 31;

/// The key an always-valid buffer is known by, from its handle on its space's open.
pub fn always_valid_key(handle: GemHandle) -> GemHandle {
    GemHandle(handle.0 | ALWAYS_VALID_BIT)
}

/// The real GEM handle on its space's open, from an always-valid key.
pub fn always_valid_handle(key: GemHandle) -> GemHandle {
    GemHandle(key.0 & !ALWAYS_VALID_BIT)
}

/// One space's open of the render node, and what it holds.
#[derive(Debug)]
pub struct SpaceVm {
    file: File,
    books: Books,
    /// One amdgpu context for each engine family, made on first use and again after a reset.
    /// Closing the file frees them.
    contexts: Contexts<Context>,
    /// Whether work here has faulted, after which nothing more is run here.
    faults: fault::Watch,
    /// The command buffers that have the card write a fence, made on first use.
    fence_ibs: Option<FenceIbs>,
    /// The daemon's copies of the video commands run here, made on first use.
    video_ib: Option<VideoIb>,
    /// The video runs on the card, and the places in that buffer they hold, by their numbers.
    video_runs: VideoRuns<(u64, Syncobj)>,
    /// Runs the daemon stopped waiting for, which may still be on the card, by their numbers.
    given_up: Vec<(u64, Syncobj)>,
    /// The daemon's own run sent with [`Self::send_after`], until [`Self::end_own`]: its number,
    /// and another name for what the kernel signals when it retires.
    own_on_card: Option<(u64, Syncobj)>,
    /// The runs sent without waiting that the kernel hasn't been seen to retire, oldest first.
    on_card: VecDeque<OnCard>,
    /// The fences of runs seen to retire since they were last asked for, each with what the kernel
    /// signalled when it retired, kept to ask how the run ended: for the newest [`SIGNALS_KEPT`].
    retired: Vec<(GuestFence, Option<Syncobj>)>,
    /// The video runs seen to retire since they were last asked for.
    video_retired: Vec<Retired>,
    /// When a video run here was last seen to retire.
    video_last_retired: Option<Instant>,
    /// Whether amdgpu refused to post a run's end to the daemon's eventfd, which is said once.
    video_wake_failed: bool,
    /// How each engine family gives way to the card's other users, see [`crate::share`].
    shares: HashMap<u32, Share>,
    /// Whether finished runs are kept for giving way, which only then judges them.
    keeps_finished: bool,
    /// Runs seen to retire since they were last asked for, with their times, while kept.
    finished: Vec<Finished>,
    /// How fast the card's clock runs, to read the times runs note.
    clock_khz: u32,
    /// The kernel's list of the buffers a run here may touch, made when they change.
    lists: BufferList,
    /// Handles here of buffers made always valid on this open, which no list names.
    own_handles: HashSet<GemHandle>,
    /// How each mapping of such a buffer was made, by address, to make it again elsewhere.
    own_flags: HashMap<u64, MapFlags>,
    /// What is mapped as zero pages here, less the buffers mapped over it: see `zero`.
    zero: AddressRanges,
}

/// How many retired runs keep what the kernel signalled for them until they are looked at, newest
/// first. The backend looks at them every few milliseconds while the guest waits on work.
const SIGNALS_KEPT: usize = 1024;

/// Where a run's fence is in guest memory, by guest physical address, and the value it ends with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GuestFence {
    pub queue: u32,
    pub address: u64,
    pub value: u64,
}

/// A run on the card: the slot its fence writer is in, what the kernel signals when it retires, and
/// the fence the run writes last.
#[derive(Debug)]
struct OnCard {
    number: u64,
    slot: usize,
    ip_type: u32,
    /// The card's clock in nanoseconds once the run was sent, if it could be read.
    sent: Option<u64>,
    retired: Syncobj,
    /// None once its queue has gone, as the fence's page may then be another queue's.
    fence: Option<GuestFence>,
}

/// A run of the space's that the card has been through: its engine family and when it ran.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Finished {
    pub ip_type: u32,
    pub times: RunTimes,
}

/// How a run on the card ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ran {
    Retired,
    /// amdgpu kept saying try again, so nothing ran, and the work can come again later.
    Refused,
    /// The kernel neither finished nor reset it in time.
    Hung,
    /// This run reached an address with nothing mapped, or amdgpu recorded such a fault for the
    /// space while it ran. Nothing more is run here.
    Faulted(Fault),
    /// Nothing was sent, as work here had already faulted in an earlier run. amdgpu keeps a space's
    /// last fault, so the fault is that earlier run's, not this one's.
    Stopped(Fault),
}

/// What the daemon's own work on the card that didn't retire comes to, for the log.
pub fn own_work_failed(ran: Ran) -> String {
    match ran {
        Ran::Retired => "it retired".into(),
        Ran::Refused => "amdgpu kept saying try again".into(),
        Ran::Hung => "it never finished".into(),
        Ran::Faulted(fault) => format!(
            "the daemon's own work on the card reached {:#x}, where nothing is mapped (fault status \
             {:#x}), so it sends the card no more",
            fault.address, fault.status
        ),
        Ran::Stopped(fault) => format!(
            "the daemon's own work on the card reached {:#x} earlier, where nothing is mapped (fault \
             status {:#x}), so it sends the card no more",
            fault.address, fault.status
        ),
    }
}

/// How sending the daemon's own work that waits for other runs went.
#[derive(Debug)]
pub enum Sent {
    /// It is on the card, and the kernel signals this when it retires.
    OnCard(Syncobj),
    /// amdgpu kept saying try again, so nothing was sent.
    Refused,
    /// Nothing was sent, as work here had already faulted.
    Stopped(Fault),
}

/// A run's command buffers with the slot's clock notes around them: one first, and one last, after
/// the fence writer, so the fence's cache flush counts as the run's own time.
fn with_clock_notes(ibs: &[Ib], slot: usize) -> Vec<Ib> {
    let [start, end] = FenceIbs::stamp_ibs(slot);
    let mut stamped = Vec::with_capacity(ibs.len() + 2);
    stamped.push(start);
    stamped.extend_from_slice(ibs);
    stamped.push(end);
    stamped
}

/// A time in the card's clock ticks, in nanoseconds.
fn ticks_to_ns(ticks: u64, clock_khz: u32) -> u64 {
    (u128::from(ticks) * 1_000_000 / u128::from(clock_khz.max(1))) as u64
}

impl SpaceVm {
    pub fn open(device: &Device) -> io::Result<Self> {
        Ok(Self {
            file: device.open_again()?,
            books: Books::default(),
            contexts: Contexts::default(),
            faults: fault::Watch::default(),
            fence_ibs: None,
            video_ib: None,
            video_runs: VideoRuns::default(),
            given_up: Vec::new(),
            own_on_card: None,
            on_card: VecDeque::new(),
            retired: Vec::new(),
            video_retired: Vec::new(),
            video_last_retired: None,
            video_wake_failed: false,
            shares: HashMap::new(),
            keeps_finished: false,
            finished: Vec::new(),
            clock_khz: device.info().counter_freq_khz,
            lists: BufferList::default(),
            own_handles: HashSet::new(),
            own_flags: HashMap::new(),
            zero: AddressRanges::default(),
        })
    }

    /// This space's own open, where an always-valid buffer for it is made.
    pub fn file(&self) -> &File {
        &self.file
    }

    /// The buffer behind an address here, by its handle on the first open, and the offset into it.
    pub fn locate(&self, address: u64) -> Option<(GemHandle, u64)> {
        self.books.locate(address)
    }

    /// Whether `bytes` from `address` lie inside one mapping here.
    pub fn holds(&self, address: u64, bytes: u64) -> bool {
        self.books.holds(address, bytes)
    }

    /// Whether every byte of `bytes` from `address` is mapped here, in one mapping or several, or
    /// lies in zero pages.
    pub fn covers(&self, address: u64, bytes: u64) -> bool {
        zero::covers(&self.books, &self.zero, address, bytes)
    }

    /// The first command buffer not wholly mapped here. The card would fault reading it, and a fault
    /// costs every program on the card a reset.
    pub fn first_unmapped<'a>(&self, ibs: &'a [Ib]) -> Option<&'a Ib> {
        ibs.iter().find(|ib| !self.books.holds(ib.address, u64::from(ib.bytes)))
    }

    /// The fault that stopped this space, if its work has had one.
    pub fn faulted(&self) -> Option<Fault> {
        self.faults.found()
    }

    /// The buffers a submission may touch, made into a list once and named by its handle after that.
    /// The guest doesn't say which it uses, so every buffer mapped here is in it.
    fn buffer_list(&mut self, buffers: &[GemHandle]) -> io::Result<Option<u64>> {
        Ok(self.lists.get(&self.file, buffers))
    }

    /// The buffers a submission here may name: every one mapped here, and this space's own for fence
    /// writers and video commands once they are made. Every way of sending names this same set, so
    /// they share one list and a guest that mixes them doesn't remake it at each switch.
    fn named_buffers(&self) -> Vec<GemHandle> {
        let mut buffers = self.books.handles();
        buffers.retain(|handle| !self.own_handles.contains(handle));
        buffers.extend(self.fence_ibs.as_ref().map(FenceIbs::handle));
        buffers.extend(self.video_ib.as_ref().map(VideoIb::handle));
        buffers
    }

    /// Runs command buffers already mapped here on the engine family `ip_type`, in order, and waits
    /// for the last to retire, as long as `patience` allows. Nothing is run once work here has
    /// faulted. amdgpu can record a fault a moment after its run retires, so there is a look before
    /// a run as well as after it. `queue` is the guest's queue the work is from, or `None` for the
    /// daemon's own.
    pub fn run(
        &mut self,
        ip_type: u32,
        queue: Option<u32>,
        ibs: &[Ib],
        patience: Patience,
    ) -> io::Result<Ran> {
        only_copies_for_the_video_ring(ip_type, ibs)?;
        if let Some(fault) = self.faults.look(&self.file) {
            return Ok(Ran::Stopped(fault));
        }
        let ran = self.submit_and_wait(ip_type, queue, ibs, patience);
        match (ran, self.faults.look(&self.file)) {
            (Ok(Ran::Retired), Some(fault)) => Ok(Ran::Faulted(fault)),
            (ran, _) => ran,
        }
    }

    /// Sync files of the guest's runs on the card that write `fence`, if one of them takes it to
    /// `value` or past it. Work that waits for all of them comes after the fence reaches the value.
    /// `None` if no run sent here does, as when the run is still to be sent.
    pub fn sync_files_reaching(&self, fence: u64, value: u64) -> io::Result<Option<Vec<OwnedFd>>> {
        let writes = |run: &&OnCard| run.fence.is_some_and(|written| written.address == fence);
        let reaches = |run: &OnCard| run.fence.is_some_and(|written| written.value >= value);
        if !self.on_card.iter().filter(writes).any(reaches) {
            return Ok(None);
        }
        let files = self.on_card.iter().filter(writes).map(|run| run.retired.export_sync_file(&self.file));
        files.collect::<io::Result<Vec<_>>>().map(Some)
    }

    /// Sends the daemon's own command buffers, already mapped here, to run once every sync file in
    /// `after` has signalled, and doesn't wait for them. Hand what it gives to [`Self::end_own`].
    pub fn send_after(&mut self, ip_type: u32, ibs: &[Ib], after: &[OwnedFd]) -> io::Result<Sent> {
        only_copies_for_the_video_ring(ip_type, ibs)?;
        if let Some(fault) = self.faults.look(&self.file) {
            return Ok(Sent::Stopped(fault));
        }
        let mut waits = Vec::with_capacity(after.len());
        for sync_file in after {
            match Syncobj::from_sync_file(&self.file, sync_file) {
                Ok(wait) => waits.push(wait),
                Err(error) => {
                    waits.iter().for_each(|wait| wait.destroy(&self.file));
                    return Err(step("taking in a run to wait for", error));
                }
            }
        }
        let sent = Syncobj::create(&self.file).map_err(|error| step("making a sync object", error));
        let number = next_run();
        let submitted = sent.and_then(|signal| {
            // As in `submit_and_wait`: any buffer mapped here may be used.
            let buffers = self.books.handles();
            let submitted = self.contexts.submit(&self.file, ip_type, None, |context| {
                submit::submit_after(&self.file, context, ip_type, ibs, &buffers, None, &waits, &signal)
                    .map(|_| ())
            });
            match submitted {
                Ok(()) => {
                    self.own_on_card = Some((number, signal.alias()));
                    Ok(Sent::OnCard(signal))
                }
                Err(error) => {
                    signal.destroy(&self.file);
                    match error.kind() {
                        io::ErrorKind::WouldBlock => Ok(Sent::Refused),
                        _ => Err(step("submitting", error)),
                    }
                }
            }
        });
        // The kernel holds the fences a submission waits for, so the objects can go now.
        waits.iter().for_each(|wait| wait.destroy(&self.file));
        submitted
    }

    /// An eventfd that becomes readable once `signal`, from [`Self::send_after`], is signalled.
    pub fn arm(&self, signal: &Syncobj) -> io::Result<OwnedFd> {
        signal.arm_eventfd(&self.file).map_err(|error| step("arming the eventfd", error))
    }

    /// How the daemon's own run from [`Self::send_after`] ended, once it retired or was given up on.
    pub fn end_own(&mut self, signal: Syncobj, retired: bool) -> Ran {
        let number = self.own_on_card.take().map(|(number, _)| number);
        match number.filter(|_| !retired) {
            Some(number) => self.given_up.push((number, signal)),
            None => signal.destroy(&self.file),
        }
        match (retired, self.faults.look(&self.file)) {
            (false, _) => Ran::Hung,
            (true, Some(fault)) => Ran::Faulted(fault),
            (true, None) => Ran::Retired,
        }
    }

    fn submit_and_wait(
        &mut self,
        ip_type: u32,
        queue: Option<u32>,
        ibs: &[Ib],
        patience: Patience,
    ) -> io::Result<Ran> {
        let signal = Syncobj::create(&self.file).map_err(|error| step("making a sync object", error))?;
        let number = next_run();
        // The guest doesn't say which buffers the work uses, so it may use any mapped here, named by
        // a list the kernel keeps rather than by every handle each time.
        let buffers = self.named_buffers();
        let list = self.buffer_list(&buffers)?;
        let submitted = self.contexts.submit(&self.file, ip_type, queue, |context| {
            submit::submit_all(&self.file, context, ip_type, ibs, &buffers, list, &signal).map(|_| ())
        });
        let ran = match submitted {
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(Ran::Refused),
            Err(error) => Err(step("submitting", error)),
            Ok(()) => {
                let ran = signal
                    .arm_eventfd(&self.file)
                    .map_err(|error| step("arming the eventfd", error))
                    .and_then(|event| run_wait::wait_for_run(&event, patience, ip_type))
                    .map(|waited| match waited {
                        Waited::Retired { .. } => Ran::Retired,
                        Waited::Hung => Ran::Hung,
                    });
                if !matches!(ran, Ok(Ran::Retired)) {
                    // Not seen to end, so it may still be on the card until the kernel ends it.
                    self.given_up.push((number, signal));
                    return ran;
                }
                ran
            }
        };
        signal.destroy(&self.file);
        ran
    }

    /// Writes the command buffer that has the card store `value` at `fence` when a run is through,
    /// to go last in that run. Returns its slot with it, or `None` while every slot's run is still
    /// on the card.
    pub fn fence_writer(
        &mut self,
        alignment: u64,
        writer: Writer,
        fence: u64,
        value: u64,
    ) -> io::Result<Option<(usize, Ib)>> {
        self.take_back_slots(false);
        if self.fence_ibs.is_none() {
            let made =
                FenceIbs::make(&self.file, alignment).map_err(|error| step("making fence writers", error))?;
            self.fence_ibs = Some(made);
        }
        if let Some(written) = self.fence_ibs.as_mut().and_then(|ibs| ibs.write(writer, fence, value)) {
            return Ok(Some(written));
        }
        // Runs on other engines can retire before the oldest one does.
        self.take_back_slots(true);
        Ok(self.fence_ibs.as_mut().and_then(|ibs| ibs.write(writer, fence, value)))
    }

    /// Frees the slot of a fence writer whose run won't be sent.
    pub fn drop_fence_writer(&mut self, slot: usize) {
        if let Some(ibs) = &mut self.fence_ibs {
            ibs.give_back(slot);
        }
    }

    /// Sends command buffers already mapped here to run in order on the engine family `ip_type`,
    /// and doesn't wait for them. The last is the fence writer in `slot`, which writes `fence`.
    /// `compute` are buffers of the same work for the compute engine, which runs them alongside.
    pub fn send(
        &mut self,
        ip_type: u32,
        ibs: &[Ib],
        compute: &[Ib],
        slot: usize,
        fence: GuestFence,
    ) -> io::Result<()> {
        only_copies_for_the_video_ring(ip_type, ibs)?;
        if self.fence_ibs.is_none() {
            return Err(io::Error::other("no fence writers were made here"));
        }
        // As in `run`: nothing more is sent to a space whose work has faulted.
        if let Some(fault) = self.faults.look(&self.file) {
            return Err(io::Error::other(format!(
                "work here reached {:#x} earlier, where nothing is mapped (fault status {:#x}), so nothing \
                 more is sent",
                fault.address, fault.status
            )));
        }
        let retired = Syncobj::create(&self.file).map_err(|error| step("making a sync object", error))?;
        let number = next_run();
        // The guest doesn't say which buffers the work uses, so it may use any mapped here, and the
        // fence writers, which are this file's own.
        let buffers = self.named_buffers();
        let stamped = with_clock_notes(ibs, slot);
        let list = self.buffer_list(&buffers)?;
        let submitted = self.contexts.submit(&self.file, ip_type, Some(fence.queue), |context| {
            if compute.is_empty() {
                submit::submit_all(&self.file, context, ip_type, &stamped, &buffers, list, &retired)
                    .map(|_| ())
            } else {
                submit::submit_with_compute(
                    &self.file, context, compute, ip_type, &stamped, &buffers, list, &retired,
                )
                .map(|_| ())
            }
        });
        match submitted {
            Ok(_) => {
                let sent = info::read_gpu_clock(&self.file, self.clock_khz).ok();
                self.on_card.push_back(OnCard { number, slot, ip_type, sent, retired, fence: Some(fence) });
                Ok(())
            }
            Err(error) => {
                retired.destroy(&self.file);
                Err(error)
            }
        }
    }

    /// Has the space keep its finished runs for [`Self::take_finished`], to give way.
    pub fn keep_finished(&mut self) {
        self.keeps_finished = true;
    }

    /// The runs seen to retire since this was last asked, looking at them all, with their times.
    pub fn take_finished(&mut self) -> Vec<Finished> {
        self.take_back_slots(true);
        std::mem::take(&mut self.finished)
    }

    /// When the runs still on the card that the card has been through ended, by engine family: the
    /// card notes a run's end before the kernel retires it.
    pub fn ends_on_card(&self) -> Vec<(u32, u64)> {
        let Some(fence_ibs) = &self.fence_ibs else { return Vec::new() };
        self.on_card
            .iter()
            .filter(|run| run.sent.is_some())
            .filter_map(|run| {
                let (started, ended) = fence_ibs.times(run.slot);
                (started != 0 && ended >= started).then(|| (run.ip_type, ticks_to_ns(ended, self.clock_khz)))
            })
            .collect()
    }

    /// Judges a finished run for giving way, with when the guest's own work last ended before it
    /// started: see [`Share::retired`].
    pub fn judge(&mut self, finished: Finished, own_end: u64) {
        self.shares.entry(finished.ip_type).or_default().retired(finished.times, own_end);
    }

    /// Whether a run may go to the engine family `ip_type` now, or should wait while the space gives
    /// way to others on the card. See [`crate::share`].
    pub fn may_send(&mut self, ip_type: u32) -> bool {
        let Some(share) = self.shares.get(&ip_type) else { return true };
        let Ok(now) = info::read_gpu_clock(&self.file, self.clock_khz) else { return true };
        if !share.contended(now) {
            return true;
        }
        self.take_back_slots(true);
        let on_card = self.on_card.iter().filter(|run| run.ip_type == ip_type).count();
        self.shares.get(&ip_type).is_none_or(|share| share.may_send(now, on_card))
    }

    /// The runs the kernel has retired since this was last asked, looking at them all, that `lost`
    /// says are lost: each one's fence, and how the kernel says it ended (see
    /// [`Syncobj::end_status`]), if it could be asked.
    pub fn take_lost(&mut self, mut lost: impl FnMut(&GuestFence) -> bool) -> Vec<(GuestFence, Option<i32>)> {
        self.take_back_slots(true);
        let file = &self.file;
        let mut found = Vec::new();
        for (fence, signal) in std::mem::take(&mut self.retired) {
            if lost(&fence) {
                found.push((fence, signal.as_ref().and_then(|signal| signal.end_status(file).ok())));
            }
            signal.inspect(|signal| signal.destroy(file));
        }
        found
    }

    /// The number of the oldest run sent here that the kernel hasn't said has ended, whatever became
    /// of its queue or of the daemon's wait for it. Runs given up on are let go here once they end.
    pub fn oldest_on_card(&mut self) -> Option<u64> {
        // A sync object that can't be asked about is one the kernel has no run for.
        let file = &self.file;
        let ended = |signal: &Syncobj| signal.signalled(file).unwrap_or(true);
        self.given_up.retain(|(_, signal)| {
            let gone = ended(signal);
            if gone {
                signal.destroy(file);
            }
            !gone
        });
        let guests = self.on_card.iter().filter(|run| !ended(&run.retired)).map(|run| run.number);
        let video = self.video_runs.on_card().filter(|(_, signal)| !ended(signal)).map(|&(number, _)| number);
        let given_up = self.given_up.iter().map(|&(number, _)| number);
        let own = self.own_on_card.iter().filter(|(_, signal)| !ended(signal)).map(|&(number, _)| number);
        guests.chain(video).chain(given_up).chain(own).min()
    }

    /// Forgets the fences of a queue that has gone.
    pub fn forget_queue(&mut self, queue: u32) {
        self.contexts.forget_queue(queue);
        self.video_runs.forget_queue(queue);
        self.video_retired.retain(|run| run.queue != queue);
        let file = &self.file;
        self.retired.retain(|(fence, signal)| {
            let gone = fence.queue == queue;
            if let Some(signal) = signal.as_ref().filter(|_| gone) {
                signal.destroy(file);
            }
            !gone
        });
        for run in &mut self.on_card {
            run.fence = run.fence.filter(|fence| fence.queue != queue);
        }
    }

    /// Frees the slots of runs the kernel says have retired: the oldest ones, or with `all` any.
    fn take_back_slots(&mut self, all: bool) {
        let Some(fence_ibs) = &mut self.fence_ibs else { return };
        let mut still_on_card = VecDeque::new();
        while let Some(run) = self.on_card.pop_front() {
            // A sync object that can't be asked about is one the kernel has no run for.
            if run.retired.signalled(&self.file).unwrap_or(true) {
                let (started, ended) = fence_ibs.times(run.slot);
                if let Some(sent) = run.sent.filter(|_| self.keeps_finished) {
                    let ticks = |ticks| ticks_to_ns(ticks, self.clock_khz);
                    let times = RunTimes { sent, started: ticks(started), ended: ticks(ended) };
                    self.finished.push(Finished { ip_type: run.ip_type, times });
                }
                fence_ibs.give_back(run.slot);
                let Some(fence) = run.fence else {
                    run.retired.destroy(&self.file);
                    continue;
                };
                if let Some(oldest) = self.retired.len().checked_sub(SIGNALS_KEPT) {
                    self.retired[oldest].1.take().inspect(|signal| signal.destroy(&self.file));
                }
                self.retired.push((fence, Some(run.retired)));
            } else if all {
                still_on_card.push_back(run);
            } else {
                self.on_card.push_front(run);
                break;
            }
        }
        still_on_card.append(&mut self.on_card);
        self.on_card = still_on_card;
    }

    /// Maps `length` bytes of `buffer`, a handle on `device`, from `offset`, at `address`. A space
    /// that doesn't have the buffer yet takes in `own`, a dma-buf of its pages made for this space
    /// alone, when there is one.
    #[allow(clippy::too_many_arguments)]
    pub fn map(
        &mut self,
        device: &Device,
        buffer: GemHandle,
        origin: Origin,
        own: Option<OwnedFd>,
        address: u64,
        offset: u64,
        length: u64,
        flags: MapFlags,
    ) -> io::Result<()> {
        let fresh = self.books.handle_of(buffer).is_none();
        let handle = match (self.books.handle_of(buffer), origin) {
            (Some(handle), _) => handle,
            (None, _) if let Some(own) = &own => {
                memory::import(&self.file, own).map_err(|error| step("taking the buffer in", error))?
            }
            (None, Origin::Made | Origin::HostPages { as_dma_buf: true, .. }) => {
                let shared =
                    memory::export(device, buffer).map_err(|error| step("handing the buffer over", error))?;
                memory::import(&self.file, &shared).map_err(|error| step("taking the buffer in", error))?
            }
            (None, Origin::HostPages { address, size, as_dma_buf: false }) => {
                memory::adopt_userptr(&self.file, address, size, false)
                    .map_err(|error| step("adopting the pages", error))?
            }
            (None, Origin::AlwaysValid) => always_valid_handle(buffer),
        };
        let always_valid = origin == Origin::AlwaysValid;
        // Over zero pages the buffer takes their place, in the same call.
        let over_zero = self.zero.overlaps(address, length);
        let mapped = if over_zero {
            memory::replace(&self.file, handle, address, offset, length, flags)
        } else {
            memory::map(&self.file, handle, address, offset, length, flags)
        };
        if let Err(error) = mapped {
            if fresh && !always_valid {
                memory::close(&self.file, handle);
            }
            return Err(error);
        }
        self.books.add(buffer, handle, address, offset, length);
        if over_zero {
            self.zero.remove(address, length);
        }
        if always_valid {
            // Valid in this VM for as long as it lives, so the list stays as it was.
            self.own_flags.insert(address, flags);
        } else {
            self.lists.mark_stale();
        }
        Ok(())
    }

    /// Whether this space has taken `buffer`, a handle on the first open, in.
    pub fn has_taken_in(&self, buffer: GemHandle) -> bool {
        self.books.handle_of(buffer).is_some()
    }

    /// Takes back the mapping at `address`, if there is one.
    pub fn unmap(&mut self, address: u64) -> io::Result<()> {
        let Some(unmapping) = self.books.remove(address) else {
            return Ok(());
        };
        if self.own_handles.contains(&unmapping.handle) {
            // An always-valid buffer is let go with its memory, not with its last mapping.
            self.own_flags.remove(&address);
            return memory::unmap(&self.file, unmapping.handle, unmapping.address, unmapping.length);
        }
        self.lists.mark_stale();
        let result = memory::unmap(&self.file, unmapping.handle, unmapping.address, unmapping.length);
        if unmapping.last_use {
            // The cached list holds a reference on this buffer, so closing the handle alone would
            // keep its memory until the next submission remakes the list.
            self.lists.close(&self.file, unmapping.handle);
            memory::close(&self.file, unmapping.handle);
        }
        result
    }

    /// Takes back every mapping of `buffer`, as before it is freed. Returns where they were.
    pub fn forget(&mut self, buffer: GemHandle) -> Vec<u64> {
        let addresses = self.books.addresses_of(buffer);
        for &address in &addresses {
            if let Err(error) = self.unmap(address) {
                log::warn!("GEM_VA unmap at {address:#x}: {error}");
            }
        }
        addresses
    }
}

impl ContextCalls for File {
    type Context = Context;

    fn make(&self) -> io::Result<Context> {
        Context::create(self)
    }

    fn spoiled(&self, context: &Context, error: &io::Error) -> bool {
        let flags = context.reset_flags(self).ok();
        let spoiled = reset::spoiled_by_reset(error, flags);
        if spoiled {
            let flag = |bit| flags.map_or("unknown".to_string(), |flags| (flags & bit != 0).to_string());
            log::error!(
                "amdgpu refused work after a reset ({error}). Video memory lost: {}, this space's \
                 work hung the card: {}. The space's contexts are made again, and guest queues from \
                 before the reset fail",
                flag(reset::FLAG_VRAM_LOST),
                flag(reset::FLAG_GUILTY)
            );
        }
        spoiled
    }

    fn free(&self, context: Context) {
        context.destroy(self);
    }
}

/// `error`, saying which step it came from.
fn step(doing: &str, error: io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("{doing}: {error}"))
}

/// Why a command buffer a guest placed isn't sent to the video ring.
const NOT_A_COPY: &str = "the video ring is only given the daemon's copy of a guest's commands";

/// Refuses work for the video ring unless every command buffer lies in the daemon's own video
/// buffer, where no guest mapping can be. amdgpu maps a video command buffer with the CPU, and for
/// one that is guest pages that is a fault in the host's kernel: see [`crate::video_ib`]. Every
/// submission here passes this, so no caller can send the ring a guest's buffer by mistake.
fn only_copies_for_the_video_ring(ip_type: u32, ibs: &[Ib]) -> io::Result<()> {
    if ip_type == HW_IP_VCN_ENC && !ibs.iter().all(video_ib::holds) {
        return Err(io::Error::other(NOT_A_COPY));
    }
    Ok(())
}

mod always_valid;
mod video;
mod zero;

#[cfg(test)]
mod tests;
