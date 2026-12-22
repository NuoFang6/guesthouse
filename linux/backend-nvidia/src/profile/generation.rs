//! What changes with a GPU's architecture. Class numbers are in the open kernel module's headers.

use super::guest::{ChannelObject, GuestBranch};
use crate::depth::DepthKinds;
use crate::page_kind::PageKinds;

/// One class bound to a channel, and the size of its parameters.
pub type ChannelClass = (u32, usize);

/// An engine's index in the RM's list of its kind, and the node type the guest's driver knows it by.
pub type IndexedNode = (usize, u32);

/// A node listed with no type in the record. The field stays at zero.
pub const NODE_TYPE_NOT_SET: u32 = 0;

/// The node type of each engine that gets a node, by engine. An engine that isn't here gets no node,
/// so the guest doesn't see it and nothing reaches it.
#[derive(Debug, PartialEq, Eq)]
pub struct EngineNodes {
    /// The display's node, straight after graphics, if the guest gets one. It takes no work here.
    pub overlay: Option<u32>,
    pub decode: &'static [IndexedNode],
    pub encode: &'static [IndexedNode],
    pub optical_flow: &'static [IndexedNode],
    /// The class of a channel on an optical flow engine, where contexts can be made on its nodes.
    /// With none, they're only listed.
    pub optical_flow_class: Option<u32>,
    pub jpeg: &'static [IndexedNode],
    /// Whether contexts and channels can be made on the video nodes. If not, they're only listed,
    /// and none of their commands reach the card.
    pub video_runs: bool,
    /// Whether Vulkan's contexts on the video nodes get the engine's channel, as any other context
    /// there does. If not, they get copy channels, as Vulkan's video queue families can also
    /// transfer, and Vulkan Video's commands then go to a copy engine.
    pub vulkan_video_runs: bool,
}

/// The record's flags for video. All zero, the guest's video runtimes offer no decoders. The record's
/// fourth caps word gets the bits of the generation's graphics, channel and copy classes on top.
#[derive(Debug, PartialEq, Eq)]
pub struct VideoRecordFlags {
    /// Four words with a bit for each class a card can have. The guest's runtimes choose the
    /// decoders and encoders they offer from these, and each generation has its own classes, so it
    /// has its own words.
    pub caps: [u32; 4],
    /// A bit for each decoder the guest may use: the RM's engine number less
    /// `FIRST_ENGINE_IN_DECODER_FLAGS`.
    pub decoder: EngineFlags,
    /// The same for encoders, from `FIRST_ENGINE_IN_ENCODER_FLAGS`.
    pub encoder: EngineFlags,
}

impl VideoRecordFlags {
    /// The decoder byte, on a card whose decoder nodes run on these of the RM's engines.
    pub fn decoder_byte(&self, engines: impl Iterator<Item = u32>) -> u8 {
        self.decoder.byte(FIRST_ENGINE_IN_DECODER_FLAGS, engines)
    }

    /// The same for the encoder byte.
    pub fn encoder_byte(&self, engines: impl Iterator<Item = u32>) -> u8 {
        self.encoder.byte(FIRST_ENGINE_IN_ENCODER_FLAGS, engines)
    }
}

/// Where the decoder byte's or the encoder byte's bits come from.
#[derive(Debug, PartialEq, Eq)]
pub enum EngineFlags {
    /// The same on every card of the generation.
    Fixed(u8),
    /// A bit for each engine a node on this card runs on, for a generation whose chips differ in
    /// how many they have. An engine whose number the byte has no bit for gets none.
    FromNodes,
}

impl EngineFlags {
    fn byte(&self, first: u32, engines: impl Iterator<Item = u32>) -> u8 {
        match self {
            Self::Fixed(byte) => *byte,
            Self::FromNodes => engines
                .filter_map(|engine| 1u8.checked_shl(engine.checked_sub(first)?))
                .fold(0, |byte, bit| byte | bit),
        }
    }
}

/// The decoder and encoder bytes are the third and fourth of a mask of the RM's engine numbers, so
/// they start at these engines.
const FIRST_ENGINE_IN_DECODER_FLAGS: u32 = 16;
const FIRST_ENGINE_IN_ENCODER_FLAGS: u32 = 24;

/// What a generation changes.
#[derive(Debug, PartialEq, Eq)]
pub struct Generation {
    pub name: &'static str,
    /// The architecture numbers the RM reports for this generation.
    pub architectures: &'static [u32],
    pub channel_class: u32,
    pub copy_class: u32,
    pub video_decode_class: u32,
    pub video_encode_class: u32,
    pub usermode_class: u32,
    /// The compute class, one of `graphics_classes`. Its objects are what the RM maps as a SKED page.
    pub compute_class: u32,
    /// What graphics channels bind, in subchannel order, which the guest's commands assume.
    pub graphics_classes: &'static [ChannelClass],
    /// The class of each object a guest's channel starts with.
    pub channel_objects: &'static [(ChannelObject, u32)],
    /// The shader instruction set the guest's user-mode drivers use, by the SM version the RM reports.
    /// An SM version that isn't here has never been run, so the backend refuses it and doesn't guess.
    pub shader_sets: &'static [(u32, u32)],
    pub nodes: EngineNodes,
    /// What every copy node's record says, or `None` to ask the card about each copy engine. Each
    /// bit can go alone, but a guest with none of them failed its Vulkan test.
    pub copy_node_flags: Option<u32>,
    pub video_record_flags: VideoRecordFlags,
    /// Which surfaces get a depth kind for their memory.
    pub depth_kinds: DepthKinds,
    /// Whether a map of depth memory sets a page kind of its own.
    pub page_kinds: PageKinds,
    /// Guest branches this generation has been run with. On any other the backend still starts, and
    /// says so in the log.
    pub run_on_guest_branches: &'static [&'static str],
    /// Whether channel control blocks (USERD) must sit in video memory rather than host pages.
    /// Turing, Ampere and Ada only store 40 physical address bits for USERD, which Linux's IOMMU
    /// exceeds with 47-bit IOVAs once the 32-bit IOVA pool fills up. Video memory addresses stay
    /// inside the card's VRAM range (well under 40 bits).
    pub userd_in_video_memory: bool,
}

const BLACKWELL_DMA_COPY_B: u32 = 0xCAB5;
const BLACKWELL_B: u32 = 0xCE97;
const BLACKWELL_COMPUTE_B: u32 = 0xCEC0;
const BLACKWELL_INLINE_TO_MEMORY_A: u32 = 0xCD40;
const ADA_A: u32 = 0xC997;
const ADA_COMPUTE_A: u32 = 0xC9C0;
const AMPERE_B: u32 = 0xC797;
const AMPERE_COMPUTE_B: u32 = 0xC7C0;
const AMPERE_DMA_COPY_B: u32 = 0xC7B5;
const TURING_A: u32 = 0xC597;
const TURING_COMPUTE_A: u32 = 0xC5C0;
const TURING_DMA_COPY_A: u32 = 0xC5B5;
const KEPLER_INLINE_TO_MEMORY_B: u32 = 0xA140;
const FERMI_TWOD_A: u32 = 0x902D;
const DEFERRED_API: u32 = super::super::rm::classes::DEFERRED_API;

/// With this bit of the first word clear, NVENC opens on a Direct3D 11 device but can't set up an
/// encoder.
const BLACKWELL_VIDEO_ENCODER_SETUP: u32 = 1 << 24;
/// With this bit of the second word clear, Direct3D 11 doesn't list the encoder's profile, and NVENC
/// can't open on a Direct3D 11 device, which is what Sunshine uses.
const BLACKWELL_VIDEO_ENCODER: u32 = 1 << 26;
/// With this bit of the third word clear, Direct3D 11 offers no video decoders at all.
const BLACKWELL_VIDEO_DECODERS: u32 = 1 << 20;
/// The fourth word comes from the generation's classes, as on every generation (record::build).
const BLACKWELL_VIDEO_CAPS: [u32; 4] =
    [BLACKWELL_VIDEO_ENCODER_SETUP, BLACKWELL_VIDEO_ENCODER, BLACKWELL_VIDEO_DECODERS, 0];
/// Either bit is enough, and with it at zero, making a decoder fails as out of memory.
const BLACKWELL_DECODER_FLAGS: u8 = 0x48;
/// The byte after it, for the encoder. At zero, NVENC opens on a Direct3D 11 device and then fails
/// to set up an encoder. Bit 5 would do as well as this one.
const BLACKWELL_ENCODER_FLAGS: u8 = 0x10;

/// Blackwell.
pub const BLACKWELL: Generation = Generation {
    name: "Blackwell",
    architectures: &[0x1A0, 0x1B0],
    channel_class: 0xCA6F,
    copy_class: BLACKWELL_DMA_COPY_B,
    video_decode_class: 0xCFB0,
    video_encode_class: 0xCFB7,
    usermode_class: 0xC761,
    compute_class: BLACKWELL_COMPUTE_B,
    graphics_classes: &[
        (BLACKWELL_B, 16),
        (BLACKWELL_COMPUTE_B, 16),
        (BLACKWELL_INLINE_TO_MEMORY_A, 16),
        (FERMI_TWOD_A, 16),
        (BLACKWELL_DMA_COPY_B, 8),
        (DEFERRED_API, 1),
    ],
    channel_objects: &[
        (ChannelObject::InlineToMemory, BLACKWELL_INLINE_TO_MEMORY_A),
        (ChannelObject::Graphics, BLACKWELL_B),
        (ChannelObject::TwoD, FERMI_TWOD_A),
    ],
    shader_sets: &[(0xA04, 0x9004)],
    nodes: EngineNodes {
        overlay: None,
        decode: &[(0, 0x1A), (3, 0x22)],
        encode: &[(1, 0x14), (2, 0x15), (3, 0x36)],
        optical_flow: &[(0, 0x21)],
        optical_flow_class: None,
        jpeg: &[(3, 0x27)],
        video_runs: true,
        vulkan_video_runs: false,
    },
    copy_node_flags: Some(0x1A0),
    video_record_flags: VideoRecordFlags {
        caps: BLACKWELL_VIDEO_CAPS,
        decoder: EngineFlags::Fixed(BLACKWELL_DECODER_FLAGS),
        encoder: EngineFlags::Fixed(BLACKWELL_ENCODER_FLAGS),
    },
    depth_kinds: DepthKinds::AsStated,
    page_kinds: PageKinds::NotCarried,
    run_on_guest_branches: &["617"],
    userd_in_video_memory: false,
};

const OVERLAY_NODE: u32 = 0x02;

// The nodes these generations list go in the order of the card's own list, overlay included.

/// Ada's decoder, encoders and optical flow engine take work. The node types are the ones the other
/// generations have for the same engines: the second encoder's is Blackwell's, and the rest are
/// Ampere's. Ada's chips differ in how many encoders they have, and the second gets its node only on
/// a card that lists it.
///
/// Vulkan's contexts get the engine's channel and the optical flow engine takes a context, both for
/// the reasons Ampere's do, below. A program that copies on a video queue family hasn't been run, and
/// neither has a program's own work on the optical flow engine.
const ADA_NODES: EngineNodes = EngineNodes {
    overlay: Some(OVERLAY_NODE),
    decode: &[(0, 0x1A)],
    encode: &[(0, 0x13), (1, 0x14)],
    optical_flow: &[(0, 0x21)],
    optical_flow_class: Some(0xC9FA),
    jpeg: &[],
    video_runs: true,
    vulkan_video_runs: true,
};
/// Ampere's decoder and encoder take work, which has run on a GA102. The decoder's node type is the
/// one Blackwell's first decoder has, and the encoder's is the first encoder's, as in Turing's list.
///
/// Vulkan's contexts on them get the engine's channel. With these nodes running, the guest's driver
/// offers Vulkan Video, and its commands are the decoder's and the encoder's own: on a copy channel
/// they are illegal methods (Xid 32), and the queue never reaches its fence. On the GA102, ffmpeg
/// decoded H.264 and encoded H.264 and HEVC through Vulkan Video this way. What Vulkan sends to the
/// video node a program doesn't use, which is semaphore releases, ran on the engine's channel too.
/// A program that copies on a video queue family hasn't been run.
///
/// The optical flow engine takes a context. Refused one, the guest's driver reports its device as
/// lost when a Direct3D 12 encoder opens. Given one, ffmpeg's Direct3D 12 encoders ran on the GA102,
/// H.264 and HEVC with I and P pictures, and sent that node no work. Its class is the one the open
/// headers have for Ampere, which the card lists. The card check made a channel of it on the GA102's
/// engine, and its semaphore release ran, as on the decoder and encoder. A program's own work there
/// hasn't been run.
const AMPERE_NODES: EngineNodes = EngineNodes {
    overlay: Some(OVERLAY_NODE),
    decode: &[(0, 0x1A)],
    encode: &[(0, 0x13)],
    optical_flow: &[(0, 0x21)],
    optical_flow_class: Some(0xC7FA),
    jpeg: &[],
    video_runs: true,
    vulkan_video_runs: true,
};
/// Turing's video nodes take no context, so none of their commands reach the card, and the record's
/// flags tell the guest's runtimes not to offer them.
const TURING_NODES: EngineNodes = EngineNodes {
    overlay: Some(OVERLAY_NODE),
    decode: &[(0, NODE_TYPE_NOT_SET)],
    encode: &[(0, 0x13)],
    optical_flow: &[],
    optical_flow_class: None,
    jpeg: &[],
    video_runs: false,
    vulkan_video_runs: false,
};
const NO_VIDEO_FLAGS: VideoRecordFlags =
    VideoRecordFlags { caps: [0; 4], decoder: EngineFlags::Fixed(0), encoder: EngineFlags::Fixed(0) };

// The first three words have a bit for each class as well, and Ampere's have the bits of the classes
// the guest's video runtimes use: its copy, decoder, compute and encoder classes. They aren't from
// the table in record::builder, which has the fourth word's bits only, for graphics, channel and
// copy classes. They are what NVIDIA's driver gives a card that lists these classes, in the words
// and rows that table leaves out, so they are constants here, and each was taken out in turn on a
// GA102 to see what it stops. Blackwell's words on an Ampere card name Blackwell's compute class:
// NVENC on a Direct3D 11 device then sends a compute program for Blackwell's shaders, which the card
// refuses, and the picture is black.

/// The copy class, in the first word. With this bit clear, NVENC opens on a Direct3D 11 device but
/// can't set up an encoder.
const AMPERE_VIDEO_COPY_CLASS: u32 = 1 << 28;
/// The decoder's class, in the first word. With this bit clear, decoding on a Direct3D 11 device
/// doesn't start.
const AMPERE_VIDEO_DECODER_CLASS: u32 = 1 << 8;
/// The compute class, in the second word. With this bit clear, NVENC on a Direct3D 11 device fails
/// with a generic error.
const AMPERE_VIDEO_COMPUTE_CLASS: u32 = 1 << 20;
/// The encoder's class, in the third word. With this bit clear, NVENC finds no encode device behind
/// a Direct3D 11 device.
const AMPERE_VIDEO_ENCODER_CLASS: u32 = 1 << 8;
/// The fourth word comes from the generation's classes, as on every generation (record::build).
const AMPERE_VIDEO_CAPS: [u32; 4] = [
    AMPERE_VIDEO_COPY_CLASS | AMPERE_VIDEO_DECODER_CLASS,
    AMPERE_VIDEO_COMPUTE_CLASS,
    AMPERE_VIDEO_ENCODER_CLASS,
    0,
];
/// The RM's numbers for the one decoder and the one encoder an Ampere card has.
const AMPERE_RM_DECODER: u32 = 0x13;
const AMPERE_RM_ENCODER: u32 = 0x1B;
/// At zero, Direct3D 11 can't make a decoder.
const AMPERE_DECODER_FLAGS: u8 = 1 << (AMPERE_RM_DECODER - FIRST_ENGINE_IN_DECODER_FLAGS);
/// At zero, NVENC on a Direct3D 11 device fails with a generic error.
const AMPERE_ENCODER_FLAGS: u8 = 1 << (AMPERE_RM_ENCODER - FIRST_ENGINE_IN_ENCODER_FLAGS);

/// Ada's words, for Ada's classes and no other generation's. Of Ampere's bits only the copy class's is
/// here, as Ada keeps that class and has a decoder, compute and encoder class of its own. The fourth
/// word comes from the generation's classes, as on every generation (record::build).
const ADA_VIDEO_CAPS: [u32; 4] = [0x1020_0020, 0x2180_0000, 0x2080_2080, 0];

/// Ada, which keeps Ampere's channel, copy and doorbell classes. Experimental. A tester ran video on
/// an RTX 4080, an AD103 with two encoders, with an earlier build: NVENC with H.264, HEVC and AV1,
/// decoding of all three, Vulkan Video, Direct3D 12's encoders without B pictures, and Media
/// Foundation. This code has run on the pretend cards only, and no build has run video on a chip with
/// one encoder.
pub const ADA: Generation = Generation {
    name: "Ada",
    architectures: &[0x190],
    channel_class: 0xC56F,
    copy_class: AMPERE_DMA_COPY_B,
    video_decode_class: 0xC9B0,
    video_encode_class: 0xC9B7,
    usermode_class: 0xC561,
    compute_class: ADA_COMPUTE_A,
    graphics_classes: &[
        (ADA_A, 16),
        (ADA_COMPUTE_A, 16),
        (KEPLER_INLINE_TO_MEMORY_B, 16),
        (FERMI_TWOD_A, 16),
        (AMPERE_DMA_COPY_B, 8),
        (DEFERRED_API, 1),
    ],
    channel_objects: &[
        (ChannelObject::InlineToMemory, KEPLER_INLINE_TO_MEMORY_B),
        (ChannelObject::Graphics, ADA_A),
        (ChannelObject::TwoD, FERMI_TWOD_A),
    ],
    shader_sets: &[(0x809, 0x7005)],
    nodes: ADA_NODES,
    copy_node_flags: None,
    video_record_flags: VideoRecordFlags {
        caps: ADA_VIDEO_CAPS,
        decoder: EngineFlags::FromNodes,
        encoder: EngineFlags::FromNodes,
    },
    depth_kinds: DepthKinds::Always,
    page_kinds: PageKinds::InEntries,
    run_on_guest_branches: &["617"],
    userd_in_video_memory: true,
};

/// Ampere's 30 series, the GA10x chips. Experimental. The GA100 has no graphics class, and reports
/// another SM version, so it's refused. Video has run on a GA102: NVENC with H.264 and HEVC, through
/// CUDA and on a Direct3D 11 device, Direct3D 11's decoders, Vulkan Video, and Direct3D 12's encoders
/// without B pictures.
pub const AMPERE: Generation = Generation {
    name: "Ampere",
    architectures: &[0x170],
    channel_class: 0xC56F,
    copy_class: AMPERE_DMA_COPY_B,
    video_decode_class: 0xC7B0,
    video_encode_class: 0xC7B7,
    usermode_class: 0xC561,
    compute_class: AMPERE_COMPUTE_B,
    graphics_classes: &[
        (AMPERE_B, 16),
        (AMPERE_COMPUTE_B, 16),
        (KEPLER_INLINE_TO_MEMORY_B, 16),
        (FERMI_TWOD_A, 16),
        (AMPERE_DMA_COPY_B, 8),
        (DEFERRED_API, 1),
    ],
    channel_objects: &[
        (ChannelObject::InlineToMemory, KEPLER_INLINE_TO_MEMORY_B),
        (ChannelObject::Graphics, AMPERE_B),
        (ChannelObject::TwoD, FERMI_TWOD_A),
    ],
    shader_sets: &[(0x806, 0x7002)],
    nodes: AMPERE_NODES,
    copy_node_flags: None,
    video_record_flags: VideoRecordFlags {
        caps: AMPERE_VIDEO_CAPS,
        decoder: EngineFlags::Fixed(AMPERE_DECODER_FLAGS),
        encoder: EngineFlags::Fixed(AMPERE_ENCODER_FLAGS),
    },
    depth_kinds: DepthKinds::Always,
    page_kinds: PageKinds::InEntries,
    run_on_guest_branches: &["617"],
    userd_in_video_memory: true,
};

/// Turing, the 20 and 16 series. Experimental. Each SM version needs its own row in `shader_sets`, so
/// a chip that reports another one is refused. A GTX 1660 SUPER reports SM 0x703 and an RTX 2080
/// 0x705, and each has the set NVIDIA's Windows driver gives a card of that version. The TU117's encoder has another class, 0xB4B7, which
/// makes no difference while encoders take no context.
pub const TURING: Generation = Generation {
    name: "Turing",
    architectures: &[0x160],
    channel_class: 0xC46F,
    copy_class: TURING_DMA_COPY_A,
    video_decode_class: 0xC4B0,
    video_encode_class: 0xC4B7,
    usermode_class: 0xC461,
    compute_class: TURING_COMPUTE_A,
    graphics_classes: &[
        (TURING_A, 16),
        (TURING_COMPUTE_A, 16),
        (KEPLER_INLINE_TO_MEMORY_B, 16),
        (FERMI_TWOD_A, 16),
        (TURING_DMA_COPY_A, 8),
        (DEFERRED_API, 1),
    ],
    channel_objects: &[
        (ChannelObject::InlineToMemory, KEPLER_INLINE_TO_MEMORY_B),
        (ChannelObject::Graphics, TURING_A),
        (ChannelObject::TwoD, FERMI_TWOD_A),
    ],
    shader_sets: &[(0x703, 0x6000), (0x705, 0x6001)],
    nodes: TURING_NODES,
    copy_node_flags: None,
    video_record_flags: NO_VIDEO_FLAGS,
    depth_kinds: DepthKinds::Always,
    page_kinds: PageKinds::InEntries,
    run_on_guest_branches: &[],
    userd_in_video_memory: true,
};

const GENERATIONS: [&Generation; 4] = [&BLACKWELL, &ADA, &AMPERE, &TURING];

/// The profile for an architecture number, if this build has one.
pub fn generation_for(architecture: u32) -> Option<&'static Generation> {
    GENERATIONS.iter().copied().find(|generation| generation.architectures.contains(&architecture))
}

/// The class behind each handle the guest's driver uses, by (handle, class). The guest's branch gives
/// the handles, and the card's generation the classes.
pub fn guest_channel_classes(guest: &GuestBranch, generation: &Generation) -> Vec<(u32, u32)> {
    let class_of = |object| generation.channel_objects.iter().find(|known| known.0 == object);
    let found = guest.channel_handles.iter();
    found.filter_map(|&(handle, object)| class_of(object).map(|&(_, class)| (handle, class))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fixed_byte_is_the_same_on_every_card() {
        let flags = &AMPERE.video_record_flags;
        assert_eq!(flags.decoder_byte([].into_iter()), AMPERE_DECODER_FLAGS);
        assert_eq!(flags.encoder_byte([0x1C, 0x1D].into_iter()), AMPERE_ENCODER_FLAGS);
    }

    #[test]
    fn a_byte_from_the_nodes_has_a_bit_for_each_engine_it_can_name() {
        let flags = &ADA.video_record_flags;
        assert_eq!(flags.decoder_byte([0x13, 0x16].into_iter()), 1 << 3 | 1 << 6);
        assert_eq!(flags.encoder_byte([0x1B, 0x1C].into_iter()), 1 << 3 | 1 << 4);
        assert_eq!(flags.encoder_byte([].into_iter()), 0);
        assert_eq!(flags.encoder_byte([0x1B, 0x3F, 0x13].into_iter()), 1 << 3, "none past either end");
    }
}
