//! The window's parts, shared by every page and sheet: buttons, controls that hold a value, and
//! cards with their rows.

mod buttons;
mod fields;
mod rows;
mod tip;

pub use buttons::{BtnKind, clickable_btn, large_btn, segmented};
pub(crate) use buttons::{DISABLED, icon_btn, menu_btn, on_red, segment};
pub(crate) use fields::masked_field_box;
pub use fields::{stepper, text_field_box, toggle_switch};
pub use rows::{Section, card, row_note, section, section_block, setting_block, setting_row};
pub(crate) use rows::{WORDS_LEAST, floating, lifted, raised, row_words, surface};
pub(crate) use tip::tip;

use crate::model::{MachineStatus, MachineVm};
use crate::theme::Palette;
use gpui::{
    CursorStyle, Div, FontWeight, InteractiveElement, ParentElement, Rgba, StatefulInteractiveElement,
    Styled, div, px,
};

/// The dot of a machine's state: green while it runs, amber while something is under way.
pub(crate) fn state_dot(status: &MachineStatus, p: &Palette) -> Rgba {
    if *status == MachineStatus::Running {
        p.live
    } else if *status == MachineStatus::Off {
        p.share_other
    } else {
        gpui::rgba(0xe0a100ff)
    }
}

/// A machine's state in a pill, its dot before `words`.
pub(crate) fn state_chip(m: &MachineVm, words: String, p: &Palette) -> Div {
    let color = if m.status.is_active() {
        p.green
    } else if m.status.is_busy_or_warning() {
        p.amber
    } else {
        p.subtext
    };
    chip(p)
        .text_color(color)
        .child(div().size(px(7.0)).rounded_full().bg(state_dot(&m.status, p)))
        .child(words)
}

/// A small pill of words.
pub(crate) fn chip(p: &Palette) -> Div {
    div()
        .flex_shrink_0()
        .h(px(24.0))
        .pl(px(9.0))
        .pr(px(11.0))
        .rounded_full()
        .bg(p.surface0)
        .flex()
        .items_center()
        .gap(px(7.0))
        .whitespace_nowrap()
        .text_size(px(12.5))
        .font_weight(FontWeight::MEDIUM)
}

/// A state in a pill of its own colors, with a dot where `with_dot`. The guest's and the installer's
/// windows use it too.
pub fn pill_badge(label: &str, fg: Rgba, bg: Rgba, with_dot: bool) -> Div {
    let dot = with_dot.then(|| div().size(px(7.0)).rounded_full().bg(fg));
    div()
        .flex_shrink_0()
        .h(px(24.0))
        .px(px(10.0))
        .rounded_full()
        .bg(bg)
        .flex()
        .items_center()
        .gap(px(7.0))
        .whitespace_nowrap()
        .text_size(px(12.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .children(dot)
        .child(label.to_owned())
}

/// Inline informational or error callout banner.
pub fn notice_banner(message: &str, is_error: bool, p: &Palette) -> Div {
    let (fg, bg) = if is_error { (p.red, p.red_bg) } else { (p.amber, p.amber_bg) };
    div()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .rounded(px(14.0))
        .bg(bg)
        .px(px(14.0))
        .py(px(10.0))
        .text_size(px(13.0))
        .text_color(fg)
        .child(message.to_string())
}

/// Extension trait for clean conditional builder chains.
pub trait DivWhenExt: Sized {
    fn when(self, cond: bool, f: impl FnOnce(Self) -> Self) -> Self {
        if cond { f(self) } else { self }
    }
}

impl<T> DivWhenExt for T {}

/// A line of read-only text that a click copies (`UiAction::CopyText` through `on_click`), for logs
/// and reports: GPUI has no selectable text, and a read-only selection of many lines would be
/// a text view of its own. The pointer and the hover show that it can be clicked.
pub fn copy_line(
    id: impl Into<gpui::ElementId>,
    text: &str,
    p: &Palette,
    on_click: impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> gpui::Stateful<Div> {
    let hover = p.hover_bg;
    div()
        .id(id)
        .flex_shrink_0()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .rounded(px(4.0))
        .px(px(2.0))
        .cursor(CursorStyle::PointingHand)
        .hover(move |s| s.bg(hover))
        .on_click(on_click)
        .child(text.to_owned())
}
