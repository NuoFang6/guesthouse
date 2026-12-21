//! The adapter record: the answer to the private adapter query, KMTQAITYPE_UMDRIVERPRIVATE.
//!
//! A four-byte ask gets the number of linked adapters, which is one, and an ask of [`RECORD_SIZE`]
//! bytes gets the record. Any other size is refused, as the vendor's kernel driver wouldn't take it.
//!
//! The record is built once, from the card and its generation: the platform and core families,
//! the card's ids, clocks and shape, the feature table, and the GPU address partition. The shape of
//! the GPU includes its slice arrays, [`super::shape`]. For a card Intel's kernel driver knows, the
//! feature table, the platform words and the hwconfig fields are that driver's,
//! [`super::card_data`], with this backend's own flags on top. Compression is off except on
//! discrete Xe2+ cards whose FlatCCS self-test passed, and the byte that marks the adapter as a
//! virtual machine's is set.
//! The workaround table is the one Intel's kernel driver would give the card,
//! [`super::workarounds`]. What is left at zero is listed in [`super::gaps::RECORD`].

use super::bytes::{dword, put_dword, put_qword, put_word};
use super::card_data;
use super::features::{self, Feature};
use super::partition;
use super::shape::{self, Core};
use super::workarounds::{self, Outcome};
use guesthouse_backend::{Status, VendorQuery};

/// KMTQAITYPE_UMDRIVERPRIVATE.
pub const QUERY_TYPE: u32 = 0;
/// One adapter's record.
pub const RECORD_SIZE: usize = 0x2574;
/// The ask for how many linked adapters there are.
pub const COUNT_SIZE: usize = 4;
/// A paravirtual adapter is never linked to another.
const LINKED_ADAPTERS: u32 = 1;

/// The registry key the record names as the device's, under HKEY_LOCAL_MACHINE. Intel's OpenCL and
/// Level Zero drivers read it from the record and look in the guest's own registry for the OpenCL
/// driver's name there, and offer no device when it has none. On a real machine the kernel driver
/// names the adapter's key under the display class; in the guest that key belongs to Windows' virtual
/// render driver and its number isn't known here, so the key is this backend's choice, and the app
/// writes [`DEVICE_KEY_VALUES`] into it at start.
pub const DEVICE_KEY: &str = r"SOFTWARE\Guesthouse\Intel adapter";
/// The values the drivers look for in [`DEVICE_KEY`], as text.
pub const DEVICE_KEY_VALUES: [(&str, &str); 1] = [("OpenCLDriverName", "igdrcl64.dll")];
/// The bytes of the adapter's name field, its ending zero included.
const ADAPTER_NAME_SIZE: usize = 250;
/// How the kernel driver's path starts, which Intel's drivers cut off before opening the key.
const MACHINE_ROOT: &str = r"\REGISTRY\MACHINE\";

/// Where the record's fields are. The names are those of gmmlib's ADAPTER_INFO and the structures
/// in it, though the record's order is not that header's.
mod at {
    /// A word the guest writes in its ask, which goes back as it came.
    pub const BUILD_STAMP: usize = 0x004;
    /// The device's registry path, a string of bytes ending in zero.
    pub const DEVICE_REGISTRY_PATH: usize = 0x008;
    pub const PRODUCT_FAMILY: usize = 0x208;
    pub const PCH_FAMILY: usize = 0x20C;
    pub const DISPLAY_CORE: usize = 0x210;
    pub const RENDER_CORE: usize = 0x214;
    pub const PLATFORM_TYPE: usize = 0x218;
    pub const DEVICE_ID: usize = 0x21C;
    pub const REVISION: usize = 0x21E;
    /// The PCI subsystem vendor and subsystem, a word each.
    pub const SUBSYSTEM_VENDOR: usize = 0x220;
    pub const SUBSYSTEM: usize = 0x222;
    pub const GT_TYPE: usize = 0x228;
    pub const MEDIA_CORE: usize = 0x22C;
    /// The display, render and media IP versions, each an [`super::IpWord`].
    pub const DISPLAY_IP: usize = 0x230;
    pub const RENDER_IP: usize = 0x238;
    pub const MEDIA_IP: usize = 0x23C;
    /// The PCI revision again, a word.
    pub const REVISION_AGAIN: usize = 0x240;
    /// The core family of each IP block: the display's, then four dwords later the render's four
    /// times, then the media's four times.
    pub const DISPLAY_IP_CORE: usize = 0x244;
    pub const RENDER_IP_CORES: usize = 0x254;
    pub const MEDIA_IP_CORES: usize = 0x264;
    /// The dword of the feature table that holds the Direct3D 11 interface versions.
    pub const DDI_VERSIONS: usize = 0x364;
    pub const TIMESTAMP_FREQUENCY: usize = 0x998;
    pub const MIN_RENDER_FREQUENCY: usize = 0x9AC;
    pub const MAX_RENDER_FREQUENCY: usize = 0x9B0;
    pub const NUMBER_OF_EUS: usize = 0x9BC;
    pub const CACHE_LINE_SIZE: usize = 0x9E4;
    pub const DEDICATED_VIDEO_MEMORY: usize = 0x9F4;
    pub const SYSTEM_SHARED_MEMORY: usize = 0x9FC;
    pub const SYSTEM_VIDEO_MEMORY: usize = 0xA04;
    /// A string of [`ADAPTER_NAME_SIZE`] bytes, ending in zero. Intel's Vulkan driver copies it into
    /// its physical device's name.
    pub const ADAPTER_NAME: usize = 0xA1C;
    /// GT_SYSTEM_INFO.
    pub const EU_COUNT: usize = 0xB34;
    pub const THREAD_COUNT: usize = 0xB38;
    pub const SLICE_COUNT: usize = 0xB3C;
    pub const SUBSLICE_COUNT: usize = 0xB40;
    pub const DUAL_SUBSLICE_COUNT: usize = 0xB44;
    /// TotalVsThreads, then the hull, domain, geometry and pixel (windower range) stages' and
    /// TotalVsThreads_Pocs, a dword each.
    pub const STAGE_THREADS: usize = 0xB78;
    /// The most render, compute, video, video-enhancement and copy engines, a dword each. Only the
    /// fourth has an open name, MaxVECS. The order is the hwconfig keys' for the same five, which
    /// puts MaxVECS fourth too, and Intel's Vulkan driver reads the first for its graphics queues
    /// and the last for its transfer queues.
    pub const ENGINE_MAXIMA: usize = 0x21A0;
    pub const MAX_EU_PER_SUBSLICE: usize = 0xB94;
    pub const MAX_SLICES: usize = 0xB98;
    pub const MAX_SUBSLICES: usize = 0xB9C;
    pub const MAX_DUAL_SUBSLICES: usize = 0xBA0;
    /// The compute engines' enable mask and count, and the flag that says they are filled in.
    pub const COMPUTE_ENGINE_MASK: usize = 0x2078;
    pub const COMPUTE_ENGINE_COUNT: usize = 0x207C;
    pub const COMPUTE_ENGINES_VALID: usize = 0x2090;
    /// GMM_GFX_PARTITIONING, [`super::partition`].
    pub const PARTITION: usize = 0x23B8;
    /// NumThreadsPerEu, inside GT_SYSTEM_INFO.
    pub const THREADS_PER_EU: usize = 0x2110;
    /// The URB's size for the whole GPU in KB, inside GT_SYSTEM_INFO. A 3D driver divides it by
    /// [`SLICE_COUNT`] for a slice's share.
    pub const URB_SIZE: usize = 0x211C;
    /// The least and most URB entries of each stage, a dword each, least first.
    pub const VS_URB_ENTRIES: usize = 0x2120;
    pub const HS_URB_ENTRIES: usize = 0x2130;
    pub const GS_URB_ENTRIES: usize = 0x2138;
    pub const DS_URB_ENTRIES: usize = 0x2140;
    /// The task and mesh stages', in the order of the hwconfig keys.
    pub const TASK_URB_ENTRIES: usize = 0x2150;
    pub const MESH_URB_ENTRIES: usize = 0x2158;
    /// The highest URB starting address a stage may be given.
    pub const MAX_URB_STARTING_ADDRESS: usize = 0x2174;
    /// KMD_CAPS_INFO, the kernel driver's capability bits.
    pub const KERNEL_DRIVER_CAPS: usize = 0xB18;
    /// GT_VDBOX_INFO and GT_VEBOX_INFO, inside GT_SYSTEM_INFO and again in the record's own copy of
    /// them that Intel's Vulkan driver reads.
    pub const VDBOX_INFO: [usize; 2] = [0x209C, 0x2324];
    pub const VEBOX_INFO: [usize; 2] = [0x20C0, 0x2348];
    /// A byte that marks the adapter as a virtual machine's.
    pub const FROM_VIRTUAL_MACHINE: usize = 0x2468;
    /// A byte that marks that machine as a secure one.
    pub const SECURE_VIRTUAL_MACHINE: usize = 0x2469;
}

/// Inside GT_VDBOX_INFO: the enable mask, then the number enabled and the valid flag. The SFC
/// support bits between stay zero, as nothing here knows them.
const VDBOX_COUNT: usize = 0x1C;
const VDBOX_VALID: usize = 0x20;
/// The same inside GT_VEBOX_INFO.
const VEBOX_COUNT: usize = 0x14;
const VEBOX_VALID: usize = 0x18;

/// The workaround entry that is set for an adapter that is a virtual machine's, and its value.
/// Intel's kernel driver sets it only when asked for a virtual machine's record; this adapter always
/// is one, so the entry is set whatever the table gives. On every card the table covers it gives 1.
const VIRTUAL_MACHINE_WORKAROUND: (usize, u8) = (968, 1);
/// An unnamed entry, the top nibble of the record's dword at 0x4A8, that Intel's Direct3D 11 driver
/// reads as tiled resources at tier 2 or above. Direct3D 11 refuses a device at 12_0 or above from a
/// driver that says less, which is every device, the desktop compositor's included, so it is set
/// whatever the table gives. On every card the table covers it gives 1 too; a card it doesn't cover
/// still needs it.
const TILED_RESOURCES_WORKAROUND: (usize, u8) = (535, 1);
/// An unnamed entry, the top nibble of the record's byte at 0x817. With it set, Intel's Direct3D 11
/// driver takes the render colour cache to be keyed by binding table and index, as Intel's kernel
/// driver keys it on cards whose table sets it, and leaves out the render target cache flush the
/// hardware otherwise needs whenever a binding comes to name another surface. xe keys the cache by
/// index alone unless a queue is made keyed by binding table, so the entry is kept as the table
/// gives it only when every render queue is made so ([`RecordFacts::render_cache_keyed`]), and
/// cleared otherwise, so the driver flushes. Set over a cache keyed by index alone, draws into
/// several surfaces one after another can land in the wrong one, and the display driver stamps its
/// slots that way.
pub const RENDER_CACHE_KEYING_WORKAROUND: usize = 2287;
/// KMD_CAPS_INFO's DriverStoreEnabled: the driver runs from the driver store, as one from a DCH INF
/// always does, and the guest's copy is in its host driver store. Intel's Direct3D 12 driver loads
/// its shader compiler from its own folder only when this is set, and by bare name, from nowhere it
/// is, when it isn't: then every device fails.
const DRIVER_STORE_ENABLED: u32 = 1 << 10;
/// The compute engines the record's mask has room for.
const MAX_COMPUTE_ENGINES: u32 = 4;
/// The GPU address bits from which the card has five levels of page tables.
const FIVE_LEVEL_ADDRESS_BITS: u64 = 57;

/// GTTYPE_GT1, which Intel's kernel driver gives every card it knows.
const KNOWN_CARD_GT_TYPE: u32 = 0;

const COMPRESSION_BIT_684: Feature = features::bit("unnamed bit 684, which goes with compression", 684);
const COMPRESSION_BIT_686: Feature = features::bit("unnamed bit 686, which goes with compression", 686);

/// Feature bits the driver's table sets that this record keeps clear on every card.
const KEPT_CLEAR: [Feature; 9] = [
    // The guest's tiled resources: xe never turns on the hardware's translation table for them,
    // whether the kernel driver or the user-mode driver keeps it (see `work::choices`); the core has
    // no request that maps a range to nothing, which null pages are; and tiles mapped through the
    // page tables need remapping the core has not been shown to give.
    features::TILE_MAPPED_RESOURCE,
    features::TRANSLATION_TABLE,
    features::USER_MODE_TRANSLATION_TABLE,
    features::NULL_PAGES,
    // Compression, kept off except on discrete Xe2+ cards: render compression for what the display
    // shows, and two unnamed bits that the table sets on an Arrow Lake card only when it sets
    // compression too.
    features::RENDER_COMPRESSION,
    COMPRESSION_BIT_684,
    COMPRESSION_BIT_686,
    // A service of the kernel driver rather than of the card: resetting the function, which the
    // host does.
    features::DRIVER_FLR,
    // A capability the Direct3D 12 driver offers on this bit's word. Offered on an adapter whose
    // display is another device's, as the guest's display always is, Windows then wants resources
    // shared across adapters, which the guest is never offered, and refuses to make a Direct3D 12
    // device there: on every adapter but the render-only one, the default adapter among them.
    CROSS_ADAPTER_CAPABILITY,
];

/// The hwconfig key for how many bits a bindless surface offset has. The record leaves its place
/// at zero on every card, where a real card says 26 or so. With it set Intel's Direct3D 12 driver
/// fills a heap of surface states in memory the guest's program was never given, and the program
/// dies; with zero it makes no such heap.
const BINDLESS_SURFACE_OFFSET_BITS_KEY: u32 = 60;

/// The unnamed bit [`KEPT_CLEAR`] keeps for Direct3D 12.
const CROSS_ADAPTER_CAPABILITY: Feature = features::bit("unnamed bit 505, a Direct3D 12 capability", 505);

/// The inputs to the driver's tables that are its defaults rather than the card's, as the log
/// names them.
const PCI_CAPABILITIES_DEFAULT: &str = "PCI capabilities as the platform's cards have them";
const DISPLAY_FUSES_DEFAULT: &str = "every display pipe present";
const CPU_DEFAULT: &str = "a CPU that is not a Xeon";
const FUSE_WORD_DEFAULT: &str = "a fuse word xe doesn't report, as zero";
const SUBSYSTEM_DEFAULT: &str = "a subsystem the driver doesn't single out";
/// The product family from which the driver reads that fuse word, Battlemage's.
const FUSE_WORD_FROM_FAMILY: u32 = 1274;
/// The devices for which the driver singles out some subsystems.
const SUBSYSTEM_DEVICES: [u16; 2] = [0x7D55, 0x7D51];

/// The bytes a CPU cache line takes on the hosts this runs on.
const CACHE_LINE_BYTES: u32 = 64;

/// What the record says the platform is. Families and types are gmmlib's enums.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Platform {
    pub product_family: u32,
    pub pch_family: u32,
    pub display_core: u32,
    pub render_core: u32,
    pub platform_type: u32,
    pub device_id: u16,
    pub revision: u16,
    pub gt_type: u32,
    pub render_ip: IpWord,
}

/// An IP version as the record packs it: architecture in bits 22 to 31, release in 14 to 21 and
/// revision in 0 to 5, as compute-runtime's HardwareIpVersion lays it out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct IpWord(pub u32);

impl IpWord {
    const ARCHITECTURE_SHIFT: u32 = 22;
    const RELEASE_SHIFT: u32 = 14;
    const RELEASE_MASK: u32 = 0xFF;
    const REVISION_MASK: u32 = 0x3F;

    pub fn new(architecture: u16, release: u16, revision: u16) -> Self {
        Self(
            u32::from(architecture) << Self::ARCHITECTURE_SHIFT
                | (u32::from(release) & Self::RELEASE_MASK) << Self::RELEASE_SHIFT
                | u32::from(revision) & Self::REVISION_MASK,
        )
    }

    pub fn architecture(self) -> u32 {
        self.0 >> Self::ARCHITECTURE_SHIFT
    }

    pub fn release(self) -> u32 {
        self.0 >> Self::RELEASE_SHIFT & Self::RELEASE_MASK
    }

    pub fn revision(self) -> u32 {
        self.0 & Self::REVISION_MASK
    }

    /// As the workaround table reads it, or none for a word that is all zero.
    fn workaround_ip(self) -> Option<workarounds::Ip> {
        let part = |value: u32| value as u16;
        (self.0 != 0).then(|| {
            workarounds::Ip::new(part(self.architecture()), part(self.release()), part(self.revision()))
        })
    }
}

/// The GPU's shape, as GT_SYSTEM_INFO counts it. Zero where the card didn't say.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GtSystem {
    pub eu_count: u32,
    pub thread_count: u32,
    pub slice_count: u32,
    pub subslice_count: u32,
    pub dual_subslice_count: u32,
    pub max_eu_per_subslice: u32,
    pub max_slices: u32,
    pub max_subslices: u32,
    pub max_dual_subslices: u32,
    pub threads_per_eu: u32,
    /// The threads each 3D stage may have across the GPU, as the card's hwconfig gives them.
    pub stage_threads: StageThreads,
    pub engine_maxima: EngineMaxima,
}

/// The most engines of each kind the card can have, near GT_SYSTEM_INFO's end. Intel's Vulkan driver
/// counts its graphics queues from the render count, and with it at zero offered compute and video
/// queues alone. It reads the copy count for its transfer queues.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EngineMaxima {
    pub render: u32,
    pub compute: u32,
    pub video: u32,
    pub video_enhance: u32,
    pub copy: u32,
}

/// GT_SYSTEM_INFO's thread counts for the 3D stages. A 3D driver sizes its pipeline from these, and
/// Intel's Vulkan driver offers no graphics queue with them all zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StageThreads {
    pub vertex: u32,
    pub hull: u32,
    pub domain: u32,
    pub geometry: u32,
    pub pixel: u32,
    pub vertex_pocs: u32,
}

/// The URB, the on-chip memory the 3D stages pass vertices through, as GT_SYSTEM_INFO describes
/// it. A 3D driver lays its stages out in it from these, so they have to be the card's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Urb {
    /// For the whole GPU, in KB.
    pub size_kb: u32,
    pub vertex: UrbEntries,
    pub hull: UrbEntries,
    pub geometry: UrbEntries,
    pub domain: UrbEntries,
    pub task: UrbEntries,
    pub mesh: UrbEntries,
    pub max_starting_address: u32,
}

/// The least and most URB entries a stage may have.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct UrbEntries {
    pub min: u32,
    pub max: u32,
}

impl Urb {
    fn stages(&self) -> [(usize, UrbEntries); 6] {
        [
            (at::VS_URB_ENTRIES, self.vertex),
            (at::HS_URB_ENTRIES, self.hull),
            (at::GS_URB_ENTRIES, self.geometry),
            (at::DS_URB_ENTRIES, self.domain),
            (at::TASK_URB_ENTRIES, self.task),
            (at::MESH_URB_ENTRIES, self.mesh),
        ]
    }
}

impl std::fmt::Display for Urb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let range = |entries: UrbEntries| format!("{}-{}", entries.min, entries.max);
        write!(
            f,
            "size_kb={} vs={} hs={} gs={} ds={} task={} mesh={} max_start={}",
            self.size_kb,
            range(self.vertex),
            range(self.hull),
            range(self.geometry),
            range(self.domain),
            range(self.task),
            range(self.mesh),
            self.max_starting_address
        )
    }
}

fn write_urb(record: &mut [u8], urb: &Urb) {
    put_dword(record, at::URB_SIZE, urb.size_kb);
    for (field, entries) in urb.stages() {
        put_dword(record, field, entries.min);
        put_dword(record, field + 4, entries.max);
    }
    put_dword(record, at::MAX_URB_STARTING_ADDRESS, urb.max_starting_address);
}

/// The URB as the record gives it.
pub fn urb(record: &[u8]) -> Urb {
    let read = |field| dword(record, field).unwrap_or(0);
    let entries = |field| UrbEntries { min: read(field), max: read(field + 4) };
    Urb {
        size_kb: read(at::URB_SIZE),
        vertex: entries(at::VS_URB_ENTRIES),
        hull: entries(at::HS_URB_ENTRIES),
        geometry: entries(at::GS_URB_ENTRIES),
        domain: entries(at::DS_URB_ENTRIES),
        task: entries(at::TASK_URB_ENTRIES),
        mesh: entries(at::MESH_URB_ENTRIES),
        max_starting_address: read(at::MAX_URB_STARTING_ADDRESS),
    }
}

/// Memory as the record describes it, in bytes. An integrated card has none of its own and shares
/// the system's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Memory {
    pub dedicated: u64,
    pub system_shared: u64,
    pub system_video: u64,
}

/// Everything the record is built from.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RecordFacts {
    pub platform: Platform,
    pub gt: GtSystem,
    /// The GPU timestamp's frequency, in Hz.
    pub timestamp_hz: u32,
    /// The adapter's name, which Intel's Vulkan driver copies for its device name.
    pub adapter_name: String,
    /// The render clock's least and most, in MHz.
    pub render_mhz: (u32, u32),
    pub memory: Memory,
    pub local_memory: bool,
    pub urb: Urb,
    /// The Xe cores, as [`shape::representable`] leaves them. The counts in [`GtSystem`] are of these.
    pub cores: Vec<Core>,
    /// The card's compute engines, and whether it has a copy engine.
    pub compute_engines: u32,
    pub copy_engine: bool,
    /// The video decode and video enhancement engines the card has, a bit for each by its instance.
    pub video_engines: u32,
    pub video_enhance_engines: u32,
    /// The bits of GPU address the card has.
    pub address_bits: u64,
    /// Whether the card tiles as Xe2 and later do.
    pub xe2_tiling: bool,
    /// The media GT's IP version, which the workaround table is built from. A card with no media
    /// GT has none.
    pub media_ip: Option<IpWord>,
    /// The PCI subsystem vendor and subsystem, and the PCI class.
    pub subsystem: (u16, u16),
    pub pci_class: u32,
    /// The card's hwconfig, each key with its first value.
    pub hwconfig: Vec<(u32, u32)>,
    /// Whether memory on the card may be mapped in 4 KiB pages.
    pub local_memory_small_pages: bool,
    /// Whether every queue on a render engine has its colour cache keyed by binding table and
    /// index: see [`RENDER_CACHE_KEYING_WORKAROUND`].
    pub render_cache_keyed: bool,
    /// Whether discrete Xe2+ FlatCCS compression is enabled on this card.
    pub compressed_card: bool,
}

/// How the parts of the record that come from data were built, for the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Telling {
    pub workarounds: Outcome,
    pub card_data: CardData,
}

/// Whether the feature table, platform words and hwconfig fields are the kernel driver's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CardData {
    Built(DataBuilt),
    /// The data has no table for this device: those parts are this backend's alone.
    Uncovered {
        device: u16,
        revision: u8,
        feature_bits: u32,
    },
}

/// What the kernel driver's data gave the record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataBuilt {
    pub platform: &'static str,
    pub device: u16,
    pub revision: u8,
    /// The feature table's set bits, this backend's own included.
    pub feature_bits: u32,
    /// The hwconfig keys copied into the record.
    pub hwconfig_keys: usize,
    /// The inputs that are defaults rather than the card's.
    pub defaults: Vec<&'static str>,
    /// What the data has no value for, left at zero.
    pub unknown: Vec<String>,
}

impl std::fmt::Display for DataBuilt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "platform=\"{}\" device={:#06x} pci_rev={:#04x} bits={} hwconfig_keys={} defaults=\"{}\"",
            self.platform,
            self.device,
            self.revision,
            self.feature_bits,
            self.hwconfig_keys,
            self.defaults.join(", ")
        )?;
        if !self.unknown.is_empty() {
            write!(f, " unknown=\"{}\"", self.unknown.join(", "))?;
        }
        Ok(())
    }
}

/// The feature table's set bits.
pub fn feature_bits(record: &[u8]) -> u32 {
    record[features::TABLE..features::TABLE + card_data::TABLE_BYTES]
        .iter()
        .map(|byte| byte.count_ones())
        .sum()
}

/// Builds the record.
pub fn build(facts: &RecordFacts) -> Vec<u8> {
    build_telling(facts).0
}

/// Builds the record, and says how its parts that come from data were built.
pub fn build_telling(facts: &RecordFacts) -> (Vec<u8>, Telling) {
    let mut record = vec![0u8; RECORD_SIZE];
    let platform = &facts.platform;
    for (field, value) in [
        (at::PRODUCT_FAMILY, platform.product_family),
        (at::PCH_FAMILY, platform.pch_family),
        (at::DISPLAY_CORE, platform.display_core),
        (at::RENDER_CORE, platform.render_core),
        (at::PLATFORM_TYPE, platform.platform_type),
        (at::GT_TYPE, platform.gt_type),
        (at::RENDER_IP, platform.render_ip.0),
    ] {
        put_dword(&mut record, field, value);
    }
    put_word(&mut record, at::DEVICE_ID, platform.device_id);
    put_word(&mut record, at::REVISION, platform.revision);

    let path = format!("{MACHINE_ROOT}{DEVICE_KEY}");
    record[at::DEVICE_REGISTRY_PATH..at::DEVICE_REGISTRY_PATH + path.len()].copy_from_slice(path.as_bytes());
    put_dword(&mut record, at::TIMESTAMP_FREQUENCY, facts.timestamp_hz);
    let name = facts.adapter_name.as_bytes();
    let name = &name[..name.len().min(ADAPTER_NAME_SIZE - 1)];
    record[at::ADAPTER_NAME..at::ADAPTER_NAME + name.len()].copy_from_slice(name);
    put_dword(&mut record, at::MIN_RENDER_FREQUENCY, facts.render_mhz.0);
    put_dword(&mut record, at::MAX_RENDER_FREQUENCY, facts.render_mhz.1);
    put_dword(&mut record, at::NUMBER_OF_EUS, facts.gt.eu_count);
    put_dword(&mut record, at::CACHE_LINE_SIZE, CACHE_LINE_BYTES);
    put_qword(&mut record, at::DEDICATED_VIDEO_MEMORY, facts.memory.dedicated);
    put_qword(&mut record, at::SYSTEM_SHARED_MEMORY, facts.memory.system_shared);
    put_qword(&mut record, at::SYSTEM_VIDEO_MEMORY, facts.memory.system_video);

    let gt = &facts.gt;
    for (field, value) in [
        (at::EU_COUNT, gt.eu_count),
        (at::THREAD_COUNT, gt.thread_count),
        (at::SLICE_COUNT, gt.slice_count),
        (at::SUBSLICE_COUNT, gt.subslice_count),
        (at::DUAL_SUBSLICE_COUNT, gt.dual_subslice_count),
        (at::MAX_EU_PER_SUBSLICE, gt.max_eu_per_subslice),
        (at::MAX_SLICES, gt.max_slices),
        (at::MAX_SUBSLICES, gt.max_subslices),
        (at::MAX_DUAL_SUBSLICES, gt.max_dual_subslices),
        (at::THREADS_PER_EU, gt.threads_per_eu),
    ] {
        put_dword(&mut record, field, value);
    }
    let most = &gt.engine_maxima;
    for (at, value) in
        [most.render, most.compute, most.video, most.video_enhance, most.copy].into_iter().enumerate()
    {
        put_dword(&mut record, at::ENGINE_MAXIMA + at * 4, value);
    }
    let stages = &gt.stage_threads;
    for (at, value) in
        [stages.vertex, stages.hull, stages.domain, stages.geometry, stages.pixel, stages.vertex_pocs]
            .into_iter()
            .enumerate()
    {
        put_dword(&mut record, at::STAGE_THREADS + at * 4, value);
    }

    write_urb(&mut record, &facts.urb);

    shape::write(&mut record, &facts.cores);
    if facts.compute_engines > 0 {
        let engines = facts.compute_engines.min(MAX_COMPUTE_ENGINES);
        put_dword(&mut record, at::COMPUTE_ENGINE_MASK, (1 << engines) - 1);
        put_dword(&mut record, at::COMPUTE_ENGINE_COUNT, engines);
        record[at::COMPUTE_ENGINES_VALID] = 1;
    }

    put_dword(&mut record, at::KERNEL_DRIVER_CAPS, DRIVER_STORE_ENABLED);
    for (blocks, mask, count, valid) in [
        (at::VDBOX_INFO, facts.video_engines, VDBOX_COUNT, VDBOX_VALID),
        (at::VEBOX_INFO, facts.video_enhance_engines, VEBOX_COUNT, VEBOX_VALID),
    ] {
        for block in blocks {
            put_dword(&mut record, block, mask);
            put_dword(&mut record, block + count, mask.count_ones());
            record[block + valid] = 1;
        }
    }
    // The workaround table reads the feature table, so it comes after it, and the entries this
    // backend insists on after the table.
    let revision = platform.revision as u8;
    let card_data = match card_data::table(platform.product_family, platform.device_id, revision) {
        Some(table) => CardData::Built(fill_from_data(&mut record, facts, &table)),
        None => {
            set_features(&mut record, facts);
            CardData::Uncovered { device: platform.device_id, revision, feature_bits: feature_bits(&record) }
        }
    };
    let card = workarounds::Card {
        product_family: platform.product_family,
        device_id: platform.device_id,
        pci_revision: platform.revision as u8,
        render: platform.render_ip.workaround_ip(),
        media: facts.media_ip.and_then(IpWord::workaround_ip),
    };
    let outcome = workarounds::fill(&mut record, &card);
    for (entry, value) in [VIRTUAL_MACHINE_WORKAROUND, TILED_RESOURCES_WORKAROUND] {
        features::set_workaround(&mut record, entry, value);
    }
    if !facts.render_cache_keyed {
        features::set_workaround(&mut record, RENDER_CACHE_KEYING_WORKAROUND, 0);
    }
    let block = &mut record[at::PARTITION..at::PARTITION + partition::SIZE];
    partition::write(block, &partition::ours());
    record[at::FROM_VIRTUAL_MACHINE] = 1;
    record[at::SECURE_VIRTUAL_MACHINE] = 0;
    (record, Telling { workarounds: outcome, card_data })
}

/// The parts of the record the kernel driver's data gives a card it knows: the platform words, the
/// hwconfig fields and the feature table, with this backend's flags on top of the table.
fn fill_from_data(record: &mut [u8], facts: &RecordFacts, table: &card_data::Table) -> DataBuilt {
    let platform = &facts.platform;
    let data = table.platform;
    let mut built = DataBuilt {
        platform: data.name,
        device: platform.device_id,
        revision: platform.revision as u8,
        feature_bits: 0,
        hwconfig_keys: 0,
        defaults: Vec::new(),
        unknown: Vec::new(),
    };

    // The platform words.
    put_dword(record, at::PLATFORM_TYPE, data.platform_type);
    put_dword(record, at::DISPLAY_CORE, data.display_core);
    put_dword(record, at::GT_TYPE, KNOWN_CARD_GT_TYPE);
    put_word(record, at::SUBSYSTEM_VENDOR, facts.subsystem.0);
    put_word(record, at::SUBSYSTEM, facts.subsystem.1);
    put_word(record, at::REVISION_AGAIN, platform.revision);
    let media_core = facts.media_ip.and_then(|ip| {
        let core = card_data::media_core(ip.architecture() as u16, ip.release() as u16);
        if core.is_none() {
            built.unknown.push(format!("the media core of media {}.{:02}", ip.architecture(), ip.release()));
        }
        core
    });
    if let Some(ip) = facts.media_ip {
        put_dword(record, at::MEDIA_IP, ip.0);
    }
    put_dword(record, at::MEDIA_CORE, media_core.unwrap_or(0));
    // xe doesn't report the display IP: it is the platform's, at revision 0, as the workaround
    // table takes it.
    if let Some((architecture, release)) =
        workarounds::platform_display_ip(platform.product_family, platform.device_id)
    {
        put_dword(record, at::DISPLAY_IP, IpWord::new(architecture, release, 0).0);
        built.defaults.extend([workarounds::DISPLAY_IP_DEFAULT, workarounds::DISPLAY_REVISION_DEFAULT]);
    }
    if data.per_ip_cores {
        put_dword(record, at::DISPLAY_IP_CORE, data.display_core);
        for slot in 0..4 {
            put_dword(record, at::RENDER_IP_CORES + slot * 4, platform.render_core);
            put_dword(record, at::MEDIA_IP_CORES + slot * 4, media_core.unwrap_or(0));
        }
    }

    // Every hwconfig key the card gives, where the driver puts it. These come after this backend's
    // own fields, so a key the card gives wins over what was worked out without it.
    for &(key, value) in &facts.hwconfig {
        if key == BINDLESS_SURFACE_OFFSET_BITS_KEY {
            continue;
        }
        let places = card_data::hwconfig_places(key);
        for &place in places {
            put_dword(record, place, value);
        }
        built.hwconfig_keys += usize::from(!places.is_empty());
    }

    // The feature table: the driver's known bits, but the Direct3D 11 interface versions, which
    // stay this backend's; then the bits this record keeps clear; then this backend's flags.
    let ddi_word = (at::DDI_VERSIONS - features::TABLE) / 4;
    for (word, (&value, &known)) in table.features.iter().zip(&table.known).enumerate() {
        let known = if word == ddi_word { 0 } else { known };
        let place = features::TABLE + word * 4;
        let kept = dword(record, place).unwrap_or(0) & !known;
        put_dword(record, place, kept | value & known);
    }
    if card_data::is_not_vga(facts.pci_class) {
        for &bit in card_data::not_vga_clears() {
            features::set(record, features::bit("VGA-compatible", usize::from(bit)), false);
        }
    }
    let compression_bit = |feature: Feature| {
        [
            (features::RENDER_COMPRESSION.byte, features::RENDER_COMPRESSION.bit),
            (COMPRESSION_BIT_684.byte, COMPRESSION_BIT_684.bit),
            (COMPRESSION_BIT_686.byte, COMPRESSION_BIT_686.bit),
        ]
        .contains(&(feature.byte, feature.bit))
    };
    for feature in KEPT_CLEAR {
        if facts.compressed_card && compression_bit(feature) {
            continue;
        }
        features::set(record, feature, false);
    }
    set_features(record, facts);
    features::set(
        record,
        features::LOCAL_MEMORY_ALLOWS_4KB,
        facts.local_memory && facts.local_memory_small_pages,
    );

    built.defaults.extend([
        workarounds::GUEST_SETTINGS_DEFAULT,
        PCI_CAPABILITIES_DEFAULT,
        DISPLAY_FUSES_DEFAULT,
        CPU_DEFAULT,
    ]);
    if platform.product_family >= FUSE_WORD_FROM_FAMILY {
        built.defaults.push(FUSE_WORD_DEFAULT);
    }
    if SUBSYSTEM_DEVICES.contains(&platform.device_id) {
        built.defaults.push(SUBSYSTEM_DEFAULT);
    }
    built.feature_bits = feature_bits(record);
    built
}

/// The flags this backend sets: the memory model the core offers, hardware scheduling, Xe2's
/// tiling where the card has it, the engines the card has and the preemption Xe2 has. Compression is
/// kept off except on discrete Xe2+ cards whose FlatCCS self-test passed. On a card the kernel
/// driver's data covers these go on top of its table, and where they differ from it the comment says
/// so.
///
/// Five-level page tables are on only when the card has the address bits for them. The core's
/// addresses stop at 1 TiB, so a guest told it has five levels still never gets an address that
/// needs more than the first four; the card's own bits decide whether to say so.
fn set_features(record: &mut [u8], facts: &RecordFacts) {
    let compute = facts.compute_engines > 0;
    let flags: [(Feature, bool); 19] = [
        (features::PPGTT, true),
        (features::WDDM2_GPU_MMU, true),
        (features::WDDM2_64KB_PAGES, true),
        // The core's GPU addresses stop at 1 TiB, below where a process's own pointers live, so the
        // GPU can't share them. A real card says both.
        (features::SVM, false),
        (features::WDDM2_SVM, false),
        (features::LOCAL_MEMORY, facts.local_memory),
        (features::TILE_Y, false),
        (features::HW_SEMAPHORE_64, false),
        // The kernel driver's own table leaves this clear; Windows sets it later for a card that
        // schedules in hardware, as every card here is offered to the guest.
        (features::HW_SCHEDULING, true),
        (features::XE2_TILING, facts.xe2_tiling),
        // A real Xe2 or Xe3 card says this whatever xe gives.
        (features::PML5, facts.address_bits >= FIVE_LEVEL_ADDRESS_BITS),
        (features::WALKER_MTP, compute),
        // The engines are the ones xe gives. Alchemist G10's table has no compute ring, and every
        // Alchemist table says more than one compute engine.
        (features::CCS_RING, compute),
        (features::CCS_NODE, compute),
        (features::CCS_MULTI_INSTANCE, facts.compute_engines > 1),
        (features::BLITTER_RING, facts.copy_engine),
        (features::GPGPU_MID_BATCH_PREEMPT, compute),
        (features::GPGPU_THREAD_GROUP_PREEMPT, compute),
        // Compute-runtime takes mid-thread preemption to be the walker's. The kernel driver's own
        // table leaves this clear.
        (features::GPGPU_MID_THREAD_PREEMPT, compute),
    ];
    for (feature, on) in flags {
        features::set(record, feature, on);
    }
    for feature in features::PIPELINE_LEVELS.into_iter().chain(offered_ddi_versions(&facts.urb)) {
        features::set(record, feature, true);
    }
    // A real card says compression on every Xe2 and Xe3 card and most others.
    if facts.compressed_card {
        features::set(record, features::COMPRESSION[2], true);
        features::set(record, features::COMPRESSION[3], true);
    } else {
        for feature in features::COMPRESSION {
            features::set(record, feature, false);
        }
    }
}

/// The Direct3D 11 interface versions the record offers: every one a real card offers, when the
/// record has the stage limits Intel's OpenGL driver needs, and otherwise the newest alone.
///
/// Intel's OpenGL driver takes part only when the older versions are offered too. Offered the
/// newest alone it stays out, and a program gets Microsoft's OpenGL 1.1 in its place, which has no
/// pixel formats to choose by attribute, multisampled ones among them, so a program that asks for
/// one stops. Making a context, Intel's driver divides by the most URB entries of the vertex, hull,
/// domain and geometry stages, so on a record without them it would fail every program that uses
/// OpenGL rather than leave them Microsoft's.
fn offered_ddi_versions(urb: &Urb) -> Vec<Feature> {
    let stages = [urb.vertex, urb.hull, urb.domain, urb.geometry];
    if stages.iter().all(|stage| stage.max > 0) {
        features::every_ddi_version().collect()
    } else {
        vec![features::NEWEST_DDI_VERSION]
    }
}

/// What a record query asked for, for the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Asked {
    Count,
    Record { build_stamp: u32 },
    Refused(&'static str),
}

/// Answers a record query with `record`, keeping the guest's build stamp.
pub fn answer(record: &[u8], query: &VendorQuery<'_>, out: &mut Vec<u8>) -> (Status, Asked) {
    if query.size == COUNT_SIZE {
        out.extend_from_slice(&LINKED_ADAPTERS.to_le_bytes());
        return (Status::SUCCESS, Asked::Count);
    }
    if query.size < RECORD_SIZE {
        return (Status::INVALID_PARAMETER, Asked::Refused("shorter than one record"));
    }
    if query.size != RECORD_SIZE * LINKED_ADAPTERS as usize {
        return (Status::INVALID_PARAMETER, Asked::Refused("not the size of one record"));
    }
    let start = out.len();
    out.extend_from_slice(record);
    let build_stamp = dword(query.data, at::BUILD_STAMP).unwrap_or(0);
    put_dword(&mut out[start..], at::BUILD_STAMP, build_stamp);
    (Status::SUCCESS, Asked::Record { build_stamp })
}

/// The record's fields a log line names.
pub fn summary(record: &[u8]) -> RecordSummary {
    let field = |at| dword(record, at).unwrap_or(0);
    RecordSummary {
        product_family: field(at::PRODUCT_FAMILY),
        render_core: field(at::RENDER_CORE),
        device_id: field(at::DEVICE_ID) & 0xFFFF,
        render_ip: field(at::RENDER_IP),
        eu_count: field(at::EU_COUNT),
        virtual_machine: record.get(at::FROM_VIRTUAL_MACHINE).copied().unwrap_or(0),
        compression: features::COMPRESSION.iter().any(|&feature| features::is_set(record, feature)),
    }
}

/// The few fields of a record a person checks first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordSummary {
    pub product_family: u32,
    pub render_core: u32,
    pub device_id: u32,
    pub render_ip: u32,
    pub eu_count: u32,
    pub virtual_machine: u8,
    pub compression: bool,
}

impl std::fmt::Display for RecordSummary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "product_family={} render_core={:#x} device={:#06x} render_ip={:#x} eus={} vm={} compression={}",
            self.product_family,
            self.render_core,
            self.device_id,
            self.render_ip,
            self.eu_count,
            self.virtual_machine,
            if self.compression { "on" } else { "off" }
        )
    }
}

#[cfg(test)]
#[path = "record_data_tests.rs"]
mod data_tests;
#[cfg(test)]
#[path = "record_tests.rs"]
mod tests;
