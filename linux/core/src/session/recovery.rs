//! Reconsider placement when Windows asks for a new GPU mapping. An idle card
//! alone cannot authorize moving a live mapping: a guest ring can submit work
//! without a message to the host. Never disturb an address to make room.

use super::Session;
use guesthouse_backend::{Backend, BackendError, GuestMemory, MapRequest, MemoryKind};
use std::time::{Duration, Instant};

// Keep room for the next burst of allocations and bound synchronous copy work.
// A large resource stays on its old backing rather than delaying a presentation.
const EXTRA_ROOM: u64 = 128 << 20;
const MAX_COPY: u64 = 32 << 20;
const COPY_INTERVAL: Duration = Duration::from_millis(50);

impl<B: Backend, M: GuestMemory> Session<B, M> {
    /// Commit the new backing only after both the copy and the requested mapping
    /// have succeeded. A refused optimization still leaves a usable allocation.
    pub(super) fn map_with_recovery(&mut self, handle: u32, map: &MapRequest) -> Result<(), BackendError> {
        if self.config.card_reserve != 0
            && self.allocations[&handle].spilled
            && self.try_card_mapping(handle, map)
        {
            return Ok(());
        }
        self.backend.map(map)
    }

    fn try_card_mapping(&mut self, handle: u32, map: &MapRequest) -> bool {
        let allocation = &self.allocations[&handle];
        let size = allocation.size;
        if allocation.memory != Some(map.memory)
            || !allocation.mappings.is_empty()
            || allocation.guest_address.is_some()
            || allocation.view.is_some()
            || allocation.pending_pages.is_some()
            || allocation.primary
            || allocation.kind != MemoryKind::PLAIN
            || allocation.in_video_for_cpu
            || self.global_shares.contains(&allocation.resource)
            || self.resource_users.get(&allocation.resource).is_some_and(|&n| n > 1)
            || self.shared_objects.values().any(|&resource| resource == allocation.resource)
            || self.copy_uses(handle)
            || !self.backend.can_promote_spill(map.memory)
        {
            return false;
        }

        let copy = allocation.first_mapped.is_some();
        let now = Instant::now();
        if copy
            && (size > MAX_COPY
                || self.next_spill_copy.is_some_and(|next| now < next)
                || self.copy_engine_busy()
                || !self.copies.is_empty()
                || allocation
                    .mapped_at
                    .iter()
                    .any(|(space, _)| self.ring_spaces.contains(space) || Some(*space) == self.own_space)
                || self.queues.values().any(|q| {
                    allocation.mapped_at.iter().any(|(space, _)| *space == q.space)
                        && (q.failed
                            || q.stays
                            || q.last_fence.is_some_and(|v| self.fence_value(q.fence) < v))
                })
                || self.runs_on_card().is_some())
        {
            return false;
        }

        let Some(free) = self.backend.card_memory_free() else { return false };
        let room = free.saturating_sub(self.config.card_reserve).saturating_sub(EXTRA_ROOM);
        if size == 0 || room < size || self.exceeded_video_cap(size).is_some() {
            return false;
        }

        let Ok((local, given)) = self.backend.allocate_video_memory(size, MemoryKind::PLAIN) else {
            return false;
        };
        // The byte count returned to the guest, the spill ledger and the video
        // cap must all continue to describe the same object, even on a card
        // that rounds local allocations differently from system allocations.
        if given != size {
            self.backend.release_memory(local);
            return false;
        }
        if copy {
            self.next_spill_copy = Some(now + COPY_INTERVAL);
            let copied = self.own_space().and_then(|own| {
                self.backend.preserve_contents(&mut super::services!(self), own, map.memory, local, size)
            });
            if copied.is_err() {
                self.backend.release_memory(local);
                return false;
            }
        }
        if self.backend.map(&MapRequest { memory: local, ..*map }).is_err() {
            self.backend.release_memory(local);
            return false;
        }
        let allocation = self.allocations.get_mut(&handle).expect("the allocation being mapped");
        allocation.memory = Some(local);
        allocation.spilled = false;
        self.backend.release_memory(map.memory);
        log::debug!("returned {size:#x} bytes of allocation {handle:#x} to the card on a new mapping");
        true
    }
}
