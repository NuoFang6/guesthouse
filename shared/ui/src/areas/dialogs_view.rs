//! The Dialogs area, drawn: the sheets the Mac and Linux apps open, one at a time. About, the log, a
//! plugin's details and the keyboard shortcuts are in `dialogs_sheets.rs`, and Send Report is in
//! `dialogs_report.rs`. What they share is here.
//!
//! The area's preferences are rows of the Settings page (`settings_page.rs`), and its menu is the
//! title bar's (`menu.rs`).

#[path = "dialogs_report.rs"]
mod report;
#[path = "dialogs_sheets.rs"]
mod sheets;

use super::PageCx;
use super::dialogs::{DialogsArea, DialogsSheet};
use crate::theme::{Palette, monospace_family};
use gpui::{AnyElement, Div, InteractiveElement, IntoElement, ParentElement, Stateful, Styled, div, px};

/// How far the line under a sheet's title is drawn up to it, out of the gap between a sheet's parts.
const UP_TO_TITLE: f32 = -9.0;

/// A report's sheet: wide enough for the kinds of problem to stay on one line.
pub(crate) const REPORT_WIDTH: f32 = 680.0;

/// The area's sheet, when one is open.
pub(crate) fn modal(area: &DialogsArea, cx: &PageCx) -> Option<Div> {
    let sheet = match area.open.as_ref()? {
        DialogsSheet::About(about) => sheets::about(about, cx),
        DialogsSheet::Log(log) => sheets::log(log, cx),
        DialogsSheet::PluginDetails(details) => sheets::plugin_details(details, cx),
        DialogsSheet::Shortcuts(keys) => sheets::shortcuts(keys, cx),
        DialogsSheet::Report(report) => report::report(report, cx),
    };
    Some(div().child(sheet))
}

/// What this computer is called: the sheets' words are the same on Mac and Linux but for this.
fn computer(cx: &PageCx) -> &'static str {
    if on_mac(cx) { "Mac" } else { "PC" }
}

/// Only the Mac app fills these in.
fn on_mac(cx: &PageCx) -> bool {
    cx.model.areas.dialogs.mac_settings.is_some()
}

/// Small words right under a sheet's title: the file it shows, or whose details they are.
pub(crate) fn under_title(words: &str, p: &Palette) -> Div {
    div()
        .w_full()
        .flex_shrink_0()
        .mt(px(UP_TO_TITLE))
        .text_size(px(12.5))
        .text_color(p.muted)
        .child(words.to_owned())
}

/// Choices under a row's title, no wider than they are: they would else be drawn across the row.
pub(crate) fn choices_below(choices: Div) -> AnyElement {
    div().w_full().flex().child(choices).into_any_element()
}

/// A box of text in a fixed-width font, to read and to copy: a log, a license, what a report holds.
pub(crate) fn well(id: &'static str, p: &Palette) -> Stateful<Div> {
    div()
        .id(id)
        .w_full()
        .min_h_0()
        .overflow_hidden()
        .rounded(px(14.0))
        .bg(p.surface0)
        .px(px(15.0))
        .py(px(12.0))
        .font_family(monospace_family())
        .text_size(px(12.0))
        .line_height(px(20.0))
        .text_color(p.subtext)
}
