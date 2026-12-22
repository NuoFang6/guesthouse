// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Export telemetry counters and per-frame completion accounting for the control socket.

use super::{FORMAT_L10R, FORMAT_RGHA};
use crate::display::ShownSurface;
use crate::own;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// What the export has done, for the control socket's `status`.
#[derive(Default)]
pub struct Counts {
    /// How many readers there are.
    pub readers: AtomicU64,
    /// Frame messages readers were sent: a frame sent to two readers counts two.
    pub published: AtomicU64,
    /// Guest submissions held up by a busy queue, resize, snapshot or lack of slots.
    /// The newest picture is retried and may still be copied.
    pub skipped: AtomicU64,
    /// Frame messages a reader's queue had no room for.
    pub dropped: AtomicU64,
    /// Frames the display would not draw into a slot, such as one of the size before.
    pub failed: AtomicU64,
    /// Surfaces shown through Kosmodrom's display, and those of them that were not: no such
    /// surface, or not of the picture's size.
    pub shown: AtomicU64,
    pub show_refused: AtomicU64,
    /// Completed Metal copies from Kosmodrom-owned and PVG-mapped display surfaces.
    pub owned_copies: AtomicU64,
    pub mapped_copies: AtomicU64,
    pub owned_fp16_copies: AtomicU64,
    pub owned_pq_copies: AtomicU64,
    /// Zero-copy direct IOSurface frames published without Copy 1 GPU blit.
    pub zero_copy_frames: AtomicU64,
    /// Frames exported via GPU blit / packed draw into a fallback slot.
    pub blit_frames: AtomicU64,
    /// Zero-copy-backed frames that fell back to GPU blit (contended or format mismatch).
    pub zero_copy_fallbacks: AtomicU64,
    /// Accumulated GPU execution time (ns) spent in Copy 1 blits.
    pub blit_gpu_ns: AtomicU64,
    /// Whether the picture is now such a surface's, not the firmware's.
    pub by_kosm: AtomicBool,
    /// The slots' size, width above height; 0 before there are slots.
    pub size: AtomicU64,
    /// Words of the cursor that came through Kosmodrom's display.
    pub cursors: AtomicU64,
}

impl Counts {
    /// The counts as the `status` line shows them.
    pub fn line(&self) -> String {
        format!(
            " readers {} published {} skipped {} dropped {} failed {} kosm {} shown {} refused {} cursor {} owned_copies {} mapped_copies {} owned_fp16_copies {} owned_pq_copies {} zero_copy_frames {} blit_frames {} zero_copy_fallbacks {}",
            self.readers.load(Ordering::Relaxed),
            self.published.load(Ordering::Relaxed),
            self.skipped.load(Ordering::Relaxed),
            self.dropped.load(Ordering::Relaxed),
            self.failed.load(Ordering::Relaxed),
            if self.by_kosm.load(Ordering::Relaxed) { "on" } else { "off" },
            self.shown.load(Ordering::Relaxed),
            self.show_refused.load(Ordering::Relaxed),
            self.cursors.load(Ordering::Relaxed),
            self.owned_copies.load(Ordering::Relaxed),
            self.mapped_copies.load(Ordering::Relaxed),
            self.owned_fp16_copies.load(Ordering::Relaxed),
            self.owned_pq_copies.load(Ordering::Relaxed),
            self.zero_copy_frames.load(Ordering::Relaxed),
            self.blit_frames.load(Ordering::Relaxed),
            self.zero_copy_fallbacks.load(Ordering::Relaxed),
        )
    }

    /// The `copy-stats` control socket reply, proving Copy 1 = 0 under zero-copy scanout.
    pub fn copy_stats_line(&self) -> String {
        let blits = self.blit_frames.load(Ordering::Relaxed);
        format!(
            "ok blits {blits} blit_ns {} zero_copy_frames {} blit_frames {blits} zero_copy_fallbacks {}",
            self.blit_gpu_ns.load(Ordering::Relaxed),
            self.zero_copy_frames.load(Ordering::Relaxed),
            self.zero_copy_fallbacks.load(Ordering::Relaxed),
        )
    }
}

/// Remembers the slot a surface's copy is in, once the GPU is done with it.
pub(super) fn note_copied(
    counts: &Counts,
    copied: &Mutex<Option<(i32, u32, u32)>>,
    index: i32,
    surface: ShownSurface,
    format: u32,
    gpu_ns: u64,
) {
    if format == FORMAT_RGHA && surface.mapping & own::OWN != 0 {
        counts.owned_fp16_copies.fetch_add(1, Ordering::Relaxed);
    }
    if format == FORMAT_L10R && surface.mapping & own::OWN != 0 {
        counts.owned_pq_copies.fetch_add(1, Ordering::Relaxed);
    }
    let counter = if surface.mapping & own::OWN != 0 { &counts.owned_copies } else { &counts.mapped_copies };
    counter.fetch_add(1, Ordering::Relaxed);
    counts.blit_frames.fetch_add(1, Ordering::Relaxed);
    counts.blit_gpu_ns.fetch_add(gpu_ns, Ordering::Relaxed);
    *copied.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) =
        Some((index, surface.width, surface.height));
}

/// Remembers the direct slot published without Copy 1 GPU blit.
pub(super) fn note_zero_copy(
    counts: &Counts,
    copied: &Mutex<Option<(i32, u32, u32)>>,
    index: i32,
    surface: ShownSurface,
) {
    counts.zero_copy_frames.fetch_add(1, Ordering::Relaxed);
    *copied.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) =
        Some((index, surface.width, surface.height));
}
