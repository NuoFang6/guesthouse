//! What the small window of `guesthouse --app` looks like: a heading, the lines of an opening under
//! way or the words of one that stopped, and its buttons. It is as high as its words need.

use crate::bar_paint::{Painter, draw_checkmark, fill_rounded_rect, stroke_rounded_rect};
use guesthouse_app_core::app_windows::opening::{Action, StepState};
use guesthouse_basics::theme::ThemePalette;
use tiny_skia::Pixmap;

pub const WIDTH: i32 = 420;
const MARGIN: f32 = 20.0;
const HEADING_SIZE: f32 = 15.0;
const TEXT_SIZE: f32 = 13.0;
const HEADING_LINE: f32 = 22.0;
const TEXT_LINE: f32 = 20.0;
const STEP_LINE: f32 = 28.0;
/// Where a step's text starts, after its mark.
const STEP_TEXT: f32 = 28.0;
const BUTTON_H: f32 = 32.0;
const BUTTON_PAD: f32 = 16.0;
const BUTTON_GAP: f32 = 10.0;
/// So many lines of a message, and no more: the log has all of it.
const MOST_LINES: usize = 14;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Press {
    Close,
    ShowLog,
    Act(Action),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Content {
    Steps(Vec<(String, StepState)>),
    Words(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    pub heading: String,
    pub content: Content,
    /// From left to right. The last is the one Enter presses when it is an [`Action`].
    pub buttons: Vec<(String, Press)>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn has(&self, x: f64, y: f64) -> bool {
        let (x, y) = (x as f32, y as f32);
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
}

/// The page with every line broken and placed, for a window [`WIDTH`] wide.
#[derive(Debug, Clone, PartialEq)]
pub struct Laid {
    heading: Vec<String>,
    words: Vec<String>,
    pub height: i32,
    pub buttons: Vec<(Rect, Press)>,
}

/// Breaks text into lines no wider than `most`: between words, and inside one that is too wide itself,
/// as a path can be.
pub fn wrap(text: &str, most: f32, width: &dyn Fn(&str) -> f32) -> Vec<String> {
    let mut lines = Vec::new();
    for paragraph in text.lines() {
        let mut line = String::new();
        for word in paragraph.split_whitespace() {
            let joined = if line.is_empty() { word.to_owned() } else { format!("{line} {word}") };
            if width(&joined) <= most {
                line = joined;
                continue;
            }
            if !line.is_empty() {
                lines.push(std::mem::take(&mut line));
            }
            for character in word.chars() {
                line.push(character);
                if width(&line) > most && line.chars().count() > 1 {
                    line.pop();
                    lines.push(std::mem::replace(&mut line, character.to_string()));
                }
            }
        }
        lines.push(line);
    }
    lines
}

pub fn lay_out(page: &Page, painter: &Painter) -> Laid {
    let most = WIDTH as f32 - 2.0 * MARGIN;
    let heading = wrap(&page.heading, most, &|text| painter.measure_text(text, HEADING_SIZE, false));
    let mut y = MARGIN + HEADING_LINE * heading.len() as f32 + 8.0;
    let words = match &page.content {
        Content::Steps(steps) => {
            y += STEP_LINE * steps.len() as f32;
            Vec::new()
        }
        Content::Words(text) => {
            let mut lines = wrap(text, most, &|text| painter.measure_text(text, TEXT_SIZE, false));
            lines.truncate(MOST_LINES);
            y += TEXT_LINE * lines.len() as f32;
            lines
        }
    };
    y += 14.0;
    let mut right = WIDTH as f32 - MARGIN;
    let mut buttons = Vec::new();
    for (label, press) in page.buttons.iter().rev() {
        let w = painter.measure_text(label, TEXT_SIZE, false) + 2.0 * BUTTON_PAD;
        buttons.push((Rect { x: right - w, y, w, h: BUTTON_H }, *press));
        right -= w + BUTTON_GAP;
    }
    buttons.reverse();
    if !buttons.is_empty() {
        y += BUTTON_H;
    }
    Laid { heading, words, height: (y + MARGIN).ceil() as i32, buttons }
}

/// What Enter presses: the way on, if there is one.
pub fn main_press(page: &Page) -> Option<Press> {
    page.buttons.iter().map(|(_, press)| *press).find(|press| matches!(press, Press::Act(_)))
}

pub fn paint(
    painter: &mut Painter,
    page: &Page,
    laid: &Laid,
    palette: &ThemePalette,
    scale: f32,
    phase: f32,
    under_pointer: Option<Press>,
) -> Option<Pixmap> {
    let (w, h) = (WIDTH as f32, laid.height as f32);
    let mut pm = Pixmap::new((w * scale).round() as u32, (h * scale).round() as u32)?;
    let s = scale;
    fill_rounded_rect(&mut pm, 0.0, 0.0, w * s, h * s, 12.0 * s, palette.modal_bg);
    let edge = 0.5 * s;
    stroke_rounded_rect(
        &mut pm,
        edge,
        edge,
        (w - 1.0) * s,
        (h - 1.0) * s,
        12.0 * s,
        s,
        palette.border_strong,
    );
    let mut y = MARGIN + 15.0;
    for line in &laid.heading {
        painter.draw_text(&mut pm, line, MARGIN * s, y * s, HEADING_SIZE * s, palette.text, false);
        y += HEADING_LINE;
    }
    y += 8.0;
    for line in &laid.words {
        painter.draw_text(&mut pm, line, MARGIN * s, y * s, TEXT_SIZE * s, palette.subtext, false);
        y += TEXT_LINE;
    }
    if let Content::Steps(steps) = &page.content {
        for (text, state) in steps {
            let (cx, cy) = (MARGIN + 8.0, y - 4.5);
            match state {
                StepState::Done => draw_checkmark(&mut pm, cx * s, cy * s, s, palette.green),
                StepState::Now => painter.draw_spinner(&mut pm, (cx, cy), 7.0, 2.0, s, palette.accent, phase),
                StepState::Later => {}
            }
            let colour = if *state == StepState::Later { palette.muted } else { palette.text };
            painter.draw_text(&mut pm, text, (MARGIN + STEP_TEXT) * s, y * s, TEXT_SIZE * s, colour, false);
            y += STEP_LINE;
        }
    }
    for ((rect, press), (label, _)) in laid.buttons.iter().zip(&page.buttons) {
        let is_way_on = matches!(press, Press::Act(_));
        let (fill, text) = match (is_way_on, under_pointer == Some(*press)) {
            (true, _) => (palette.accent, palette.on_accent),
            (false, true) => (palette.selected, palette.text),
            (false, false) => (palette.surface1, palette.text),
        };
        fill_rounded_rect(&mut pm, rect.x * s, rect.y * s, rect.w * s, rect.h * s, 8.0 * s, fill);
        let x = rect.x + BUTTON_PAD;
        painter.draw_text(&mut pm, label, x * s, (rect.y + 21.0) * s, TEXT_SIZE * s, text, false);
    }
    Some(pm)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ten to a character, whatever it is.
    fn width(text: &str) -> f32 {
        text.chars().count() as f32 * 10.0
    }

    #[test]
    fn text_is_broken_between_words_and_a_long_word_inside() {
        assert_eq!(wrap("one two three", 80.0, &width), ["one two", "three"]);
        assert_eq!(wrap("one\ntwo", 80.0, &width), ["one", "two"]);
        assert_eq!(wrap("a C:\\Windows\\x.exe b", 60.0, &width), ["a", "C:\\Win", "dows\\x", ".exe b"]);
        assert_eq!(wrap("", 80.0, &width), Vec::<String>::new());
    }

    #[test]
    fn a_window_is_as_high_as_its_words_and_its_buttons_are_inside() {
        let painter = Painter::new();
        let page = |words: &str| Page {
            heading: "Paint was not opened".into(),
            content: Content::Words(words.into()),
            buttons: vec![
                ("Show Log".into(), Press::ShowLog),
                ("Close".into(), Press::Close),
                ("Try Again".into(), Press::Act(Action::Again)),
            ],
        };
        let short = lay_out(&page("No."), &painter);
        let long = lay_out(&page(&"The machine did not answer. ".repeat(12)), &painter);
        assert!(long.height > short.height);
        for laid in [&short, &long] {
            assert_eq!(laid.buttons.len(), 3);
            for (rect, _) in &laid.buttons {
                assert!(rect.x >= MARGIN && rect.x + rect.w <= WIDTH as f32 - MARGIN + 0.5, "{rect:?}");
                assert!(rect.y + rect.h <= laid.height as f32 - MARGIN + 1.0, "{rect:?}");
            }
        }
        let endless = lay_out(&page(&"word ".repeat(5000)), &painter);
        assert_eq!(endless.words.len(), MOST_LINES);
        assert_eq!(main_press(&page("No.")), Some(Press::Act(Action::Again)));
    }
}
