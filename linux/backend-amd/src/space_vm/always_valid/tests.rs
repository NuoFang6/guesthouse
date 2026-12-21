use super::*;
use crate::memory::MemoryType;
use crate::space_vm::always_valid_key;
use crate::space_vm::tests::space_without_a_card;

const PLAIN: GemHandle = GemHandle(7);
const PLAIN_HERE: GemHandle = GemHandle(3);
const OWN: GemHandle = GemHandle(9);
const AT: u64 = 0x40_0000;
const SIZE: u64 = 0x1_0000;
const FLAGS: MapFlags =
    MapFlags { readable: true, writable: true, executable: false, memory_type: MemoryType::Default };

/// A space with a plain buffer mapped at `AT`, and the always-valid buffer `OWN` at the two
/// ranges after it. Returns the always-valid buffer's key.
fn space_with_both(space: &mut SpaceVm) -> GemHandle {
    let key = always_valid_key(OWN);
    space.books.add(PLAIN, PLAIN_HERE, AT, 0, SIZE);
    space.adopt_own(OWN);
    for (address, offset) in [(AT + SIZE, 0), (AT + 2 * SIZE, SIZE)] {
        space.books.add(key, OWN, address, offset, SIZE);
        space.own_flags.insert(address, FLAGS);
    }
    key
}

#[test]
fn an_always_valid_key_is_apart_from_every_handle_on_the_first_open() {
    let key = always_valid_key(OWN);
    assert_ne!(key, OWN);
    assert_ne!(key.0 & ALWAYS_VALID_BIT, 0);
    assert_eq!(GemHandle(key.0 & !ALWAYS_VALID_BIT), OWN);
}

#[test]
fn a_submission_lists_no_always_valid_buffer() {
    let mut space = space_without_a_card();
    space_with_both(&mut space);
    let listed = space.named_buffers();
    assert!(listed.contains(&PLAIN_HERE));
    assert!(!listed.contains(&OWN), "valid in the VM without a list: {listed:?}");
}

#[test]
fn own_mappings_are_the_always_valid_buffers_alone_with_how_they_were_made() {
    let mut space = space_without_a_card();
    let key = space_with_both(&mut space);
    let mut mappings = space.own_mappings(key);
    mappings.sort_unstable_by_key(|mapping| mapping.0);
    assert_eq!(mappings, [(AT + SIZE, 0, SIZE, FLAGS), (AT + 2 * SIZE, SIZE, SIZE, FLAGS)]);
    assert!(space.own_mappings(PLAIN).is_empty(), "a plain buffer's mappings aren't its own");
}

#[test]
fn a_move_notes_every_mapping_as_the_plain_buffers_and_lists_it() {
    let mut space = space_without_a_card();
    let key = space_with_both(&mut space);
    let mappings = space.own_mappings(key);
    let (moved, moved_here) = (GemHandle(11), GemHandle(12));
    space.note_moved(moved, moved_here, &mappings);
    assert_eq!(space.locate(AT + SIZE), Some((moved, 0)));
    assert_eq!(space.locate(AT + 2 * SIZE), Some((moved, SIZE)));
    assert!(space.own_mappings(key).is_empty());
    assert!(!space.has_taken_in(key));
    assert!(space.named_buffers().contains(&moved_here));
    assert_eq!(space.locate(AT), Some((PLAIN, 0)), "the plain buffer stays as it was");
}

#[test]
fn every_mapping_moves_when_each_replace_works() {
    let mappings = [(AT, 0, SIZE, FLAGS), (AT + SIZE, SIZE, SIZE, FLAGS)];
    let mut calls = Vec::new();
    let moved = replace_all(&mappings, OWN, PLAIN_HERE, |handle, mapping| {
        calls.push((handle, mapping.0));
        Ok(())
    });
    assert!(moved.is_ok());
    assert_eq!(calls, [(PLAIN_HERE, AT), (PLAIN_HERE, AT + SIZE)]);
}

#[test]
fn a_replace_that_fails_puts_those_already_moved_back() {
    let mappings = [(AT, 0, SIZE, FLAGS), (AT + SIZE, SIZE, SIZE, FLAGS), (AT + 2 * SIZE, 0, SIZE, FLAGS)];
    let mut calls = Vec::new();
    let moved = replace_all(&mappings, OWN, PLAIN_HERE, |handle, mapping| {
        calls.push((handle, mapping.0));
        if handle == PLAIN_HERE && mapping.0 == AT + 2 * SIZE {
            return Err(io::Error::other("refused"));
        }
        Ok(())
    });
    assert!(moved.is_err());
    assert_eq!(
        calls,
        [(PLAIN_HERE, AT), (PLAIN_HERE, AT + SIZE), (PLAIN_HERE, AT + 2 * SIZE), (OWN, AT), (OWN, AT + SIZE),],
        "the two that moved go back, and the one refused isn't touched again"
    );
}
