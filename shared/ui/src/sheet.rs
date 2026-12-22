//! The sheets that open over a page: their frame, their foot, and the question every host asks.

use crate::areas::PageCx;
use crate::components::{BtnKind, icon_btn, large_btn, lifted};
use crate::icons::Icon;
use crate::model::{DialogVm, UiAction};
use gpui::{
    Div, FontWeight, InteractiveElement, MouseButton, ParentElement, Role, Stateful,
    StatefulInteractiveElement, Styled, div, px,
};

/// The space a sheet leaves to the window's edges.
const BESIDE: f32 = 24.0;

/// A sheet's surface with nothing in it, `width` wide where the window has room. A click on it stays
/// on it; one beside it closes the sheet.
pub(crate) fn frame(id: &'static str, width: f32, cx: &PageCx) -> Stateful<Div> {
    let p = cx.p;
    div()
        .id(id)
        .role(Role::Dialog)
        .w(px(width.min(cx.room.width - 2.0 * BESIDE)))
        .max_h(px(cx.room.height - 2.0 * BESIDE))
        .rounded(px(24.0))
        .bg(p.modal_bg)
        .border_1()
        .border_color(p.border)
        .shadow(lifted(p))
        .flex()
        .flex_col()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(|_, _, cx| cx.stop_propagation())
}

/// A sheet with a title, and a close button at its end; what the caller adds comes under them. What
/// can grow past the window goes in a [`scroll`].
pub(crate) fn sheet(id: &'static str, title: &str, width: f32, cx: &PageCx) -> Stateful<Div> {
    frame(id, width, cx).pt(px(16.0)).pb(px(18.0)).px(px(22.0)).gap(px(12.0)).child(
        div()
            .w_full()
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(
                div().min_w_0().text_size(px(18.0)).font_weight(FontWeight::SEMIBOLD).child(title.to_owned()),
            )
            .child(
                icon_btn(
                    format!("{id}-close"),
                    Icon::Close,
                    "Close",
                    28.0,
                    false,
                    cx.p,
                    cx.on(UiAction::CloseModal),
                )
                .mr(px(-6.0)),
            ),
    )
}

/// The part of a sheet that scrolls when the window is too low for all of it.
pub(crate) fn scroll(id: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_y_scroll()
        .overflow_x_hidden()
        .flex()
        .flex_col()
        .gap(px(14.0))
}

/// The row of buttons at a sheet's foot.
pub(crate) fn foot() -> Div {
    div().w_full().flex_shrink_0().pt(px(6.0)).flex().items_center().justify_end().gap(px(8.0))
}

/// A question to answer before anything is done.
pub(crate) fn render_confirm(dialog: &DialogVm, cx: &PageCx) -> Stateful<Div> {
    let p = cx.p;
    let yes = if dialog.destructive { BtnKind::Danger } else { BtnKind::Primary };
    frame("modal-confirm", 400.0, cx)
        .p(px(22.0))
        .pb(px(18.0))
        .child(div().text_size(px(16.0)).font_weight(FontWeight::SEMIBOLD).child(dialog.title.clone()))
        .child(
            div()
                .id("modal-confirm-body")
                .mt(px(6.0))
                .min_h_0()
                .overflow_y_scroll()
                .line_height(px(20.0))
                .text_color(p.subtext)
                .child(dialog.body.clone()),
        )
        .child(
            foot()
                .pt(px(20.0))
                .child(large_btn(
                    "dlg-cancel",
                    &dialog.cancel_label,
                    BtnKind::Secondary,
                    true,
                    p,
                    cx.on(UiAction::CancelDialog),
                ))
                .child(large_btn(
                    "dlg-confirm",
                    &dialog.confirm_label,
                    yes,
                    dialog.confirm_enabled,
                    p,
                    cx.on(UiAction::ConfirmDialog),
                )),
        )
}
