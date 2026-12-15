//! Reusable GPUI primitives shared across views, tabs, and modal sheets.

use crate::model::{AppModel, UiAction};
use crate::text_field::FieldText;
use crate::text_input::{FieldFocus, TextFieldId};
use crate::theme::{Palette, monospace_family, with_alpha};
use gpui::{
    AnyElement, ClickEvent, CursorStyle, Div, FontWeight, InteractiveElement, IntoElement, ParentElement,
    Rgba, SharedString, Stateful, StatefulInteractiveElement, Styled, div, px,
};

/// Visual tone for an interactive button.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum BtnKind {
    Primary,
    Secondary,
    Danger,
    Ghost,
}

/// Callback signature invoked by shared stateless helper widgets.
pub type Emit<'a> = &'a dyn Fn(UiAction);

/// Standard padded surface card with crisp `ruxn.com` hairline border.
pub fn card(p: &Palette) -> Div {
    div()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .rounded(px(16.0))
        .bg(p.card_bg)
        .border_1()
        .border_color(p.rule)
        .p(px(18.0))
        .flex()
        .flex_col()
        .gap(px(12.0))
}

/// Signature 1px hairline grid container (`ruxn.com` `.gridline` / monolith).
///
/// The background is painted on the rounded outer container itself rather than on square child
/// cells, because GPUI clips `overflow_hidden()` to a rectangle and square child backgrounds
/// would otherwise bleed into the four outer corners.
pub fn monolith(p: &Palette) -> Div {
    div().w_full().min_w_0().rounded(px(16.0)).bg(p.card_bg).border_1().border_color(p.rule).flex()
}

/// One transparent cell inside a [`monolith`] 1px hairline container.
pub fn monolith_cell(_p: &Palette) -> Div {
    div().min_w_0().p(px(14.0)).flex().flex_col().gap(px(4.0))
}

/// Tracked monospace uppercase eyebrow label (`ruxn.com` `.eyebrow`).
pub fn eyebrow(label: &str, color: Rgba) -> Div {
    div()
        .font_family(monospace_family())
        .text_size(px(10.5))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(color)
        .child(label.to_uppercase())
}

/// Compact section header with title and optional mono right note.
pub fn card_header(title: &str, right: Option<&str>, p: &Palette) -> Div {
    let mut row = div().w_full().flex().items_center().justify_between().gap(px(8.0));
    row = row.child(
        div()
            .text_size(px(13.5))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(p.text)
            .child(title.to_string()),
    );
    if let Some(hint) = right {
        row = row.child(
            div()
                .font_family(monospace_family())
                .text_size(px(11.0))
                .text_color(p.muted)
                .child(hint.to_string()),
        );
    }
    row
}

/// Rounded status pill with an optional colored dot.
pub fn pill_badge(label: &str, fg: Rgba, bg: Rgba, with_dot: bool) -> Div {
    let mut row = div()
        .px(px(10.0))
        .py(px(3.5))
        .rounded_full()
        .bg(bg)
        .border_1()
        .border_color(with_alpha(
            ((fg.r * 255.0) as u32) << 16 | ((fg.g * 255.0) as u32) << 8 | ((fg.b * 255.0) as u32),
            0.35,
        ))
        .flex()
        .items_center()
        .gap(px(6.0));
    if with_dot {
        row = row.child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(fg));
    }
    row.child(
        div()
            .font_family(monospace_family())
            .text_size(px(11.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(fg)
            .child(label.to_string()),
    )
}

/// Two-line key/value setting row with a right-aligned control element.
pub fn setting_row(title: &str, subtitle: &str, right: AnyElement, p: &Palette) -> Div {
    div()
        .w_full()
        .py(px(9.0))
        .border_t_1()
        .border_color(p.rule)
        .flex()
        .items_center()
        .justify_between()
        .gap(px(16.0))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.text)
                        .child(title.to_string()),
                )
                .child(div().text_size(px(11.5)).text_color(p.subtext).child(subtitle.to_string())),
        )
        .child(div().flex_shrink_0().child(right))
}

/// `setting_row` with its control under the title, across the whole row: for choices whose number
/// depends on the PC, as its network interfaces, which can wrap onto more lines. Beside the title
/// they would wrap without the row growing, and the last line would hang off the card.
pub fn setting_block(title: &str, subtitle: &str, below: AnyElement, p: &Palette) -> Div {
    div()
        .w_full()
        .py(px(9.0))
        .border_t_1()
        .border_color(p.rule)
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.text)
                        .child(title.to_string()),
                )
                .child(div().text_size(px(11.5)).text_color(p.subtext).child(subtitle.to_string())),
        )
        .child(below)
}

/// Styled button supporting Primary, Secondary, Danger, and Ghost tones.
pub fn action_btn(
    id: impl Into<SharedString>,
    label: &str,
    kind: BtnKind,
    enabled: bool,
    p: &Palette,
    on_press: impl Fn(&mut AppModel) + 'static,
) -> Stateful<Div> {
    let (bg, fg, border) = match (kind, enabled) {
        (_, false) => (p.surface0, p.muted, p.border),
        (BtnKind::Primary, true) => (p.accent, p.on_accent, p.accent),
        (BtnKind::Secondary, true) => (p.surface0, p.text, p.border_strong),
        (BtnKind::Danger, true) => (p.red_bg, p.red, p.red),
        (BtnKind::Ghost, true) => (gpui::rgba(0x00000000), p.subtext, gpui::rgba(0x00000000)),
    };

    let mut btn = div()
        .id(id.into())
        .flex_shrink_0()
        .h(px(30.0))
        .px(px(11.0))
        .rounded(px(7.0))
        .bg(bg)
        .border_1()
        .border_color(border)
        .flex()
        .items_center()
        .justify_center()
        .whitespace_nowrap()
        .text_size(px(12.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .child(label.to_string());

    if enabled {
        btn = btn.cursor(CursorStyle::PointingHand).hover(move |s| s.opacity(0.88)).on_click(
            move |_: &ClickEvent, _, _| {
                // Clicks routed through GuesthouseView wrappers; helper leaves noop unless bound.
                let _ = &on_press;
            },
        );
    }
    btn
}

/// Click-capable button: full-pill (`999px`) on Primary CTAs, crisp `9px` radius on dense controls.
pub fn clickable_btn(
    id: impl Into<SharedString>,
    label: &str,
    kind: BtnKind,
    enabled: bool,
    p: &Palette,
    on_click: impl Fn(&ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> Stateful<Div> {
    let (bg, fg, border) = match (kind, enabled) {
        (_, false) => (p.surface0, p.muted, p.rule),
        (BtnKind::Primary, true) => (p.accent, p.on_accent, p.accent),
        (BtnKind::Secondary, true) => (p.surface0, p.text, p.border_strong),
        (BtnKind::Danger, true) => (p.red_bg, p.red, p.red),
        (BtnKind::Ghost, true) => (gpui::rgba(0x00000000), p.subtext, gpui::rgba(0x00000000)),
    };
    let is_primary = kind == BtnKind::Primary;
    let mut btn = div()
        .id(id.into())
        .flex_shrink_0()
        .h(px(if is_primary { 34.0 } else { 31.0 }))
        .px(px(if is_primary { 16.0 } else { 12.0 }))
        .when(is_primary, |d| d.rounded_full())
        .when(!is_primary, |d| d.rounded(px(9.0)))
        .bg(bg)
        .border_1()
        .border_color(border)
        .flex()
        .items_center()
        .justify_center()
        .whitespace_nowrap()
        .text_size(px(12.5))
        .font_weight(if is_primary { FontWeight::BOLD } else { FontWeight::MEDIUM })
        .text_color(fg)
        .child(label.to_string());

    if enabled {
        btn = btn.cursor(CursorStyle::PointingHand).hover(move |s| s.opacity(0.9)).on_click(on_click);
    }
    btn
}

/// Full-pill secondary outline button for hero stage actions (`Shut Down`, `Pause`, etc.).
pub fn pill_btn(
    id: impl Into<SharedString>,
    label: &str,
    enabled: bool,
    p: &Palette,
    on_click: impl Fn(&ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> Stateful<Div> {
    let (bg, fg, border) =
        if enabled { (p.card_bg, p.text, p.border_strong) } else { (p.surface0, p.muted, p.rule) };
    let hover_bg = p.hover_bg;
    let mut btn = div()
        .id(id.into())
        .flex_shrink_0()
        .h(px(34.0))
        .px(px(15.0))
        .rounded_full()
        .bg(bg)
        .border_1()
        .border_color(border)
        .flex()
        .items_center()
        .justify_center()
        .whitespace_nowrap()
        .text_size(px(12.5))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(fg)
        .child(label.to_string());
    if enabled {
        btn = btn.cursor(CursorStyle::PointingHand).hover(move |s| s.bg(hover_bg)).on_click(on_click);
    }
    btn
}

/// Boolean switch pill rendered on setting rows.
pub fn toggle_switch(
    id: impl Into<SharedString>,
    checked: bool,
    enabled: bool,
    p: &Palette,
    on_click: impl Fn(&ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> Stateful<Div> {
    // A disabled switch keeps its on and off colours, dimmed, so on still reads as on.
    let track_bg = if checked { p.accent } else { p.surface1 };
    let knob_bg = if checked { p.on_accent } else { p.text };

    let mut track = div()
        .id(id.into())
        .w(px(38.0))
        .h(px(22.0))
        .rounded_full()
        .bg(track_bg)
        .p(px(3.0))
        .flex()
        .items_center()
        .when(checked, |d| d.justify_end())
        .child(div().w(px(16.0)).h(px(16.0)).rounded_full().bg(knob_bg))
        .when(!enabled, |d| d.opacity(0.45));

    if enabled {
        track = track.cursor(CursorStyle::PointingHand).on_click(on_click);
    }
    track
}

/// Stepper control (`- value +`) for memory, CPUs, and disk sizing.
pub fn stepper(
    id_prefix: &str,
    value_label: &str,
    can_dec: bool,
    can_inc: bool,
    p: &Palette,
    on_dec: impl Fn(&ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
    on_inc: impl Fn(&ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> Div {
    let mut dec = div()
        .id(SharedString::from(format!("{id_prefix}-dec")))
        .w(px(28.0))
        .h(px(28.0))
        .rounded(px(6.0))
        .bg(p.surface0)
        .border_1()
        .border_color(p.border)
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(14.0))
        .text_color(if can_dec { p.text } else { p.muted })
        .child("-");
    if can_dec {
        dec = dec.cursor(CursorStyle::PointingHand).hover(|s| s.opacity(0.85)).on_click(on_dec);
    }

    let mut inc = div()
        .id(SharedString::from(format!("{id_prefix}-inc")))
        .w(px(28.0))
        .h(px(28.0))
        .rounded(px(6.0))
        .bg(p.surface0)
        .border_1()
        .border_color(p.border)
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(14.0))
        .text_color(if can_inc { p.text } else { p.muted })
        .child("+");
    if can_inc {
        inc = inc.cursor(CursorStyle::PointingHand).hover(|s| s.opacity(0.85)).on_click(on_inc);
    }

    div()
        .flex()
        .items_center()
        .gap(px(8.0))
        .child(dec)
        .child(
            div()
                .min_w(px(68.0))
                .text_center()
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text)
                .child(value_label.to_string()),
        )
        .child(inc)
}

/// Interactive single-line text box backed by `GuesthouseView`'s active-field key handler.
pub fn text_field_box(
    id: impl Into<SharedString>,
    field: TextFieldId,
    value: &str,
    placeholder: &str,
    focus: &FieldFocus,
    p: &Palette,
    on_focus: impl Fn(TextFieldId, &mut gpui::Window, &mut gpui::App) + 'static,
) -> Stateful<Div> {
    masked_field_box(id, field, value, placeholder, false, focus, p, on_focus)
}

/// `text_field_box`, with what is in it shown as dots when `masked`: a password's field.
#[allow(clippy::too_many_arguments, reason = "text_field_box's, and whether it is masked")]
pub(crate) fn masked_field_box(
    id: impl Into<SharedString>,
    field: TextFieldId,
    value: &str,
    placeholder: &str,
    masked: bool,
    focus: &FieldFocus,
    p: &Palette,
    on_focus: impl Fn(TextFieldId, &mut gpui::Window, &mut gpui::App) + 'static,
) -> Stateful<Div> {
    let focused = focus.active == Some(field);
    let border = if focused { p.accent } else { p.border_strong };
    // The focused field draws its line itself, with the caret, the selection and what an input
    // method is composing; the others show their value, or the placeholder.
    let text: AnyElement = match &focus.edit {
        Some((edit, view)) if focused => {
            FieldText::new(edit.clone(), view.clone(), placeholder, p).masked(masked).into_any_element()
        }
        _ if value.is_empty() => placeholder.to_string().into_any_element(),
        _ if masked => crate::text_field::dots(value).into_any_element(),
        _ => value.to_string().into_any_element(),
    };

    // Never shrunk: in a scrolling column, as the report's, a field that clips what is in it would
    // otherwise shrink to its border, and there would be nothing to click or type in.
    div()
        .id(id.into())
        .w_full()
        .h(px(34.0))
        .flex_shrink_0()
        .px(px(10.0))
        .rounded(px(7.0))
        .bg(p.surface0)
        .border_1()
        .border_color(border)
        .cursor(CursorStyle::IBeam)
        .flex()
        .items_center()
        .overflow_hidden()
        .text_size(px(13.0))
        .text_color(if value.is_empty() { p.muted } else { p.text })
        .on_click(move |_, window, cx| on_focus(field, window, cx))
        .child(text)
}

/// Inline informational or error callout banner.
pub fn notice_banner(message: &str, is_error: bool, p: &Palette) -> Div {
    let (fg, bg) = if is_error { (p.red, p.red_bg) } else { (p.amber, p.amber_bg) };
    div()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .rounded(px(9.0))
        .bg(bg)
        .border_1()
        .border_color(fg)
        .px(px(12.0))
        .py(px(9.0))
        .text_size(px(12.5))
        .text_color(p.text)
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
