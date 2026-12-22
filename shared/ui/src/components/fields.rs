//! Controls that hold a value: the switch, the stepper and the text field.

use super::DivWhenExt;
use super::buttons::{DISABLED, icon_btn};
use crate::icons::Icon;
use crate::text_field::FieldText;
use crate::text_input::{FieldFocus, TextFieldId};
use crate::theme::Palette;
use gpui::{
    AnyElement, App, ClickEvent, CursorStyle, Div, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Role, SharedString, Stateful, StatefulInteractiveElement, Styled, Toggled, Window, div,
    px, rgba,
};

/// On or off.
pub fn toggle_switch(
    id: impl Into<SharedString>,
    checked: bool,
    enabled: bool,
    p: &Palette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    // A disabled switch keeps its on and off colours, dimmed, so on still reads as on. A white knob
    // on the light theme's pale track would not be seen dimmed, so that one is dark.
    let unseen = !enabled && !checked && !p.is_dark;
    let knob = if unseen { p.muted } else { rgba(0xffffffff) };
    let track = div()
        .id(id.into())
        .role(Role::Switch)
        .aria_toggled(if checked { Toggled::True } else { Toggled::False })
        .w(px(42.0))
        .h(px(25.0))
        .flex_shrink_0()
        .rounded_full()
        .bg(if checked { p.accent } else { p.surface1 })
        .p(px(2.5))
        .flex()
        .items_center()
        .when(checked, |d| d.justify_end())
        .child(div().size(px(20.0)).rounded_full().bg(knob).shadow(super::raised()))
        .when(!enabled, |d| d.opacity(DISABLED));
    if enabled { track.cursor(CursorStyle::PointingHand).on_click(on_click) } else { track }
}

/// `- value +`, for memory, processors and disk sizes.
pub fn stepper(
    id_prefix: &str,
    value_label: &str,
    can_dec: bool,
    can_inc: bool,
    p: &Palette,
    on_dec: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_inc: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    type OnClick = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;
    // At its end a button stays where it is, dimmed, and its click does nothing.
    let end = |id: &str, icon, label, can: bool, on_click: OnClick| {
        icon_btn(format!("{id_prefix}-{id}"), icon, label, 28.0, false, p, move |event, window, cx| {
            if can {
                on_click(event, window, cx);
            }
        })
        .when(!can, |d| d.opacity(DISABLED).cursor(CursorStyle::Arrow))
    };
    div()
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap(px(6.0))
        .child(end("dec", Icon::Minus, "Less", can_dec, Box::new(on_dec)))
        .child(
            div()
                .min_w(px(68.0))
                .text_center()
                .text_size(px(13.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text)
                .child(value_label.to_owned()),
        )
        .child(end("inc", Icon::Plus, "More", can_inc, Box::new(on_inc)))
}

/// Interactive single-line text box backed by `GuesthouseView`'s active-field key handler.
pub fn text_field_box(
    id: impl Into<SharedString>,
    field: TextFieldId,
    value: &str,
    placeholder: &str,
    focus: &FieldFocus,
    p: &Palette,
    on_focus: impl Fn(TextFieldId, &mut Window, &mut App) + 'static,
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
    on_focus: impl Fn(TextFieldId, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let focused = focus.active == Some(field);
    let border = if focused { p.accent } else { p.border };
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
        .px(px(14.0))
        .rounded_full()
        .bg(p.surface0)
        .border_1()
        .border_color(border)
        .cursor(CursorStyle::IBeam)
        .flex()
        .items_center()
        .overflow_hidden()
        .text_size(px(13.5))
        .text_color(if value.is_empty() { p.muted } else { p.text })
        .on_click(move |_, window, cx| on_focus(field, window, cx))
        .child(text)
}
