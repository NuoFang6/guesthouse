// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Doorbells in the guest's memory: the shadow doorbells of NVM Express 1.3 and later, which its command Doorbell
//! Buffer Config turns on.
//!
//! The driver writes how far it is to a page of its memory, and to the register only to wake the controller. Up to
//! where it needn't do even that, the controller tells it in a second page. A driver that doesn't use them goes on with
//! the registers, as Linux does for the admin queue. Offered only where a queue's thread looks for new commands
//! before it sleeps, see [`crate::storage::look`].

use std::sync::atomic::{Ordering, fence};
use std::sync::{Arc, MutexGuard};

use super::NvmeCore;
use super::queues::CompletionQueue;
use super::regs::*;
use super::wake::SqWake;
use crate::mem::GuestMemory;
use crate::storage::look::{LOOKS, Look};

/// The driver's two pages, laid out like the registers: a submission queue's doorbell and then its completion
/// queue's, four bytes each.
#[derive(Clone, Copy)]
pub(super) struct Pages {
    doorbells: u64,
    events: u64,
}

/// One doorbell in the two pages.
pub(super) struct Shadow {
    mem: Arc<GuestMemory>,
    doorbell: u64,
    event: u64,
    /// How many entries its queue has.
    size: u16,
}

impl Shadow {
    /// Doorbell `index` of a queue of `size` entries, which both sides know to be at `at`.
    fn new(mem: &Arc<GuestMemory>, pages: Pages, index: usize, size: u16, at: u16) -> Self {
        let offset = 4 * index as u64;
        let (doorbell, event) = (pages.doorbells + offset, pages.events + offset);
        let _ = mem.write_u32_le(doorbell, at.into());
        let new = Self { mem: Arc::clone(mem), doorbell, event, size };
        new.wake_past(at);
        new
    }

    /// What the driver wrote last. `None` if the queue has no such place.
    pub(super) fn read(&self) -> Option<u16> {
        let value = self.mem.read_u32_le(self.doorbell)?;
        // What the driver wrote before this is there for whoever has seen it.
        fence(Ordering::Acquire);
        u16::try_from(value).ok().filter(|value| *value < self.size)
    }

    /// Whether `look` finds that the driver has gone on from `at`, as `there` has it.
    pub(super) fn look(&self, look: &mut Look, at: u16, there: impl Fn(u16) -> bool) -> bool {
        look.out(&self.mem, self.doorbell, at, there)
    }

    /// The driver is to write to the register when it goes on from `at`. It may have done so already, so the
    /// doorbell has to be read again after this. It writes the one and then reads the other as well, so one of the
    /// two sides sees what the other did.
    pub(super) fn wake_past(&self, at: u16) {
        let _ = self.mem.write_u32_le(self.event, at.into());
        fence(Ordering::SeqCst);
    }
}

/// The queues don't change under these, as all but the first two run with the admin lock held.
impl NvmeCore {
    pub(super) fn offers_shadow_doorbells() -> bool {
        LOOKS
    }

    fn shadow_pages(&self) -> MutexGuard<'_, Option<Pages>> {
        self.shadow_pages.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn admin_doorbell_buffer_config(&self, cmd: &NvmeCmd, page_size: u64) -> u16 {
        if !Self::offers_shadow_doorbells() {
            return NVME_INVALID_OPCODE | NVME_DNR;
        }
        let pages = Pages { doorbells: cmd.prp1, events: cmd.prp2 };
        let usable =
            |page| page % page_size == 0 && self.mem.checked_offset(page, page_size as usize).is_some();
        if !usable(pages.doorbells) || !usable(pages.events) || pages.doorbells == pages.events {
            return NVME_INVALID_FIELD | NVME_DNR;
        }
        // The queues there are use the first ones until they end.
        if self.shadow_pages().is_some() {
            return NVME_CMD_SEQ_ERROR | NVME_DNR;
        }
        *self.shadow_pages() = Some(pages);
        let tail = {
            let st = self.ctrl.lock().unwrap_or_else(|e| e.into_inner());
            st.admin_sq.as_ref().map_or(0, |sq| sq.tail)
        };
        let _ = self.mem.write_u32_le(pages.doorbells, tail.into());
        self.wake_past_admin_tail(tail);
        let db = self.doorbells.read().unwrap_or_else(|e| e.into_inner());
        if let Some(ref cq) = db.cqs[0] {
            let _ = self.mem.write_u32_le(pages.doorbells + 4, cq.head().into());
            self.wake_past_admin_head(cq);
        }
        for (qid, cq) in db.cqs.iter().enumerate().skip(1) {
            cq.iter().for_each(|cq| self.shadow_cq(qid, cq));
        }
        for (qid, sq) in db.io_sqs.iter().enumerate().skip(1) {
            sq.iter().for_each(|sq| self.shadow_sq(qid, sq.size, &sq.wake));
        }
        NVME_SUCCESS
    }

    /// What counts for the admin queue is the register, as nobody looks at it in memory. So the driver has to be told
    /// to write there each time it goes on from where the register is. For the submission queue's tail with the admin
    /// lock held, and before the commands up to there run: once one is done, the driver may give the next.
    pub(super) fn wake_past_admin_tail(&self, tail: u16) {
        if let Some(pages) = *self.shadow_pages() {
            let _ = self.mem.write_u32_le(pages.events, tail.into());
        }
    }

    /// The same for the completion queue. Its head may move at any time, so it is read with the pages held, and the
    /// last one to write the event has seen the last head.
    pub(super) fn wake_past_admin_head(&self, cq: &CompletionQueue) {
        let pages = self.shadow_pages();
        if let Some(pages) = *pages {
            let _ = self.mem.write_u32_le(pages.events + 4, cq.head().into());
        }
    }

    /// For a completion queue that the driver doesn't use yet, or not while it turns shadow doorbells on.
    pub(super) fn shadow_cq(&self, qid: usize, cq: &CompletionQueue) {
        if let Some(pages) = *self.shadow_pages() {
            cq.use_shadow(|size, head| Shadow::new(&self.mem, pages, 2 * qid + 1, size, head));
        }
    }

    /// The same for a submission queue.
    pub(super) fn shadow_sq(&self, qid: usize, size: u16, wake: &SqWake) {
        if let Some(pages) = *self.shadow_pages() {
            wake.use_shadow(|tail| Shadow::new(&self.mem, pages, 2 * qid, size, tail));
        }
    }

    /// The queues are gone, and the driver's pages with them.
    pub(super) fn end_shadow_doorbells(&self) {
        *self.shadow_pages() = None;
    }
}
