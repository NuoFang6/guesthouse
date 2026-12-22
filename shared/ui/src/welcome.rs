//! The window with no machine in it yet: the two systems most people start with, each one press away.

use crate::areas::PageCx;
use crate::components::{BtnKind, large_btn, surface};
use crate::icon_tiles;
use crate::model::{GuestKind, MachineIcon, UiAction};
use gpui::{Div, FontWeight, ParentElement, Styled, div, img, px};

const CARD: f32 = 250.0;

pub(crate) fn render_welcome(cx: &PageCx) -> Div {
    let computer = if cfg!(target_os = "macos") { "Mac" } else { "PC" };
    let card = |id: &'static str, kind, title: &'static str, about: &'static str, button| {
        let icon = MachineIcon::default_for(kind);
        surface(cx.p)
            .w(px(CARD))
            .rounded(px(20.0))
            .px(px(20.0))
            .pt(px(22.0))
            .pb(px(18.0))
            .flex()
            .flex_col()
            .items_center()
            .text_center()
            .child(img(icon_tiles::tile(icon, 52.0)).size(px(52.0)))
            .child(div().mt(px(12.0)).text_size(px(16.0)).font_weight(FontWeight::SEMIBOLD).child(title))
            .child(div().mt(px(3.0)).mb(px(16.0)).text_color(cx.p.muted).child(about))
            .child(large_btn(id, "New Machine", button, true, cx.p, cx.on(UiAction::OpenNewMachine)).w_full())
    };
    div()
        .w_full()
        .flex_1()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .child(div().text_size(px(28.0)).font_weight(FontWeight::SEMIBOLD).child("Add your first machine"))
        .child(
            div()
                .mt(px(6.0))
                .text_size(px(15.0))
                .text_color(cx.p.muted)
                .child(format!("It gets its own window, disk and network on this {computer}.")),
        )
        .child(
            div()
                .mt(px(28.0))
                .flex()
                .flex_wrap()
                .justify_center()
                .gap(px(16.0))
                .child(card(
                    "welcome-windows",
                    GuestKind::Windows,
                    "Windows 11",
                    "Installed and set up for you",
                    BtnKind::Primary,
                ))
                .child(card(
                    "welcome-linux",
                    GuestKind::Linux,
                    "Linux",
                    "Ubuntu, Debian or Fedora",
                    BtnKind::Secondary,
                )),
        )
}
