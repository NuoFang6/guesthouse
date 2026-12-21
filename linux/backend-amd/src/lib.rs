//! The AMD backend: the host's open amdgpu driver, and the private data AMD's Windows driver passes
//! to it.
//!
//! The host-execution side turns a guest's GPU work into real work on the host's AMD card through
//! amdgpu's DRM ioctls. It opens the render node, reads the card's facts, makes and maps buffers,
//! and submits a command buffer that completes on an eventfd.
//!
//! The guest-protocol side, in [`protocol`], is the private data in the WDDM calls the guest's
//! driver makes: it answers the adapter block, checks allocations, contexts, queues, submissions and
//! escapes the way the kernel driver would, and tiles a surface's host buffer the way the guest laid
//! it out. It is plain byte work, tested without a guest.
//!
//! Where the backend trait is shaped for NVIDIA and does not fit amdgpu, the mismatch is called out
//! at the method. The chief one is submission: amdgpu has no doorbell, only the `DRM_AMDGPU_CS`
//! call. So [`Backend::start_work`] gets a run ready, with a command buffer of the daemon's last
//! that has the card write the queue's fence, and [`Backend::ring_doorbell`] makes the call. The
//! guest's fence then moves when the card is through, as the core expects of a GPU.

// Linux only: it talks to amdgpu through ioctl. Other systems get an empty crate.
#![cfg(target_os = "linux")]

mod always_valid;
mod buffer_list;
mod card_name;
mod channel_order;
mod copy_ib;
mod device;
mod engine_time;
mod evict;
mod facts;
mod fault;
mod fence_ib;
mod gl_present;
mod guest_dma;
mod guest_reach;
mod ib_dump;
mod info;
mod ioctl;
mod lost_runs;
mod memory;
mod moves;
mod nodes;
pub mod protocol;
mod reset;
mod run_wait;
mod screen_copy;
mod sdma_copy;
mod share;
mod space_vm;
mod submission;
mod submit;
mod task_shaders;
mod traffic;
mod udmabuf;
mod video;
mod video_close;
mod video_ib;
mod video_message;
mod video_runs;
mod video_work;
mod wake;
mod watch;

pub use device::{Device, Mapping};
pub use fence_ib::{
    Stamp, Writer as FenceWriter, stamp_words, words as fence_words, writer_for as fence_writer_for,
};
pub use gl_present::VARIABLE as GL_COPY_VARIABLE;
pub use ib_dump::VARIABLE as IB_DUMP_VARIABLE;
pub use info::{
    CardDetails, DeviceInfo, EngineSet, Firmware, HW_IP_DMA, HW_IP_GFX, read_device_info, read_gpu_clock,
};
pub use ioctl::{AMD_VENDOR, amd_render_node};
pub use memory::{
    CpuAccess, DOMAIN_GTT, DOMAIN_VRAM, GemHandle, MapFlags, MemoryType, set_tiling as set_buffer_tiling,
    tiling as buffer_tiling,
};
pub use share::VARIABLE as GIVE_WAY_VARIABLE;
pub use share::{OwnEnds, RunTimes, Share};
pub use submit::{Context, Ib, Syncobj, sdma_write_ib, submit, submit_after, submit_all, wait_eventfd};
pub use udmabuf::Udmabuf;
pub use video::{VARIABLE as VIDEO_VARIABLE, switch_is_on as video_switch_is_on, video_is_on};
pub use video_close::{
    CLOSE_VARIABLE as VIDEO_CLOSE_VARIABLE, HOLD_VARIABLE as VIDEO_HOLD_FREED_VARIABLE,
    REST_VARIABLE as VIDEO_REST_VARIABLE,
};

/// The daemon's switch that makes memory one space alone uses always valid in that space, see
/// [`AmdBackend::make_always_valid`]. Off without it.
pub const ALWAYS_VALID_VARIABLE: &str = "GUESTHOUSE_AMD_ALWAYS_VALID";

// The buffer calls under harness-facing names, so a proof binary can drive the card without the
// trait. They are the same functions the trait methods use.
pub use memory::{
    adopt_userptr as adopt_buffer, close as close_buffer, create as create_buffer, export as export_buffer,
    import as import_buffer, map as map_buffer, unmap as unmap_buffer,
};

use always_valid::AlwaysValidBuffer;
use channel_order::WrittenRows;
use copy_ib::CopyIb;
use facts::facts_from;
use guesthouse_backend::{
    AdapterFacts, AllocationShape, Backend, BackendError, CardLabel, Doorbell, DriverFound, DriverSurvey,
    FilePages, FileRange, GpuClock, GpuRange, GuestBooks, HostServices, MapRequest, MemoryId, MemoryKind,
    PciCard, Refusal, RegistryName, RegistryValue, Setup, SlotCopy, SpaceId, StagingCopy, StagingStart,
    StandardSurface, Status, SurfaceShape, UnmapRequest, VendorQuery, Work, WorkStart,
};
use lost_runs::stand_in_for_lost_runs;
#[cfg(test)]
use nodes::Node;
use nodes::nodes;
use run_wait::Patience;
use screen_copy::{CopyPlan, PIXEL_BYTES};
use sdma_copy::{EngineForm, LinearCopy, TiledCopy};
use space_vm::{GuestFence, Origin, Ran, SpaceVm, own_work_failed};
use std::collections::{BTreeMap, HashMap};
use std::io;
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::time::{Duration, Instant};
#[cfg(test)]
use submission::named_dma_buffer;
use submission::submission_read;
use video_message::copy_video_commands;
use wake::{drain_wake, make_wake};

/// How this backend names the host driver's branch. There is no Windows-style branch here: the host
/// side is the Linux kernel's amdgpu.
const HOST_BRANCH: &str = "amdgpu";
/// The CPU maps whole pages.
const PAGE_BYTES: usize = 4096;

/// One buffer object the backend is holding, on its first open. Where it is mapped is in each
/// space's [`SpaceVm`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct Bo {
    pub(crate) handle: GemHandle,
    pub(crate) origin: Origin,
    pub(crate) vram_bytes: u64,
    pub(crate) exported: bool,
}

/// A GPU address space, with a VM of its own on amdgpu. The ranges and mappings are kept here too,
/// to refuse what the core shouldn't ask for before the kernel is asked.
#[derive(Debug)]
struct Space {
    ranges: Vec<GpuRange>,
    mappings: BTreeMap<u64, u64>,
    vm: SpaceVm,
}

/// See the crate documentation.
pub struct AmdBackend {
    device: Device,
    facts: AdapterFacts,
    next_id: u64,
    memory: HashMap<MemoryId, Bo>,
    spaces: HashMap<SpaceId, Space>,
    /// The opens of spaces that have gone while a run of theirs was still on the card.
    closing_vms: Vec<SpaceVm>,
    /// CPU mappings of buffers made on the card, kept while the buffer lives, for the screen copy.
    cpu_views: HashMap<GemHandle, Mapping>,
    /// The DMA engine's commands for copies of tiled surfaces, made at the first.
    copy_ib: Option<CopyIb>,
    /// A copy to the screen that outlasted the wait for it. It uses `copy_ib`, so the next run of
    /// the daemon's waits for it, and finishes it then.
    copy_on_card: Option<CopyOnCard>,
    /// How long the next run is waited for, which is less after one that hung.
    patience: Patience,
    /// Whether the guest gives way to the card's other users, see [`share`]. Off unless asked for.
    gives_way: bool,
    /// OpenGL in a window keeps the blt present and its copies, see [`gl_present`].
    gl_copies: bool,
    /// Whether memory one space alone uses is made always valid in that space's own open, see
    /// [`Self::make_always_valid`].
    always_valid: bool,
    /// The always-valid buffers, by memory id.
    always_valid_buffers: HashMap<MemoryId, AlwaysValidBuffer>,
    /// When the guest's runs ended on each engine, over all its spaces, for giving way.
    own_ends: share::OwnEnds,
    /// When runs were last judged for giving way.
    judged_at: Option<Instant>,
    /// Runs the core has had prepared and not yet let go, by the doorbell that sends each.
    prepared: HashMap<u64, PreparedRun>,
    /// Video runs the core has had prepared and not yet let go, by the doorbell that sends each.
    prepared_video: HashMap<u64, PreparedVideo>,
    /// The guest processes' contexts on the video node.
    video_contexts: video::Contexts,
    /// An eventfd every video run's sync object posts to when the run retires, made when the guest
    /// is offered video. The daemon sleeps on it, so a video run's fence is written as soon as the
    /// run has retired, rather than at the next poll.
    video_wake: Option<OwnedFd>,
    /// When the runs on the card were last looked at.
    looked_at_runs: Option<Instant>,
    /// Spaces whose own runs hung since the core last asked: see [`Backend::take_fault`].
    lost_runs: lost_runs::Blame,
    /// Makes dma-bufs of guest memory, where this user may.
    udmabuf: Udmabuf,
    /// The file and its ranges behind each buffer on the first open that every space maps, such as
    /// the fence pages. A dma-buf brings its reservation along, and amdgpu has each submission wait
    /// for other spaces' work on every buffer it lists, so each space gets a dma-buf of its own.
    pages_for_each_space: HashMap<GemHandle, (OwnedFd, Vec<FileRange>)>,
    /// Copies of the last command buffers, when the daemon was asked for them.
    ib_dump: Option<ib_dump::Keeper>,
    /// The copy of the video commands being run, kept for its room. See [`video_ib`].
    video_commands: video_ib::Copied,
    /// The books of the guest's video sessions, when it is offered the card's video engine.
    video: Option<video::Sessions>,
    /// What is kept of the firmware's encode sessions, when the daemon was asked to close them or
    /// to rest the engine between them. See [`video_close`].
    video_close: Option<video_close::Watch>,
    /// How long freed GPU addresses rest before they are handed out again, if that was asked for.
    /// See [`video_close`].
    hold_freed: Option<Duration>,
    /// Where each space's last encode session had its context buffer, for the log.
    video_starts: video_close::Starts,
    /// Video memory moved off the card while paused, to restore on resume.
    evicted: evict::EvictedBuffers,
}

/// A run ready to send: its command buffers, the fence writer in `slot` last.
#[derive(Debug)]
struct PreparedRun {
    space: SpaceId,
    ip_type: u32,
    ibs: Vec<Ib>,
    /// Buffers of the same work for the compute engine, run alongside: a task shader's dispatch.
    compute: Vec<Ib>,
    slot: usize,
    fence: GuestFence,
}

/// A video run, copied into its place in its space's video buffer and waiting for its doorbell.
/// The video ring writes no fence of the guest's, so the host writes `fence` when the kernel says
/// the run has retired: see [`video_runs`].
#[derive(Debug)]
struct PreparedVideo {
    space: SpaceId,
    slot: usize,
    runs: Vec<Ib>,
    fence: GuestFence,
    /// What its commands say of their session, if they name one.
    seen: Option<video_close::Seen>,
    /// Whether the log has said it rests, as it is rung again and again meanwhile.
    rest_said: bool,
}

/// The bytes of a fence the card writes.
const FENCE_BYTES: u64 = size_of::<u64>() as u64;

/// Sends a prepared run, if its command buffers are still mapped.
fn send(vm: &mut SpaceVm, run: &PreparedRun) -> io::Result<()> {
    let (_, guests) = run.ibs.split_last().expect("the fence writer is always there");
    if let Some(ib) = vm.first_unmapped(guests) {
        return Err(io::Error::other(format!(
            "{:#x} for {:#x} bytes is no longer mapped",
            ib.address, ib.bytes
        )));
    }
    if let Some(ib) = vm.first_unmapped(&run.compute) {
        return Err(io::Error::other(format!(
            "{:#x} for {:#x} bytes is no longer mapped",
            ib.address, ib.bytes
        )));
    }
    vm.send(run.ip_type, &run.ibs, &run.compute, run.slot, run.fence)
}

/// How often runs on the card are looked at for ones the kernel ended early.
const LOOK_AT_RUNS_EVERY: Duration = Duration::from_millis(50);
/// What a copy by the DMA engine fails with on a card whose packets aren't written here.
const DMA_NOT_WRITTEN: &str = "the DMA copy is written for GFX10 to GFX12";

impl std::fmt::Debug for AmdBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AmdBackend").field("facts", &self.facts).finish_non_exhaustive()
    }
}

impl AmdBackend {
    /// Opens the card directly, for the standalone harness. `open` is the trait's door; this is the
    /// same work without a survey.
    pub fn open_card(address: Option<&str>) -> Result<Self, Refusal> {
        let device =
            Device::open(address).map_err(|error| Refusal(format!("opening the AMD card: {error}")))?;
        let facts = facts_from(device.info());
        Ok(Self {
            device,
            facts,
            next_id: 1,
            memory: HashMap::new(),
            spaces: HashMap::new(),
            closing_vms: Vec::new(),
            cpu_views: HashMap::new(),
            copy_ib: None,
            copy_on_card: None,
            patience: Patience::RUN,
            gives_way: false,
            gl_copies: false,
            always_valid: false,
            always_valid_buffers: HashMap::new(),
            own_ends: share::OwnEnds::default(),
            judged_at: None,
            prepared: HashMap::new(),
            looked_at_runs: None,
            lost_runs: lost_runs::Blame::default(),
            udmabuf: Udmabuf::open(),
            pages_for_each_space: HashMap::new(),
            ib_dump: None,
            video_commands: video_ib::Copied::default(),
            prepared_video: HashMap::new(),
            video_contexts: video::Contexts::default(),
            video_wake: None,
            video: None,
            video_close: None,
            hold_freed: None,
            video_starts: video_close::Starts::default(),
            evicted: evict::EvictedBuffers::default(),
        })
    }

    /// Copies the guest's graphics and compute command buffers as they are sent, and writes them to
    /// `folder` now and then and when a run hangs. `started` is when the log's clock started.
    pub fn keep_command_buffers(&mut self, folder: &std::path::Path, started: Instant) {
        let info = self.device.info();
        let (major, minor) = info.details.gfx_version;
        let card = format!(
            "card device={:#06x} revision={:#04x} family={:#x} external_revision={:#x} gfx={major}.{minor}",
            info.device_id, info.pci_revision, info.family, info.details.external_revision
        );
        self.ib_dump = Some(ib_dump::Keeper::new(folder, started, card));
    }

    /// Has the guest give way to the card's other users, see [`share`]. The daemon calls this when
    /// it was started with [`GIVE_WAY_VARIABLE`] on. Off by default since 0.7.7: as built in 0.7.6,
    /// a guest alone on the card took its own other processes, and the card waking from idle, for
    /// others, and kept giving way to itself (#327).
    pub fn give_way(&mut self) {
        log::info!("{GIVE_WAY_VARIABLE} is on: the guest gives way when it sees others waiting for the card");
        self.gives_way = true;
        for space in self.spaces.values_mut() {
            space.vm.keep_finished();
        }
    }

    /// Keeps OpenGL in a window on the blt present, which the guest copies twice, see
    /// [`gl_present`]. The daemon calls this when it was started with [`GL_COPY_VARIABLE`] on.
    pub fn keep_gl_copies(&mut self) {
        log::info!("{GL_COPY_VARIABLE} is on: OpenGL in a window is copied, not presented through DXGI");
        self.gl_copies = true;
    }

    /// Offers the guest the card's video engine, where it can be: see [`video`]. The daemon calls
    /// this when it was started with [`VIDEO_VARIABLE`] on, before the guest is told anything about
    /// the card. On a card it can't be offered on, a warning says why, and the guest is told what
    /// it is told without the switch. Returns whether it is offered.
    pub fn offer_video(&mut self) -> bool {
        let most = match video::most_throughput(self.device.info()) {
            Ok(most) => most,
            Err(why) => {
                log::warn!("{VIDEO_VARIABLE} is on, but {why}, so the guest is offered no video");
                return false;
            }
        };
        self.device.offer_video();
        self.facts.node_count = self.device.info().engines.count();
        self.facts.engines.video = true;
        self.video = Some(video::Sessions::new(most));
        self.video_wake = make_wake()
            .inspect_err(|error| log::debug!("no eventfd for video runs ({error}), so they are polled"))
            .ok();
        log::info!(
            "the guest is offered the card's video engine ({VIDEO_VARIABLE}=0 turns it off). Video work \
             the engine doesn't take can have amdgpu reset it, and a reset reaches every program on this \
             host that is using the engine"
        );
        true
    }

    /// Has the daemon close the encode sessions a guest leaves open in the firmware, and rest the
    /// video engine before a new one for the milliseconds `rest` says: see [`video_close`]. The
    /// daemon calls this after [`Self::offer_video`], with whether it was started with
    /// [`VIDEO_CLOSE_VARIABLE`] on and the value of [`VIDEO_REST_VARIABLE`]. Neither does anything
    /// for a guest that isn't offered video.
    pub fn close_and_rest_video(&mut self, closes: bool, rest: Option<&str>) {
        if self.video.is_none() {
            if closes || rest.is_some() {
                log::warn!(
                    "{VIDEO_CLOSE_VARIABLE} and {VIDEO_REST_VARIABLE} do nothing for a guest that isn't \
                     offered video"
                );
            }
            return;
        }
        let rest = video_close::rest_from(rest);
        if closes {
            log::warn!(
                "{VIDEO_CLOSE_VARIABLE} is on, which is an experiment: an encode session the guest leaves \
                 open is closed on the card when the guest says it is over, or when its queue goes"
            );
        }
        if let Some(rest) = rest {
            log::warn!(
                "{VIDEO_REST_VARIABLE} is set, which is an experiment: the video engine rests {rest:?} \
                 before a new session's first work, and nothing else of the guest's is served meanwhile"
            );
        }
        self.video_close = video_close::Watch::new(closes, rest);
    }

    /// Whether the guest's node `node` is the one with the card's video ring behind it.
    fn is_video_node(&self, node: u32) -> bool {
        let nodes = nodes(&self.device.info().engines);
        nodes.get(node as usize).is_some_and(|node| node.ip_type == info::HW_IP_VCN_ENC)
    }

    /// Has freed GPU addresses rest for the milliseconds `hold` says before they are handed out
    /// again: see [`video_close`]. The daemon calls this after [`Self::offer_video`] with the value
    /// of [`VIDEO_HOLD_FREED_VARIABLE`], before the session starts. It does nothing for a guest that
    /// isn't offered video.
    pub fn hold_freed_addresses(&mut self, hold: Option<&str>) {
        if self.video.is_none() {
            if hold.is_some() {
                log::warn!("{VIDEO_HOLD_FREED_VARIABLE} does nothing for a guest that isn't offered video");
            }
            return;
        }
        self.hold_freed = video_close::hold_from(hold);
        if let Some(hold) = self.hold_freed {
            log::warn!(
                "{VIDEO_HOLD_FREED_VARIABLE} is set, which is an experiment: a GPU address range the daemon \
                 chose rests {hold:?} after its mapping goes before it is handed out again"
            );
        }
    }

    /// Copies a run's command buffers, if that was asked for.
    fn note_run(&mut self, work: &Work<'_>, engine: u32, listed: &[Ib]) {
        if self.ib_dump.is_none() || !matches!(engine, HW_IP_GFX | info::HW_IP_COMPUTE) {
            return;
        }
        let facts =
            ib_dump::RunFacts { queue: work.queue, space: work.space.0, engine, fence: work.fence_value };
        let mut keeper = self.ib_dump.take().expect("just checked");
        let mut read = |ib: &Ib| {
            let at = self.cpu_address(work.space, ib.address, u64::from(ib.bytes)).ok()?;
            let mut bytes = vec![0u8; ib.bytes as usize];
            // SAFETY: `cpu_address` gave an address good for the buffer's bytes. The guest can write
            // them meanwhile, which a copy takes as it finds them.
            unsafe { std::ptr::copy_nonoverlapping(at, bytes.as_mut_ptr(), bytes.len()) };
            Some(bytes)
        };
        keeper.note_run(facts, listed, Instant::now(), &mut read);
        self.ib_dump = Some(keeper);
    }

    /// The full device readings, richer than [`AdapterFacts`], for the harness and the report.
    pub fn device_info(&self) -> &DeviceInfo {
        self.device.info()
    }

    pub fn device(&self) -> &Device {
        &self.device
    }

    /// Copies a frame with the CPU. The core starts a copy once the queue that drew the frame has
    /// reached its fence, so the work has retired.
    fn copy_with_cpu(&mut self, copy: &StagingCopy) -> Result<(), String> {
        let plan = CopyPlan::of(copy).ok_or("a tiled surface, or a rectangle past a surface")?;
        let source = self.cpu_address(copy.own_space, copy.source_address, plan.source_end())?;
        let target = self.cpu_address(copy.own_space, copy.target_address, plan.target_end())?;
        // SAFETY: each address is good for the bytes asked of `cpu_address`, which are the plan's
        // ends. The two may be one allocation, which `run` takes.
        unsafe { plan.run(source, target) };
        Ok(())
    }

    /// Copies a tiled frame with the DMA engine, which reads tiles as the CPU can't, and waits for it.
    fn copy_with_dma(&mut self, space: SpaceId, plan: &TiledCopy) -> Result<(), String> {
        if self.dma_form().is_none() {
            return Err(DMA_NOT_WRITTEN.into());
        }
        self.run_dma(space, &tiled_reaches(plan), &plan.commands())
    }

    /// Copies a tiled frame with the DMA engine once the guest's runs behind `after` are done, which
    /// the card waits for, and waits for it at most `wait`. `Ok(false)` if it is still on the card
    /// then: it lands late, and the next run of the daemon's waits for it first. `None` if nothing
    /// was sent, as when a run to wait for can't be taken in.
    fn copy_with_dma_after(
        &mut self,
        copy: &StagingCopy,
        plan: &TiledCopy,
        after: &[OwnedFd],
        wait: Duration,
    ) -> Option<Result<bool, String>> {
        self.dma_form()?;
        let space = copy.own_space;
        let ib = self.copy_commands(space, &tiled_reaches(plan), &plan.commands()).ok()?;
        let space_vm = &mut self.spaces.get_mut(&space)?.vm;
        let signal = match space_vm.send_after(HW_IP_DMA, &[ib], after) {
            Ok(space_vm::Sent::OnCard(signal)) => signal,
            Ok(space_vm::Sent::Refused) => return None,
            Ok(space_vm::Sent::Stopped(fault)) => return Some(Err(own_work_failed(Ran::Stopped(fault)))),
            Err(error) => {
                screen_copy::handover_failed(&error);
                return None;
            }
        };
        let retired =
            space_vm.arm(&signal).and_then(|event| submit::wait_eventfd(&event, whole_millis(wait)));
        match retired {
            Ok(true) => Some(match space_vm.end_own(signal, true) {
                Ran::Retired => Ok(true),
                ran => Err(own_work_failed(ran)),
            }),
            Ok(false) => {
                self.copy_on_card = Some(CopyOnCard { space, signal, copy: *copy });
                Some(Ok(false))
            }
            Err(error) => {
                self.copy_on_card = Some(CopyOnCard { space, signal, copy: *copy });
                Some(Err(error.to_string()))
            }
        }
    }

    /// Waits for a copy that [`Self::copy_with_dma_after`] left on the card, as the next run of the
    /// daemon's may write the same commands' buffer.
    fn finish_copy_on_card(&mut self) {
        let Some(CopyOnCard { space, signal, copy }) = self.copy_on_card.take() else { return };
        let Some(space_vm) = self.spaces.get_mut(&space).map(|space| &mut space.vm) else { return };
        let waited =
            space_vm.arm(&signal).and_then(|event| run_wait::wait_for_run(&event, self.patience, HW_IP_DMA));
        let retired = matches!(waited, Ok(run_wait::Waited::Retired { .. }));
        let ran = space_vm.end_own(signal, retired);
        self.note_how_it_ran(&Ok(ran));
        match ran {
            Ran::Retired => self.after_copy(&copy),
            ran => log::warn!("a late copy to the screen: {}", own_work_failed(ran)),
        }
    }

    /// The form of the DMA engine's packets this card takes, or `None` for a card they aren't
    /// written for here.
    fn dma_form(&self) -> Option<EngineForm> {
        EngineForm::of(self.device.info().details.gfx_version)
    }

    /// Runs a plain copy on the DMA engine, and waits for it.
    pub(crate) fn run_linear_dma(&mut self, space: SpaceId, copy: &LinearCopy) -> Result<(), String> {
        let form = self.dma_form().ok_or(DMA_NOT_WRITTEN)?;
        let reaches = [(copy.source_address, copy.bytes), (copy.target_address, copy.bytes)];
        self.run_dma(space, &reaches, &copy.commands(form))
    }

    /// Runs commands on the DMA engine in the daemon's space, and waits for them. `reaches` are the
    /// ranges they touch, each of which must be mapped there.
    pub(crate) fn run_dma(
        &mut self,
        space: SpaceId,
        reaches: &[(u64, u64)],
        commands: &[u32],
    ) -> Result<(), String> {
        let ib = self.copy_commands(space, reaches, commands)?;
        let space_vm = &mut self.spaces.get_mut(&space).ok_or("no such space")?.vm;
        let ran = space_vm.run(HW_IP_DMA, None, &[ib], self.patience);
        self.note_how_it_ran(&ran);
        match ran {
            Ok(Ran::Retired) => Ok(()),
            Ok(ran) => Err(own_work_failed(ran)),
            Err(error) => Err(error.to_string()),
        }
    }

    /// Writes commands for the DMA engine into the daemon's buffer for them, mapped in `space`, once
    /// a copy left on the card is done with it. `reaches` are the ranges they touch, each of which
    /// must be mapped there.
    fn copy_commands(
        &mut self,
        space: SpaceId,
        reaches: &[(u64, u64)],
        commands: &[u32],
    ) -> Result<Ib, String> {
        self.finish_copy_on_card();
        let alignment = self.device.info().va_alignment;
        if self.copy_ib.is_none() {
            let made = CopyIb::make(&self.device, alignment)
                .map_err(|error| format!("its commands' buffer: {error}"))?;
            self.copy_ib = Some(made);
        }
        let ib = self.copy_ib.as_mut().expect("made above");
        let Some(space_vm) = self.spaces.get_mut(&space).map(|space| &mut space.vm) else {
            return Err("no such space".into());
        };
        if !reaches.iter().all(|&(address, bytes)| space_vm.holds(address, bytes)) {
            return Err("a surface isn't mapped in the daemon's space".into());
        }
        if !ib.mapped_in.contains(&space) {
            let flags = MapFlags {
                readable: true,
                writable: false,
                executable: true,
                memory_type: MemoryType::Uncached,
            };
            space_vm
                .map(&self.device, ib.handle(), Origin::Made, None, copy_ib::ADDRESS, 0, ib.size(), flags)
                .map_err(|error| format!("mapping its commands: {error}"))?;
            ib.mapped_in.insert(space);
        }
        let bytes = ib.write(commands).map_err(|error| error.to_string())?;
        Ok(Ib { address: copy_ib::ADDRESS, bytes })
    }

    /// What the core is told of work that was waited for, by how it ran.
    fn waited_for(&mut self, work: &Work<'_>, ip_type: u32, ran: io::Result<Ran>) -> WorkStart {
        self.note_how_it_ran(&ran);
        match ran {
            Ok(Ran::Retired) => WorkStart::Ran,
            // Nothing ran, so the guest's submission waits and comes again, and the guest never
            // hears of it.
            Ok(Ran::Refused) => WorkStart::Busy,
            Ok(Ran::Hung) => {
                log::error!("work on engine family {ip_type} never finished, and the kernel didn't reset it");
                WorkStart::QueueFailed
            }
            // The guest's driver hears its queue failed, as it would after a fault on its own card.
            Ok(Ran::Faulted(fault)) => {
                log::error!(
                    "work in space {:?} reached {:#x} on the card, where nothing is mapped (fault status \
                     {:#x}). No more work from that space is run, on engine family {ip_type} or any other",
                    work.space,
                    fault.address,
                    fault.status
                );
                WorkStart::QueueFailed
            }
            // amdgpu still holds the space's last fault, which is an earlier run's: this work was
            // never sent, and logging it as a new fault would put that address on it.
            Ok(Ran::Stopped(fault)) => {
                log::warn!(
                    "work on engine family {ip_type} not run: work in space {:?} reached {:#x} earlier \
                     (fault status {:#x}), so nothing more from it is sent",
                    work.space,
                    fault.address,
                    fault.status
                );
                WorkStart::QueueFailed
            }
            Err(error) => {
                log::warn!("work on engine family {ip_type} not run: {error}");
                WorkStart::QueueFailed
            }
        }
    }

    /// Keeps the patience for the next run in step with how this one ended.
    fn note_how_it_ran(&mut self, ran: &io::Result<Ran>) {
        match ran {
            Ok(Ran::Retired) => self.patience = Patience::RUN,
            Ok(Ran::Hung) => self.patience = Patience::AFTER_A_HANG,
            Ok(Ran::Refused | Ran::Faulted(_) | Ran::Stopped(_)) | Err(_) => {}
        }
    }

    /// Copies a frame into a viewer's slot. The guest's surface is in video memory, which the CPU
    /// reads slowly, so a run of rows goes by the DMA engine, and anything else the way the screen's
    /// copies go.
    fn copy_to_slot(&mut self, staging: &StagingCopy) -> Result<(), String> {
        let linear = CopyPlan::of(staging)
            .and_then(|plan| LinearCopy::of(&plan, staging.source_address, staging.target_address));
        let Some(linear) = linear else { return self.copy_staging(staging) };
        self.run_linear_dma(staging.own_space, &linear)
    }

    /// Puts right what a finished copy wrote to a target whose red and blue lie the other way round.
    fn after_copy(&mut self, copy: &StagingCopy) {
        if channel_order::differs(&copy.source, &copy.target) {
            // The picture is there either way, so a target the CPU can't reach isn't a failed copy.
            if let Err(reason) = self.swap_red_and_blue(copy) {
                log::warn!("a copy's red and blue were left changed over: {reason}");
            }
        }
    }

    /// Changes red and blue over in what a copy wrote. The copy has finished, as each is waited for.
    fn swap_red_and_blue(&mut self, copy: &StagingCopy) -> Result<(), String> {
        let rows = WrittenRows::of(copy).ok_or("a tiled target")?;
        let target = self.cpu_address(copy.own_space, copy.target_address, rows.end())?;
        // SAFETY: `cpu_address` gave an address good for the rows' end.
        unsafe { rows.swap_red_and_blue(target) };
        Ok(())
    }

    /// Where the CPU reaches `bytes` bytes at a GPU address of a space.
    fn cpu_address(&mut self, space: SpaceId, address: u64, bytes: u64) -> Result<*mut u8, String> {
        let vm = &self.spaces.get(&space).ok_or("no such space")?.vm;
        let (buffer, offset) = vm.locate(address).ok_or_else(|| format!("nothing mapped at {address:#x}"))?;
        let (id, bo) = self
            .memory
            .iter()
            .find(|(_, bo)| bo.handle == buffer)
            .map(|(id, bo)| (*id, *bo))
            .ok_or("the buffer has gone")?;
        // The CPU can't reach an always-valid buffer, so it is made plain first, at the same
        // addresses.
        if bo.origin == Origin::AlwaysValid {
            self.make_plain(id, "read by the CPU")?;
        }
        let bo = self.memory.get(&id).copied().ok_or("the buffer has gone")?;
        self.cpu_reach(bo.handle, bo.origin, offset, bytes)
    }

    /// Where the CPU reaches `bytes` bytes at `offset` into a buffer, mapping it on first use.
    fn cpu_reach(
        &mut self,
        buffer: GemHandle,
        origin: Origin,
        offset: u64,
        bytes: u64,
    ) -> Result<*mut u8, String> {
        let end = offset.checked_add(bytes).ok_or("too long")?;
        if origin == Origin::AlwaysValid {
            return Err("an always-valid buffer isn't reached by the CPU".into());
        }
        if let Origin::HostPages { address: host, size, .. } = origin {
            if end > size {
                return Err(format!("{bytes:#x} bytes at {offset:#x} run past the pages"));
            }
            return Ok((host + offset) as *mut u8);
        }
        let length = usize::try_from(end).map_err(|_| "too long")?.next_multiple_of(PAGE_BYTES);
        if self.cpu_views.get(&buffer).is_none_or(|view| view.size() < length) {
            let view = self
                .device
                .map_cpu(buffer, length)
                .map_err(|error| format!("mapping {buffer:?}: {error}"))?;
            self.cpu_views.insert(buffer, view);
        }
        // SAFETY: the view covers `length` bytes, which is past `offset`.
        Ok(unsafe { self.cpu_views[&buffer].as_ptr().add(offset as usize) })
    }

    /// A buffer on the first open that is these pages of a file, when the kernel makes a dma-buf of
    /// them and amdgpu takes it in.
    fn file_pages_buffer(&mut self, size: u64, pages: &FilePages<'_>) -> Option<GemHandle> {
        if pages.size() != size {
            return None;
        }
        let shared = self.udmabuf.wrap(pages)?;
        memory::import(&self.device, &shared)
            .inspect_err(|error| log::debug!("amdgpu did not take in a dma-buf of guest memory: {error}"))
            .ok()
    }

    fn new_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }
}

/// A copy to the screen left on the card when the wait for it ended.
#[derive(Debug)]
struct CopyOnCard {
    space: SpaceId,
    signal: submit::Syncobj,
    /// What it copies, for what has to follow it once it's done.
    copy: StagingCopy,
}

/// The ranges a DMA copy of a tiled frame touches: a pixel of the tiled surface, as the engine takes
/// any start inside it, and the rows it writes of the linear one.
fn tiled_reaches(plan: &TiledCopy) -> [(u64, u64); 2] {
    let target_start =
        (u64::from(plan.to.1) * u64::from(plan.linear_pitch) + u64::from(plan.to.0)) * PIXEL_BYTES;
    let target_bytes =
        (u64::from(plan.height - 1) * u64::from(plan.linear_pitch) + u64::from(plan.width)) * PIXEL_BYTES;
    [(plan.tiled_address, PIXEL_BYTES), (plan.linear_address + target_start, target_bytes)]
}

/// A wait in whole milliseconds, rounded up, as `poll` takes it.
fn whole_millis(wait: Duration) -> i32 {
    i32::try_from(wait.as_micros().div_ceil(1000)).unwrap_or(i32::MAX)
}

/// Writes the fence of each retired video run that has one, unless the fence is already past it, as
/// when the core gave up waiting for the run and wrote it itself.
fn write_retired_video_fences(host: &mut dyn HostServices, retired: &[video_runs::Retired]) {
    for run in retired {
        traffic::video_retired(run.queue, run.fence.map(|fence| fence.value), run.took);
        let Some(fence) = run.fence else { continue };
        if host.fence_value(fence.address).is_ok_and(|reached| reached >= fence.value) {
            continue;
        }
        if let Err(error) = host.write_u64(fence.address, fence.value) {
            log::warn!("writing the fence of queue {:#x} for a video run: {error}", fence.queue);
        }
    }
}

/// Whether every range lies inside the card's usable addresses, `start..end`.
fn ranges_fit(ranges: &[GpuRange], start: u64, end: u64) -> bool {
    ranges.iter().all(|range| range.start >= start && range.end <= end && range.start <= range.end)
}

/// How often finished runs are judged for giving way at most, as it looks at every space's runs.
const JUDGE_EVERY: Duration = Duration::from_millis(1);

/// Judges every space's finished runs for giving way, against the guest's own work in all its
/// spaces: see [`share`]. A run that another space sent before this one's started is ended on the
/// card by then, so it is noted from the card's times, retired or not, before anything is judged.
fn settle_shares(spaces: &mut HashMap<SpaceId, Space>, own: &mut share::OwnEnds) {
    let mut finished = Vec::new();
    for (&id, space) in spaces.iter_mut() {
        finished.extend(space.vm.take_finished().into_iter().map(|run| (id, run)));
    }
    if finished.is_empty() {
        return;
    }
    for space in spaces.values() {
        for (ip_type, ended) in space.vm.ends_on_card() {
            own.noted(ip_type, ended);
        }
    }
    for (_, run) in &finished {
        own.noted(run.ip_type, run.times.ended);
    }
    finished.sort_by_key(|(_, run)| run.times.started);
    for (id, run) in finished {
        let own_end = own.last_by(run.ip_type, run.times.started);
        if let Some(space) = spaces.get_mut(&id) {
            space.vm.judge(run, own_end);
        }
    }
}

/// Answers an escape where it lies, and logs how. Every escape has an `amd escape` line at debug,
/// which says the same and more of the ones that get no line of their own here. `video` is the
/// books of the guest's video sessions, if it is offered video, which answer a session's escapes.
fn answer_escape(process: u32, data: &mut [u8], video: Option<&mut video::Sessions>) {
    // The answer is written into the buffer the escape came in, so the log takes its copy first.
    let asked = traffic::escape_asked(process, data);
    let answered = match video {
        Some(video) => {
            protocol::escape::answer_with(data, |code, payload| video.answer(process, code, payload))
        }
        None => protocol::escape::answer(data),
    };
    match &answered {
        Ok(answered) if !answered.done && answered.code.needed_by_the_guest() => log::warn!(
            "escape from {process}: service {} subfunction {:#x}, not shaped as the guest's driver \
             sends it, answered as failed; the guest can't go on without it",
            answered.code.service,
            answered.code.subfunction
        ),
        Ok(_) => {}
        Err(refused) => log::info!(
            "an escape from {process} is {} ({} bytes, starting {})",
            refused.0,
            data.len(),
            protocol::bytes::first_dwords(data, 4)
        ),
    }
    traffic::escape_answered(process, asked, &answered);
}

/// The answer to an adapter query this backend owns, appended to `out`, or `None` for one it leaves
/// to the core.
fn own_answer(info: &DeviceInfo, query: &VendorQuery<'_>, out: &mut Vec<u8>) -> Option<Status> {
    if query.kind == guesthouse_backend::guest_text::QUERY_USER_DRIVER_NAME {
        protocol::guest_driver::write_name(query, out);
        return Some(Status::SUCCESS);
    }
    if query.kind == protocol::api_drivers::QUERY_OPENGL {
        protocol::api_drivers::write_opengl_info(query, out);
        return Some(Status::SUCCESS);
    }
    if let Some(status) = protocol::adapter_registry::answer(query, out) {
        return Some(status);
    }
    if let Some(status) = protocol::wddm_caps::answer(query, out) {
        return Some(status);
    }
    if let Some(status) = protocol::gpu_mmu_caps::answer(query, out) {
        return Some(status);
    }
    if let Some(status) = protocol::node_metadata::answer(query, &info.engines, out) {
        return Some(status);
    }
    protocol::adapter_info::answer(query, info, out)
}

/// Answers an adapter query as [`own_answer`] does, and logs that it was asked.
fn answer_query(info: &DeviceInfo, query: &VendorQuery<'_>, out: &mut Vec<u8>) -> Option<Status> {
    let answer = own_answer(info, query, out);
    traffic::query(query, answer);
    answer
}

/// The registry value this backend has under a name, logged when it has one. A name it has no value
/// for is the core's to log.
/// `gl_dxgi` says OpenGL in a window is presented through DXGI, see [`gl_present`].
fn registry_answer(
    name: &RegistryName,
    card_name: &str,
    asked_type: u32,
    gl_dxgi: bool,
) -> Option<RegistryValue> {
    let gl_value = match name {
        RegistryName::Value(name) if gl_dxgi => gl_present::registry_value(name, asked_type),
        _ => None,
    };
    let value = gl_value.or_else(|| protocol::guest_driver::registry(name, card_name));
    if let Some(value) = &value {
        traffic::registry(name, value);
    }
    value
}

/// Whether the kernel driver would take a new context's private data, and logs what it holds.
fn context_taken(process: u32, node: u32, private: &[u8]) -> bool {
    let checked = protocol::context::check(private);
    if let Err(refused) = &checked {
        log::info!("refused a context on node {node}: {}", refused.0);
    }
    traffic::context(process, node, private, &checked);
    checked.is_ok()
}

/// Checks a new hardware queue's private data, which nothing is written back into, and logs it.
fn queue_checked(queue: u32, serial: u32, private: &[u8]) -> Result<(), BackendError> {
    let checked = protocol::hw_queue::check(private);
    traffic::queue(queue, serial, private, checked);
    checked.map_err(|refused| BackendError::new(refused.0))
}

mod backend_impl;

impl Drop for AmdBackend {
    fn drop(&mut self) {
        self.evicted.destroy(&self.device);
    }
}

#[cfg(test)]
mod tests;
