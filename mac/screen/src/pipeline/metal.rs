// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What the Metal thread draws next, and the frame it keeps while nobody can see the window.

use super::{GpuSlotTracker, MetalPresentMailbox, PendingMetalFrame};

#[derive(Default)]
pub struct MetalState {
    pub mailbox: MetalPresentMailbox,
    pub gpu_slots: GpuSlotTracker,
    pub active_generation: u32,
    pub redraw: bool,
    /// The window was covered since the last frame was taken, even if it is seen again by now.
    pub was_covered: bool,
    pub stop: bool,
}

impl MetalState {
    /// The next frame to draw, and whether it is the shown one again. A covered window draws
    /// nothing: the mailbox keeps the newest frame, and a redraw stays asked for.
    pub fn next_frame(&mut self, covered: bool) -> Option<(PendingMetalFrame, bool)> {
        if covered {
            return None;
        }
        loop {
            let redraw = std::mem::take(&mut self.redraw);
            let pending = self.mailbox.take_next();
            let replay = pending.is_none();
            let frame = pending.or_else(|| {
                let token = self.gpu_slots.shown?;
                redraw.then_some(PendingMetalFrame {
                    token,
                    host_time: 0,
                    signal_value: 0,
                    stream: 0,
                    sequence: 0,
                })
            })?;
            if frame.token.generation != self.active_generation {
                continue;
            }
            self.was_covered = false;
            self.gpu_slots.begin_presenting(frame.token);
            self.gpu_slots.add_gpu_read(frame.token);
            return Some((frame, replay));
        }
    }

    /// The window is seen again. On the Metal route, draw the frame that waited, or the shown one
    /// once more, since the window can have another size by now.
    pub fn uncover(&mut self, on_metal: bool) {
        if let Some(frame) = &mut self.mailbox.pending {
            // The time it waited is not a latency.
            frame.host_time = 0;
        }
        self.redraw = on_metal;
    }

    /// A replay owns no new slot. Keep the request while that picture is still current.
    pub fn retry_replay(&mut self, frame: PendingMetalFrame) -> bool {
        if self.mailbox.has_pending() || self.gpu_slots.shown != Some(frame.token) {
            return false;
        }
        self.redraw = true;
        true
    }

    /// `frame` got no drawable, as happens while the window is being covered. Keeps it for the
    /// next draw, unless a newer one waits or its slots have gone. Call before `finish_presenting`.
    pub fn keep_undrawn(&mut self, frame: PendingMetalFrame, covered: bool) -> bool {
        let hidden = covered || self.was_covered || self.redraw;
        let keep = hidden && !self.mailbox.has_pending() && self.gpu_slots.reading();
        if keep {
            self.mailbox.pending = Some(PendingMetalFrame { host_time: 0, ..frame });
        }
        keep
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipeline::FrameSlotToken;

    fn frame(slot: u32) -> PendingMetalFrame {
        let token = FrameSlotToken { generation: 1, slot, width: 1920, height: 1080 };
        PendingMetalFrame { token, host_time: 5, signal_value: 7, stream: 1, sequence: slot.into() }
    }

    /// A state with slot 0 on screen and nothing in flight.
    fn showing() -> MetalState {
        let mut m = MetalState { active_generation: 1, ..Default::default() };
        m.mailbox.enqueue(frame(0));
        let (first, replay) = m.next_frame(false).unwrap();
        assert!(!replay);
        assert!(m.gpu_slots.finish_presenting(first.token, true).is_empty());
        assert_eq!(m.gpu_slots.finish_gpu_read(first.token), None);
        m
    }

    #[test]
    fn covered_window_keeps_the_newest_frame_and_draws_it_when_seen() {
        let mut m = showing();
        let mut released = Vec::new();
        for slot in 1..=5 {
            released.extend(m.mailbox.enqueue(frame(slot)).0.map(|t| t.slot));
            assert_eq!(m.next_frame(true), None);
            assert!(!m.gpu_slots.reading());
        }
        // The shown slot and the newest one: a reader may hold four.
        assert_eq!(released, [1, 2, 3, 4]);
        assert_eq!(m.gpu_slots.held_count() + usize::from(m.mailbox.has_pending()), 2);

        m.uncover(true);
        let waited = PendingMetalFrame { host_time: 0, ..frame(5) };
        assert_eq!(m.next_frame(false), Some((waited, false)));
        assert_eq!(m.gpu_slots.finish_presenting(waited.token, true), [frame(0).token]);
        // One draw, and the next frame wakes the thread again.
        assert_eq!(m.next_frame(false), None);
        assert!(m.mailbox.enqueue(frame(6)).1);
    }

    #[test]
    fn uncovering_an_idle_screen_draws_the_shown_frame_once() {
        let mut m = showing();
        m.redraw = true;
        assert_eq!(m.next_frame(true), None);
        m.uncover(true);
        let (again, replay) = m.next_frame(false).unwrap();
        assert_eq!((again.token, replay), (frame(0).token, true));
        assert_eq!(m.next_frame(false), None);

        // The layer has the picture now, and an old Metal frame must not cover it.
        m.redraw = true;
        m.uncover(false);
        assert_eq!(m.next_frame(false), None);
    }

    #[test]
    fn a_replay_without_a_drawable_tries_again_unless_replaced() {
        let mut m = showing();
        m.uncover(true);
        let (f, replay) = m.next_frame(false).unwrap();
        assert!(replay);
        assert_eq!(m.gpu_slots.finish_gpu_read(f.token), None);
        assert!(m.gpu_slots.finish_presenting(f.token, false).is_empty());
        assert!(m.retry_replay(f));
        assert_eq!(m.next_frame(false), Some((f, true)));
        m.mailbox.enqueue(frame(1));
        assert!(!m.retry_replay(f));
        m.mailbox.clear_pending();
        m.gpu_slots.reset_for_new_generation();
        assert!(!m.retry_replay(f));
    }

    #[test]
    fn last_frame_without_a_drawable_waits_for_the_window() {
        let failed = |m: &mut MetalState| {
            m.mailbox.enqueue(frame(1));
            let (f, _) = m.next_frame(false).unwrap();
            assert_eq!(m.gpu_slots.finish_gpu_read(f.token), None);
            f
        };
        // Covered while it waited for a drawable, and the guest drew nothing after it.
        let mut m = showing();
        let f = failed(&mut m);
        assert!(m.keep_undrawn(f, true));
        m.gpu_slots.finish_presenting(f.token, false);
        assert_eq!(m.next_frame(true), None);
        m.uncover(true);
        assert_eq!(m.next_frame(false).unwrap().0.token, frame(1).token);

        // Seen again before the drawable timed out.
        let mut m = showing();
        let f = failed(&mut m);
        m.uncover(true);
        assert!(m.keep_undrawn(f, false));

        // The same, and `uncover` has not run yet.
        let mut m = showing();
        let f = failed(&mut m);
        m.was_covered = true;
        assert!(m.keep_undrawn(f, false));
        m.gpu_slots.finish_presenting(f.token, false);
        assert_eq!(m.next_frame(false).unwrap().0.token, frame(1).token);
        assert!(!m.was_covered);

        // A visible window doesn't try again by itself, a newer frame wins, and a slot of an old
        // generation is not ours to keep.
        let mut m = showing();
        let f = failed(&mut m);
        assert!(!m.keep_undrawn(f, false));
        let mut m = showing();
        let f = failed(&mut m);
        m.mailbox.enqueue(frame(2));
        assert!(!m.keep_undrawn(f, true));
        let mut m = showing();
        let f = failed(&mut m);
        m.gpu_slots.reset_for_new_generation();
        assert!(!m.keep_undrawn(f, true));
    }
}
