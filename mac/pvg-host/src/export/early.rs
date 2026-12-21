// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! The firmware's picture on a machine whose device has Kosmodrom's part alone: before the
//! guest's kernel driver is up nothing shows frames, and what the firmware and the kernel's early
//! console draw lies in a framebuffer in guest memory, which QEMU's device names when the
//! firmware turns it on (`bypass::transport`'s EARLY_FB). The export's thread copies that memory
//! into a slot a few times a second, with the processor, until the guest shows its first surface
//! or the framebuffer is turned off. Nothing of it runs once the desktop is up.

use super::plan::Outcome;
use super::{Export, FORMAT_BGRA, Publisher, pvg_export_fill_slot};
use crate::guest_memory::GuestMemory;
use std::time::{Duration, Instant};

/// How often the framebuffer is copied: enough for a boot menu and a kernel's lines.
const EVERY: Duration = Duration::from_millis(100);

/// The framebuffer as QEMU named it: `width` by `height` pixels of four bytes, blue first, rows
/// with no gap, at `base` in the guest's memory. The words were the guest's and are checked by
/// whoever makes this: the bytes are all guest memory in one range, and stay mapped while
/// `_memory` is held.
pub struct Picture {
    pub base: *const u8,
    pub width: u32,
    pub height: u32,
    pub _memory: GuestMemory,
}

// SAFETY: the pointer is to guest memory that `_memory` keeps mapped; it is only read, and the
// guest may write it meanwhile, which a picture copied a moment later mends.
unsafe impl Send for Picture {}

impl Export {
    /// The firmware turned its framebuffer on, moved it, or (none) turned it off.
    pub(super) fn early(&mut self, picture: Option<Picture>) {
        // The first announcement only registers the framebuffer. A later one
        // reselects it, including after Linux turned it off and rebooted into
        // a kernel without the driver. The previous surface belongs to the
        // old boot. Periodic copies alone never take over a running desktop.
        if self.early_seen && picture.is_some() && self.surface.is_some() {
            self.display_takes_over(false);
            self.plan.tried(&Outcome::NotDrawn);
        }
        self.early_seen |= picture.is_some();
        self.early = picture.map(|picture| (picture, None));
    }

    /// Copies the firmware's framebuffer into a free slot and hands it out, if it is on, no
    /// surface of the guest's is on show, and the last copy is `EVERY` old.
    pub(super) fn early_frame(&mut self) {
        let Some((picture, last)) = &self.early else { return };
        if self.surface.is_some() || last.is_some_and(|last: Instant| last.elapsed() < EVERY) {
            return;
        }
        let (base, width, height) = (picture.base, picture.width, picture.height);
        if super::needs_new_slots(self.size, width, height, FORMAT_BGRA) {
            if self.in_flight.load(std::sync::atomic::Ordering::Acquire) > 0 {
                return;
            }
            self.new_slots(width, height, FORMAT_BGRA);
        }
        if let Some((_, last)) = &mut self.early {
            *last = Some(Instant::now());
        }
        let Some(slot) = self.publisher.acquire() else { return };
        // SAFETY: the publisher is live, the slot is its own, and the framebuffer is width *
        // height * 4 bytes of mapped guest memory.
        let filled = unsafe { pvg_export_fill_slot(self.publisher.0, slot.index, base, width, height) };
        if filled {
            self.publisher.publish_slot(slot.index, slot.generation);
            *self.copied.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) =
                Some((slot.index, width, height));
        } else {
            self.publisher.cancel(slot);
        }
    }
}

impl Publisher {
    /// Whether the firmware's picture of this size could be a slot's.
    pub fn takes(width: u32, height: u32) -> bool {
        (1..=16384).contains(&width) && (1..=16384).contains(&height)
    }
}
