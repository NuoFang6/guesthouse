//! The video engines of two pretend Ada cards, one with two encoders and one with one: their nodes,
//! what the record says of them, and the channel each context ends on. The other generations' pretend
//! cards are held to what they gave before Ada had video. Nothing here goes near a card.

#![cfg(target_os = "linux")]

use guesthouse_backend::{Backend, Status, VendorQuery};
use guesthouse_backend_nvidia::NvidiaBackend;
use guesthouse_backend_nvidia::answers::nodes::{Node, node_entry, node_list, node_metadata};
use guesthouse_backend_nvidia::fake_guest::{message, start_on_card};
use guesthouse_backend_nvidia::profile::{ADA, AMPERE, BLACKWELL, GUEST_617, Generation, TURING};
use guesthouse_backend_nvidia::pushbuffer::{RingEntry, ZERO_EXTENDED_BASE, ring_entry};
use guesthouse_backend_nvidia::rm::classes::{CHANNEL_GROUP, ENGINE_COPY_0};
use guesthouse_backend_nvidia::rm::fake::{Call, FakeRm};
use guesthouse_backend_nvidia::rm::fake_card::{
    FAKE_ADA, FAKE_ADA_ONE_ENCODER, FAKE_AMPERE, FAKE_BLACKWELL, FAKE_TURING, FakeCard,
};
use guesthouse_backend_standin::SparseMemory;
use guesthouse_core::{Answer, Config, MemoryLimits, ReplyTicket, Session};
use guesthouse_messages::wire::{set_u32, set_u64, u32_at};
use guesthouse_messages::{Command, HEADER_SIZE};
use std::time::Duration;

const LAYOUT: &guesthouse_backend_nvidia::profile::RecordLayout = &GUEST_617.record;
const RECORD_QUERY: u32 = 0;
const NODE_ENTRY_SIZE: usize = 40;

const WINDOW: u64 = 1 << 40;
const WINDOW_END: u64 = WINDOW + (1 << 30);
const TICKET: Option<ReplyTicket> = Some(ReplyTicket { channel: 1, transaction: 9 });

// The fields of a submission's private data, with a list inside it.
const LIST_OFFSET_FIELD: usize = 0x0C;
const ENTRIES_FIELD: usize = 0x14;
const LIST_AT: usize = 0x84;
const WORK_ADDRESS: u64 = 0x1000;
const WORK_WORDS: u32 = 4;
/// Where a request for a context says what the guest's runtime wants it for.
const CONTEXT_CLIENT_FIELD: usize = 0x2C;
const NO_CLIENT: u32 = 0;
const VULKAN_CLIENT: u32 = 4;
const CLIENTS: [u32; 2] = [NO_CLIENT, VULKAN_CLIENT];

/// Where a channel group's and a channel's parameters name the engine.
const GROUP_ENGINE_FIELD: usize = 0x0C;
const CHANNEL_ENGINE_FIELD: usize = 0x88;
/// The size of a video class's parameters, which they start with. Whether others may share the engine
/// and which of its kind it is come after.
const VIDEO_CLASS_PARAMS_SIZE: u32 = 12;

// The RM's engine numbers, as `cl2080_notification.h` has them.
const RM_DECODER: u32 = 0x13;
const RM_ENCODER: u32 = 0x1B;
const RM_SECOND_ENCODER: u32 = 0x1C;
const RM_THIRD_ENCODER: u32 = 0x1D;
const RM_OPTICAL_FLOW: u32 = 0x33;

// Ada's classes, as `clc9b0.h`, `clc9b7.h` and `clc9fa.h` have them.
const ADA_DECODER: u32 = 0xC9B0;
const ADA_ENCODER: u32 = 0xC9B7;
const ADA_OPTICAL_FLOW: u32 = 0xC9FA;

/// A video node: its place in the guest's list, its type, and the channel its contexts get.
struct VideoNode {
    node: u32,
    kind: u32,
    rm_engine: u32,
    class: u32,
    /// Which of its kind the engine is.
    instance: u32,
}

const fn video(node: u32, kind: u32, rm_engine: u32, class: u32, instance: u32) -> VideoNode {
    VideoNode { node, kind, rm_engine, class, instance }
}

/// A pretend Ada card and what its guest should get.
struct AdaCard {
    card: &'static FakeCard,
    /// The type of each node, in the order the guest is told them.
    kinds: &'static [u32],
    video: &'static [VideoNode],
    encoder_flags: u8,
}

const TWO_ENCODERS: AdaCard = AdaCard {
    card: &FAKE_ADA,
    kinds: &[0x01, 0x02, 0x1A, 0x0B, 0x0C, 0x0A, 0x13, 0x14, 0x21, 0x1C, 0x1D, 0x0E, 0x0F, 0x10, 0x3B],
    video: &[
        video(2, 0x1A, RM_DECODER, ADA_DECODER, 0),
        video(6, 0x13, RM_ENCODER, ADA_ENCODER, 0),
        video(7, 0x14, RM_SECOND_ENCODER, ADA_ENCODER, 1),
        video(8, 0x21, RM_OPTICAL_FLOW, ADA_OPTICAL_FLOW, 0),
    ],
    encoder_flags: 0x18,
};

const ONE_ENCODER: AdaCard = AdaCard {
    card: &FAKE_ADA_ONE_ENCODER,
    kinds: &[0x01, 0x02, 0x1A, 0x0B, 0x0C, 0x0A, 0x13, 0x21, 0x1C, 0x1D, 0x0E, 0x0F, 0x10, 0x3B],
    video: &[
        video(2, 0x1A, RM_DECODER, ADA_DECODER, 0),
        video(6, 0x13, RM_ENCODER, ADA_ENCODER, 0),
        video(7, 0x21, RM_OPTICAL_FLOW, ADA_OPTICAL_FLOW, 0),
    ],
    encoder_flags: 0x08,
};

const ADA_CARDS: [AdaCard; 2] = [TWO_ENCODERS, ONE_ENCODER];
/// The first copy node on both.
const COPY_NODE: u32 = 3;

fn nodes_of(card: &FakeCard, generation: &Generation) -> Vec<Node> {
    node_list(card.engines, Some(card.graphics_copy), &generation.nodes)
}

fn started(card: &FakeCard) -> NvidiaBackend<FakeRm> {
    let backend = start_on_card(FakeRm::new(), card, card.device as u16);
    backend.map_err(|refusal| refusal.0).expect("the pretend card passes")
}

fn record(card: &FakeCard) -> Vec<u8> {
    let mut out = Vec::new();
    let query = VendorQuery {
        kind: RECORD_QUERY,
        size: LAYOUT.size,
        data: &[],
        process_is_32_bit: false,
        program: "",
    };
    assert_eq!(started(card).answers().answer(&query, &mut out), Some(Status::SUCCESS));
    out
}

fn video_words(record: &[u8]) -> Vec<u32> {
    (0..4).map(|index| u32_at(record, LAYOUT.video_caps + index * 4).unwrap()).collect()
}

/// The record's decoder and encoder bytes.
fn engine_bytes(card: &FakeCard) -> (u8, u8) {
    let record = record(card);
    (record[LAYOUT.decoder_flags], record[LAYOUT.encoder_flags])
}

type Guest = Session<NvidiaBackend<FakeRm>, SparseMemory>;

fn send(session: &mut Guest, message: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    assert_eq!(session.handle_message(message, TICKET, &mut out), Answer::Now);
    out
}

fn guest_on(card: &FakeCard) -> Guest {
    let backend = started(card);
    let limits = MemoryLimits::new(backend.facts(), None, 16 << 30);
    let mut config = Config::new(limits);
    config.frame_wait = Duration::ZERO;
    let mut session = Session::new(backend, SparseMemory::new(WINDOW_END), config);
    let mut io_space = message(Command::SetIoSpace, HEADER_SIZE + 16);
    set_u64(&mut io_space, HEADER_SIZE, WINDOW);
    send(&mut session, &io_space);
    session
}

/// A context on a node, from a runtime that says what it is for, or `None` if it's refused.
fn context_on(session: &mut Guest, node: u32, client: u32) -> Option<u32> {
    let mut request = message(Command::CreateContext, 0x34);
    set_u32(&mut request, 0x20, node);
    set_u32(&mut request, CONTEXT_CLIENT_FIELD, client);
    u32_at(&send(session, &request), 0x18).ok().filter(|&context| context != 0)
}

/// A hardware queue on a context, and a submission to it with these ring entries as its list.
fn submit(session: &mut Guest, context: u32, entries: &[u64]) -> u32 {
    let mut request = message(Command::CreateHardwareQueue, 0x44 + 0x80);
    set_u32(&mut request, 0x38, context);
    set_u32(&mut request, 0x40, 0x80);
    let queue = u32_at(&send(session, &request), 0x1C).unwrap();

    let mut private = vec![0; LIST_AT];
    set_u32(&mut private, LIST_OFFSET_FIELD, LIST_AT as u32);
    set_u32(&mut private, ENTRIES_FIELD, entries.len() as u32);
    entries.iter().for_each(|entry| private.extend_from_slice(&entry.to_le_bytes()));
    let mut submission = message(Command::SubmitToHardwareQueue, 0x50);
    set_u32(&mut submission, 0x18, queue);
    set_u64(&mut submission, 0x20, 1);
    submission.extend_from_slice(&private);
    send(session, &submission);
    queue
}

/// A channel the RM was asked for, and what was made on it.
#[derive(Debug, PartialEq, Eq)]
struct Made {
    group_engine: u32,
    channel_engine: u32,
    /// Each object's class and parameters.
    objects: Vec<(u32, Vec<u8>)>,
}

/// Every channel of this generation's class, with the group it's in and the objects on it.
fn channels_made(session: &Guest, generation: &Generation) -> Vec<Made> {
    let calls = &session.backend().device().rm.calls;
    let on = |wanted: u32| {
        calls.iter().filter_map(move |call| match call {
            Call::Alloc { parent, class, params, .. } if *parent == wanted => Some((*class, params.clone())),
            _ => None,
        })
    };
    let mut made = Vec::new();
    for call in calls {
        let Call::Alloc { parent, handle, class, params } = call else { continue };
        if *class != generation.channel_class {
            continue;
        }
        let group = calls.iter().find_map(|call| match call {
            Call::Alloc { handle, class: CHANNEL_GROUP, params, .. } if handle == parent => Some(params),
            _ => None,
        });
        made.push(Made {
            group_engine: u32_at(group.expect("a channel is in a group"), GROUP_ENGINE_FIELD).unwrap(),
            channel_engine: u32_at(params, CHANNEL_ENGINE_FIELD).unwrap(),
            objects: on(*handle).collect(),
        });
    }
    made
}

/// The one channel a context on this node gets once it sends work, or `None` if it gets no context.
fn channel_of_a_context(card: &FakeCard, generation: &Generation, node: u32, client: u32) -> Option<Made> {
    let mut session = guest_on(card);
    let context = context_on(&mut session, node, client)?;
    submit(&mut session, context, &[ring_entry(WORK_ADDRESS, WORK_WORDS)]);
    assert_eq!(session.backend().device().rm.doorbells().len(), 1, "node {node} ran its work");
    let mut made = channels_made(&session, generation);
    assert_eq!(made.len(), 1, "node {node}: {made:x?}");
    made.pop()
}

/// A channel on a video engine, with that engine's class alone.
fn on_video_engine(rm_engine: u32, class: u32, instance: u32) -> Made {
    let words = [VIDEO_CLASS_PARAMS_SIZE, 0, instance];
    let params = words.iter().flat_map(|word| word.to_le_bytes()).collect();
    Made { group_engine: rm_engine, channel_engine: rm_engine, objects: vec![(class, params)] }
}

#[test]
fn adas_nodes_come_in_order_with_the_types_the_guests_driver_knows() {
    for ada in &ADA_CARDS {
        let nodes = nodes_of(ada.card, &ADA);
        let kinds: Vec<u32> = nodes.iter().map(|node| node.kind).collect();
        assert_eq!(kinds, ada.kinds, "{}", ada.card.name);
        let record = record(ada.card);
        assert_eq!(u32_at(&record, LAYOUT.node_count), Ok(ada.kinds.len() as u32));
        for (ordinal, kind) in ada.kinds.iter().enumerate() {
            let at = LAYOUT.node_entries + ordinal * NODE_ENTRY_SIZE;
            assert_eq!(u32_at(&record, at), Ok(*kind), "{}: node {ordinal}", ada.card.name);
        }
    }
}

#[test]
fn each_of_adas_video_nodes_stands_for_its_own_engine_and_no_other_node_does() {
    for ada in &ADA_CARDS {
        let nodes = nodes_of(ada.card, &ADA);
        for (ordinal, node) in (0u32..).zip(&nodes) {
            let wanted = ada.video.iter().find(|video| video.node == ordinal);
            assert_eq!(node.video, wanted.map(|video| (video.rm_engine, video.instance)), "node {ordinal}");
            assert_eq!(node.video_class(&ADA), wanted.map(|video| video.class), "node {ordinal}");
            assert!(wanted.is_none_or(|video| video.kind == node.kind), "node {ordinal}");
        }
    }
}

/// Vulkan Video's commands are the decoder's and the encoder's own, so Vulkan's contexts get the engine
/// too.
#[test]
fn a_context_on_each_of_adas_video_nodes_runs_on_that_engine_with_its_class() {
    for ada in &ADA_CARDS {
        for video in ada.video {
            for client in CLIENTS {
                let made = channel_of_a_context(ada.card, &ADA, video.node, client);
                let wanted = on_video_engine(video.rm_engine, video.class, video.instance);
                assert_eq!(made, Some(wanted), "{}: node {}, client {client}", ada.card.name, video.node);
            }
        }
    }
}

/// The guest's driver makes one when a Direct3D 12 encoder opens, and loses its device if it can't.
#[test]
fn adas_optical_flow_node_takes_a_context() {
    for ada in &ADA_CARDS {
        let node = ada.video.iter().find(|video| video.rm_engine == RM_OPTICAL_FLOW).unwrap().node;
        assert_eq!(nodes_of(ada.card, &ADA)[node as usize].name, "OFA_0");
        for client in CLIENTS {
            assert!(started(ada.card).context_allowed(node, client));
            assert!(context_on(&mut guest_on(ada.card), node, client).is_some());
        }
    }
}

#[test]
fn adas_record_has_its_own_video_words() {
    for ada in &ADA_CARDS {
        let words = video_words(&record(ada.card));
        assert_eq!(words, [0x1020_0020, 0x2180_0000, 0x2080_2080, 0x8_0001], "{}", ada.card.name);
    }
}

/// The words name classes. Ada's copy class is Ampere's, and its decoder, compute and encoder classes
/// aren't.
#[test]
fn adas_video_words_share_only_the_copy_class_with_amperes_and_nothing_with_blackwells() {
    const COPY_CLASS: u32 = 1 << 28;
    assert_eq!(ADA.copy_class, AMPERE.copy_class);
    let shared = |other: &Generation| {
        let words = ADA.video_record_flags.caps.iter().zip(&other.video_record_flags.caps);
        words.map(|(adas, others)| adas & others).collect::<Vec<u32>>()
    };
    assert_eq!(shared(&AMPERE), [COPY_CLASS, 0, 0, 0]);
    assert_eq!(shared(&BLACKWELL), [0; 4]);
}

#[test]
fn adas_record_names_the_decoder_and_the_encoders_the_card_lists() {
    for ada in &ADA_CARDS {
        assert_eq!(engine_bytes(ada.card), (0x08, ada.encoder_flags), "{}", ada.card.name);
    }
}

/// An engine with no node is not offered either, as nothing the guest sends could reach it.
#[test]
fn adas_record_names_no_engine_a_context_could_not_reach() {
    let named = |engines: &'static [u32]| engine_bytes(&FakeCard { engines, ..FAKE_ADA });
    assert_eq!(named(&[0x01, 0x09, 0x0D]), (0, 0), "no video engines at all");
    assert_eq!(named(&[0x01, 0x09, 0x0D, RM_DECODER]), (0x08, 0));
    assert_eq!(named(&[0x01, 0x09, 0x0D, RM_SECOND_ENCODER]), (0, 0x10), "only the second encoder");
    let workstation: &[u32] = &[
        0x01,
        0x09,
        0x0D,
        RM_DECODER,
        RM_DECODER + 1,
        RM_DECODER + 2,
        RM_ENCODER,
        RM_SECOND_ENCODER,
        RM_THIRD_ENCODER,
        RM_OPTICAL_FLOW,
    ];
    assert_eq!(named(workstation), (0x08, 0x18), "the decoders and the encoder that get no node");
}

/// Ada's channel is of Ampere's class, which has no opcode for the extended base.
#[test]
fn a_list_that_sets_the_extended_base_to_zero_reaches_adas_engines_without_that_entry() {
    let extended_base = RingEntry::parse(ZERO_EXTENDED_BASE.to_le_bytes());
    let work = ring_entry(WORK_ADDRESS, WORK_WORDS);
    let later_work = ring_entry(2 * WORK_ADDRESS, WORK_WORDS);
    for ada in &ADA_CARDS {
        for node in ada.video.iter().map(|video| video.node).chain([COPY_NODE]) {
            let mut session = guest_on(ada.card);
            let context = context_on(&mut session, node, NO_CLIENT).unwrap();
            let queue =
                submit(&mut session, context, &[ZERO_EXTENDED_BASE, work, ZERO_EXTENDED_BASE, later_work]);
            let ran = session.backend().ring_of_list_queue(queue).unwrap();
            for address in [WORK_ADDRESS, 2 * WORK_ADDRESS] {
                assert!(ran.contains(&RingEntry { address, length: WORK_WORDS }), "node {node}: {ran:x?}");
            }
            assert!(!ran.contains(&extended_base), "node {node}: {ran:x?}");
            assert_eq!(session.backend().device().rm.doorbells().len(), 1);
        }
    }
}

/// The pretend Blackwell card with an optical flow engine, whose node takes no context.
const BLACKWELL_WITH_OPTICAL_FLOW: FakeCard = FakeCard {
    engines: &[
        0x01,
        0x0B,
        0x0C,
        0x0F,
        RM_DECODER,
        RM_SECOND_ENCODER,
        RM_THIRD_ENCODER,
        0x26,
        0x2E,
        RM_OPTICAL_FLOW,
    ],
    ..FAKE_BLACKWELL
};

/// A node of another generation's card, and the engine and class of the channel a context there gets.
/// `None` is a context refused.
struct OtherNode {
    node: u32,
    channel: Option<(u32, u32)>,
    /// The same for one of Vulkan's contexts.
    vulkans: Option<(u32, u32)>,
}

const fn alike(node: u32, channel: Option<(u32, u32)>) -> OtherNode {
    OtherNode { node, channel, vulkans: channel }
}

/// Blackwell's video nodes give Vulkan copy channels.
const fn blackwells(node: u32, rm_engine: u32, class: u32) -> OtherNode {
    OtherNode { node, channel: Some((rm_engine, class)), vulkans: Some((ENGINE_COPY_0, 0xCAB5)) }
}

/// What each generation gave before Ada had video.
#[test]
fn the_other_generations_video_contexts_get_the_channels_they_did() {
    let amperes = [
        alike(2, Some((RM_DECODER, 0xC7B0))),
        alike(6, Some((RM_ENCODER, 0xC7B7))),
        alike(7, Some((RM_OPTICAL_FLOW, 0xC7FA))),
    ];
    let turings = [alike(2, None), alike(7, None)];
    let blackwells = [
        blackwells(1, RM_DECODER, 0xCFB0),
        blackwells(5, RM_SECOND_ENCODER, 0xCFB7),
        blackwells(6, RM_THIRD_ENCODER, 0xCFB7),
        alike(7, None),
    ];
    let cards: [(&FakeCard, &Generation, &[OtherNode]); 3] = [
        (&FAKE_AMPERE, &AMPERE, &amperes),
        (&FAKE_TURING, &TURING, &turings),
        (&BLACKWELL_WITH_OPTICAL_FLOW, &BLACKWELL, &blackwells),
    ];
    for (card, generation, nodes) in cards {
        for &OtherNode { node, channel, vulkans } in nodes {
            for (client, wanted) in [(NO_CLIENT, channel), (VULKAN_CLIENT, vulkans)] {
                let made = channel_of_a_context(card, generation, node, client);
                let found = made.map(|made| {
                    assert_eq!(made.group_engine, made.channel_engine);
                    (made.group_engine, made.objects[0].0)
                });
                assert_eq!(found, wanted, "{}: node {node}, client {client}", generation.name);
            }
        }
    }
}

fn digest(bytes: &[u8]) -> u64 {
    const FNV_START: u64 = 0xCBF2_9CE4_8422_2325;
    const FNV_STEP: u64 = 0x0100_0000_01B3;
    bytes.iter().fold(FNV_START, |hash, &byte| (hash ^ u64::from(byte)).wrapping_mul(FNV_STEP))
}

/// Blackwell's are held in `blackwell_unchanged.rs`.
#[test]
fn amperes_and_turings_records_and_nodes_have_not_changed() {
    let expected = [
        (&FAKE_AMPERE, &AMPERE, 0xdaad_2a8b_9e2f_c97e, 0x37b2_5457_ff34_1c0b),
        (&FAKE_TURING, &TURING, 0xb8f6_8f2a_444d_6841, 0xfe38_6d46_ecd9_7e91),
    ];
    for (card, generation, record_digest, node_digest) in expected {
        let mut told = Vec::new();
        for (ordinal, node) in (0u32..).zip(&nodes_of(card, generation)) {
            told.extend(node_metadata(ordinal, node));
            told.extend(node_entry(node));
        }
        let found = (digest(&record(card)), digest(&told));
        assert_eq!(found, (record_digest, node_digest), "{}: {found:#x?}", generation.name);
    }
}
