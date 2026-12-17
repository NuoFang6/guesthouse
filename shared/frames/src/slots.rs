//! Who has each slot of a frame ring.
//!
//! Only this decides. A slot goes to the viewer when its frame has really left, and comes back
//! only by the viewer's release of a slot it has. So the GPU never writes a slot a viewer may be
//! reading, and nothing a viewer says can make that happen.
//!
//! A mirror, a second viewer that only watches, holds one slot at most, beside the viewer's own
//! account: a finished frame, whether the viewer has it too or not. A slot it holds is never
//! written until it gives it back, whatever the viewer does with it.
//!
//! The slots can outlive the generation they were handed out under, when the producer keeps their
//! memory and gives it out again. A slot that the viewer or the mirror still has from the older
//! generation stays theirs until they give it back under that generation, as they may still be
//! reading it.

/// What a slot is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Slot {
    /// Holds nothing anyone wants.
    Free,
    /// A copy is writing it.
    Writing,
    /// Holds a finished frame that hasn't left yet.
    Pending { sequence: u64 },
    /// The viewer has it.
    Viewer { sequence: u64 },
}

/// A release that doesn't match what the slot is doing. A viewer's mistake, which changes nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotTheViewers;

/// See the module documentation.
#[derive(Debug)]
pub struct Slots {
    slots: Vec<Slot>,
    /// Where the last claim was, so that slots take turns.
    turn: usize,
    /// The slot the mirror holds.
    mirror: Option<u32>,
    /// The older generation the mirror's slot was given under, when the slots have outlived it.
    mirror_from: Option<u32>,
    /// The newest frame the mirror has had, so it never gets one twice.
    mirror_seen: u64,
    /// Slots the viewer still has from older generations, as (generation, slot).
    viewer_from: Vec<(u32, u32)>,
}

impl Slots {
    pub fn new(count: u32) -> Self {
        Self {
            slots: vec![Slot::Free; count as usize],
            turn: 0,
            mirror: None,
            mirror_from: None,
            mirror_seen: 0,
            viewer_from: Vec::new(),
        }
    }

    /// Free, and held by nobody under this generation or an older one.
    fn can_write(&self, index: usize) -> bool {
        let slot = index as u32;
        self.slots[index] == Slot::Free
            && self.mirror != Some(slot)
            && !self.viewer_from.iter().any(|&(_, held)| held == slot)
    }

    /// Takes the next free slot for a copy to write. `None` means this frame has to be skipped.
    pub fn claim(&mut self) -> Option<u32> {
        let count = self.slots.len();
        let mut next = (1..=count).map(|step| (self.turn + step) % count);
        let found = next.find(|&index| self.can_write(index))?;
        self.turn = found;
        self.slots[found] = Slot::Writing;
        Some(found as u32)
    }

    /// The copy into a slot has finished on the GPU. A frame still waiting to leave is older, so
    /// it's replaced, and its slot is free. Says whether that happened.
    pub fn finished(&mut self, slot: u32, sequence: u64) -> bool {
        let older = self.pending();
        if let Some((older, _)) = older {
            self.slots[older as usize] = Slot::Free;
        }
        self.slots[slot as usize] = Slot::Pending { sequence };
        older.is_some()
    }

    /// The copy failed, so the slot holds nothing.
    pub fn abandoned(&mut self, slot: u32) {
        self.slots[slot as usize] = Slot::Free;
    }

    /// The frame waiting to leave, as (slot, sequence). There is one at most.
    pub fn pending(&self) -> Option<(u32, u64)> {
        self.slots.iter().enumerate().find_map(|(index, slot)| match slot {
            Slot::Pending { sequence } => Some((index as u32, *sequence)),
            _ => None,
        })
    }

    /// The frame in this slot has left, so the slot is the viewer's.
    pub fn sent(&mut self, slot: u32) {
        let state = &mut self.slots[slot as usize];
        if let Slot::Pending { sequence } = *state {
            *state = Slot::Viewer { sequence };
        }
    }

    /// The viewer has gone, and the slots outlive it. Only a producer that keeps its memory needs this.
    /// The newest picture goes back to waiting, as the next viewer may have nothing else to show: a
    /// still desktop sends no more frames.
    pub fn viewer_gone(&mut self) {
        self.viewer_from.clear();
        self.give_back_the_viewers();
    }

    /// The slots go on under a new generation, and the viewer stays and reads the same memory. Each
    /// slot it has stays its own until it gives it back under `generation`, the one it has them
    /// under. The newest picture goes back to waiting, as for a new viewer, for its new buffers.
    pub fn viewer_next_generation(&mut self, generation: u32) {
        for (index, slot) in self.slots.iter().enumerate() {
            if matches!(slot, Slot::Viewer { .. }) {
                self.viewer_from.push((generation, index as u32));
            }
        }
        self.give_back_the_viewers();
    }

    /// The viewer gives back a slot it had under an older generation.
    pub fn released_from(&mut self, generation: u32, slot: u32) -> Result<(), NotTheViewers> {
        let at = self.viewer_from.iter().position(|&held| held == (generation, slot)).ok_or(NotTheViewers)?;
        self.viewer_from.swap_remove(at);
        Ok(())
    }

    /// The slots the viewer has are its own no more under this generation: the newest picture waits
    /// again, unless a newer one does, and the rest are free.
    fn give_back_the_viewers(&mut self) {
        let shown = |slot: &Slot| match slot {
            Slot::Viewer { sequence } => Some(*sequence),
            _ => None,
        };
        let newest = self.slots.iter().filter_map(shown).max();
        let waiting = self.pending().is_some();
        for slot in &mut self.slots {
            match shown(slot) {
                Some(sequence) if !waiting && Some(sequence) == newest => *slot = Slot::Pending { sequence },
                Some(_) => *slot = Slot::Free,
                None => {}
            }
        }
    }

    /// The viewer gives a slot back.
    pub fn released(&mut self, slot: u32) -> Result<(), NotTheViewers> {
        match self.slots.get_mut(slot as usize) {
            Some(state @ Slot::Viewer { .. }) => {
                *state = Slot::Free;
                Ok(())
            }
            _ => Err(NotTheViewers),
        }
    }

    /// The newest finished frame the mirror hasn't had, as (slot, sequence): waiting to leave, or
    /// already the viewer's. `None` while the mirror holds a slot, as it may hold only one.
    pub fn for_mirror(&self) -> Option<(u32, u64)> {
        if self.mirror.is_some() {
            return None;
        }
        let finished = |(index, slot): (usize, &Slot)| match slot {
            Slot::Pending { sequence } | Slot::Viewer { sequence } => Some((index as u32, *sequence)),
            _ => None,
        };
        let newest = self.slots.iter().enumerate().filter_map(finished).max_by_key(|(_, sequence)| *sequence);
        newest.filter(|(_, sequence)| *sequence > self.mirror_seen)
    }

    /// The frame [`Slots::for_mirror`] gave has reached the mirror, which holds its slot from now on.
    pub fn mirrored(&mut self, slot: u32, sequence: u64) {
        self.mirror = Some(slot);
        self.mirror_seen = sequence;
    }

    /// The mirror gives back the slot it was given under this generation.
    pub fn mirror_released(&mut self, slot: u32) -> Result<(), NotTheViewers> {
        if self.mirror != Some(slot) || self.mirror_from.is_some() {
            return Err(NotTheViewers);
        }
        self.mirror = None;
        Ok(())
    }

    /// The mirror gives back the slot it was given under an older generation.
    pub fn mirror_released_from(&mut self, generation: u32, slot: u32) -> Result<(), NotTheViewers> {
        if self.mirror != Some(slot) || self.mirror_from != Some(generation) {
            return Err(NotTheViewers);
        }
        self.mirror = None;
        self.mirror_from = None;
        Ok(())
    }

    /// The mirror has gone, or the slots go to the next one, which hasn't had a frame yet.
    pub fn mirror_gone(&mut self) {
        self.mirror = None;
        self.mirror_from = None;
        self.mirror_seen = 0;
    }

    /// The slots go on under a new generation, and the mirror stays and reads the same memory. The
    /// slot it holds stays its own until it gives it back under `generation`, the one it has it
    /// under, and it gets no other meanwhile. It hasn't had a frame of the new generation yet.
    pub fn mirror_next_generation(&mut self, generation: u32) {
        if self.mirror.is_some() && self.mirror_from.is_none() {
            self.mirror_from = Some(generation);
        }
        self.mirror_seen = 0;
    }

    /// Whether a copy is writing a slot, which means the memory can't go yet.
    pub fn is_writing(&self) -> bool {
        self.slots.contains(&Slot::Writing)
    }

    pub fn has_free(&self) -> bool {
        (0..self.slots.len()).any(|index| self.can_write(index))
    }

    pub fn count(&self) -> u32 {
        self.slots.len() as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A slot taken all the way to the viewer.
    fn given_to_viewer(slots: &mut Slots, sequence: u64) -> u32 {
        let slot = slots.claim().unwrap();
        slots.finished(slot, sequence);
        slots.sent(slot);
        slot
    }

    #[test]
    fn the_newest_picture_outlives_its_viewer() {
        let mut slots = Slots::new(3);
        let older = given_to_viewer(&mut slots, 1);
        let newer = given_to_viewer(&mut slots, 2);
        slots.viewer_gone();
        assert_eq!(slots.pending(), Some((newer, 2)));
        assert_eq!(slots.released(older), Err(NotTheViewers));
        assert!(slots.has_free());
    }

    #[test]
    fn a_frame_still_waiting_beats_one_a_viewer_saw() {
        let mut slots = Slots::new(3);
        given_to_viewer(&mut slots, 1);
        let waiting = slots.claim().unwrap();
        slots.finished(waiting, 2);
        slots.viewer_gone();
        assert_eq!(slots.pending(), Some((waiting, 2)));
    }

    #[test]
    fn slots_take_turns() {
        let mut slots = Slots::new(3);
        let first = given_to_viewer(&mut slots, 1);
        slots.released(first).unwrap();
        assert_ne!(slots.claim(), Some(first), "the newest picture stays readable a little longer");
    }

    #[test]
    fn with_every_slot_taken_there_is_nothing_to_claim() {
        let mut slots = Slots::new(2);
        given_to_viewer(&mut slots, 1);
        let second = given_to_viewer(&mut slots, 2);
        assert_eq!(slots.claim(), None);
        assert!(!slots.has_free());
        slots.released(second).unwrap();
        assert_eq!(slots.claim(), Some(second));
    }

    #[test]
    fn a_slot_being_written_or_waiting_is_never_claimed() {
        let mut slots = Slots::new(2);
        let writing = slots.claim().unwrap();
        let waiting = slots.claim().unwrap();
        slots.finished(waiting, 1);
        assert_eq!(slots.claim(), None);
        assert_ne!(writing, waiting);
    }

    #[test]
    fn a_newer_frame_replaces_one_that_never_left() {
        let mut slots = Slots::new(3);
        let older = slots.claim().unwrap();
        assert!(!slots.finished(older, 1));
        let newer = slots.claim().unwrap();
        assert!(slots.finished(newer, 2));
        assert_eq!(slots.pending(), Some((newer, 2)));
        assert_eq!(slots.released(older), Err(NotTheViewers), "it never reached the viewer");
        assert!(slots.has_free());
        slots.claim().unwrap();
        assert_eq!(slots.claim(), Some(older), "it is free again");
    }

    #[test]
    fn a_frame_that_left_is_not_replaced() {
        let mut slots = Slots::new(3);
        let shown = given_to_viewer(&mut slots, 1);
        let next = slots.claim().unwrap();
        assert!(!slots.finished(next, 2));
        slots.released(shown).unwrap();
    }

    #[test]
    fn only_a_slot_the_viewer_has_can_be_released() {
        let mut slots = Slots::new(2);
        assert_eq!(slots.released(0), Err(NotTheViewers), "free");
        assert_eq!(slots.released(9), Err(NotTheViewers), "no such slot");
        let writing = slots.claim().unwrap();
        assert_eq!(slots.released(writing), Err(NotTheViewers), "the GPU is writing it");
        slots.finished(writing, 1);
        assert_eq!(slots.released(writing), Err(NotTheViewers), "it hasn't been sent");
        slots.sent(writing);
        assert_eq!(slots.released(writing), Ok(()));
        assert_eq!(slots.released(writing), Err(NotTheViewers), "released twice");
    }

    #[test]
    fn a_slot_the_mirror_holds_is_never_written_after_the_viewer_lets_go() {
        let mut slots = Slots::new(2);
        let shared = given_to_viewer(&mut slots, 1);
        assert_eq!(slots.for_mirror(), Some((shared, 1)));
        slots.mirrored(shared, 1);
        slots.released(shared).unwrap();
        let other = slots.claim().unwrap();
        assert_ne!(other, shared);
        slots.finished(other, 2);
        slots.sent(other);
        assert_eq!(slots.claim(), None, "the mirror still has the first");
        assert!(!slots.has_free());
        slots.mirror_released(shared).unwrap();
        assert_eq!(slots.claim(), Some(shared));
    }

    #[test]
    fn the_mirror_holds_one_slot_and_gets_the_newest_frame_once() {
        let mut slots = Slots::new(4);
        given_to_viewer(&mut slots, 1);
        let newest = given_to_viewer(&mut slots, 2);
        assert_eq!(slots.for_mirror(), Some((newest, 2)), "the newest, not the oldest");
        slots.mirrored(newest, 2);
        let waiting = slots.claim().unwrap();
        slots.finished(waiting, 3);
        assert_eq!(slots.for_mirror(), None, "one at a time");
        slots.mirror_released(newest).unwrap();
        assert_eq!(slots.for_mirror(), Some((waiting, 3)), "a frame still waiting for the viewer will do");
        slots.mirrored(waiting, 3);
        slots.mirror_released(waiting).unwrap();
        assert_eq!(slots.for_mirror(), None, "it has had them all");
    }

    #[test]
    fn with_no_viewer_the_mirror_keeps_its_frame_from_being_replaced_in_place() {
        let mut slots = Slots::new(2);
        let first = slots.claim().unwrap();
        slots.finished(first, 1);
        slots.mirrored(first, 1);
        let second = slots.claim().unwrap();
        assert!(slots.finished(second, 2), "the first never left for a viewer");
        assert_eq!(slots.claim(), None, "but the mirror still reads it");
        slots.mirror_released(first).unwrap();
        assert_eq!(slots.claim(), Some(first));
    }

    #[test]
    fn only_the_slot_the_mirror_has_can_be_given_back_by_it() {
        let mut slots = Slots::new(3);
        let shown = given_to_viewer(&mut slots, 1);
        assert_eq!(slots.mirror_released(shown), Err(NotTheViewers), "the viewer's, not the mirror's");
        slots.mirrored(shown, 1);
        assert_eq!(slots.mirror_released(9), Err(NotTheViewers));
        assert_eq!(slots.mirror_released(shown), Ok(()));
        assert_eq!(slots.mirror_released(shown), Err(NotTheViewers), "given back twice");
        assert_eq!(slots.released(shown), Ok(()), "the viewer still has it");
    }

    #[test]
    fn a_mirror_that_goes_gives_its_slot_back_and_the_next_starts_afresh() {
        let mut slots = Slots::new(2);
        let shown = given_to_viewer(&mut slots, 1);
        slots.mirrored(shown, 1);
        slots.released(shown).unwrap();
        slots.mirror_gone();
        assert_eq!(slots.for_mirror(), None, "nothing finished is left");
        assert!(slots.claim().is_some());
        assert!(slots.claim().is_some(), "both slots are free");
    }

    #[test]
    fn a_slot_the_mirror_holds_outlives_its_generation_until_given_back_under_it() {
        let mut slots = Slots::new(2);
        let held = given_to_viewer(&mut slots, 1);
        slots.mirrored(held, 1);
        slots.released(held).unwrap();
        slots.mirror_next_generation(7);
        assert_eq!(slots.for_mirror(), None, "one slot at most, an old one too");
        let other = slots.claim().unwrap();
        assert_ne!(other, held);
        slots.finished(other, 2);
        slots.sent(other);
        assert_eq!(slots.claim(), None, "the mirror may still read it");
        assert_eq!(slots.mirror_released(held), Err(NotTheViewers), "it has it under the old generation");
        assert_eq!(slots.mirror_released_from(6, held), Err(NotTheViewers));
        slots.mirror_next_generation(8);
        assert_eq!(slots.mirror_released_from(8, held), Err(NotTheViewers), "it is still the first one's");
        assert_eq!(slots.mirror_released_from(7, held), Ok(()));
        assert_eq!(slots.claim(), Some(held));
        assert_eq!(slots.for_mirror(), Some((other, 2)), "the newest, under the new generation");
    }

    #[test]
    fn slots_the_viewer_has_outlive_their_generation_until_given_back_under_it() {
        let mut slots = Slots::new(3);
        let older = given_to_viewer(&mut slots, 1);
        let newer = given_to_viewer(&mut slots, 2);
        slots.viewer_next_generation(4);
        assert_eq!(slots.pending(), Some((newer, 2)), "the newest picture waits again, for the new buffers");
        assert_eq!(slots.released(older), Err(NotTheViewers), "not under the new generation");
        let free = slots.claim().unwrap();
        assert!(free != older && free != newer);
        assert_eq!(slots.claim(), None);
        slots.sent(newer);
        slots.released(newer).unwrap();
        slots.abandoned(free);
        assert_eq!(slots.claim(), Some(free), "the viewer still has the newest under the old generation");
        slots.abandoned(free);
        assert_eq!(slots.released_from(5, older), Err(NotTheViewers));
        slots.released_from(4, older).unwrap();
        slots.released_from(4, newer).unwrap();
        assert_eq!(slots.released_from(4, newer), Err(NotTheViewers), "given back twice");
        assert!((0..3).all(|_| slots.claim().is_some()), "all three are free");
    }

    #[test]
    fn a_viewer_that_goes_takes_its_older_slots_with_it() {
        let mut slots = Slots::new(2);
        let shown = given_to_viewer(&mut slots, 1);
        slots.viewer_next_generation(1);
        slots.viewer_gone();
        assert_eq!(slots.released_from(1, shown), Err(NotTheViewers));
        assert!(slots.has_free());
    }

    #[test]
    fn a_failed_copy_frees_its_slot() {
        let mut slots = Slots::new(1);
        let slot = slots.claim().unwrap();
        assert!(slots.is_writing());
        slots.abandoned(slot);
        assert!(!slots.is_writing());
        assert_eq!(slots.claim(), Some(slot));
    }
}
