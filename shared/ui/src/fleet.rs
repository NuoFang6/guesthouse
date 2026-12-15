//! Multi-VM "All Machines" Live Wall inspired by `ruxn.com`'s GPU stage.
//!
//! Displays all virtual machines side-by-side with live screen previews, aggregate running count,
//! and single-click Start / Open Screen actions.

use crate::components::{BtnKind, DivWhenExt, clickable_btn, eyebrow, monolith, monolith_cell, pill_badge};
use crate::icon_tiles;
use crate::model::{AppModel, MachineVm, UiAction};
use crate::overview::drawn_preview;
use crate::theme::{Palette, monospace_family};
use gpui::{
    CursorStyle, Div, FontWeight, InteractiveElement, ObjectFit, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, StyledImage, div, img, px, rgba,
};

/// Renders the All Machines Live Wall.
pub fn render_fleet(
    model: &AppModel,
    p: &Palette,
    on_focus_machine: impl Fn(String, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
    emit_clone: impl Fn() -> Box<dyn Fn(UiAction, &mut gpui::Window, &mut gpui::App)> + Copy,
) -> Div {
    let running = model.running_count();
    let total = model.machines.len();
    let e_new = emit_clone();
    let first_gpu = model
        .machines
        .iter()
        .map(|m| m.graphics_summary.as_str())
        .find(|s| !s.is_empty())
        .unwrap_or("Hardware 3D");

    let header = div()
        .w_full()
        .flex()
        .items_end()
        .justify_between()
        .gap(px(16.0))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(eyebrow("All Machines · Live Overview", p.green))
                .child(div().text_size(px(30.0)).font_weight(FontWeight::BOLD).text_color(p.text).child(
                    if running == 1 {
                        "1 machine running right now".to_owned()
                    } else {
                        format!("{running} machines running right now")
                    },
                )),
        )
        .child(clickable_btn(
            "fleet-new-machine",
            "+ New Machine",
            BtnKind::Primary,
            true,
            p,
            move |_, w, cx| e_new(UiAction::OpenNewMachine, w, cx),
        ));

    let stats = monolith(p)
        .child(
            monolith_cell(p).flex_1().child(eyebrow("Running Now", p.muted)).child(
                div()
                    .text_size(px(24.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(if running > 0 { p.green } else { p.text })
                    .child(format!("{running} / {total}")),
            ),
        )
        .child(
            monolith_cell(p).flex_1().child(eyebrow("Graphics", p.muted)).child(
                div()
                    .text_size(px(18.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(p.text)
                    .truncate()
                    .child(first_gpu.to_owned()),
            ),
        )
        .child(monolith_cell(p).flex_1().child(eyebrow("Library", p.muted)).child(
            div().text_size(px(18.0)).font_weight(FontWeight::BOLD).text_color(p.text).child(if total == 1 {
                "1 machine".to_owned()
            } else {
                format!("{total} machines")
            }),
        ));

    let mut grid = div().w_full().flex().flex_wrap().gap(px(16.0));
    for m in &model.machines {
        grid = grid.child(machine_monitor_card(m, p, on_focus_machine.clone(), emit_clone));
    }

    div().w_full().min_w_0().flex().flex_col().gap(px(16.0)).child(header).child(stats).child(grid)
}

fn machine_monitor_card(
    m: &MachineVm,
    p: &Palette,
    on_focus_machine: impl Fn(String, &mut gpui::Window, &mut gpui::App) + 'static,
    emit_clone: impl Fn() -> Box<dyn Fn(UiAction, &mut gpui::Window, &mut gpui::App)> + Copy,
) -> gpui::Stateful<Div> {
    let active = m.status.is_active();
    let key_pick = m.key().to_owned();
    let key_act = m.key().to_owned();
    let e_act = emit_clone();

    let (badge_fg, badge_bg) = if active {
        (p.green, p.green_bg)
    } else if m.status.is_busy_or_warning() {
        (p.amber, p.amber_bg)
    } else {
        (p.muted, p.surface0)
    };

    let mut screen = div()
        .w_full()
        .h(px(176.0))
        .rounded(px(12.0))
        .overflow_hidden()
        .bg(rgba(0x05060bff))
        .border_1()
        .border_color(if active { p.hot } else { p.rule })
        .relative()
        .flex()
        .items_center()
        .justify_center();

    if let Some(preview) = drawn_preview(m) {
        screen =
            screen.child(img(preview.clone()).size_full().rounded(px(11.0)).object_fit(ObjectFit::Cover));
    } else {
        screen = screen.child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(6.0))
                .child(img(icon_tiles::tile(m.icon)).size(px(36.0)).when(!active, |d| d.opacity(0.65)))
                .child(
                    div()
                        .font_family(monospace_family())
                        .text_size(px(11.0))
                        .text_color(rgba(0x888ea3ff))
                        .child(if active { "Live preview pending…" } else { "Standby" }),
                ),
        );
    }

    screen = screen.child(div().absolute().top(px(10.0)).left(px(10.0)).child(pill_badge(
        &m.status.label(),
        badge_fg,
        badge_bg,
        active,
    )));

    let action_btn = if active && m.can_screen {
        Some(clickable_btn(
            SharedString::from(format!("fleet-screen-{}", m.key())),
            "Open Screen",
            BtnKind::Primary,
            true,
            p,
            move |_, w, cx| e_act(UiAction::OpenScreen(key_act.clone()), w, cx),
        ))
    } else if !active && m.can_start {
        Some(clickable_btn(
            SharedString::from(format!("fleet-start-{}", m.key())),
            "Start",
            BtnKind::Secondary,
            true,
            p,
            move |_, w, cx| e_act(UiAction::StartMachine(key_act.clone()), w, cx),
        ))
    } else {
        None
    };

    div()
        .id(SharedString::from(format!("fleet-card-{}", m.key())))
        .w(px(340.0))
        .flex_grow(1.0)
        .min_w(px(290.0))
        .max_w(px(460.0))
        .rounded(px(16.0))
        .bg(p.card_bg)
        .border_1()
        .border_color(if active { p.hot } else { p.rule })
        .p(px(12.0))
        .cursor(CursorStyle::PointingHand)
        .hover(|s| s.border_color(p.accent))
        .on_click(move |_, w, cx| on_focus_machine(key_pick.clone(), w, cx))
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(screen)
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(15.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(p.text)
                                .truncate()
                                .child(m.name.clone()),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(p.muted)
                                .truncate()
                                .child(format!("{} · {}", m.system_label, m.graphics_summary)),
                        ),
                )
                .children(action_btn),
        )
}
