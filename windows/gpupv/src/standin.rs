//! A stand-in for Windows' graphics kernel and a card, for tests and for trying the way there without a card.
//!
//! It keeps the same objects by handles of its own, shares them between processes, and runs what is submitted
//! by doing nothing for it. It's stricter than Windows: whatever should have been stopped before it got here
//! goes on a list ([`Standin::wrong`]), which has to be empty at the end of a test.

#[cfg(any(test, feature = "testing"))]
pub mod drawn;
mod memory;
mod pages;
mod work;

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ffi::c_void;
use std::sync::{Arc, Condvar, Mutex, Weak};

use guesthouse_messages::Status;
use guesthouse_messages::registry::{RegistryName, RegistryQuery};
use guesthouse_surface_data_core::amd::adapter as amd_adapter;
use guesthouse_surface_data_core::amd::bytes::{index_xor_sum, put_dword};
use windows_sys::Wdk::Graphics::Direct3D as d3d;
use windows_sys::Win32::Foundation::NTSTATUS;

use crate::kernel::{Call, Graphics, ShareObjects};
use crate::objects::lock;
use crate::{Place, Vendor};
use memory::{Allocation, Resource};
use pages::FencePlaces;
use work::{CpuWait, Step, SyncObject};

/// Like Windows' own, these leave gaps, and are far from zero.
/// Memory of its own, and how much of the PC's it may use.
pub const MEMORY: (u64, u64) = (1 << 30, 1 << 32);
/// What it says that any process has of the two.
pub const USED: [u64; 2] = [3 << 20, 1 << 20];
const FIRST_HANDLE: u32 = 0x4000_0000;
const HANDLE_STEP: u32 = 0x40;
pub const ENGINES: u32 = 3;
/// What NVIDIA's say of who schedules their work. Made up, but not zero.
pub const ENGINES_FLAGS: u32 = 0x21;
const PENDING: Status = Status(0x103);
/// A renderer in software and a virtual display that says it's the card, before the card.
const NO_CARDS: u32 = 2;
/// Where the card is.
pub const PLACE: Place = Place { bus: 3, device: 0, function: 0 };
/// Asked for a card here, it doesn't say where its card is.
pub const PLACELESS: Place = Place { bus: 0xFF, device: 0x1F, function: 6 };
/// Asked for a card here, it never says where its card is, as a driver that hangs.
pub const SILENT: Place = Place { bus: 0xFF, device: 0x1F, function: 7 };
const FIRST_LUID: u32 = 0x1000;
/// What it says that it is.
pub const CARDS_NAME: &str = "Stand-in for a graphics card";
/// Where it says that its driver is. Nothing is there.
const DRIVERS_FOLDER: &str = r"C:\Windows\System32\DriverStore\FileRepository\standin.inf_amd64_gpupv";
/// Its files for 32-bit programs, for Direct3D 9, 10, 11 and 12, and the one for OpenGL with its version and flags.
pub const FOR_32_BITS: [&str; 4] = ["nine-32.dll", "ten-32.dll", "eleven-32.dll", "twelve-32.dll"];
pub const OPENGL_32: (&str, u8, u8) = ("gl-32.dll", 7, 3);
/// Its driver's version, 32.0.0.1, with the lower half first.
const DRIVERS_VERSION: [u32; 2] = [1, 32 << 16];
/// What it says of screens, as a card that shows a window's picture as it is. None of these numbers is one that a
/// guest gets.
pub const OF_A_SCREEN: [(i32, &[u32]); 6] = [
    (d3d::KMTQAITYPE_FLIPQUEUEINFO, &[3, 7, 1]),
    (d3d::KMTQAITYPE_WDDM_1_2_CAPS, &[0x1F4, 0x12C, 0x3FF]),
    (d3d::KMTQAITYPE_DIRECTFLIP_SUPPORT, &[1]),
    (d3d::KMTQAITYPE_WDDM_1_3_CAPS, &[0x3B]),
    (d3d::KMTQAITYPE_WDDM_1_2_CAPS_RENDER, &[0x1F4, 0x12C, 0x3FE]),
    (d3d::KMTQAITYPE_WDDM_1_3_CAPS_RENDER, &[0x3A]),
];
/// What tells this card from every other.
const UNIQUE_NAME: &str = "{5AD00000-0000-4000-8000-000000000001}";
/// A guest that gives a device up for this reason is one whose work hung the card, in tests.
pub const ITS_WORK_HANGS: u32 = 0x5AD_0001;

/// A piece of work that was submitted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Submitted {
    pub queue: u32,
    pub commands: u64,
    pub length: u32,
    pub private_data: Vec<u8>,
}

enum Object {
    /// Which of the cards.
    Adapter(usize),
    Device,
    Context {
        device: u32,
    },
    HardwareQueue {
        context: u32,
        device: u32,
        fence: u32,
        gap: Vec<usize>,
    },
    PagingQueue {
        device: u32,
        fence: u32,
        raised: u64,
    },
    Sync(Arc<SyncObject>),
    Allocation(Allocation),
    Resource(Resource),
}

impl Object {
    fn device(&self) -> Option<u32> {
        match self {
            Self::Adapter(_) | Self::Device => None,
            Self::Context { device }
            | Self::HardwareQueue { device, .. }
            | Self::PagingQueue { device, .. } => Some(*device),
            Self::Sync(object) => Some(object.device),
            Self::Allocation(allocation) => Some(allocation.device),
            Self::Resource(resource) => Some(resource.device),
        }
    }

    fn name(&self) -> &'static str {
        match self {
            Self::Adapter(_) => "adapter",
            Self::Device => "device",
            Self::Context { .. } => "context",
            Self::HardwareQueue { .. } => "hardware queue",
            Self::PagingQueue { .. } => "paging queue",
            Self::Sync(_) => "sync object",
            Self::Allocation(_) => "allocation",
            Self::Resource(_) => "resource",
        }
    }
}

struct State {
    vendor: Vendor,
    /// Where each card is that it has. There is only one in most tests.
    places: Vec<Place>,
    /// Which generation an AMD card is of. Zero is none that there is.
    family: u32,
    next_handle: u32,
    objects: BTreeMap<u32, Object>,
    fences: FencePlaces,
    /// What each context and hardware queue still has to do.
    queues: HashMap<u32, VecDeque<Step>>,
    waits: Vec<CpuWait>,
    /// Work isn't finished while this is set.
    held: bool,
    /// The same for what paging queues do.
    holds_paging: bool,
    /// Mappings are said to be done, and only their value tells that they aren't.
    says_mapped: bool,
    /// Unfinished work counts as failed when its queue goes.
    hangs_at_the_end: bool,
    /// The driver writes nothing where it should describe the card.
    is_silent: bool,
    /// Which opened sync objects have an address is the wrong way round.
    mixes_up_kinds: bool,
    /// A call that should have destroyed something was made to fail.
    kept_something: bool,
    /// How many events the last context of NVIDIA's names.
    events: usize,
    /// Those of the last hardware queue.
    queue_flags: u32,
    /// The allocation that its data named.
    queue_named: u32,
    /// Addresses that are set aside, and their lengths.
    reserved: BTreeMap<u64, u64>,
    /// Those that the card reads zeroes from, and their lengths.
    zeroes: Vec<(u64, u64)>,
    next_address: u64,
    /// Allocations that are made together lie end to end, each with at most so many bytes.
    end_to_end: Option<usize>,
    fail: Vec<(Call, Status)>,
    calls: Vec<Call>,
    /// Each question about the card with its size.
    questions: Vec<(i32, usize)>,
    submitted: Vec<Submitted>,
    wrong: Vec<String>,
    /// How often the card was reset, and what became of the devices there were.
    resets: u32,
    stopped: HashMap<u32, i32>,
    /// Where the work of those was that used memory that isn't there.
    faults: HashMap<u32, d3d::D3DKMT_DEVICEPAGEFAULT_STATE>,
}

struct Inner {
    state: Mutex<State>,
    /// Calls that destroy memory don't return while this is set.
    keeps_destroys: Mutex<bool>,
    /// They may.
    let_go: Condvar,
    /// There is something to look after.
    busy: Condvar,
}

pub struct Standin {
    inner: Arc<Inner>,
}

impl Standin {
    pub fn new(vendor: Vendor) -> Self {
        Self::with_cards_at(vendor, &[PLACE])
    }

    /// One that fails as these places have it, so that the options alone can try how a machine takes that.
    pub fn asked_for(vendor: Vendor, at: Option<Place>) -> Self {
        let its = at.filter(|at| [PLACELESS, SILENT].contains(at)).unwrap_or(PLACE);
        Self::with_cards_at(vendor, &[its])
    }

    /// A PC with so many alike.
    pub fn with_cards_at(vendor: Vendor, places: &[Place]) -> Self {
        let state = State {
            vendor,
            places: places.to_vec(),
            family: 0,
            next_handle: FIRST_HANDLE,
            objects: BTreeMap::new(),
            fences: FencePlaces::default(),
            queues: HashMap::new(),
            waits: Vec::new(),
            held: false,
            holds_paging: false,
            says_mapped: false,
            hangs_at_the_end: false,
            is_silent: false,
            mixes_up_kinds: false,
            kept_something: false,
            events: 0,
            queue_flags: 0,
            queue_named: 0,
            reserved: BTreeMap::new(),
            zeroes: Vec::new(),
            next_address: 0x2_0000_0000,
            fail: Vec::new(),
            calls: Vec::new(),
            questions: Vec::new(),
            submitted: Vec::new(),
            wrong: Vec::new(),
            resets: 0,
            stopped: HashMap::new(),
            faults: HashMap::new(),
            end_to_end: None,
        };
        let inner = Arc::new(Inner {
            state: Mutex::new(state),
            keeps_destroys: Mutex::default(),
            let_go: Condvar::new(),
            busy: Condvar::new(),
        });
        let card = Arc::downgrade(&inner);
        std::thread::Builder::new().name("standin card".into()).spawn(move || run(&card)).expect("a thread");
        Self { inner }
    }

    /// What should have been stopped before it got here.
    pub fn wrong(&self) -> Vec<String> {
        lock(&self.inner.state).wrong.clone()
    }

    /// Whether the card has an address for a fence, which its work could write to.
    pub fn is_in_reach(&self, fence: u32) -> bool {
        let state = lock(&self.inner.state);
        let Some(Object::Sync(object)) = state.objects.get(&fence) else {
            panic!("{fence:#x} isn't a fence")
        };
        object.flags & work::NO_GPU_ACCESS == 0
    }

    /// Every call so far, in order.
    pub fn calls(&self) -> Vec<Call> {
        lock(&self.inner.state).calls.clone()
    }

    /// As if work of another program had hung the card.
    pub fn reset_card(&self) {
        lock(&self.inner.state).reset_by(None);
    }

    /// Which generation an AMD card says that it's of from now on, by AMD's own number.
    pub fn be_of_family(&self, family: u32) {
        lock(&self.inner.state).family = family;
    }

    /// From now on the driver leaves the place for its description as it was, and says that all went well.
    pub fn be_silent(&self) {
        lock(&self.inner.state).is_silent = true;
    }

    /// From now on a monitored fence is opened without an address, and any other sync object with one.
    pub fn mix_up_kinds(&self) {
        lock(&self.inner.state).mixes_up_kinds = true;
    }

    /// Every question about the card so far, by its kind and size.
    pub fn questions(&self) -> Vec<(i32, usize)> {
        lock(&self.inner.state).questions.clone()
    }

    /// The runs of addresses that the card was told to read zeroes from, each with its length.
    pub fn zeroes(&self) -> Vec<(u64, u64)> {
        lock(&self.inner.state).zeroes.clone()
    }

    pub fn submitted(&self) -> Vec<Submitted> {
        lock(&self.inner.state).submitted.clone()
    }

    /// The kinds of all objects that are left, and of addresses that are still set aside. An open card isn't
    /// one of them.
    pub fn left(&self) -> Vec<&'static str> {
        let state = lock(&self.inner.state);
        let objects = state.objects.values().filter(|object| !matches!(object, Object::Adapter(_)));
        objects.map(Object::name).chain(state.reserved.iter().map(|_| "addresses")).collect()
    }

    /// How many events the last context of NVIDIA's names.
    pub fn events(&self) -> usize {
        lock(&self.inner.state).events
    }

    /// The flags of the last hardware queue.
    pub fn queue_flags(&self) -> u32 {
        lock(&self.inner.state).queue_flags
    }

    /// The allocation that the data of the last hardware queue named.
    pub fn queue_named(&self) -> u32 {
        lock(&self.inner.state).queue_named
    }

    /// How many cards are open, of all that it lists.
    pub fn open_cards(&self) -> usize {
        let state = lock(&self.inner.state);
        state.objects.values().filter(|object| matches!(object, Object::Adapter(_))).count()
    }

    /// Has the next call of this kind fail.
    pub fn fail_next(&self, call: Call, status: Status) {
        lock(&self.inner.state).fail.push((call, status));
    }

    /// Lays the allocations of each message end to end from now on, as Windows does with a card's memory. None gets
    /// more than `most` bytes, whatever it states.
    pub fn lay_end_to_end(&self, most: usize) {
        lock(&self.inner.state).end_to_end = Some(most);
    }

    /// Has a device's work end like this, with no word from the guest.
    pub fn stop_device(&self, device: u32, state: i32) {
        lock(&self.inner.state).stopped.insert(device, state);
    }

    /// The same for work that wrote to an address where nothing was.
    pub fn miss(&self, device: u32, address: u64) {
        let fault = d3d::D3DKMT_DEVICEPAGEFAULT_STATE {
            FaultedPipelineStage: d3d::DXGK_RENDER_PIPELINE_STAGE_PIXEL_SHADER,
            PageFaultFlags: d3d::DXGK_PAGE_FAULT_WRITE | d3d::DXGK_PAGE_FAULT_IOMMU,
            FaultedVirtualAddress: address,
            ..Default::default()
        };
        lock(&self.inner.state).faults.insert(device, fault);
        self.stop_device(device, d3d::D3DKMT_DEVICEEXECUTION_ERROR_DMAPAGEFAULT);
    }

    /// Whether work stays unfinished from now on.
    pub fn hold_work(&self, held: bool) {
        lock(&self.inner.state).held = held;
        self.inner.busy.notify_all();
    }

    /// Whether paging queues don't get on from now on, while everything else does.
    pub fn hold_paging(&self, held: bool) {
        lock(&self.inner.state).holds_paging = held;
        self.inner.busy.notify_all();
    }

    /// Mappings are said to be done from now on, with the value of when they are.
    pub fn say_mapped(&self) {
        lock(&self.inner.state).says_mapped = true;
    }

    /// Whether a context or a queue has done all that can be done now, and has nothing left.
    pub fn is_through(&self, queue: u32) -> bool {
        let mut state = lock(&self.inner.state);
        state.step();
        state.queues.get(&queue).is_none_or(VecDeque::is_empty)
    }

    /// Whether calls that destroy memory don't return from now on.
    pub fn keep_destroys(&self, kept: bool) {
        *lock(&self.inner.keeps_destroys) = kept;
        self.inner.let_go.notify_all();
    }

    /// From now on, work that isn't finished when its context or queue goes counts as failed.
    pub fn hang_at_the_end(&self) {
        lock(&self.inner.state).hangs_at_the_end = true;
    }
}

/// The card: gets on with the queues, and sees to who waits. Another process can raise a fence, so it looks
/// again and again as long as anybody waits for something.
fn run(card: &Weak<Inner>) {
    use std::time::Duration;
    while let Some(inner) = card.upgrade() {
        let mut state = lock(&inner.state);
        if state.is_idle() {
            drop(inner.busy.wait_timeout(state, Duration::from_millis(50)));
        } else {
            state.step();
            drop(state);
            drop(inner);
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

/// Describes an AMD card of this family, if there is room for all of it.
pub fn describe_amd(data: &mut [u8], family: u32) {
    use amd_adapter::{
        BLOCK_SIZE, BLOCK_VERSION, CHECKSUM, FAMILY, HEADER_SIZE, MAJOR_VERSION, MINOR_VERSION,
    };
    let Some(block) = data.get_mut(HEADER_SIZE..HEADER_SIZE + BLOCK_SIZE) else { return };
    put_dword(block, MAJOR_VERSION, BLOCK_VERSION.0);
    put_dword(block, MINOR_VERSION, BLOCK_VERSION.1);
    put_dword(block, FAMILY, family);
    let sum = index_xor_sum(block, BLOCK_SIZE / 4, CHECKSUM);
    put_dword(block, CHECKSUM, sum);
}

type Outcome = Result<Status, Status>;

const DONE: Outcome = Ok(Status::SUCCESS);
const INVALID: Status = Status::INVALID_PARAMETER;

/// A list from a block.
///
/// # Safety
/// `at` is null, or good for `count` of these for as long as the block is.
unsafe fn list<'a, T>(at: *const T, count: u32) -> Option<&'a [T]> {
    if count == 0 {
        return Some(&[]);
    }
    // SAFETY: not null, and by the caller's word that long.
    (!at.is_null()).then(|| unsafe { std::slice::from_raw_parts(at, count as usize) })
}

impl State {
    fn is_idle(&self) -> bool {
        self.waits.is_empty() && self.queues.values().all(VecDeque::is_empty)
    }

    /// The card was reset because of this device, or of another program. All others lost their work by that.
    fn reset_by(&mut self, hung: Option<u32>) {
        self.resets += 1;
        let devices = self.objects.iter().filter(|(_, object)| matches!(object, Object::Device));
        for (&device, _) in devices {
            self.stopped.entry(device).or_insert(d3d::D3DKMT_DEVICEEXECUTION_RESET);
        }
        if let Some(hung) = hung {
            self.stopped.insert(hung, d3d::D3DKMT_DEVICEEXECUTION_HUNG);
        }
    }

    fn wrong(&mut self, what: String) {
        eprintln!("standin: {what}");
        self.wrong.push(what);
    }

    fn add(&mut self, object: Object) -> u32 {
        let handle = self.next_handle;
        self.next_handle += HANDLE_STEP;
        self.objects.insert(handle, object);
        handle
    }

    /// Says that a handle isn't what it should be.
    fn not_a(&mut self, handle: u32, what: &str) -> Status {
        self.wrong(format!("{handle:#x} is no {what}"));
        INVALID
    }

    fn device(&mut self, handle: u32) -> Result<(), Status> {
        match self.objects.get(&handle) {
            Some(Object::Device) => Ok(()),
            _ => Err(self.not_a(handle, "device")),
        }
    }

    fn adapter(&mut self, handle: u32) -> Result<usize, Status> {
        match self.objects.get(&handle) {
            Some(Object::Adapter(which)) => Ok(*which),
            _ => Err(self.not_a(handle, "adapter")),
        }
    }

    fn cards(&self) -> u32 {
        NO_CARDS + self.places.len() as u32
    }

    fn adapters(&mut self, block: &mut d3d::D3DKMT_ENUMADAPTERS2) -> Outcome {
        let cards = self.cards();
        if block.NumAdapters < cards || block.pAdapters.is_null() {
            return Err(Status::BUFFER_TOO_SMALL);
        }
        for which in 0..cards {
            let mut info = d3d::D3DKMT_ADAPTERINFO {
                hAdapter: self.add(Object::Adapter(which as usize)),
                ..Default::default()
            };
            info.AdapterLuid.LowPart = FIRST_LUID + which;
            // SAFETY: the list has room for more than this, by the count that was looked at.
            unsafe { block.pAdapters.add(which as usize).write(info) };
        }
        block.NumAdapters = cards;
        DONE
    }

    fn query(&mut self, block: &d3d::D3DKMT_QUERYADAPTERINFO) -> Outcome {
        let which = self.adapter(block.hAdapter)?;
        if block.pPrivateDriverData.is_null() {
            self.wrong("a question without room for its answer".into());
            return Err(INVALID);
        }
        let length = block.PrivateDriverDataSize as usize;
        self.questions.push((block.Type, length));
        // SAFETY: the caller of `call` vouches for as many bytes as the block says, and that nobody else uses
        // them now.
        let data = unsafe { std::slice::from_raw_parts_mut(block.pPrivateDriverData.cast::<u8>(), length) };
        if block.Type == d3d::KMTQAITYPE_GETSEGMENTSIZE {
            let sizes = [MEMORY.0, 0, MEMORY.1].map(u64::to_le_bytes).concat();
            data.get_mut(..sizes.len()).ok_or(INVALID)?.copy_from_slice(&sizes);
            return DONE;
        }
        let asked_first = data.first_chunk().map(|word| u32::from_le_bytes(*word));
        let mut put = |at: usize, value: u32| {
            data.get_mut(at..at + 4).map(|place| place.copy_from_slice(&value.to_le_bytes())).ok_or(INVALID)
        };
        match block.Type {
            // The kinds: software, a virtual display, and one that draws.
            d3d::KMTQAITYPE_ADAPTERTYPE => put(0, [0x5, 0x41, 0x1][which.min(2)])?,
            d3d::KMTQAITYPE_ADAPTERADDRESS => {
                // The virtual display says that of the card too.
                let place =
                    self.places.get(which.saturating_sub(NO_CARDS as usize)).copied().unwrap_or(PLACE);
                if place == PLACELESS {
                    return Err(INVALID);
                }
                if place == SILENT {
                    loop {
                        std::thread::park();
                    }
                }
                for (at, number) in [place.bus, place.device, place.function].into_iter().enumerate() {
                    put(4 * at, number)?;
                }
            }
            d3d::KMTQAITYPE_PHYSICALADAPTERDEVICEIDS => {
                let vendor = if which == 0 { 0x1414 } else { u32::from(self.vendor.pci()) };
                let ids = [0, vendor, 0x5A5A, 0x1043, 1, 2, 3];
                for (place, id) in ids.into_iter().enumerate() {
                    put(4 * place, id)?;
                }
            }
            // Not several that act as one.
            d3d::KMTQAITYPE_PHYSICALADAPTERCOUNT => put(0, 1)?,
            d3d::KMTQAITYPE_NODEMETADATA => {
                let node = asked_first.ok_or(INVALID)?;
                if node >= ENGINES {
                    return Err(INVALID);
                }
                put(4, node + 1)?;
                // NVIDIA's, as a card that schedules the work itself, with an engine that has no page tables of its own.
                let is_nvidias = self.vendor == Vendor::Nvidia;
                put(72, if is_nvidias { ENGINES_FLAGS } else { 0 })?;
                let can_page = !is_nvidias || node + 1 < ENGINES;
                data.get_mut(76..78)
                    .ok_or(INVALID)?
                    .copy_from_slice(&[u8::from(can_page), u8::from(!can_page)]);
            }
            d3d::KMTQAITYPE_UMDRIVERPRIVATE => return self.describe_driver(data),
            d3d::KMTQAITYPE_QUERYREGISTRY => {
                let ask = RegistryQuery::parse(data).map_err(|_| INVALID)?;
                let list = |names: &[&str]| names.join("\0") + "\0\0";
                // Small ones, so the upper half is the closing zero.
                let number = |number: u8| format!("{}\0", char::from(number));
                // A Windows guest has no card if the path of the driver's file is empty.
                let text = match &ask.name {
                    RegistryName::DriverStorePath => format!("{DRIVERS_FOLDER}\0"),
                    RegistryName::DriverImagePath => format!("{DRIVERS_FOLDER}\\standin.sys\0"),
                    RegistryName::Value(name) if name == "UserModeDriverNameWsl" => "standin.so\0\0".into(),
                    RegistryName::Value(name) if name == "UserModeDriverNameWow" => list(&FOR_32_BITS),
                    RegistryName::Value(name) if name == "OpenGLDriverNameWow" => list(&[OPENGL_32.0]),
                    RegistryName::Value(name) if name == "OpenGLVersionWow" => number(OPENGL_32.1),
                    RegistryName::Value(name) if name == "OpenGLFlagsWow" => number(OPENGL_32.2),
                    RegistryName::Value(_) => return Err(Status::NOT_FOUND),
                };
                let text: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
                let mut answer = Vec::new();
                ask.answer(&text, &mut answer).map_err(|_| INVALID)?;
                data.copy_from_slice(&answer);
            }
            d3d::KMTQAITYPE_UMDRIVERNAME => {
                let name: Vec<u8> =
                    "standin.dll".encode_utf16().flat_map(|unit| unit.to_le_bytes()).collect();
                data.get_mut(4..4 + name.len()).ok_or(INVALID)?.copy_from_slice(&name);
            }
            d3d::KMTQAITYPE_UMOPENGLINFO => {
                data.fill(0);
                let name: Vec<u8> = "standin-gl.dll".encode_utf16().flat_map(u16::to_le_bytes).collect();
                data.get_mut(..name.len()).ok_or(INVALID)?.copy_from_slice(&name);
            }
            d3d::KMTQAITYPE_DRIVERVERSION | d3d::KMTQAITYPE_DRIVERVERSION_RENDER => {
                put(0, d3d::KMT_DRIVERVERSION_WDDM_3_1 as u32)?;
            }
            d3d::KMTQAITYPE_UMD_DRIVER_VERSION | d3d::KMTQAITYPE_KMD_DRIVER_VERSION => {
                for (place, half) in DRIVERS_VERSION.into_iter().enumerate() {
                    put(4 * place, half)?;
                }
            }
            // It has none of what this asks for.
            d3d::KMTQAITYPE_CROSSADAPTERRESOURCE_SUPPORT => data.fill(0),
            kind if let Some((_, words)) = OF_A_SCREEN.iter().find(|(one, _)| *one == kind) => {
                for (place, word) in words.iter().enumerate() {
                    put(4 * place, *word)?;
                }
            }
            // Its speed, power and heat are all zero. Which engine and which card is asked about stays.
            d3d::KMTQAITYPE_NODEPERFDATA => data.get_mut(8..).ok_or(INVALID)?.fill(0),
            d3d::KMTQAITYPE_ADAPTERPERFDATA => data.get_mut(4..).ok_or(INVALID)?.fill(0),
            d3d::KMTQAITYPE_QUERY_ADAPTER_UNIQUE_GUID => {
                data.fill(0);
                let name: Vec<u8> = UNIQUE_NAME.encode_utf16().flat_map(u16::to_le_bytes).collect();
                data.get_mut(..name.len()).ok_or(INVALID)?.copy_from_slice(&name);
            }
            // Windows takes no other size either, though a name is far shorter.
            d3d::KMTQAITYPE_DRIVER_DESCRIPTION | d3d::KMTQAITYPE_DRIVER_DESCRIPTION_RENDER => {
                if length != size_of::<d3d::D3DKMT_DRIVER_DESCRIPTION>() {
                    return Err(INVALID);
                }
                data.fill(0);
                let name: Vec<u8> = CARDS_NAME.encode_utf16().flat_map(|unit| unit.to_le_bytes()).collect();
                data[..name.len()].copy_from_slice(&name);
            }
            // A guest that needed the answer may have no card without it, and doesn't say why.
            kind => {
                eprintln!("standin: no answer to question {kind} about the card, {length} bytes");
                return Err(INVALID);
            }
        }
        DONE
    }

    /// The description that a vendor's driver gives of its card.
    fn describe_driver(&self, data: &mut [u8]) -> Outcome {
        if !self.is_silent {
            data.fill(0);
            if self.vendor == Vendor::Amd {
                describe_amd(data, self.family);
            }
        }
        DONE
    }

    fn create_device(&mut self, block: &mut d3d::D3DKMT_CREATEDEVICE) -> Outcome {
        // SAFETY: a handle, however it's read.
        self.adapter(unsafe { block.Anonymous.hAdapter })?;
        if block.Flags._bitfield & !0b11 != 0 {
            self.wrong(format!("a device with flags {:#x}", block.Flags._bitfield));
        }
        block.hDevice = self.add(Object::Device);
        DONE
    }

    fn destroy_device(&mut self, handle: u32) -> Outcome {
        self.device(handle)?;
        let on_it = self.objects.values().filter(|object| object.device() == Some(handle));
        let on_it: Vec<&str> = on_it.map(Object::name).collect();
        if !on_it.is_empty() && !self.kept_something {
            self.wrong(format!("a device was destroyed before its {on_it:?}"));
        }
        // As Windows does. The fences' places are of no matter any more.
        let of_it = |object: &Object| object.device() == Some(handle);
        self.objects.retain(|_, object| !of_it(object));
        self.objects.remove(&handle);
        DONE
    }

    /// # Safety
    /// As for [`Graphics::call`].
    #[expect(clippy::unnecessary_mut_passed, reason = "all blocks are had in one way")]
    unsafe fn answer(&mut self, call: Call, block: *mut c_void) -> Outcome {
        self.calls.push(call);
        if let Some(place) = self.fail.iter().position(|(of, _)| *of == call) {
            self.kept_something |= format!("{call:?}").starts_with("Destroy");
            return Err(self.fail.remove(place).1);
        }
        macro_rules! block {
            ($kind:ty) => {
                &mut *block.cast::<$kind>()
            };
        }
        // SAFETY: the caller's block is the one that this call takes, nobody else uses it until this returns, and
        // its pointers are good for what is beside them.
        unsafe {
            match call {
                Call::EnumAdapters => self.adapters(block!(d3d::D3DKMT_ENUMADAPTERS2)),
                Call::CloseAdapter => {
                    let handle = block!(d3d::D3DKMT_CLOSEADAPTER).hAdapter;
                    self.adapter(handle)?;
                    self.objects.remove(&handle);
                    DONE
                }
                Call::QueryAdapter => self.query(block!(d3d::D3DKMT_QUERYADAPTERINFO)),
                Call::QueryStatistics => {
                    let block = block!(d3d::D3DKMT_QUERYSTATISTICS);
                    let card = block.AdapterLuid.LowPart.checked_sub(FIRST_LUID);
                    if card.is_none_or(|card| card >= self.cards()) {
                        return Err(INVALID);
                    }
                    match block.Type {
                        d3d::D3DKMT_QUERYSTATISTICS_ADAPTER => {
                            block.QueryResult.AdapterInformation.TdrDetectedCount = self.resets;
                        }
                        d3d::D3DKMT_QUERYSTATISTICS_PROCESS_SEGMENT_GROUP if !block.hProcess.is_null() => {
                            let used = USED.get(block.Anonymous.QueryProcessSegmentGroup as usize);
                            block.QueryResult.ProcessSegmentGroupInformation.Usage = *used.ok_or(INVALID)?;
                        }
                        _ => return Err(INVALID),
                    }
                    DONE
                }
                Call::QueryVideoMemory => {
                    let block = block!(d3d::D3DKMT_QUERYVIDEOMEMORYINFO);
                    self.adapter(block.hAdapter)?;
                    (block.Budget, block.CurrentUsage) = (1 << 30, 1 << 20);
                    (block.CurrentReservation, block.AvailableForReservation) = (0, 1 << 29);
                    DONE
                }
                Call::QueryClock => {
                    let block = block!(d3d::D3DKMT_QUERYCLOCKCALIBRATION);
                    self.adapter(block.hAdapter)?;
                    block.ClockData.GpuFrequency = 100_000_000;
                    (block.ClockData.GpuClockCounter, block.ClockData.CpuClockCounter) = (1234, 5678);
                    DONE
                }
                Call::CreateDevice => self.create_device(block!(d3d::D3DKMT_CREATEDEVICE)),
                Call::DestroyDevice => self.destroy_device(block!(d3d::D3DKMT_DESTROYDEVICE).hDevice),
                Call::DeviceState => {
                    let block = block!(d3d::D3DKMT_GETDEVICESTATE);
                    self.device(block.hDevice)?;
                    if block.StateType == d3d::D3DKMT_DEVICESTATE_PAGE_FAULT {
                        block.Anonymous.PageFaultState =
                            self.faults.get(&block.hDevice).copied().ok_or(INVALID)?;
                        return DONE;
                    }
                    let state = self.stopped.get(&block.hDevice).copied();
                    block.Anonymous.ExecutionState = state.unwrap_or(d3d::D3DKMT_DEVICEEXECUTION_ACTIVE);
                    DONE
                }
                Call::MarkDeviceFailed => {
                    let block = block!(d3d::D3DKMT_MARKDEVICEASERROR);
                    self.device(block.hDevice)?;
                    // The last two change the state of a device without work. The first reason stays.
                    let becomes = match block.Reason {
                        reason if reason == ITS_WORK_HANGS as i32 => {
                            self.reset_by(Some(block.hDevice));
                            return DONE;
                        }
                        d3d::D3DKMT_DEVICE_ERROR_REASON_DRIVER_ERROR => {
                            d3d::D3DKMT_DEVICEEXECUTION_ERROR_DMAFAULT
                        }
                        d3d::D3DKMT_DEVICE_ERROR_REASON_GENERIC => d3d::D3DKMT_DEVICEEXECUTION_RESET,
                        _ => return DONE,
                    };
                    self.stopped.entry(block.hDevice).or_insert(becomes);
                    DONE
                }
                Call::SetQueuedLimit => {
                    let block = block!(d3d::D3DKMT_SETQUEUEDLIMIT);
                    self.device(block.hDevice)?;
                    if block.Type == d3d::D3DKMT_GET_QUEUEDLIMIT_PRESENT {
                        block.Anonymous.QueuedPresentLimit = 3;
                    }
                    DONE
                }
                Call::CreateAllocation => self.create_allocations(block!(d3d::D3DKMT_CREATEALLOCATION)),
                Call::DestroyAllocation => self.destroy_allocations(block!(d3d::D3DKMT_DESTROYALLOCATION2)),
                Call::Lock => self.lock(block!(d3d::D3DKMT_LOCK2)),
                Call::Unlock => self.unlock(block!(d3d::D3DKMT_UNLOCK2)),
                Call::MakeResident => self.make_resident(block!(d3d::D3DDDI_MAKERESIDENT)),
                Call::Evict => self.evict(block!(d3d::D3DKMT_EVICT)),
                Call::ReserveAddresses => self.reserve(block!(d3d::D3DDDI_RESERVEGPUVIRTUALADDRESS)),
                Call::MapAddresses => self.map(block!(d3d::D3DDDI_MAPGPUVIRTUALADDRESS)),
                Call::UpdateAddresses => self.update(block!(d3d::D3DKMT_UPDATEGPUVIRTUALADDRESS)),
                Call::FreeAddresses => self.free(block!(d3d::D3DKMT_FREEGPUVIRTUALADDRESS)),
                Call::ResourceInfoByHandle => {
                    self.resource_info_by_handle(block!(d3d::D3DKMT_QUERYRESOURCEINFOFROMNTHANDLE))
                }
                Call::OpenResourceByHandle => {
                    self.open_resource_by_handle(block!(d3d::D3DKMT_OPENRESOURCEFROMNTHANDLE))
                }
                Call::ShareObjects => self.share(block!(ShareObjects)),
                Call::CreatePagingQueue => self.create_paging_queue(block!(d3d::D3DKMT_CREATEPAGINGQUEUE)),
                Call::DestroyPagingQueue => {
                    self.destroy_paging_queue(block!(d3d::D3DDDI_DESTROYPAGINGQUEUE).hPagingQueue)
                }
                Call::CreateContext => self.create_context(block!(d3d::D3DKMT_CREATECONTEXTVIRTUAL)),
                Call::DestroyContext => self.destroy_context(block!(d3d::D3DKMT_DESTROYCONTEXT).hContext),
                Call::SetContextPriority => {
                    self.context(block!(d3d::D3DKMT_SETCONTEXTINPROCESSSCHEDULINGPRIORITY).hContext)?;
                    DONE
                }
                Call::Submit => self.submit(block!(d3d::D3DKMT_SUBMITCOMMAND)),
                Call::CreateHardwareQueue => self.create_hardware_queue(block!(d3d::D3DKMT_CREATEHWQUEUE)),
                Call::DestroyHardwareQueue => {
                    self.destroy_hardware_queue(block!(d3d::D3DKMT_DESTROYHWQUEUE).hHwQueue)
                }
                Call::SubmitToHardwareQueue => {
                    self.submit_to_queue(block!(d3d::D3DKMT_SUBMITCOMMANDTOHWQUEUE))
                }
                Call::SignalFromHardwareQueue => {
                    self.signal_from_queues(block!(d3d::D3DKMT_SUBMITSIGNALSYNCOBJECTSTOHWQUEUE))
                }
                Call::WaitInHardwareQueue => {
                    self.wait_in_queue(block!(d3d::D3DKMT_SUBMITWAITFORSYNCOBJECTSTOHWQUEUE))
                }
                Call::CreateSyncObject => {
                    self.create_sync_object(block!(d3d::D3DKMT_CREATESYNCHRONIZATIONOBJECT2))
                }
                Call::DestroySyncObject => {
                    self.destroy_sync_object(block!(d3d::D3DKMT_DESTROYSYNCHRONIZATIONOBJECT).hSyncObject)
                }
                Call::OpenSyncObjectAnywhere => {
                    self.open_sync_object_anywhere(block!(d3d::D3DKMT_OPENSYNCOBJECTFROMNTHANDLE))
                }
                Call::OpenSyncObjectByHandle => {
                    self.open_sync_object_by_handle(block!(d3d::D3DKMT_OPENSYNCOBJECTFROMNTHANDLE2))
                }
                Call::SignalFromCpu => {
                    self.signal_from_cpu(block!(d3d::D3DKMT_SIGNALSYNCHRONIZATIONOBJECTFROMCPU))
                }
                Call::SignalFromGpu => {
                    self.signal_from_gpu(block!(d3d::D3DKMT_SIGNALSYNCHRONIZATIONOBJECTFROMGPU2))
                }
                Call::WaitOnCpu => self.wait_on_cpu(block!(d3d::D3DKMT_WAITFORSYNCHRONIZATIONOBJECTFROMCPU)),
                Call::WaitOnGpu => self.wait_on_gpu(block!(d3d::D3DKMT_WAITFORSYNCHRONIZATIONOBJECTFROMGPU)),
            }
        }
    }
}

impl Graphics for Standin {
    unsafe fn call(&self, call: Call, block: *mut c_void) -> NTSTATUS {
        if call == Call::DestroyAllocation {
            let kept = lock(&self.inner.keeps_destroys);
            drop(self.inner.let_go.wait_while(kept, |kept| *kept));
        }
        let mut state = lock(&self.inner.state);
        // SAFETY: the caller's word is what this asks for.
        let status = unsafe { state.answer(call, block) }.unwrap_or_else(|failure| failure);
        state.step();
        drop(state);
        self.inner.busy.notify_all();
        status.0 as NTSTATUS
    }
}
