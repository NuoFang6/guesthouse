//! Bottom floating live-blade machine dock replacing the bulky left sidebar.
//!
//! Keeps horizontal screen space dedicated to the GPU Stage monitor while offering single-click
//! machine switching, live status dots, `+ New Machine`, and Service health.

use crate::components::DivWhenExt;
use crate::icon_tiles;
use crate::model::{AppModel, MachineStatus, MachineVm, ServiceView, UiAction};
use crate::theme::{Palette, monospace_family};
use gpui::{
    ClickEvent, CursorStyle, Div, FontWeight, InteractiveElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, img, px,
};

const BLADE_ICON: f32 = 24.0;
const BLADE_HOLDER: f32 = 30.0;

fn blade_tile(m: &MachineVm, p: &Palette) -> Div {
    let ring = if m.status.is_active() {
        p.green
    } else if m.status.is_busy_or_warning() {
        p.amber
    } else {
        p.rule
    };
    div()
        .size(px(BLADE_HOLDER))
        .flex_shrink_0()
        .rounded(px(8.0))
        .border_2()
        .border_color(ring)
        .bg(p.main_bg)
        .flex()
        .items_center()
        .justify_center()
        .when(m.status == MachineStatus::Off, |d| d.opacity(0.72))
        .child(img(icon_tiles::tile(m.icon)).size(px(BLADE_ICON)))
}

/// Renders the bottom machine filmstrip dock.
pub fn render_dock(
    model: &AppModel,
    fleet_open: bool,
    p: &Palette,
    on_select: impl Fn(String, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
    on_toggle_fleet: impl Fn(&ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
    emit_clone: impl Fn() -> Box<dyn Fn(UiAction, &mut gpui::Window, &mut gpui::App)> + Copy,
) -> Div {
    let selected_key = (!fleet_open).then(|| model.current_machine().map(|m| m.key())).flatten();
    let e_new = emit_clone();

    let mut strip = div()
        .id("dock-machine-strip")
        .flex_1()
        .min_w_0()
        .overflow_x_scroll()
        .flex()
        .items_center()
        .gap(px(8.0));

    for m in &model.machines {
        let selected = selected_key == Some(m.key());
        let key = m.key().to_owned();
        let select_cb = on_select.clone();

        let dot_color = if m.status.is_active() {
            p.green
        } else if m.status.is_busy_or_warning() {
            p.amber
        } else {
            p.muted
        };

        let status_color = if m.status.is_active() {
            p.green
        } else if m.status.is_busy_or_warning() {
            p.amber
        } else {
            p.subtext
        };

        let bg = if selected { p.accent_bg } else { p.card_bg };
        let border = if selected { p.hot } else { p.rule };
        let hover_bg = p.hover_bg;

        let mut name_row = div().flex().items_center().gap(px(5.0)).child(
            div()
                .text_size(px(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text)
                .whitespace_nowrap()
                .child(m.name.clone()),
        );
        if m.is_drive {
            name_row = name_row.child(
                div()
                    .px(px(5.0))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .bg(p.surface0)
                    .border_1()
                    .border_color(p.rule)
                    .font_family(monospace_family())
                    .text_size(px(10.0))
                    .text_color(p.subtext)
                    .child("Drive"),
            );
        }

        let blade = div()
            .id(SharedString::from(format!("dock-vm-{}", m.key())))
            .flex_shrink_0()
            .h(px(46.0))
            .min_w(px(148.0))
            .px(px(10.0))
            .rounded(px(11.0))
            .bg(bg)
            .border_1()
            .border_color(border)
            .cursor(CursorStyle::PointingHand)
            .when(!selected, |d| d.hover(move |s| s.bg(hover_bg)))
            .on_click(move |_, w, cx| select_cb(key.clone(), w, cx))
            .flex()
            .items_center()
            .gap(px(9.0))
            .child(blade_tile(m, p))
            .child(
                div().flex().flex_col().gap(px(1.0)).child(name_row).child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(5.0))
                        .child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(dot_color))
                        .child(
                            div()
                                .font_family(monospace_family())
                                .text_size(px(10.5))
                                .text_color(status_color)
                                .whitespace_nowrap()
                                .child(m.status.label()),
                        ),
                ),
            );
        strip = strip.child(blade);
    }

    if model.machines.is_empty() {
        strip = strip.child(
            div()
                .px(px(8.0))
                .text_size(px(12.0))
                .text_color(p.muted)
                .child("No machines yet — click + New Machine"),
        );
    }

    let service = match &model.service {
        ServiceView::Ready => model.host.service_pill.as_deref().map(|word| (p.green, word)),
        ServiceView::Connecting => Some((p.amber, "Connecting")),
        ServiceView::NeedsOwner { .. } => Some((p.amber, "Needs setup")),
        ServiceView::ServiceAway { .. } => Some((p.red, "Away")),
    };

    let hover_bg = p.hover_bg;
    let fleet_btn = div()
        .id("dock-fleet-toggle")
        .flex_shrink_0()
        .h(px(34.0))
        .px(px(12.0))
        .rounded_full()
        .bg(if fleet_open { p.accent_bg } else { p.card_bg })
        .border_1()
        .border_color(if fleet_open { p.hot } else { p.border_strong })
        .cursor(CursorStyle::PointingHand)
        .hover(move |s| s.bg(hover_bg))
        .on_click(on_toggle_fleet)
        .flex()
        .items_center()
        .gap(px(6.0))
        .child(
            div()
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if fleet_open { p.accent } else { p.text })
                .child("All Machines"),
        );

    let new_btn = div()
        .id("dock-new-machine")
        .flex_shrink_0()
        .h(px(34.0))
        .px(px(14.0))
        .rounded_full()
        .bg(p.surface0)
        .border_1()
        .border_color(p.border_strong)
        .cursor(CursorStyle::PointingHand)
        .hover(move |s| s.bg(hover_bg))
        .on_click(move |_, w, cx| e_new(UiAction::OpenNewMachine, w, cx))
        .flex()
        .items_center()
        .gap(px(6.0))
        .child(
            div()
                .text_size(px(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text)
                .child("+ New Machine"),
        );

    let right_utils = div()
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap(px(10.0))
        .pl(px(10.0))
        .border_l_1()
        .border_color(p.rule)
        .when(model.machines.len() > 1, |d| d.child(fleet_btn))
        .child(new_btn)
        .children(service.map(|(svc_color, svc_text)| {
            div()
                .flex()
                .items_center()
                .gap(px(5.0))
                .child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(svc_color))
                .child(
                    div()
                        .font_family(monospace_family())
                        .text_size(px(11.0))
                        .text_color(p.subtext)
                        .child(svc_text.to_owned()),
                )
        }));

    div()
        .w_full()
        .flex_shrink_0()
        .px(px(14.0))
        .py(px(10.0))
        .bg(p.sidebar_bg)
        .border_t_1()
        .border_color(p.rule)
        .flex()
        .items_center()
        .gap(px(10.0))
        .child(strip)
        .child(right_utils)
}
