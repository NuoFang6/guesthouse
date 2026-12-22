//! The Display area, drawn: its cards, on the tabs `placement.rs` gives them.

use super::display::{CardVm, DisplayAction, DisplayArea, DisplayField, DisplayRow, RateVm};
use super::placement::CardId;
use super::rows::{Explain, RowText, choice_row, note_row, row, section_line, switch_row, titled};
use super::{Cards, PageCx};
use crate::components::{BtnKind, Section, clickable_btn, row_words};
use crate::model::{TabId, UiAction};
use crate::text_input::TextFieldId;
use gpui::{Div, IntoElement, ParentElement, Styled, div, px};

fn act(action: DisplayAction) -> UiAction {
    UiAction::Display(action)
}

fn explain_action(id: String) -> UiAction {
    act(DisplayAction::Explain(id))
}

/// Adds the area's cards for `tab` to `out`, below the tab's own.
pub(crate) fn sections(tab: TabId, area: &DisplayArea, cx: &PageCx, out: &mut Cards) {
    let explain = Explain { open: area.explained.as_deref(), action: &explain_action };
    let screen = area.screen.is_some() || area.rate.is_some() || !area.display_rows.is_empty();
    out.put(tab, CardId::Screen, || screen.then(|| display_card(area, cx, &explain)));
    out.put(tab, CardId::Viewer, || area.viewer.as_ref().map(|viewer| card_of(viewer, cx, &explain)));
    out.put(tab, CardId::Gpu, || area.gpu.as_ref().map(|gpu| card_of(gpu, cx, &explain)));
    out.put(tab, CardId::GraphicsTuning, || {
        area.graphics.as_ref().map(|graphics| card_of(graphics, cx, &explain))
    });
}

/// The Display card: the screen's size and rate, HDR and the driver.
fn display_card(area: &DisplayArea, cx: &PageCx, explain: &Explain) -> Section {
    let mut out = titled(cx, "Screen", "");
    if let Some(screen) = &area.screen {
        let sizes = cx.choices("display-screen", &screen.sizes, screen.chosen, screen.can_edit, |n| {
            act(DisplayAction::ChooseScreenSize(n))
        });
        let text = RowText { id: "screen-size", title: "Screen Size", subtitle: "", info: "" };
        out = out.child(row(cx, text, explain, Some(sizes.into_any_element()), None));
    }
    if let Some(rate) = &area.rate {
        out = out.child(rate_row(rate, cx, explain));
    }
    for each in &area.display_rows {
        out = out.child(display_row(each, cx, explain));
    }
    out
}

/// The rates, and under them the custom rate's field with its Apply button.
fn rate_row(rate: &RateVm, cx: &PageCx, explain: &Explain) -> Div {
    let rates = cx.choices("display-rate", &rate.labels, rate.chosen, rate.can_edit, |n| {
        act(DisplayAction::ChooseRate(n))
    });
    let custom = rate.custom.as_ref().map(|value| {
        div()
            .w_full()
            .mt(px(8.0))
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(row_words("Custom Rate", "", cx.p))
            .child(div().w(px(120.0)).child(cx.text_field(
                "display-custom-rate",
                TextFieldId::Display(DisplayField::CustomRate),
                value,
                "Hz",
            )))
            .child(clickable_btn(
                "display-custom-apply",
                "Apply",
                BtnKind::Secondary,
                rate.can_edit,
                cx.p,
                cx.on(act(DisplayAction::ApplyCustomRate)),
            ))
            .into_any_element()
    });
    let text =
        RowText { id: "refresh-rate", title: "Refresh Rate", subtitle: &rate.subtitle, info: &rate.info };
    // From the start, so the track is as wide as its choices and not as the card.
    let mut below = div().w_full().flex().flex_col().items_start().child(rates);
    if let Some(custom) = custom {
        below = below.child(custom);
    }
    // Under the field, where the person is looking: the range, or why a rate was refused.
    if let Some(note) = &rate.note {
        below = below.child(section_line(cx, note, rate.note_is_error).pb_0());
    }
    row(cx, text, explain, None, Some(below.into_any_element()))
}

/// A card of rows, with its title and note.
fn card_of(vm: &CardVm<DisplayRow>, cx: &PageCx, explain: &Explain) -> Section {
    let mut out = titled(cx, &vm.title, &vm.note);
    for each in &vm.rows {
        out = out.child(display_row(each, cx, explain));
    }
    out
}

fn display_row(each: &DisplayRow, cx: &PageCx, explain: &Explain) -> Div {
    match each {
        DisplayRow::Switch(vm) => switch_row(cx, vm, explain, |key| act(DisplayAction::Toggle(key))),
        DisplayRow::Choice(vm) => choice_row(cx, vm, explain, |key, n| act(DisplayAction::Choose(key, n))),
        DisplayRow::Note(vm) => note_row(cx, vm, explain, act),
    }
}
