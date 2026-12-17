//! The rows the Display and Devices areas draw their cards with: a switch, a row of chips, a row that
//! says something with buttons at its end. Each row can have a longer explanation behind a small
//! button after its title, as the GTK app's info buttons, which opens under the row; a host keeps
//! which one is open.

use crate::areas::PageCx;
use crate::areas::display::{ButtonVm, ChoiceVm, NoteVm, SwitchVm};
use crate::components::{BtnKind, card, clickable_btn, toggle_switch};
use crate::model::UiAction;
use gpui::{
    AnyElement, CursorStyle, Div, FontWeight, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, px,
};
use std::fmt::Debug;

/// Which row's explanation is open, and what opens or closes one.
pub(crate) struct Explain<'a> {
    pub open: Option<&'a str>,
    pub action: &'a dyn Fn(String) -> UiAction,
}

/// A row's words: its id, title, subtitle and longer explanation.
pub(crate) struct RowText<'a> {
    pub id: &'a str,
    pub title: &'a str,
    pub subtitle: &'a str,
    pub info: &'a str,
}

/// Labels this long in all go under a row's title rather than at its end.
const CHIPS_AT_END_MOST: usize = 36;

/// A card with its title and, under it, a line such as why nothing on it can change now.
pub(crate) fn titled_card(cx: &PageCx, title: &str, note: &str) -> Div {
    let p = cx.p;
    let mut out = card(p).child(
        div()
            .text_size(px(13.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(p.text)
            .child(title.to_owned()),
    );
    if !note.is_empty() {
        out = out.child(div().text_size(px(12.0)).text_color(p.amber).child(note.to_owned()));
    }
    out
}

/// The first row of a card with no title: a row draws a divider above itself, which only parts
/// it from a title or another row, so here it goes.
pub(crate) fn first_row(row: Div) -> Div {
    row.border_t_0().pt(px(0.0))
}

/// A line under a card's rows: a note, or a problem in the card's own words.
pub(crate) fn card_line(cx: &PageCx, text: &str, is_error: bool) -> Div {
    let p = cx.p;
    div().text_size(px(12.0)).text_color(if is_error { p.red } else { p.subtext }).child(text.to_owned())
}

/// A row: the title with its info button, the subtitle, the control at its end, and under it what
/// `below` holds and the explanation while it's open.
/// The least width a row's words keep before its controls go under them.
const WORDS_LEAST: f32 = 240.0;

pub(crate) fn row(
    cx: &PageCx,
    text: RowText,
    explain: &Explain,
    end: Option<AnyElement>,
    below: Option<AnyElement>,
) -> Div {
    let RowText { id, title, subtitle, info } = text;
    let p = cx.p;
    let open = explain.open == Some(id);
    let mut heading = div().flex().items_center().gap(px(6.0)).child(
        div().text_size(px(13.0)).font_weight(FontWeight::MEDIUM).text_color(p.text).child(title.to_owned()),
    );
    if !info.is_empty() {
        heading = heading.child(
            div()
                .id(SharedString::from(format!("{id}-info")))
                .w(px(17.0))
                .h(px(17.0))
                .rounded_full()
                .border_1()
                .border_color(if open { p.accent } else { p.border_strong })
                .bg(if open { p.accent_bg } else { p.surface0 })
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(10.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if open { p.text } else { p.subtext })
                .cursor(CursorStyle::PointingHand)
                .on_click(cx.on((explain.action)(id.to_owned())))
                .child("i"),
        );
    }
    // The words keep a width of their own; where the controls don't fit beside them, the controls
    // go under them, at the row's end, instead of reaching past the card's edge.
    let mut words = div().flex_1().min_w(px(WORDS_LEAST)).flex().flex_col().gap(px(2.0)).child(heading);
    if !subtitle.is_empty() {
        words = words.child(div().text_size(px(11.5)).text_color(p.subtext).child(subtitle.to_owned()));
    }
    let mut top = div()
        .w_full()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_x(px(16.0))
        .gap_y(px(8.0))
        .child(words);
    if let Some(end) = end {
        top = top.child(div().ml_auto().max_w_full().child(end));
    }
    let mut out = div()
        .w_full()
        .py(px(8.0))
        .border_t_1()
        .border_color(p.border)
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(top);
    if let Some(below) = below {
        out = out.child(below);
    }
    if open && !info.is_empty() {
        out = out.child(
            div()
                .w_full()
                .rounded(px(8.0))
                .bg(p.surface0)
                .px(px(10.0))
                .py(px(8.0))
                .text_size(px(12.0))
                .text_color(p.subtext)
                .child(info.to_owned()),
        );
    }
    out
}

/// A switch on a row; flipping it sends `toggle(its key)`.
pub(crate) fn switch_row<K: Debug + Clone>(
    cx: &PageCx,
    vm: &SwitchVm<K>,
    explain: &Explain,
    toggle: impl Fn(K) -> UiAction,
) -> Div {
    let id = format!("{:?}", vm.key);
    let switch = toggle_switch(
        SharedString::from(format!("{id}-switch")),
        vm.on,
        vm.can_edit,
        cx.p,
        cx.on(toggle(vm.key.clone())),
    );
    let text = RowText { id: &id, title: &vm.title, subtitle: &vm.subtitle, info: &vm.info };
    row(cx, text, explain, Some(switch.into_any_element()), None)
}

/// A row of chips; choosing one sends `choose(its key, its index)`. Long labels go under the title.
pub(crate) fn choice_row<K: Debug + Clone>(
    cx: &PageCx,
    vm: &ChoiceVm<K>,
    explain: &Explain,
    choose: impl Fn(K, usize) -> UiAction,
) -> Div {
    let id = format!("{:?}", vm.key);
    let key = vm.key.clone();
    let chips =
        cx.choices(&format!("{id}-chip"), &vm.labels, vm.chosen, vm.can_edit, |n| choose(key.clone(), n));
    let long = vm.labels.iter().map(String::len).sum::<usize>() > CHIPS_AT_END_MOST;
    let (end, below) =
        if long { (None, Some(chips.into_any_element())) } else { (Some(chips.into_any_element()), None) };
    let text = RowText { id: &id, title: &vm.title, subtitle: &vm.subtitle, info: &vm.info };
    row(cx, text, explain, end, below)
}

/// A row that says something, with its buttons at its end; a button sends `press(its action)`. Its
/// block of text shows with its explanation, with a Copy button.
pub(crate) fn note_row<A: Clone>(
    cx: &PageCx,
    vm: &NoteVm<A>,
    explain: &Explain,
    press: impl Fn(A) -> UiAction,
) -> Div {
    let buttons = buttons(cx, &vm.id, &vm.buttons, press);
    let open = explain.open == Some(vm.id.as_str());
    let below = vm.block.as_ref().filter(|_| open).map(|text| block(cx, &vm.id, text).into_any_element());
    let end = (!vm.buttons.is_empty()).then(|| buttons.into_any_element());
    let text = RowText { id: &vm.id, title: &vm.title, subtitle: &vm.subtitle, info: &vm.info };
    row(cx, text, explain, end, below)
}

/// Buttons side by side.
pub(crate) fn buttons<A: Clone>(
    cx: &PageCx,
    id: &str,
    all: &[ButtonVm<A>],
    press: impl Fn(A) -> UiAction,
) -> Div {
    let mut out = div().flex().items_center().gap(px(8.0));
    for (n, button) in all.iter().enumerate() {
        let kind = if button.destructive { BtnKind::Danger } else { BtnKind::Secondary };
        out = out.child(clickable_btn(
            SharedString::from(format!("{id}-button-{n}")),
            &button.label,
            kind,
            button.enabled,
            cx.p,
            cx.on(press(button.action.clone())),
        ));
    }
    out
}

/// Text to copy, such as commands, in a monospace block with a Copy button.
pub(crate) fn block(cx: &PageCx, id: &str, text: &str) -> Div {
    let p = cx.p;
    let mut lines = div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .font_family(crate::theme::monospace_family())
        .text_size(px(12.0));
    for line in text.lines() {
        lines = lines.child(div().text_color(p.text).child(if line.is_empty() {
            " ".to_owned()
        } else {
            line.to_owned()
        }));
    }
    div()
        .w_full()
        .rounded(px(8.0))
        .bg(p.surface0)
        .border_1()
        .border_color(p.border)
        .p(px(10.0))
        .flex()
        .items_start()
        .gap(px(10.0))
        .child(lines)
        .child(clickable_btn(
            SharedString::from(format!("{id}-copy")),
            "Copy",
            BtnKind::Secondary,
            true,
            p,
            cx.on(UiAction::CopyText(text.to_owned())),
        ))
}

/// A question asked in the card, where the person is looking: its words, commands to copy if it has
/// them, and its buttons. With no confirm button it only tells, and its one button closes it.
pub(crate) fn question(
    cx: &PageCx,
    vm: &crate::areas::devices::QuestionVm,
    yes: UiAction,
    no: UiAction,
    extra: Option<(AnyElement, Option<Div>)>,
) -> Div {
    let p = cx.p;
    let destructive = vm.confirm.as_ref().is_some_and(|(_, destructive)| *destructive);
    let mut out = div()
        .w_full()
        .rounded(px(9.0))
        .bg(if destructive { p.red_bg } else { p.amber_bg })
        .border_1()
        .border_color(if destructive { p.red } else { p.amber })
        .p(px(12.0))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(
            div()
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text)
                .child(vm.title.clone()),
        );
    let body = div().text_size(px(12.5)).text_color(p.text).child(vm.body.clone());
    let mut answers = div().flex().items_center().justify_end().gap(px(8.0));
    if let Some((license, permissions)) = extra {
        // Keep both the optional details and the single decision in the same review.
        // The wheel stays inside the permission list, including at its ends.
        let mut list = div().id("plugin-review-permissions").occlude().max_h(px(150.0)).overflow_y_scroll();
        if let Some(links) = permissions {
            list = list.child(links.pb(px(8.0)));
        }
        out = out.child(list.child(body));
        let mut review = div().mr_auto().flex().items_center().gap(px(12.0)).child(license);
        if vm.body.lines().count() > 5 {
            review = review.child(card_line(cx, "Scroll to review all permissions.", false));
        }
        answers = answers.child(review);
    } else {
        out = out.child(body);
    }
    if let Some(text) = &vm.block {
        out = out.child(block(cx, &vm.id, text));
    }
    answers = answers.child(clickable_btn(
        SharedString::from(format!("{}-no", vm.id)),
        if vm.confirm.is_some() { "Cancel" } else { "Close" },
        BtnKind::Secondary,
        true,
        p,
        cx.on(no),
    ));
    if let Some((label, destructive)) = &vm.confirm {
        answers = answers.child(clickable_btn(
            SharedString::from(format!("{}-yes", vm.id)),
            label,
            if *destructive { BtnKind::Danger } else { BtnKind::Primary },
            true,
            p,
            cx.on(yes),
        ));
    }
    out.child(answers)
}
