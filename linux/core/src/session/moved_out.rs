//! Moving a paused guest's video memory to host RAM and back by copying it, for a card whose driver
//! has no way to move a buffer that is in use.
//!
//! An allocation that has moved out is one the card had no room for, like any other. So a message the
//! guest sent just before it was held finds it as it would on a full card, and one that can't come
//! back stays like that. It keeps its GPU addresses both ways. That is safe only while the guest is
//! held and its work has settled: no processor of the guest's can start more, and every doorbell comes
//! through here. The exception is work the guest feeds to the card by itself, so nothing that such
//! work, or a queue that stopped answering, can reach is moved.

use super::Session;
use guesthouse_backend::{
    Backend, BackendError, GuestMemory, MapRequest, MemoryId, MemoryKind, SpaceId, UnmapRequest,
};
use std::collections::HashSet;
use std::time::{Duration, Instant};

/// Smaller allocations stay on the card. A guest has thousands, each takes about as long to move as a
/// big one, and together they hold little.
pub(crate) const WORTH_MOVING: u64 = 1 << 20;
/// When a step starts no further allocation, so that the daemon still answers between two steps.
const STEP_TIME: Duration = Duration::from_millis(100);
/// How long the way back waits for work on the card to end.
const QUIET_WAIT: Duration = if cfg!(test) { Duration::from_millis(5) } else { Duration::from_secs(1) };
/// What the way back leaves free on the card, or what was free as the pause began if that was less. The
/// card's page tables and the daemon's own channels need video memory too, and with none left a map
/// fails.
const KEEP_FREE: u64 = 128 << 20;
const BYTES_PER_MIB: u64 = 1 << 20;

/// What pauses have moved to host RAM.
#[derive(Debug, Default)]
pub(crate) struct MovedOut {
    /// Each allocation that went, and the host memory it is in. One the card had no room for as the
    /// guest went on stays here, and the end of the next pause tries it again.
    allocations: Vec<(u32, MemoryId)>,
    /// Every allocation taken up in this pause, moved or not, so that none is taken up twice.
    tried: HashSet<u32>,
    /// What stays free on the card on the way back, in bytes.
    keep_free: u64,
    /// Whether the card failed a copy or a map in this pause, so nothing more is asked of it until the
    /// guest goes on.
    card_failed: bool,
}

/// Why an allocation stayed where it was.
#[derive(Debug)]
enum Stayed {
    /// This one can't go. Another may.
    ThisOne(BackendError),
    /// The card failed a copy or a map. Each copy it doesn't finish takes seconds, and a few of them in
    /// a row stop all of the guest's GPU work, so no other is tried.
    CardFailed(BackendError),
}

impl std::fmt::Display for Stayed {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (Self::ThisOne(why) | Self::CardFailed(why)) = self;
        why.fmt(out)
    }
}

impl MovedOut {
    /// Whether nothing is out, so what the guest holds counts where it is.
    pub fn is_empty(&self) -> bool {
        self.allocations.is_empty()
    }
}

impl<B: Backend, M: GuestMemory> Session<B, M> {
    /// Moves a step of the paused guest's allocations into at most `budget` bytes of host RAM. Returns
    /// how much went, which is nothing once there is no more to move.
    pub(super) fn move_out_a_step(&mut self, budget: u64) -> u64 {
        if self.moved_out.card_failed {
            return 0;
        }
        if self.moved_out.tried.is_empty() {
            self.moved_out.keep_free =
                self.backend.card_memory_free().map_or(KEEP_FREE, |free| free.min(KEEP_FREE));
        }
        let started = Instant::now();
        let mut moved: u64 = 0;
        for (handle, size) in self.worth_moving_out() {
            if started.elapsed() >= STEP_TIME {
                break;
            }
            if moved.saturating_add(size) > budget {
                continue;
            }
            self.moved_out.tried.insert(handle);
            match self.move_out(handle, size) {
                Ok(()) => moved += size,
                Err(why) => {
                    log::warn!("{size:#x} bytes of {handle:#x} stay on the card: {why}");
                    if matches!(why, Stayed::CardFailed(_)) {
                        self.moved_out.card_failed = true;
                        break;
                    }
                }
            }
        }
        moved
    }

    /// The allocations that can move and haven't been taken up yet, with their sizes, largest first.
    fn worth_moving_out(&self) -> Vec<(u32, u64)> {
        let unsafe_spaces = self.spaces_that_may_run();
        let slots = self.frames.indirect.as_ref().map_or(&[][..], |ring| &ring.slots);
        let mut found: Vec<(u32, u64)> = self
            .allocations
            .iter()
            .filter(|(handle, allocation)| {
                allocation.size >= WORTH_MOVING
                    && !allocation.spilled
                    && allocation.guest_address.is_none()
                    && allocation.view.is_none()
                    && allocation.pending_pages.is_none()
                    // The CPU's lock would lay it into the window, which host memory can't be.
                    && !allocation.in_video_for_cpu
                    && allocation.memory.is_some_and(|memory| self.backend.can_promote_spill(memory))
                    && !allocation.mappings.iter().any(|mapping| unsafe_spaces.contains(&mapping.space))
                    // The viewer holds these by their files.
                    && !slots.iter().any(|slot| slot.allocation == **handle)
                    && !self.moved_out.tried.contains(handle)
            })
            .map(|(&handle, allocation)| (handle, allocation.size))
            .collect();
        found.sort_unstable_by_key(|&(handle, size)| (std::cmp::Reverse(size), handle));
        found
    }

    /// The address spaces where work may be running that no fence here tells of.
    fn spaces_that_may_run(&self) -> HashSet<SpaceId> {
        let stuck = self.queues.values().filter(|queue| queue.failed || queue.stays).map(|queue| queue.space);
        stuck.chain(self.ring_spaces.iter().copied()).collect()
    }

    fn move_out(&mut self, handle: u32, size: u64) -> Result<(), Stayed> {
        let kind = self.allocations[&handle].kind;
        let (host, given) = self.backend.allocate_spill_memory(size, kind).map_err(Stayed::ThisOne)?;
        self.move_into(handle, host, given)?;
        self.allocations.get_mut(&handle).expect("it has just moved").spilled = true;
        self.moved_out.allocations.push((handle, host));
        Ok(())
    }

    /// Brings back what went to host RAM, before the guest goes on. What the card has no room for any
    /// more stays there until the end of the next pause.
    pub(super) fn move_back(&mut self) {
        self.moved_out.tried.clear();
        self.moved_out.card_failed = false;
        if self.moved_out.is_empty() {
            return;
        }
        if !self.card_is_quiet() {
            log::warn!(
                "the guest runs already, so its video memory stays in host RAM until the next pause ends"
            );
            return;
        }
        let started = Instant::now();
        let kept = match self.keep_room() {
            Ok(kept) => kept,
            Err(why) => {
                log::warn!(
                    "the card has no room, so the video memory stays in host RAM until the next pause ends: {why}"
                );
                return;
            }
        };
        let allocations = std::mem::take(&mut self.moved_out.allocations);
        let unsafe_spaces = self.spaces_that_may_run();
        let (mut back, mut left) = (0, 0);
        let mut why: Option<Stayed> = None;
        for (handle, host) in allocations {
            // The guest can have dropped or locked it with the last messages it sent.
            let Some(allocation) = self.allocations.get(&handle).filter(|allocation| {
                allocation.memory == Some(host) && allocation.spilled && allocation.guest_address.is_none()
            }) else {
                continue;
            };
            let size = allocation.size;
            let may_run = allocation.mappings.iter().any(|mapping| unsafe_spaces.contains(&mapping.space));
            let moved = match why.take_if(|why| matches!(why, Stayed::CardFailed(_))) {
                Some(why) => Err(why),
                None if may_run => {
                    Err(Stayed::ThisOne(BackendError::new("work may be running that uses it")))
                }
                None => self.move_onto_card(handle, size),
            };
            match moved {
                Ok(()) => back += size,
                Err(stayed) => {
                    self.moved_out.allocations.push((handle, host));
                    left += size;
                    why = Some(stayed);
                }
            }
        }
        if let Some(kept) = kept {
            self.backend.release_memory(kept);
        }
        log::info!(
            "moved {} MiB of video memory back to the card in {} ms",
            back / BYTES_PER_MIB,
            started.elapsed().as_millis()
        );
        if let Some(why) = why {
            log::warn!(
                "{} MiB of video memory stay in host RAM until the next pause ends, so what uses them runs \
                 slower: {why}",
                left / BYTES_PER_MIB
            );
        }
    }

    /// Holds what is to stay free on the card, so that the card itself says what doesn't fit beside it.
    /// What a sensor calls free is up to a second old, and after a short pause would still count the
    /// memory that has just left.
    fn keep_room(&mut self) -> Result<Option<MemoryId>, BackendError> {
        // Down to whole MiB, as what was free before may be all there is.
        let wanted = self.moved_out.keep_free.max(self.config.card_reserve) / BYTES_PER_MIB * BYTES_PER_MIB;
        if wanted == 0 {
            return Ok(None);
        }
        let (memory, _) = self.backend.allocate_video_memory(wanted, MemoryKind::PLAIN)?;
        Ok(Some(memory))
    }

    /// Whether nothing runs on the card. Nothing does if the guest was held all along. One that was let
    /// go by something else, such as `cont` typed into QEMU's monitor, can have work there. It gets no
    /// more while this waits, as its doorbells are rung here.
    fn card_is_quiet(&self) -> bool {
        let started = Instant::now();
        while !self.queues_settled() {
            if started.elapsed() > QUIET_WAIT {
                return false;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        !self.paused_work_in_flight()
    }

    fn move_onto_card(&mut self, handle: u32, size: u64) -> Result<(), Stayed> {
        // Others the guest made while this one was out can have filled its cap.
        if self.exceeded_video_cap(size).is_some() {
            return Err(Stayed::ThisOne(BackendError::new("the machine has all the video memory it may")));
        }
        let kind = self.allocations[&handle].kind;
        let (card, given) = self.backend.allocate_video_memory(size, kind).map_err(Stayed::ThisOne)?;
        self.move_into(handle, card, given)?;
        self.allocations.get_mut(&handle).expect("it has just moved").spilled = false;
        Ok(())
    }

    /// Moves what an allocation holds into `to`, which has `given` bytes, and each of its GPU addresses
    /// with it. If any of that fails, it stays where it was and `to` is freed.
    fn move_into(&mut self, handle: u32, to: MemoryId, given: u64) -> Result<(), Stayed> {
        let allocation = &self.allocations[&handle];
        let (from, size) = (allocation.memory.expect("only one with memory moves"), allocation.size);
        // The guest was told the size, and the counts of what it holds go by it.
        let moved = if given == size {
            self.copy_and_remap(handle, from, to, size).map_err(Stayed::CardFailed)
        } else {
            Err(Stayed::ThisOne(BackendError::new(format!("the memory for it has {given:#x} bytes"))))
        };
        if let Err(why) = moved {
            self.backend.release_memory(to);
            return Err(why);
        }
        self.allocations.get_mut(&handle).expect("read above").memory = Some(to);
        self.backend.release_memory(from);
        Ok(())
    }

    fn copy_and_remap(
        &mut self,
        handle: u32,
        from: MemoryId,
        to: MemoryId,
        size: u64,
    ) -> Result<(), BackendError> {
        let own = self.own_space()?;
        self.backend.preserve_contents(&mut super::services!(self), own, from, to, size)?;
        let maps = self.maps_of(handle);
        for (done, map) in maps.iter().enumerate() {
            if let Err(error) = self.remap(map, from, to) {
                for map in &maps[..done] {
                    self.backend.unmap(&unmap_of(map, to)).unwrap_or_else(|why| self.lost(map, &why));
                    self.map_again(map, from);
                }
                return Err(error);
            }
        }
        Ok(())
    }

    /// How each of an allocation's GPU addresses is mapped, as when it was first mapped there.
    fn maps_of(&self, handle: u32) -> Vec<MapRequest> {
        let allocation = &self.allocations[&handle];
        let memory = allocation.memory.expect("only one with memory moves");
        let own = self.own_space;
        let map = |mapping: &crate::tables::Mapping| MapRequest {
            space: mapping.space,
            memory,
            offset: mapping.first,
            length: mapping.length,
            address: mapping.address,
            // An allocation mapped whole at an address chosen here has big pages where it can.
            small_pages: !(self.mapped_addresses.contains_key(&mapping.address)
                && mapping.first == 0
                && mapping.length == allocation.size),
            // The daemon's own copies carry no cache invalidates, so its mappings stay uncached.
            gpu_cached: Some(mapping.space) != own && allocation.gpu_cached,
            readable: true,
            writable: true,
            executable: false,
            memory_type: guesthouse_backend::MapMemoryType::Default,
            driver_protection: mapping.driver_protection,
        };
        allocation.mappings.iter().map(map).collect()
    }

    /// Puts `to` where `from` is mapped. If the card refuses, `from` is there again.
    fn remap(&mut self, map: &MapRequest, from: MemoryId, to: MemoryId) -> Result<(), BackendError> {
        self.backend.unmap(&unmap_of(map, from))?;
        let mapped = self.backend.map(&MapRequest { memory: to, ..*map });
        if mapped.is_err() {
            self.map_again(map, from);
        }
        mapped
    }

    fn map_again(&mut self, map: &MapRequest, memory: MemoryId) {
        if let Err(error) = self.backend.map(&MapRequest { memory, ..*map }) {
            self.lost(map, &error);
        }
    }

    /// An address of the guest's has nothing behind it any more. Its next use would fault on the card,
    /// so the process that has it comes off the GPU before the guest goes on.
    fn lost(&mut self, map: &MapRequest, why: &BackendError) {
        log::error!("{:#x} has lost its memory, so its process comes off the GPU: {why}", map.address);
        if Some(map.space) != self.own_space {
            self.stop_space(map.space);
        }
    }
}

fn unmap_of(map: &MapRequest, memory: MemoryId) -> UnmapRequest {
    UnmapRequest { space: map.space, memory, address: map.address, length: map.length }
}
