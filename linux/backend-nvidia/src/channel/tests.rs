use super::*;
use crate::profile::{BLACKWELL, HOST_615};
use crate::pushbuffer::RingEntry;
use crate::rm::fake::{Call, FakeRm};

const AREA_ADDRESS: u64 = 0x800_0000;
/// A made-up window, as a guest's driver would set it.
const WINDOW: u64 = 0x1234_5600_0000;

fn device() -> (Device<FakeRm>, AddressSpace) {
    let mut device = Device::open(FakeRm::new(), &HOST_615).unwrap();
    let space = device.create_address_space(&[(0x400_0000, 0x1_0000_0000)]).unwrap();
    (device, space)
}

fn place() -> ChannelPlace {
    ChannelPlace {
        ring_address: 0x900_0000,
        ring_entries: 1024,
        area_address: AREA_ADDRESS,
        area_size: AREA_SIZE,
    }
}

fn channel(device: &mut Device<FakeRm>, space: &AddressSpace, engine: Engine) -> Channel {
    Channel::new(device, &BLACKWELL, &HOST_615, space, place(), engine).unwrap()
}

#[test]
fn a_move_is_a_deferred_control_naming_the_handle_and_the_new_ring() {
    let (mut device, space) = device();
    let mut channel = channel(&mut device, &space, Engine::Graphics);
    channel.register_move(&mut device, 0xC1D0_0042, 0xA00_0000, 0x1_0000).unwrap();
    let Some(Call::Control { object, command, params }) = device.rm.calls.last() else {
        panic!("no control was sent");
    };
    assert_eq!(*object, channel.deferred_api.unwrap());
    assert_eq!(*command, CONTROL_DEFERRED_API);
    assert_eq!(params.len(), DEFERRED_PARAMS);
    let word = |at: usize| u32::from_le_bytes(params[at..at + 4].try_into().unwrap());
    let long = |at: usize| u64::from_le_bytes(params[at..at + 8].try_into().unwrap());
    assert_eq!(word(DEFERRED_PARAM_HANDLE), 0xC1D0_0042);
    assert_eq!(word(DEFERRED_PARAM_CONTROL), CONTROL_UPDATE_CHANNEL_INFO);
    assert_eq!(word(MOVE_PARAM_CHANNEL), channel.channel);
    assert_eq!(word(MOVE_PARAM_CONTROL_MEMORY), channel.memory);
    assert_eq!(word(MOVE_PARAM_RING_ENTRIES), 0x1_0000);
    assert_eq!(long(MOVE_PARAM_RING), 0xA00_0000);
    assert_eq!(long(MOVE_PARAM_CONTROL_OFFSET), CONTROL_BLOCK as u64);
}

#[test]
fn a_copy_channel_has_no_move_to_offer() {
    let (mut device, space) = device();
    let mut channel = channel(&mut device, &space, Engine::Copy);
    assert!(channel.register_move(&mut device, 1, 0xA00_0000, 0x1_0000).is_err());
}

#[test]
fn a_graphics_channel_binds_the_classes_the_guest_assumes_in_order() {
    let (mut device, space) = device();
    let channel = channel(&mut device, &space, Engine::Graphics);
    let words = channel.area().load_words(PRELUDE, 4);
    assert_eq!(words[0], 0x2001_0000);
    assert_eq!(words[1], BLACKWELL.graphics_classes[0].0);
    assert_eq!(words[2], 0x2001_2000);
    let invalidate = 3 * (MEM_OP_WORDS + 1) as u64;
    assert_eq!(channel.prelude_entry() >> 42, 2 * BLACKWELL.graphics_classes.len() as u64 + invalidate);
    assert_eq!(channel.l2_invalidate_entry() >> 42, invalidate);
}

#[test]
fn a_graphics_channel_names_its_local_memory() {
    let (mut device, space) = device();
    let mut channel = channel(&mut device, &space, Engine::Graphics);
    let invalidate = channel.l2_invalidate_entry() >> 42;
    let address = 0x5000_0000;
    channel.add_local_memory(&mut device, &space, address, WINDOW).unwrap();
    let words = channel.area().load_words(PRELUDE, channel.prelude_words as usize);
    assert!(words.windows(2).any(|pair| pair == [0, address as u32]), "{words:x?}");
    let window = [(WINDOW >> 32) as u32, WINDOW as u32];
    assert!(words.windows(2).any(|pair| pair == window), "{words:x?}");
    assert_eq!(channel.l2_invalidate_entry() >> 42, invalidate);
    let mapped = device.rm.calls.iter().any(|call| {
        matches!(call, Call::MapDma(map) if map.address == address && map.length >= LOCAL_MEMORY_BYTES)
    });
    assert!(mapped, "the pool is mapped at the address the methods name");
    channel.close(&mut device, &space).unwrap();
}

#[test]
fn a_late_pool_runs_once_ahead_of_the_next_submission_and_leaves_the_prelude_alone() {
    let (mut device, space) = device();
    let mut channel = channel(&mut device, &space, Engine::Graphics);
    let (prelude, invalidate) = (channel.prelude_entry(), channel.l2_invalidate_entry());
    let prelude_words = channel.area().load_words(PRELUDE, channel.prelude_words as usize);
    assert_eq!(channel.entry_ahead(), invalidate);
    let address = 0x5000_0000;
    channel.add_late_local_memory(&mut device, &space, address, WINDOW).unwrap();
    assert!(channel.has_local_memory());
    assert_eq!((channel.prelude_entry(), channel.l2_invalidate_entry()), (prelude, invalidate));
    assert_eq!(channel.area().load_words(PRELUDE, channel.prelude_words as usize), prelude_words);

    let ahead = RingEntry::parse(channel.entry_ahead().to_le_bytes());
    let words = channel.area().load_words((ahead.address - AREA_ADDRESS) as usize, ahead.length as usize);
    assert_eq!(words[..3], [increasing(COMPUTE_SUBCHANNEL, SET_LOCAL_MEMORY_ADDRESS, 2), 0, address as u32]);
    assert!(words.windows(2).any(|pair| pair == [(WINDOW >> 32) as u32, WINDOW as u32]), "{words:x?}");
    assert!(words.ends_with(&l2_invalidate_words()), "the late pool still drops the L2");
    channel.entry_ahead_placed();
    assert_eq!(channel.entry_ahead(), invalidate);
    channel.close(&mut device, &space).unwrap();
}

#[test]
fn a_shorter_pool_still_has_the_same_bytes_per_unit() {
    let (mut device, space) = device();
    device.shader_slots = Some(99);
    let mut channel = channel(&mut device, &space, Engine::Graphics);
    channel.add_late_local_memory(&mut device, &space, 0x5000_0000, WINDOW).unwrap();
    let ahead = RingEntry::parse(channel.entry_ahead().to_le_bytes());
    let words = channel.area().load_words((ahead.address - AREA_ADDRESS) as usize, ahead.length as usize);
    let size = [increasing(COMPUTE_SUBCHANNEL, SET_LOCAL_MEMORY_SIZE, 2), 0, 128 << 10];
    assert!(words.windows(3).any(|three| three == size));
    let units = [increasing(COMPUTE_SUBCHANNEL, SET_LOCAL_MEMORY_UNITS, 1), 112];
    assert!(words.windows(2).any(|two| two == units));
    assert_eq!(channel.local_memory.unwrap().2, 14 << 20);
    channel.close(&mut device, &space).unwrap();
}

#[test]
fn our_pool_is_split_between_its_units() {
    let (mut device, space) = device();
    let mut channel = channel(&mut device, &space, Engine::Graphics);
    channel.add_late_local_memory(&mut device, &space, 0x5000_0000, WINDOW).unwrap();
    let ahead = RingEntry::parse(channel.entry_ahead().to_le_bytes());
    let words = channel.area().load_words((ahead.address - AREA_ADDRESS) as usize, ahead.length as usize);
    let per_unit = LOCAL_MEMORY_BYTES / u64::from(LOCAL_MEMORY_SMS);
    let size = [increasing(COMPUTE_SUBCHANNEL, SET_LOCAL_MEMORY_SIZE, 2), 0, per_unit as u32];
    assert!(words.windows(3).any(|three| three == size), "{words:x?}");
    let units = [increasing(COMPUTE_SUBCHANNEL, SET_LOCAL_MEMORY_UNITS, 1), LOCAL_MEMORY_SMS];
    assert!(words.windows(2).any(|two| two == units), "{words:x?}");
    channel.close(&mut device, &space).unwrap();
}

#[test]
fn a_guest_pool_goes_after_ours_and_before_the_invalidate() {
    let (mut device, space) = device();
    let mut channel = channel(&mut device, &space, Engine::Graphics);
    channel.add_late_local_memory(&mut device, &space, 0x5000_0000, WINDOW).unwrap();
    let pool = GuestPool { address: 0x5_0580_0000, per_unit: 0x3F_0000, units: 0x55, window: WINDOW };
    channel.add_late_pool_methods(&pool);
    let ahead = RingEntry::parse(channel.entry_ahead().to_le_bytes());
    let words = channel.area().load_words((ahead.address - AREA_ADDRESS) as usize, ahead.length as usize);
    let theirs = local_memory_methods(&pool);
    let at = words.windows(theirs.len()).rposition(|run| run == theirs.as_slice()).expect("the guest's pool");
    assert!(at > 0, "ours comes first");
    assert!(words[at + theirs.len()..].ends_with(&l2_invalidate_words()));
    channel.entry_ahead_placed();
    channel.close(&mut device, &space).unwrap();
}

#[test]
fn a_channel_takes_one_pool_only() {
    let (mut device, space) = device();
    let mut channel = channel(&mut device, &space, Engine::Graphics);
    channel.add_local_memory(&mut device, &space, 0x5000_0000, WINDOW).unwrap();
    let calls = device.rm.calls.len();
    channel.add_late_local_memory(&mut device, &space, 0x5200_0000, WINDOW).unwrap();
    assert_eq!(device.rm.calls.len(), calls);
    assert_eq!(channel.entry_ahead(), channel.l2_invalidate_entry());
}

#[test]
fn a_closed_channel_gives_its_local_memory_back() {
    let (mut device, space) = device();
    let mut channel = channel(&mut device, &space, Engine::Graphics);
    let address = 0x5000_0000;
    channel.add_local_memory(&mut device, &space, address, WINDOW).unwrap();
    let (pool, _, _) = channel.local_memory.unwrap();
    channel.close(&mut device, &space).unwrap();
    let calls = &device.rm.calls;
    let unmapped = calls.iter().any(|call| matches!(call, Call::UnmapDma { memory, address: at, .. } if *memory == pool && *at == address));
    assert!(unmapped, "the pool is unmapped");
    assert!(
        calls.iter().any(|call| matches!(call, Call::Free { handle, .. } if *handle == pool)),
        "and freed"
    );
}

#[test]
fn a_pool_rounded_up_by_rm_stays_inside_its_reserved_range() {
    let (mut device, space) = device();
    let mut channel = channel(&mut device, &space, Engine::Graphics);
    device.track_card_usage();
    let free = 4 * LOCAL_MEMORY_BYTES;
    assert_eq!(device.estimated_free(free), free);
    device.rm.round_memory_to = 2 * LOCAL_MEMORY_BYTES;
    let address = 0x5000_0000;
    channel.add_local_memory(&mut device, &space, address, WINDOW).unwrap();
    let (pool, _, _) = channel.local_memory.unwrap();
    assert_eq!(device.estimated_free(free), free - 2 * LOCAL_MEMORY_BYTES);
    assert!(device.rm.calls.iter().any(|call| {
        matches!(call, Call::MapDma(map) if map.address == address && map.length == LOCAL_MEMORY_BYTES)
    }));
    channel.close(&mut device, &space).unwrap();
    assert_eq!(device.estimated_free(free), free);
    assert!(device.rm.calls.iter().any(|call| {
        matches!(call, Call::UnmapDma { memory, length, .. } if *memory == pool && *length == LOCAL_MEMORY_BYTES)
    }));
    assert!(device.rm.calls.iter().any(|call| matches!(call, Call::Free { handle, .. } if *handle == pool)));
}

#[test]
fn a_pool_that_cannot_be_mapped_is_freed_and_left_out() {
    let (mut device, space) = device();
    let mut channel = channel(&mut device, &space, Engine::Graphics);
    let before = channel.area().load_words(PRELUDE, channel.prelude_words as usize);
    let address = 0x5000_0000;
    device.rm.refuse_map_at = Some(address);
    assert!(channel.add_local_memory(&mut device, &space, address, WINDOW).is_err());
    assert_eq!(channel.area().load_words(PRELUDE, channel.prelude_words as usize), before);
    assert!(channel.local_memory.is_none());
    assert!(matches!(device.rm.calls.last(), Some(Call::Free { .. })), "the pool's memory is freed");
}

#[test]
fn copy_and_video_channels_get_no_local_memory() {
    let (mut device, space) = device();
    let mut channel = channel(&mut device, &space, Engine::Copy);
    let before = channel.area().load_words(PRELUDE, channel.prelude_words as usize);
    let calls = device.rm.calls.len();
    channel.add_local_memory(&mut device, &space, 0x5000_0000, WINDOW).unwrap();
    channel.add_late_local_memory(&mut device, &space, 0x5000_0000, WINDOW).unwrap();
    assert_eq!(channel.entry_ahead(), channel.l2_invalidate_entry());
    assert_eq!(channel.area().load_words(PRELUDE, channel.prelude_words as usize), before);
    assert_eq!(device.rm.calls.len(), calls, "nothing is allocated or mapped");
}

fn timeslices_asked_for(device: &Device<FakeRm>) -> Vec<u64> {
    let asked = device.rm.calls.iter().filter_map(|call| match call {
        Call::Control { command: CONTROL_SET_TIMESLICE, params, .. } => {
            Some(u64::from_le_bytes(params.as_slice().try_into().unwrap()))
        }
        _ => None,
    });
    asked.collect()
}

#[test]
fn the_timeslice_can_be_changed() {
    let (mut device, space) = device();
    device.graphics_timeslice_micros = 4000;
    channel(&mut device, &space, Engine::Graphics);
    assert_eq!(timeslices_asked_for(&device), [4000]);
}

#[test]
fn the_timeslice_is_the_rms_unless_someone_asks() {
    let (mut device, space) = device();
    channel(&mut device, &space, Engine::Graphics);
    assert!(timeslices_asked_for(&device).is_empty());
}

#[test]
fn a_channel_can_be_given_a_slice_of_its_own_once_made() {
    let (mut device, space) = device();
    let channel = channel(&mut device, &space, Engine::Graphics);
    channel.set_timeslice(&mut device, 250);
    assert_eq!(timeslices_asked_for(&device), [250]);
}

#[test]
fn a_copy_channel_keeps_the_rms_timeslice() {
    let (mut device, space) = device();
    channel(&mut device, &space, Engine::Copy);
    assert!(timeslices_asked_for(&device).is_empty());
}

#[test]
fn a_copy_channel_uses_the_copy_subchannel() {
    let (mut device, space) = device();
    let channel = channel(&mut device, &space, Engine::Copy);
    assert_eq!(channel.area().load(PRELUDE), 0x2001_8000);
    assert_eq!(channel.area().load(PRELUDE + 4), BLACKWELL.copy_class);
}

#[test]
fn the_doorbell_page_is_mapped_once() {
    let (mut device, space) = device();
    let first = channel(&mut device, &space, Engine::Copy);
    first.close(&mut device, &space).unwrap();
    channel(&mut device, &space, Engine::Copy);
    let maps = device.rm.calls.iter().filter(|call| matches!(call, crate::rm::fake::Call::MapDoorbell));
    assert_eq!(maps.count(), 1);
}

const CONTEXT: u32 = 0x4000_0040;
const COMPUTE_SEAT: Seat = Seat::Compute { index: 1, prefer_lower: false };

fn place_at(slot: u64) -> ChannelPlace {
    let area_address = AREA_ADDRESS + slot * AREA_SIZE as u64;
    ChannelPlace { area_address, ring_address: 0x900_0000 + slot * 0x1_0000, ..place() }
}

fn seated(device: &mut Device<FakeRm>, space: &AddressSpace, slot: u64, seat: Seat) -> Channel {
    Channel::new_in_context(device, &BLACKWELL, &HOST_615, space, place_at(slot), CONTEXT, seat).unwrap()
}

fn allocations(device: &Device<FakeRm>, of: u32) -> Vec<(Handle, Handle, Vec<u8>)> {
    let made = device.rm.calls.iter().filter_map(|call| match call {
        Call::Alloc { parent, handle, class, params } if *class == of => {
            Some((*parent, *handle, params.clone()))
        }
        _ => None,
    });
    made.collect()
}

fn controls(device: &Device<FakeRm>, of: u32) -> Vec<Handle> {
    let sent = device.rm.calls.iter().filter_map(|call| match call {
        Call::Control { object, command, .. } if *command == of => Some(*object),
        _ => None,
    });
    sent.collect()
}

fn frees(device: &Device<FakeRm>) -> Vec<Handle> {
    let freed = device.rm.calls.iter().filter_map(|call| match call {
        Call::Free { handle, .. } => Some(*handle),
        _ => None,
    });
    freed.collect()
}

fn word_at(params: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(params[at..at + 4].try_into().unwrap())
}

#[test]
fn a_contexts_channels_share_one_group_with_a_subcontext_for_each_seat() {
    let (mut device, space) = device();
    let drawing = seated(&mut device, &space, 0, Seat::Drawing);
    let compute = seated(&mut device, &space, 1, COMPUTE_SEAT);
    let groups = allocations(&device, CHANNEL_GROUP);
    assert_eq!(groups.len(), 1, "one group for both");
    let (_, group, params) = &groups[0];
    assert_eq!(word_at(params, GROUP_PARAM_ERROR_CONTEXT), 0, "the group outlives any one channel");
    assert_eq!(word_at(params, GROUP_PARAM_ADDRESS_SPACE), space.handle);
    assert_eq!((drawing.group, compute.group), (*group, *group));

    let shares = allocations(&device, CONTEXT_SHARE);
    let flags: Vec<u32> = shares.iter().map(|(_, _, params)| word_at(params, SHARE_PARAM_FLAGS)).collect();
    assert_eq!(flags, [SHARE_SYNCHRONOUS, SHARE_ASYNCHRONOUS]);
    assert!(shares.iter().all(|(parent, _, params)| {
        parent == group && word_at(params, SHARE_PARAM_ADDRESS_SPACE) == space.handle
    }));

    let channels = allocations(&device, BLACKWELL.channel_class);
    assert!(channels.iter().all(|(parent, _, _)| parent == group));
    let placed: Vec<(u32, u32)> = channels
        .iter()
        .map(|(_, _, params)| (word_at(params, CHANNEL_PARAM_FLAGS), word_at(params, CHANNEL_PARAM_SHARE)))
        .collect();
    assert_eq!(placed, [(0, shares[0].1), (CHANNEL_FLAG_SECOND_RUNQUEUE, shares[1].1)]);
}

#[test]
fn a_compute_seat_gets_the_compute_class_and_deferred_controls_on_their_usual_subchannels() {
    let (mut device, space) = device();
    seated(&mut device, &space, 0, Seat::Drawing);
    let compute = seated(&mut device, &space, 1, COMPUTE_SEAT);
    let on_channel = |class: u32| {
        allocations(&device, class).iter().filter(|(parent, _, _)| *parent == compute.channel).count()
    };
    for &(class, _) in BLACKWELL.graphics_classes {
        let expected = usize::from(class == BLACKWELL.compute_class || class == DEFERRED_API);
        assert_eq!(on_channel(class), expected, "class {class:#x}");
    }
    assert!(compute.compute_object().is_some());
    let words = compute.area().load_words(PRELUDE, compute.setup_words as usize);
    assert_eq!(words[0], increasing(COMPUTE_SUBCHANNEL, SET_OBJECT, 1));
    assert_eq!(words[1], BLACKWELL.compute_class);
    assert_eq!(words[2], increasing(5, SET_OBJECT, 1));
    assert_eq!(words.len(), 4);
    assert_eq!(compute.missing_objects(), Some(0b01_1101), "drawing, inline to memory, 2D and copy");
    assert!(compute.in_context_group());
}

#[test]
fn a_drawing_seat_binds_every_class_and_is_not_held_to_some() {
    let (mut device, space) = device();
    let drawing = seated(&mut device, &space, 0, Seat::Drawing);
    let alone =
        Channel::new(&mut device, &BLACKWELL, &HOST_615, &space, place_at(1), Engine::Graphics).unwrap();
    let (seat, own) = (drawing.setup_words as usize, alone.setup_words as usize);
    assert_eq!(drawing.area().load_words(PRELUDE, seat), alone.area().load_words(PRELUDE, own));
    assert_eq!(drawing.missing_objects(), None);
    assert_eq!(alone.missing_objects(), None);
    assert!(!alone.in_context_group());
}

#[test]
fn the_group_is_started_once_and_a_channel_that_joins_is_started_alone() {
    let (mut device, space) = device();
    let drawing = seated(&mut device, &space, 0, Seat::Drawing);
    let compute = seated(&mut device, &space, 1, COMPUTE_SEAT);
    assert_eq!(controls(&device, CONTROL_SCHEDULE_CHANNEL_GROUP), [drawing.group]);
    assert_eq!(controls(&device, CONTROL_SCHEDULE_CHANNEL), [compute.channel]);
}

#[test]
fn a_channel_the_rm_will_not_start_alone_is_started_with_its_group() {
    let (mut device, space) = device();
    let drawing = seated(&mut device, &space, 0, Seat::Drawing);
    device.rm.refuse_control = Some(CONTROL_SCHEDULE_CHANNEL);
    seated(&mut device, &space, 1, COMPUTE_SEAT);
    assert_eq!(controls(&device, CONTROL_SCHEDULE_CHANNEL_GROUP), [drawing.group, drawing.group]);
    assert_eq!(device.context_groups.members(CONTEXT), 2);
}

#[test]
fn a_compute_seat_can_come_first() {
    let (mut device, space) = device();
    let compute = seated(&mut device, &space, 0, COMPUTE_SEAT);
    let drawing = seated(&mut device, &space, 1, Seat::Drawing);
    assert_eq!(controls(&device, CONTROL_SCHEDULE_CHANNEL_GROUP), [compute.group]);
    assert_eq!(controls(&device, CONTROL_SCHEDULE_CHANNEL), [drawing.channel]);
    assert_eq!(allocations(&device, CHANNEL_GROUP).len(), 1);
}

#[test]
fn queues_that_name_one_subcontext_share_it() {
    let (mut device, space) = device();
    seated(&mut device, &space, 0, COMPUTE_SEAT);
    seated(&mut device, &space, 1, COMPUTE_SEAT);
    seated(&mut device, &space, 2, Seat::Compute { index: 2, prefer_lower: true });
    let shares = allocations(&device, CONTEXT_SHARE);
    let flags: Vec<u32> = shares.iter().map(|(_, _, params)| word_at(params, SHARE_PARAM_FLAGS)).collect();
    assert_eq!(flags, [SHARE_ASYNCHRONOUS, SHARE_ASYNCHRONOUS_PREFER_LOWER]);
}

#[test]
fn another_context_gets_another_group() {
    let (mut device, space) = device();
    seated(&mut device, &space, 0, Seat::Drawing);
    let other = Channel::new_in_context(
        &mut device,
        &BLACKWELL,
        &HOST_615,
        &space,
        place_at(1),
        CONTEXT + 0x40,
        Seat::Drawing,
    );
    other.unwrap();
    assert_eq!(allocations(&device, CHANNEL_GROUP).len(), 2);
    assert_eq!(device.context_groups.len(), 2);
}

#[test]
fn a_seat_the_rm_refuses_frees_what_it_made_and_leaves_the_group_as_it_was() {
    let (mut device, space) = device();
    let drawing = seated(&mut device, &space, 0, Seat::Drawing);
    let before = device.rm.calls.len();
    device.rm.refuse_class = Some(BLACKWELL.compute_class);
    let refused = Channel::new_in_context(
        &mut device,
        &BLACKWELL,
        &HOST_615,
        &space,
        place_at(1),
        CONTEXT,
        COMPUTE_SEAT,
    );
    assert!(refused.is_err());
    device.rm.refuse_class = None;
    let shares = allocations(&device, CONTEXT_SHARE);
    let channels = allocations(&device, BLACKWELL.channel_class);
    let freed: Vec<Handle> = device.rm.calls[before..]
        .iter()
        .filter_map(|call| match call {
            Call::Free { handle, .. } => Some(*handle),
            _ => None,
        })
        .collect();
    assert_eq!(freed[..2], [channels[1].1, shares[1].1], "the channel, then the subcontext it made");
    assert!(!freed.contains(&drawing.group), "the group is the drawing channel's too");
    assert_eq!(device.context_groups.members(CONTEXT), 1);
    assert_eq!(device.context_groups.share(CONTEXT, 1), None);
    let unmapped = device.rm.calls[before..]
        .iter()
        .any(|call| matches!(call, Call::UnmapDma { address, .. } if *address == place_at(1).area_address));
    assert!(unmapped, "its area is unmapped, so the address can be used again");
    // The same place can be used for a channel in a group of its own.
    Channel::new(&mut device, &BLACKWELL, &HOST_615, &space, place_at(1), Engine::Graphics).unwrap();
}

#[test]
fn a_first_channel_the_rm_refuses_takes_its_new_group_with_it() {
    let (mut device, space) = device();
    device.rm.refuse_class = Some(BLACKWELL.compute_class);
    let refused = Channel::new_in_context(
        &mut device,
        &BLACKWELL,
        &HOST_615,
        &space,
        place_at(0),
        CONTEXT,
        COMPUTE_SEAT,
    );
    assert!(refused.is_err());
    let group = allocations(&device, CHANNEL_GROUP)[0].1;
    assert!(frees(&device).contains(&group));
    assert!(device.context_groups.is_empty());
}

#[test]
fn a_compute_seat_on_the_first_subcontext_is_refused_before_anything_is_made() {
    let (mut device, space) = device();
    let calls = device.rm.calls.len();
    let seat = Seat::Compute { index: 0, prefer_lower: false };
    let refused =
        Channel::new_in_context(&mut device, &BLACKWELL, &HOST_615, &space, place_at(0), CONTEXT, seat);
    assert!(refused.is_err());
    assert_eq!(device.rm.calls.len(), calls);
}

#[test]
fn a_channel_that_leaves_takes_its_subcontext_and_the_last_one_the_group() {
    let (mut device, space) = device();
    let drawing = seated(&mut device, &space, 0, Seat::Drawing);
    let first = seated(&mut device, &space, 1, COMPUTE_SEAT);
    let second = seated(&mut device, &space, 2, COMPUTE_SEAT);
    let (group, shares) = (drawing.group, allocations(&device, CONTEXT_SHARE));
    let (drawing_channel, first_channel, second_channel) = (drawing.channel, first.channel, second.channel);

    let before = frees(&device).len();
    first.close(&mut device, &space).unwrap();
    assert_eq!(frees(&device)[before..][0], first_channel);
    assert!(!frees(&device).contains(&shares[1].1), "the other compute channel is still on it");

    // The drawing channel can go before the rest, and the group stays for them.
    let before = frees(&device).len();
    drawing.close(&mut device, &space).unwrap();
    assert_eq!(frees(&device)[before..][..2], [drawing_channel, shares[0].1]);
    assert!(!frees(&device).contains(&group));

    let before = frees(&device).len();
    second.close(&mut device, &space).unwrap();
    assert_eq!(frees(&device)[before..][..3], [second_channel, shares[1].1, group]);
    assert!(device.context_groups.is_empty());
}

#[test]
fn a_group_of_its_own_still_goes_whole() {
    let (mut device, space) = device();
    let alone = channel(&mut device, &space, Engine::Graphics);
    let group = alone.group;
    let before = frees(&device).len();
    alone.close(&mut device, &space).unwrap();
    assert_eq!(frees(&device)[before], group);
}

#[test]
fn a_seated_channel_gets_no_slice_unless_every_graphics_channel_does() {
    let (mut device, space) = device();
    seated(&mut device, &space, 0, Seat::Drawing);
    assert!(timeslices_asked_for(&device).is_empty());
    let (mut device, space) = self::device();
    device.graphics_timeslice_micros = 4000;
    seated(&mut device, &space, 0, Seat::Drawing);
    seated(&mut device, &space, 1, COMPUTE_SEAT);
    assert_eq!(timeslices_asked_for(&device), [4000], "once, for the group");
}

#[test]
fn advancing_stores_the_position_then_rings() {
    let (mut device, space) = device();
    let channel = channel(&mut device, &space, Engine::Graphics);
    channel.advance(&mut device, 1024 + 5);
    assert_eq!(channel.area().load(CONTROL_BLOCK + GP_PUT), 5);
    assert_eq!(device.rm.doorbells(), [channel.token()]);
}
