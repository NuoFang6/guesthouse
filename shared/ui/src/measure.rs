//! How wide words are when drawn, for what must decide its layout before it is laid out.

use crate::theme::ui_font_family;
use gpui::{FontWeight, SharedString, TextRun, Window, font, px};

/// The width of `text` on one line.
pub(crate) fn text_width(text: &str, size: f32, weight: FontWeight, window: &Window) -> f32 {
    if text.is_empty() {
        return 0.0;
    }
    let mut face = font(ui_font_family());
    face.weight = weight;
    let run = TextRun {
        len: text.len(),
        font: face,
        color: gpui::black(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    f32::from(
        window.text_system().layout_line(SharedString::from(text.to_owned()), px(size), &[run], None).width,
    )
}
