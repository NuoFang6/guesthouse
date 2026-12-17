//! Growing a ring twice on the same channel.
use super::*;
use crate::fake_guest::start_on_card;
use crate::rm::fake_card::FAKE_ADA;

#[test]
fn a_gated_move_allows_preparation_but_publishes_only_at_its_own_doorbell() {
    let mut host = MoveHost::new();
    let mut backend =
        start_on_card(FakeRm::new(), &FAKE_ADA, FAKE_ADA.device as u16).map_err(|refusal| refusal.0).unwrap();
    let space = backend.create_address_space(&[GPU_RANGE]).unwrap();
    let first = submission(OLD_RING, 2, 3, 0);
    let first_work = backend.start_work(&mut host, &ring_work(space, &first, 1));
    assert_eq!(first_work, WorkStart::Started { doorbell: 3, work: 2 });
    backend.ring_moves.answered(MemoryId(0x77), MOVE, NEW_RING_BYTES);
    backend.ring_moves.mapped(space, MemoryId(0x77), NEW_RING);
    let change = submission(NEW_RING, 3, 6, MOVE);
    let change_work = backend.start_work(&mut host, &ring_work(space, &change, MOVED));
    assert_eq!(change_work, WorkStart::Started { doorbell: MOVE_DOORBELL | 6, work: 1 });
    // Both submissions were behind a gate. An older doorbell cannot
    // publish the new hardware control slot.
    backend.ring(QUEUE, 3);
    assert_eq!(backend.queue_ring(QUEUE), Some(NEW_RING));
    assert!(queue(&backend).channel.channel().unwrap().has_separate_destination());
    let next = submission(NEW_RING, 2, 4, 0);
    let next_work = ring_work(space, &next, MOVED + 1);
    assert_eq!(backend.start_work(&mut host, &next_work), WorkStart::Started { doorbell: 4, work: 2 });
    assert!(queue(&backend).channel.channel().unwrap().has_separate_destination());
    backend.ring(QUEUE, MOVE_DOORBELL | 6);
    assert_eq!(queue(&backend).position, Some(4));
    assert!(!queue(&backend).channel.channel().unwrap().has_separate_destination());
    backend.ring(QUEUE, 4);
    assert!(queue(&backend).pending_move.is_some());
    // A large subsequent expansion must not reuse a slot still in flight.
    let end = 0xf074;
    let change_again = submission(THIRD_RING, 11083, end, MOVE + 1);
    let growth = ring_work(space, &change_again, MOVED + 2);
    backend.ring_moves.answered(MemoryId(0x78), MOVE + 1, THIRD_BYTES);
    backend.ring_moves.mapped(space, MemoryId(0x78), THIRD_RING);
    assert_eq!(backend.start_work(&mut host, &growth), WorkStart::Busy);
    host.fence.set(Ok(MOVED));
    backend.settle_move(&host, QUEUE, Instant::now()).unwrap();
    assert_eq!(queue(&backend).position, Some(4));
    host.fence.set(Ok(MOVED + 1));
    let doorbell = MOVE_DOORBELL | u64::from(end);
    assert_eq!(backend.start_work(&mut host, &growth), WorkStart::Started { doorbell, work: 1 });
    backend.ring(QUEUE, doorbell);
    let last = submission(THIRD_RING, 7, 10, 0);
    let last_work = ring_work(space, &last, MOVED + 3);
    assert_eq!(backend.start_work(&mut host, &last_work), WorkStart::Started { doorbell: 10, work: 7 });
    backend.ring(QUEUE, 10);
    host.fence.set(Ok(MOVED + 2));
    backend.settle_move(&host, QUEUE, Instant::now()).unwrap();
    assert_eq!(queue(&backend).position, Some(10));
    assert_eq!(backend.queue_ring(QUEUE), Some(THIRD_RING));
    assert!(queue(&backend).pending_move.is_none());
}

#[test]
fn queued_second_growth_does_not_lose_the_move_when_another_submission_arrives() {
    let mut host = MoveHost::new();
    let mut backend =
        start_on_card(FakeRm::new(), &FAKE_ADA, FAKE_ADA.device as u16).map_err(|refusal| refusal.0).unwrap();
    let space = backend.create_address_space(&[GPU_RANGE]).unwrap();
    let first = submission(OLD_RING, 2, 3, 0);
    let work = backend.start_work(&mut host, &ring_work(space, &first, 1));
    assert_eq!(work, WorkStart::Started { doorbell: 3, work: 2 });
    backend.ring(QUEUE, 3);
    host.fence.set(Ok(1));
    backend.ring_moves.answered(MemoryId(0x77), MOVE, NEW_RING_BYTES);
    backend.ring_moves.mapped(space, MemoryId(0x77), NEW_RING);
    let change = submission(NEW_RING, 3, 6, MOVE);
    let tagged = MOVE_DOORBELL | 6;
    let work = backend.start_work(&mut host, &ring_work(space, &change, MOVED));
    assert_eq!(work, WorkStart::Started { doorbell: tagged, work: 1 });
    backend.ring(QUEUE, tagged);
    host.fence.set(Ok(MOVED));

    // A gate still holds a full batch, then the driver asks to grow the ring.
    // The move is the only submission that carries the new allocation handle.
    let previous = submission(NEW_RING, 4000, 4040, 0);
    let work = backend.start_work(&mut host, &ring_work(space, &previous, MOVED + 1));
    assert_eq!(work, WorkStart::Started { doorbell: 4040, work: 4000 });
    backend.ring_moves.answered(MemoryId(0x78), MOVE + 1, THIRD_BYTES);
    backend.ring_moves.mapped(space, MemoryId(0x78), THIRD_RING);
    let next = submission(THIRD_RING, 11000, 15054, MOVE + 1);
    host.writes.clear();
    let work = backend.start_work(&mut host, &ring_work(space, &next, MOVED + 2));
    assert_eq!(work, WorkStart::Started { doorbell: MOVE_DOORBELL | 15054, work: 1 });
    assert!(host.writes.iter().all(|&(at, _)| (NEW_RING + 4040 * 8..NEW_RING + 4054 * 8).contains(&at)));
    // Even after the usual timeout a held doorbell hasn't started executing.
    let later = Instant::now() + MOVE_TIMEOUT + Duration::from_secs(1);
    backend.settle_move(&host, QUEUE, later).unwrap();
    let after = submission(THIRD_RING, 5, 20, 0);
    let work = backend.start_work(&mut host, &ring_work(space, &after, MOVED + 3));
    assert_eq!(work, WorkStart::Started { doorbell: 20, work: 5 });
    backend.ring(QUEUE, 4040);
    assert_eq!(queue(&backend).channel.channel().unwrap().ring_entries(), NEW_RING_ENTRIES);
    backend.ring(QUEUE, MOVE_DOORBELL | 15054);
    assert_eq!(queue(&backend).channel.channel().unwrap().ring_entries(), (THIRD_BYTES / 8) as u32);
    backend.ring(QUEUE, 20);
    host.fence.set(Ok(MOVED + 3));
    backend.settle_move(&host, QUEUE, Instant::now()).unwrap();
    assert_eq!(queue(&backend).position, Some(20));
    assert!(queue(&backend).pending_move.is_none());
}
