//! A full card: what it has no room for goes to system memory, and so does what would eat into
//! the video memory kept free on it.

use super::*;

#[test]
fn a_full_card_puts_the_allocation_in_system_memory() {
    let mut session = session_with(Some(0x3000));
    session.backend_mut().spill_allowed = true;
    session.backend_mut().fail_next_allocation = true;
    let (_, spilled) = allocate(&mut session, private(0x2000));
    assert!(session.allocations[&spilled].spilled);
    assert_eq!(session.backend().spilled.len(), 1);
    // It isn't on the card, so the cap still has room for this one.
    let (_, on_card) = allocate(&mut session, private(0x2000));
    assert!(!session.allocations[&on_card].spilled);
}

#[test]
fn system_memory_for_a_full_card_stops_at_half_the_guest_s_ram() {
    // The test guest has 16 GiB, so 8 GiB can go to system memory.
    let mut session = session();
    session.backend_mut().spill_allowed = true;
    session.backend_mut().fail_next_allocation = true;
    let reply = send(&mut session, &create_message(0, &[private(9 << 30)]));
    assert_eq!(reply, Status::UNSUCCESSFUL.0.to_le_bytes());
    assert!(session.backend().spilled.is_empty());
}

#[test]
fn an_allocation_that_would_eat_the_cards_reserve_goes_to_system_memory() {
    let mut session = session();
    session.backend_mut().spill_allowed = true;
    session.set_card_reserve(256 << 20);
    session.backend_mut().card_free = Some((256 << 20) + 0x2000);
    let (_, fits) = allocate(&mut session, private(0x2000));
    assert!(!session.allocations[&fits].spilled, "the reserve is still whole after it");
    let (_, over) = allocate(&mut session, private(0x3000));
    assert!(session.allocations[&over].spilled);
    assert_eq!(session.backend().spilled.len(), 1);
}

#[test]
fn the_cards_reserve_is_only_kept_where_it_is_set_and_system_memory_can_be_had() {
    let mut session = session();
    session.backend_mut().spill_allowed = true;
    session.backend_mut().card_free = Some(0x1000);
    let (_, unset) = allocate(&mut session, private(0x2000));
    assert!(!session.allocations[&unset].spilled, "no reserve is set");
    session.set_card_reserve(256 << 20);
    session.backend_mut().spill_allowed = false;
    let (_, no_spill) = allocate(&mut session, private(0x2000));
    assert!(!session.allocations[&no_spill].spilled, "the card is asked when there is nowhere else");
    session.backend_mut().spill_allowed = true;
    session.backend_mut().card_free = None;
    let (_, unknown) = allocate(&mut session, private(0x2000));
    assert!(!session.allocations[&unknown].spilled, "nothing says what the card has free");
}

const RESERVE: u64 = 512 << 20;
const AVAILABLE: u64 = 2 << 30;
const BASE: u64 = 0x5000_0000;

fn under_pressure(cap: Option<u64>) -> TestSession {
    let mut session = session_with(cap);
    session.set_card_reserve(RESERVE);
    session.backend_mut().spill_allowed = true;
    session.backend_mut().card_free = Some(RESERVE);
    session
}

fn unbound_spill(session: &mut TestSession) -> u32 {
    let (_, handle) = allocate(session, private(0x2000));
    assert_eq!(map(session, handle, BASE, 0, 0), (BASE, SUCCESS));
    let (sync, _, _) = create_fence(session, 0);
    let free = mappings::operation(1, BASE, 0x2000, 0, 0);
    assert_eq!(status_of(&mappings::update(session, sync, 0, &[free])), SUCCESS);
    assert!(session.allocations[&handle].mappings.is_empty());
    assert!(session.allocations[&handle].spilled);
    session.backend_mut().card_free = Some(AVAILABLE);
    handle
}

#[test]
fn a_fresh_spill_can_use_local_memory_on_its_first_map() {
    for address in [0, BASE] {
        let mut session = under_pressure(None);
        let (_, handle) = allocate(&mut session, private(0x2000));
        let source = session.allocations[&handle].memory;
        assert_eq!(session.video_use().spilled, 0x2000);
        session.backend_mut().card_free = Some(AVAILABLE);
        assert_eq!(map(&mut session, handle, address, 0, 0).1, SUCCESS);
        assert_ne!(session.allocations[&handle].memory, source);
        assert_eq!(session.video_use().on_card, 0x2000);
        assert_eq!(session.video_use().spilled, 0);
        assert!(session.backend().preserved.is_empty());
    }
}

#[test]
fn a_rebind_preserves_the_whole_resource_even_for_a_partial_view() {
    let mut session = under_pressure(None);
    let handle = unbound_spill(&mut session);
    let source = session.allocations[&handle].memory.unwrap();
    let (sync, _, _) = create_fence(&mut session, 0);
    let bind = mappings::operation(0, BASE, 0x1000, u64::from(handle), 0x1000);
    assert_eq!(status_of(&mappings::update(&mut session, sync, 0, &[bind])), SUCCESS);
    let allocation = &session.allocations[&handle];
    assert!(!allocation.spilled);
    let local = allocation.memory.unwrap();
    assert_ne!(source, local);
    assert_eq!(session.backend().preserved, [(source, local, 0x2000)]);
    assert_eq!(allocation.mappings[0].first, 0x1000);
    assert_eq!(session.video_use().on_card, 0x2000);
    assert_eq!(session.video_use().spilled, 0);
}

#[test]
fn a_failed_promotion_still_maps_the_original_and_releases_the_candidate() {
    for failure in ["allocate", "copy", "map"] {
        let mut session = under_pressure(None);
        let handle = unbound_spill(&mut session);
        session.own_space().unwrap();
        let before = session.backend().live_memory_blocks();
        let source = session.allocations[&handle].memory;
        session.backend_mut().fail_next_allocation = failure == "allocate";
        session.backend_mut().fail_next_preserve = failure == "copy";
        session.backend_mut().fail_next_map = failure == "map";
        assert_eq!(map(&mut session, handle, BASE, 0, 0), (BASE, SUCCESS));
        assert_eq!(session.allocations[&handle].memory, source, "{failure}");
        assert_eq!(session.backend().live_memory_blocks(), before, "{failure}");
        assert_eq!(session.video_use().spilled, 0x2000);
    }
}

#[test]
fn no_return_without_headroom_permission_or_a_quiet_source() {
    for reason in ["no reading", "margin", "disabled", "ring", "cooldown", "shared", "display"] {
        let mut session = under_pressure(None);
        let handle = unbound_spill(&mut session);
        let allocation = &session.allocations[&handle];
        let source = allocation.memory;
        match reason {
            "no reading" => session.backend_mut().card_free = None,
            "margin" => session.backend_mut().card_free = Some(RESERVE + 0x2000),
            "disabled" => session.set_card_reserve(0),
            "ring" => {
                session.ring_spaces.insert(allocation.mapped_at[0].0);
            }
            "cooldown" => session.next_spill_copy = Some(Instant::now() + Duration::from_secs(5)),
            "shared" => {
                session.global_shares.insert(allocation.resource);
            }
            "display" => session.allocations.get_mut(&handle).unwrap().primary = true,
            _ => unreachable!(),
        }
        assert_eq!(map(&mut session, handle, BASE, 0, 0).1, SUCCESS);
        assert_eq!(session.allocations[&handle].memory, source, "{reason}");
        assert!(session.backend().preserved.is_empty(), "{reason}");
    }
}

#[test]
fn returning_a_spill_never_bypasses_the_video_cap() {
    let mut session = under_pressure(Some(0x3000));
    let handle = unbound_spill(&mut session);
    allocate(&mut session, private(0x2000));
    assert_eq!(map(&mut session, handle, BASE, 0, 0).1, SUCCESS);
    assert!(session.allocations[&handle].spilled);
    assert_eq!(session.video_use().on_card, 0x2000);
}

#[test]
fn an_alias_or_a_split_cannot_change_the_backing() {
    let mut session = under_pressure(None);
    let (_, handle) = allocate(&mut session, private(0x4000));
    let source = session.allocations[&handle].memory;
    assert_eq!(map(&mut session, handle, BASE, 0, 0).1, SUCCESS);
    session.backend_mut().card_free = Some(AVAILABLE);
    let (sync, _, _) = create_fence(&mut session, 0);
    let free = mappings::operation(1, BASE + 0x1000, 0x1000, 0, 0);
    assert_eq!(status_of(&mappings::update(&mut session, sync, 0, &[free])), SUCCESS);
    assert_eq!(session.allocations[&handle].mappings.len(), 2);
    assert_eq!(map(&mut session, handle, BASE + 0x8000, 0, 1).1, SUCCESS);
    assert_eq!(session.allocations[&handle].memory, source);
    assert!(session.backend().preserved.is_empty());
}
