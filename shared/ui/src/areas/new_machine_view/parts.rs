//! What New Machine, the first run and a machine's installation are made of, so that they look the
//! same in the Mac, Linux and Windows apps.

use crate::areas::PageCx;
use crate::areas::rows::section_line;
use crate::components::{
    BtnKind, DivWhenExt, clickable_btn, on_red, row_words, section_block, setting_row, stepper, toggle_switch,
};
use crate::icons::{self, Icon};
use crate::model::UiAction;
use crate::sheet::foot;
use crate::theme::Palette;
use gpui::{
    AnyElement, Div, FontWeight, IntoElement, ParentElement, Rgba, SharedString, Stateful, Styled, div, img,
    px, relative,
};

/// New Machine's sheet and those of the first run.
pub(crate) const SHEET: f32 = 580.0;
/// A field at the end of its row.
pub(crate) const FIELD: f32 = 260.0;
/// A bar at the end of its row.
pub(crate) const BAR: f32 = 160.0;
const BAR_HEIGHT: f32 = 6.0;
/// A note longer than this goes over a sheet's buttons and not beside them.
const NOTE_BESIDE_MOST: usize = 56;
const MARK: f32 = 20.0;

/// What a sheet says before its first section.
pub(crate) fn lead(words: &str, cx: &PageCx) -> Div {
    div()
        .w_full()
        .flex_shrink_0()
        .px(px(6.0))
        .text_size(px(13.0))
        .text_color(cx.p.muted)
        .child(words.to_owned())
}

/// A sheet's foot: `start` at its left, what finishes the sheet at its right, and a note in the colour
/// it is given.
pub(crate) fn foot_with(
    note: Option<(&str, Rgba)>,
    start: Option<AnyElement>,
    end: impl IntoIterator<Item = AnyElement>,
) -> Div {
    let say = |(words, color): (&str, Rgba)| {
        div().w_full().px(px(6.0)).text_size(px(12.5)).text_color(color).child(words.to_owned())
    };
    let long = note.is_some_and(|(words, _)| words.len() > NOTE_BESIDE_MOST);
    let (over, beside) = if long { (note, None) } else { (None, note) };
    div()
        .w_full()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .children(over.map(say))
        .child(foot().children(start).child(div().flex_1().min_w_0().children(beside.map(say))).children(end))
}

/// A button of a row.
pub(crate) fn small(
    id: impl Into<SharedString>,
    label: &str,
    enabled: bool,
    action: UiAction,
    cx: &PageCx,
) -> Stateful<Div> {
    clickable_btn(id, label, BtnKind::Secondary, enabled, cx.p, cx.on(action))
}

/// Buttons, and what goes with them, side by side.
pub(crate) fn side_by_side(items: impl IntoIterator<Item = AnyElement>) -> AnyElement {
    div().max_w_full().flex().flex_wrap().items_center().gap(px(6.0)).children(items).into_any_element()
}

/// A row with a field at its end, and under it why what is in the field won't do.
pub(crate) fn field_row(
    title: &str,
    about: &str,
    problem: Option<&str>,
    field: AnyElement,
    cx: &PageCx,
) -> Div {
    let line = div()
        .w_full()
        .flex()
        .items_center()
        .gap(px(12.0))
        .child(row_words(title, about, cx.p).flex_1().min_w_0())
        .child(div().flex_shrink_0().w(px(FIELD)).child(field));
    section_block(cx.p).child(line).children(problem.map(|why| section_line(cx, why, true).py(px(0.0))))
}

/// A row for a file or a folder: its field across the row, and the button that looks for one.
pub(crate) fn path_row(title: &str, about: &str, field: AnyElement, browse: AnyElement, cx: &PageCx) -> Div {
    section_block(cx.p).child(row_words(title, about, cx.p)).child(
        div()
            .w_full()
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(div().flex_1().min_w_0().child(field))
            .child(browse),
    )
}

/// A number, and what the buttons beside it do.
pub(crate) struct Number<'a> {
    pub id: &'a str,
    pub title: &'a str,
    pub about: &'a str,
    pub value: String,
    pub can_less: bool,
    pub can_more: bool,
    pub less: UiAction,
    pub more: UiAction,
}

pub(crate) fn number_row(number: Number, cx: &PageCx) -> Div {
    let Number { id, title, about, value, can_less, can_more, less, more } = number;
    let control = stepper(id, &value, can_less, can_more, cx.p, cx.on(less), cx.on(more));
    setting_row(title, about, control.into_any_element(), cx.p)
}

/// A row with a switch at its end, and before the switch what `more` holds.
pub(crate) fn switch_row(
    id: impl Into<SharedString>,
    (title, about): (&str, &str),
    (on, enabled): (bool, bool),
    action: UiAction,
    more: Option<AnyElement>,
    cx: &PageCx,
) -> Div {
    let switch = toggle_switch(id, on, enabled, cx.p, cx.on(action)).into_any_element();
    let end = div().flex().items_center().gap(px(10.0)).children(more).child(switch);
    setting_row(title, about, end.into_any_element(), cx.p)
}

/// How far something is, as wide as what holds it.
pub(crate) fn progress(share: f32, p: &Palette) -> Div {
    let done = relative(share.clamp(0.0, 1.0));
    div()
        .w_full()
        .h(px(BAR_HEIGHT))
        .rounded_full()
        .bg(p.surface1)
        .child(div().h_full().w(done).min_w(px(BAR_HEIGHT)).rounded_full().bg(p.accent))
}

/// How one of several things stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mark {
    /// A check that went well.
    Good,
    Warning,
    /// A check that went badly.
    Bad,
    /// A step that is done, one at work, one still to come, and the one that failed.
    Done,
    Active,
    Waiting,
    Failed,
}

/// The round mark before a check or a step.
pub(crate) fn mark(which: Mark, p: &Palette) -> Div {
    let round = div().size(px(MARK)).flex_shrink_0().rounded_full().flex().items_center().justify_center();
    let filled = |back: Rgba, icon: Icon, ink: Rgba| (back, icon, ink);
    let (back, icon, ink) = match which {
        Mark::Good => filled(p.green_bg, Icon::Check, p.green),
        Mark::Bad => filled(p.red_bg, Icon::Close, p.red),
        Mark::Done => filled(p.accent, Icon::Check, p.on_accent),
        Mark::Failed => filled(p.red, Icon::Close, on_red(p)),
        Mark::Active => return round.border(px(6.0)).border_color(p.accent),
        Mark::Waiting => return round.border(px(1.5)).border_color(p.share_other),
        Mark::Warning => {
            return round
                .bg(p.amber_bg)
                .text_size(px(12.5))
                .font_weight(FontWeight::BOLD)
                .text_color(p.amber)
                .child("!");
        }
    };
    round.bg(back).child(img(icons::line(icon, 10.0, ink)).size(px(10.0)))
}

/// Lines set apart by a dot each.
pub(crate) fn dotted(lines: &[String], p: &Palette) -> Div {
    section_block(p).gap(px(4.0)).text_size(px(13.0)).text_color(p.subtext).children(lines.iter().map(
        |line| {
            div()
                .w_full()
                .flex()
                .gap(px(9.0))
                .child(div().flex_shrink_0().text_color(p.muted).child("•"))
                .child(div().flex_1().min_w_0().child(line.clone()))
        },
    ))
}

/// `body`, dimmed while it waits for something over it.
pub(crate) fn waiting(ready: bool, body: impl IntoElement) -> Div {
    div().w_full().flex_shrink_0().when(!ready, |d| d.opacity(0.5)).child(body)
}
