// SPDX-License-Identifier: GPL-2.0-or-later

/// How a try at handing the picture out went.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    /// Drawn into a slot, and sent to every reader there is.
    Published,
    /// The readers hold every slot.
    NoSlot,
    /// The display drew nothing: the picture changed size, or there is none yet.
    NotDrawn,
    /// The surface Kosmodrom's display was to show is not there, or not of the slots' size.
    Refused,
}

/// When the newest picture is owed to the readers. No calls in it, so it can be tested alone.
#[derive(Default)]
pub(super) struct Plan {
    /// The display has a picture of the slots' size to give.
    picture: bool,
    /// The newest picture found no free slot, and has reached nobody.
    owed: bool,
}

impl Plan {
    pub(super) fn frame(&mut self) {
        self.picture = true;
    }

    /// Whether to try again now, while the guest shows nothing new.
    pub(super) fn try_again(&self) -> bool {
        self.picture && self.owed
    }

    pub(super) fn tried(&mut self, outcome: &Outcome) {
        match outcome {
            Outcome::Published => self.owed = false,
            Outcome::NoSlot => self.owed = true,
            Outcome::NotDrawn | Outcome::Refused => {
                // Not again until the guest shows something: the display would say no again.
                self.picture = false;
                self.owed = false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_tried_again_before_the_guest_shows_a_picture() {
        let mut plan = Plan::default();
        assert!(!plan.try_again());
        plan.tried(&Outcome::NoSlot);
        assert!(!plan.try_again(), "no picture of the slots' size yet");
        plan.frame();
        assert!(plan.try_again());
    }

    #[test]
    fn a_frame_that_found_no_slot_is_owed_until_it_is_published() {
        let mut plan = Plan::default();
        plan.frame();
        assert!(!plan.try_again(), "a frame handed out with the guest's word is owed nothing");
        plan.tried(&Outcome::NoSlot);
        assert!(plan.try_again());
        plan.tried(&Outcome::NoSlot);
        assert!(plan.try_again(), "still owed after another try");
        plan.tried(&Outcome::Published);
        assert!(!plan.try_again());
    }

    #[test]
    fn a_picture_the_display_would_not_draw_waits_for_the_next_frame() {
        let mut plan = Plan::default();
        plan.frame();
        plan.tried(&Outcome::NoSlot);
        plan.tried(&Outcome::NotDrawn);
        assert!(!plan.try_again(), "no retry the display would refuse again");
        plan.frame();
        plan.tried(&Outcome::NoSlot);
        assert!(plan.try_again(), "and owed once there is one");
    }
}
