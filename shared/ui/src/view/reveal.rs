//! Brings a question that has just opened into sight, and keeps it there when it grows. It opens by
//! the row that asked it, which can be at the foot of the window or behind the machine bar.

use gpui::{App, Bounds, Div, ParentElement, Pixels, Point, ScrollHandle, Styled, Window, canvas, point, px};
use std::cell::Cell;
use std::rc::Rc;

/// What has happened to a page's question.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Asked {
    #[default]
    Nothing,
    Opened,
    /// What it waited for has come, such as its list: it is taller, and its buttons are lower.
    Grown,
}

/// The page's question, between the host's models and the frames that draw it.
#[derive(Clone, Default)]
pub(crate) struct Question {
    /// What has happened to it since it was last drawn.
    news: Rc<Cell<Asked>>,
    /// Whether it was in sight when it was last drawn.
    in_sight: Rc<Cell<bool>>,
}

impl Question {
    pub fn hear(&self, asked: Asked) {
        // One that has opened and grown before it was ever drawn is still to be shown.
        if asked != Asked::Nothing && self.news.get() != Asked::Opened {
            self.news.set(asked);
        }
    }

    /// It is answered, or its page is left.
    pub fn forget(&self) {
        self.news.take();
        self.in_sight.set(false);
    }

    /// Whether the page moves to it. One that has grown is only followed by a page that had it in
    /// sight: else it is scrolled away, and the page would be pulled from under the reader.
    fn wanted(&self) -> bool {
        match self.news.take() {
            Asked::Nothing => false,
            Asked::Opened => true,
            Asked::Grown => self.in_sight.get(),
        }
    }
}

/// What one frame needs to bring a question into sight.
#[derive(Clone)]
pub(crate) struct Reveal {
    pub page: ScrollHandle,
    pub question: Question,
    /// How much of the page's top and foot is its own space, or behind the machine bar.
    pub top: f32,
    pub foot: f32,
}

impl Reveal {
    /// The question `drawn`, to which the page moves once if it has just opened, or has grown where it
    /// could be seen, and is not all in sight.
    pub fn watch(&self, drawn: Div) -> Div {
        let Self { page, question, top, foot } = self.clone();
        let look = move |at: Bounds<Pixels>, window: &mut Window, _: &mut App| {
            let window_part = page.bounds();
            let sight = (window_part.top() + px(top), window_part.bottom() - px(foot));
            let by = shift((at.top(), at.bottom()), sight);
            let moves = question.wanted();
            question.in_sight.set(moves || by.abs() < px(1.0));
            if moves && by != px(0.0) {
                // This frame's page is laid out already: the next one has it moved.
                let Point { x, y } = page.offset();
                page.set_offset(point(x, y + by));
                window.request_animation_frame();
            }
        };
        drawn.relative().child(canvas(look, |_, (), _, _| ()).absolute().inset_0())
    }
}

/// How far a question from its top to its foot moves to be in `sight`: not at all where it is, and
/// with its top at the top where all of it doesn't fit.
fn shift((top, foot): (Pixels, Pixels), sight: (Pixels, Pixels)) -> Pixels {
    if top < sight.0 || foot - top > sight.1 - sight.0 {
        sight.0 - top
    } else {
        (sight.1 - foot).min(px(0.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_question_that_grows_is_only_followed_from_where_it_was_in_sight() {
        let question = Question::default();
        question.hear(Asked::Opened);
        question.hear(Asked::Grown);
        assert!(question.wanted(), "it was not drawn yet");
        assert!(!question.wanted(), "the page moves once");

        question.in_sight.set(true);
        question.hear(Asked::Grown);
        assert!(question.wanted());
        question.in_sight.set(false);
        question.hear(Asked::Grown);
        assert!(!question.wanted(), "it is scrolled away");
        assert!(!question.wanted());

        question.hear(Asked::Opened);
        question.forget();
        assert!(!question.wanted(), "its page is left");
    }

    #[test]
    fn a_question_moves_only_as_far_as_it_is_out_of_sight() {
        let moved = |top: f32, foot: f32| f32::from(shift((px(top), px(foot)), (px(60.0), px(500.0))));
        assert_eq!(moved(100.0, 300.0), 0.0);
        assert_eq!(moved(60.0, 500.0), 0.0);
        assert_eq!(moved(450.0, 600.0), -100.0, "its foot was behind the bar");
        assert_eq!(moved(20.0, 200.0), 40.0, "its top was over the page's");
        assert_eq!(moved(300.0, 900.0), -240.0, "it is taller than the window: it starts at the top");
        assert_eq!(moved(60.0, 900.0), 0.0);
    }
}
