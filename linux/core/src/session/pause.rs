//! A pause of the whole VM: QEMU stops its processors and lets them go on later, maybe hours later,
//! and QEMU and the daemon stay alive all the while.
//!
//! Every limit on how long the guest's work may take runs on the host's clock, and a paused guest
//! sends nothing. So while the VM is paused no deadline runs out: no queue is failed, nothing counts
//! toward the fault rate, and no gate opens before its fence. [`Session::poll`] still watches work
//! already on the card so it finishes and, once settled, moves video memory off the card when host
//! RAM has room. That goes a step at a time, one for each poll, so that the daemon still answers: the
//! app waits a few seconds for its answer, and a big card's memory takes longer than that. Once
//! settled and done, polling stops so a pause over hours costs no wakeups.
//! When the VM goes on, video memory placement is restored and each deadline moves later by the
//! time it was paused, so what had three seconds left still has three. What the host driver says
//! faulted is still counted while paused: it did fault, and the fault rate is what keeps a guest
//! from stalling the card for others.

use super::Session;
use guesthouse_backend::{Backend, GuestMemory};
use std::fs;
use std::time::Instant;

/// Host RAM kept free before moving a paused guest's video memory into host RAM.
const HOST_RAM_HEADROOM: u64 = 1024 * 1024 * 1024;
const BYTES_PER_MIB: u64 = 1024 * 1024;

/// Where the guest's video memory stands during a pause.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VramHold {
    /// Video memory stays on the card (running, nothing to move, skipped for RAM, or unsupported).
    Kept,
    /// Waiting for work already on the card to settle before moving video memory off it.
    Pending,
    /// Moving off the card, a step for each poll, with this many bytes away so far.
    Releasing(u64),
    /// Moved off the card while paused, by this many bytes, to restore on resume.
    Released(u64),
}

impl VramHold {
    /// The bytes that are off the card for this pause.
    fn away(self) -> u64 {
        match self {
            Self::Releasing(bytes) | Self::Released(bytes) => bytes,
            Self::Kept | Self::Pending => 0,
        }
    }
}

impl<B: Backend, M: GuestMemory> Session<B, M> {
    /// The VM has been paused at `now`. Pausing a paused VM changes nothing. Its video memory leaves
    /// the card in the polls that follow.
    pub fn pause(&mut self, now: Instant) {
        if self.paused_at.is_some() {
            return;
        }
        self.paused_at = Some(now);
        self.vram_hold = VramHold::Pending;
        log::info!("the VM is paused, so none of its deadlines run until it goes on");
    }

    /// The VM goes on at `now`. Video memory placement is restored, and every deadline moves later
    /// by the time it was paused. Going on with a VM that wasn't paused changes nothing.
    pub fn resume(&mut self, now: Instant) {
        let Some(from) = self.paused_at.take() else { return };
        let released = std::mem::replace(&mut self.vram_hold, VramHold::Kept);
        let started = Instant::now();
        if released.away() > 0 {
            self.backend.restore_video_memory();
        }
        self.move_back();
        // The guest is held until all of it is back, so that time counts as paused too.
        let gap = now.saturating_duration_since(from) + started.elapsed();
        self.pending.iter_mut().for_each(|item| item.shift(gap));
        self.gates.values_mut().flatten().for_each(|step| step.shift(gap));
        self.shift_copy_deadlines(gap);
        self.frames.shift_deadlines(gap);
        self.faults.skip(from, now);
        log::info!("the VM goes on after {:.1} seconds paused", gap.as_secs_f64());
    }

    pub fn is_paused(&self) -> bool {
        self.paused_at.is_some()
    }

    /// Bytes of video memory currently moved off the card for this pause, if any.
    pub fn released_video_memory(&self) -> u64 {
        self.vram_hold.away()
    }

    /// Whether the next poll has video memory to move off the card.
    pub(crate) fn releasing_video_memory(&self) -> bool {
        self.is_paused() && matches!(self.vram_hold, VramHold::Releasing(_))
    }

    /// The time a new deadline counts from: now, or while paused the moment the pause began, so that
    /// moving it on by the pause when the VM goes on leaves it all its time.
    pub(crate) fn clock_now(&self) -> Instant {
        self.paused_at.unwrap_or_else(Instant::now)
    }

    /// Whether every queue with work on the card has reached its last rung fence. Work still held
    /// behind a gate has not been sent to the card, and a queue whose work never ends until the
    /// guest ends it is left out.
    pub fn queues_settled(&self) -> bool {
        self.queues.values().all(|queue| {
            queue.failed
                || queue.stays
                || queue.rung.is_none_or(|rung| self.fence_value(queue.fence) >= rung.value)
        })
    }

    /// Whether the card still has work running that must be polled while paused. Once this is
    /// false, the daemon can sleep without a timer until unparked or spoken to.
    pub(crate) fn paused_work_in_flight(&self) -> bool {
        !self.queues_settled() || !self.copies.is_empty() || self.backend.needs_polling()
    }

    /// Moves a step of video memory off the card once work already on it has settled, if host RAM has
    /// room for it all. The room is read again for each step, as others take memory meanwhile.
    pub(crate) fn try_release_video_memory(&mut self) {
        if !self.is_paused() || self.paused_work_in_flight() {
            return;
        }
        let away = match self.vram_hold {
            VramHold::Pending => 0,
            VramHold::Releasing(away) => away,
            VramHold::Kept | VramHold::Released(_) => return,
        };
        let budget = self.ram_budget_for_release();
        if away == 0 && !self.host_has_room(budget) {
            self.vram_hold = VramHold::Kept;
            return;
        }
        let moved = if self.backend.pause_moves_by_copy() {
            self.move_out_a_step(budget)
        } else {
            self.backend.release_video_memory(budget)
        };
        self.vram_hold = match (moved, away) {
            (0, 0) => VramHold::Kept,
            (0, _) => {
                log::info!("moved {} MiB of video memory off the card while paused", away / BYTES_PER_MIB);
                VramHold::Released(away)
            }
            _ => VramHold::Releasing(away.saturating_add(moved)),
        };
    }

    /// Whether the guest has video memory on the card, and host RAM has room for all of it.
    fn host_has_room(&self, budget: u64) -> bool {
        let on_card = self.video_in_use();
        if on_card > budget {
            log::info!(
                "leaving {} MiB of video memory on the card while paused: host RAM budget is {} MiB",
                on_card / BYTES_PER_MIB,
                budget / BYTES_PER_MIB
            );
        }
        (1..=budget).contains(&on_card)
    }

    fn ram_budget_for_release(&self) -> u64 {
        #[cfg(test)]
        if let Some(budget) = self.host_ram_budget {
            return budget;
        }
        read_host_ram_budget()
    }
}

/// Available host RAM minus [`HOST_RAM_HEADROOM`], read from `/proc/meminfo`, or `0` if unreadable.
fn read_host_ram_budget() -> u64 {
    let Ok(text) = fs::read_to_string("/proc/meminfo") else { return 0 };
    parse_mem_available_bytes(&text).unwrap_or(0).saturating_sub(HOST_RAM_HEADROOM)
}

/// Parses `MemAvailable: <n> kB` from `/proc/meminfo` into bytes.
pub(crate) fn parse_mem_available_bytes(meminfo: &str) -> Option<u64> {
    for line in meminfo.lines() {
        let Some(rest) = line.strip_prefix("MemAvailable:") else { continue };
        let kib: u64 = rest.split_whitespace().next()?.parse().ok()?;
        return kib.checked_mul(1024);
    }
    None
}
