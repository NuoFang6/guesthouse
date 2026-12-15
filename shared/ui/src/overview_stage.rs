//! Centerpiece GPU Stage for a machine: editorial masthead (single-source actions + split power
//! pill), lit obsidian hardware monitor bezel, and sculptural 1px hairline telemetry spine.

use crate::areas::dialogs::{DialogsAction, MacUiAction, PowerAsk};
use crate::components::{
    BtnKind, DivWhenExt, clickable_btn, eyebrow, monolith, monolith_cell, pill_badge, pill_btn,
};
use crate::icon_tiles;
use crate::model::{MachineStatus, MachineVm, UiAction};
use crate::overview::{drawn_preview, stopping_screen};
use crate::power_menu::render_power_control;
use crate::theme::{Palette, monospace_family};
use gpui::{
    ClickEvent, CursorStyle, Div, FontWeight, InteractiveElement, ObjectFit, ParentElement,
    StatefulInteractiveElement, Styled, StyledImage, div, img, px, rgba,
};

/// Single-source action cluster for the current machine (`Open Screen` + Split Power Pill `#1003`).
pub fn render_machine_actions(
    m: &MachineVm,
    p: &Palette,
    power_menu_open: bool,
    on_toggle_power: impl Fn(&ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
    emit_clone: impl Fn() -> Box<dyn Fn(UiAction, &mut gpui::Window, &mut gpui::App)> + Copy,
) -> Div {
    let e_screen = emit_clone();
    let e_start = emit_clone();
    let e_cancel = emit_clone();
    let name_screen = m.key().to_owned();
    let name_start = m.key().to_owned();
    let name_cancel = m.key().to_owned();

    let paused = m.status == MachineStatus::Paused;
    let mut row = div().flex_shrink_0().flex().flex_wrap().items_center().gap(px(8.0));

    if m.status.is_active() || paused {
        if let Some(entry) =
            m.power_menu.iter().find(|e| matches!(e.ask, PowerAsk::Pause | PowerAsk::Continue))
        {
            let emit = emit_clone();
            let action = UiAction::Dialogs(DialogsAction::Mac(MacUiAction::Power(m.key().into(), entry.ask)));
            row = row.child(if paused {
                clickable_btn(
                    "ov-pause",
                    &entry.label,
                    BtnKind::Primary,
                    entry.enabled,
                    p,
                    move |_, w, cx| emit(action.clone(), w, cx),
                )
            } else {
                pill_btn("ov-pause", &entry.label, entry.enabled, p, move |_, w, cx| {
                    emit(action.clone(), w, cx)
                })
            });
        }
        row = row.child(clickable_btn(
            "ov-open-screen",
            "Open Screen",
            if paused { BtnKind::Secondary } else { BtnKind::Primary },
            m.can_screen,
            p,
            move |_, w, cx| e_screen(UiAction::OpenScreen(name_screen.clone()), w, cx),
        ));
        if m.can_stop {
            row = row.child(render_power_control(m, p, power_menu_open, on_toggle_power, emit_clone));
        }
        return row;
    }

    if matches!(m.status, MachineStatus::Installing { .. }) {
        if m.can_screen {
            row = row.child(clickable_btn(
                "ov-open-screen",
                "Open Screen",
                BtnKind::Primary,
                true,
                p,
                move |_, w, cx| e_screen(UiAction::OpenScreen(name_screen.clone()), w, cx),
            ));
        }
        if m.can_cancel_install {
            row = row.child(clickable_btn(
                "ov-cancel-install",
                "Cancel Install",
                BtnKind::Danger,
                true,
                p,
                move |_, w, cx| e_cancel(UiAction::CancelInstall(name_cancel.clone()), w, cx),
            ));
        } else if m.can_stop {
            row = row.child(render_power_control(m, p, power_menu_open, on_toggle_power, emit_clone));
        }
        return row;
    }

    if let Some(action) = stopping_screen(m) {
        row = row.child(clickable_btn(
            "ov-open-screen",
            "Open Screen",
            BtnKind::Primary,
            true,
            p,
            move |_, w, cx| e_screen(action.clone(), w, cx),
        ));
    }
    if m.can_stop {
        row.child(render_power_control(m, p, power_menu_open, on_toggle_power, emit_clone))
    } else {
        row.child(clickable_btn(
            "ov-start",
            "Start Machine",
            BtnKind::Primary,
            m.can_start,
            p,
            move |_, w, cx| e_start(UiAction::StartMachine(name_start.clone()), w, cx),
        ))
    }
}

/// Editorial masthead above Overview's GPU Stage.
pub fn render_masthead(
    m: &MachineVm,
    p: &Palette,
    power_menu_open: bool,
    on_toggle_power: impl Fn(&ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
    emit_clone: impl Fn() -> Box<dyn Fn(UiAction, &mut gpui::Window, &mut gpui::App)> + Copy,
) -> Div {
    let active = m.status.is_active();
    let busy = m.status.is_busy_or_warning();
    let (badge_fg, badge_bg) = if active {
        (p.green, p.green_bg)
    } else if busy {
        (p.amber, p.amber_bg)
    } else {
        (p.muted, p.surface0)
    };

    let mut meta = div()
        .flex()
        .items_center()
        .flex_wrap()
        .gap(px(8.0))
        .child(pill_badge(&m.status.label(), badge_fg, badge_bg, active || busy))
        .child(
            div()
                .text_size(px(12.5))
                .text_color(p.subtext)
                .child(format!("{} · {}", m.system_label, m.graphics_summary)),
        );
    if let Some(age) = &m.preview_age
        && (active || m.status == MachineStatus::Paused)
    {
        meta = meta.child(
            div()
                .font_family(monospace_family())
                .text_size(px(11.0))
                .text_color(p.muted)
                .child(format!("· {age}")),
        );
    }

    div()
        .w_full()
        .flex()
        .flex_wrap()
        .items_end()
        .justify_between()
        .gap(px(14.0))
        .child(
            div().min_w_0().flex_1().flex().flex_col().gap(px(6.0)).child(meta).child(
                div()
                    .text_size(px(32.0))
                    .line_height(px(34.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(p.text)
                    .truncate()
                    .child(m.name.clone()),
            ),
        )
        .child(render_machine_actions(m, p, power_menu_open, on_toggle_power, emit_clone))
}

/// Compact single-line machine header shown on sub-tabs (`Sharing`, `Hardware`, `Network`,
/// `Storage`, etc.) so Start / Shut Down / Open Screen remain 1 click away without ever
/// duplicating them in the titlebar (#1049).
pub fn render_subtab_header(
    m: &MachineVm,
    p: &Palette,
    power_menu_open: bool,
    on_toggle_power: impl Fn(&ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
    emit_clone: impl Fn() -> Box<dyn Fn(UiAction, &mut gpui::Window, &mut gpui::App)> + Copy,
) -> Div {
    let active = m.status.is_active();
    let busy = m.status.is_busy_or_warning();
    let (badge_fg, badge_bg) = if active {
        (p.green, p.green_bg)
    } else if busy {
        (p.amber, p.amber_bg)
    } else {
        (p.muted, p.surface0)
    };

    div()
        .w_full()
        .pb(px(12.0))
        .border_b_1()
        .border_color(p.rule)
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(10.0))
                .min_w_0()
                .child(
                    div()
                        .text_size(px(20.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(p.text)
                        .truncate()
                        .child(m.name.clone()),
                )
                .child(pill_badge(&m.status.label(), badge_fg, badge_bg, active || busy))
                .child(div().text_size(px(12.0)).text_color(p.muted).child(m.system_label.clone())),
        )
        .child(render_machine_actions(m, p, power_menu_open, on_toggle_power, emit_clone))
}

/// Centerpiece Hardware Monitor + Sculptural 1px Hairline Telemetry Spine.
pub fn render_stage(
    m: &MachineVm,
    p: &Palette,
    emit_clone: impl Fn() -> Box<dyn Fn(UiAction, &mut gpui::Window, &mut gpui::App)> + Copy,
) -> Div {
    let monitor = render_monitor(m, p, emit_clone);
    let spine = render_telemetry_spine(m, p);

    div().w_full().min_w_0().flex().flex_wrap().items_stretch().gap(px(16.0)).child(monitor).child(spine)
}

fn render_monitor(
    m: &MachineVm,
    p: &Palette,
    emit_clone: impl Fn() -> Box<dyn Fn(UiAction, &mut gpui::Window, &mut gpui::App)> + Copy,
) -> Div {
    let active = m.status.is_active();
    let paused = m.status == MachineStatus::Paused;
    let live = active || paused;
    let e_click = emit_clone();
    let key = m.key().to_owned();

    let rim = if active {
        p.hot
    } else if m.status.is_busy_or_warning() {
        p.amber
    } else {
        p.rule
    };

    let clickable = (live && m.can_screen) || (!live && m.can_start);
    let mut frame = div()
        .id("gpu-stage-monitor")
        .flex_1()
        .min_w(px(400.0))
        .min_h(px(292.0))
        .rounded(px(18.0))
        .overflow_hidden()
        .bg(rgba(0x05060bff))
        .border_2()
        .border_color(rim)
        .relative()
        .flex()
        .items_center()
        .justify_center()
        .when(clickable, |d| {
            d.cursor(CursorStyle::PointingHand).hover(|s| s.border_color(p.accent)).on_click(
                move |_, w, cx| {
                    if live {
                        e_click(UiAction::OpenScreen(key.clone()), w, cx);
                    } else {
                        e_click(UiAction::StartMachine(key.clone()), w, cx);
                    }
                },
            )
        });

    if let Some(preview) = drawn_preview(m) {
        frame = frame
            .child(img(preview.clone()).size_full().rounded(px(16.0)).object_fit(ObjectFit::Cover))
            .child(
                div()
                    .absolute()
                    .top(px(12.0))
                    .left(px(12.0))
                    .px(px(10.0))
                    .py(px(4.0))
                    .rounded_full()
                    .bg(rgba(0x05060bd4))
                    .border_1()
                    .border_color(rgba(0xffffff22))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(if paused {
                        p.amber
                    } else {
                        p.green
                    }))
                    .child(
                        div()
                            .font_family(monospace_family())
                            .text_size(px(11.0))
                            .text_color(rgba(0xf3f5fcff))
                            .child(if paused {
                                "Paused · Click Continue to resume".to_owned()
                            } else if let Some(age) = &m.preview_age {
                                format!("Live preview · {age}")
                            } else {
                                "Live preview · Click to open screen".to_owned()
                            }),
                    ),
            );
    } else if let MachineStatus::Installing { percent, label } = &m.status {
        let pct = percent.unwrap_or(24).clamp(4, 100);
        let step = m.install_step.clone().unwrap_or_else(|| label.clone());
        frame = frame.child(
            div()
                .w(px(360.0))
                .px(px(20.0))
                .flex()
                .flex_col()
                .items_center()
                .gap(px(12.0))
                .child(eyebrow("Setting Up Machine", p.amber))
                .child(
                    div()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgba(0xf3f5fcff))
                        .text_center()
                        .child(step),
                )
                .child(
                    div()
                        .w_full()
                        .h(px(6.0))
                        .rounded_full()
                        .bg(rgba(0x181a26ff))
                        .overflow_hidden()
                        .child(div().h_full().w(gpui::relative(f32::from(pct) / 100.0)).bg(p.amber)),
                )
                .children(m.install_detail.clone().map(|detail| {
                    div().text_size(px(11.5)).text_color(rgba(0x888ea3ff)).text_center().child(detail)
                })),
        );
    } else {
        let hint = if live {
            if paused {
                "Paused — click Continue to resume"
            } else if m.can_screen {
                "Waiting for screen preview… Click to open screen"
            } else {
                "Screen connects once guest setup finishes"
            }
        } else if m.status == MachineStatus::Stopping {
            "Shutting down cleanly…"
        } else if m.can_start {
            "Click anywhere on this display to start"
        } else {
            "Standby"
        };
        frame = frame.child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(10.0))
                .px(px(20.0))
                .child(img(icon_tiles::tile(m.icon)).size(px(46.0)).when(!live, |d| d.opacity(0.75)))
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgba(0xd8ddeeff))
                        .child(hint),
                )
                .child(
                    div()
                        .font_family(monospace_family())
                        .text_size(px(11.0))
                        .text_color(rgba(0x8c93abff))
                        .child(format!("{} · {}", m.graphics_summary, m.compute_summary)),
                ),
        );
    }

    div().flex_1().min_w(px(400.0)).flex().child(frame)
}

fn render_telemetry_spine(m: &MachineVm, p: &Palette) -> Div {
    monolith(p)
        .w(px(320.0))
        .flex_shrink_0()
        .flex_col()
        .child(spine_cell("Graphics", &m.graphics_summary, &m.graphics_detail, p.accent, p, false))
        .child(spine_cell("Compute", &m.compute_summary, &m.compute_detail, p.muted, p, true))
        .child(spine_cell("Network", &m.network_summary, &m.network_detail, p.muted, p, true))
        .child(spine_cell("Access", &m.access_summary, &m.access_detail, p.muted, p, true))
}

fn spine_cell(
    label: &str,
    value: &str,
    detail: &str,
    eyebrow_color: gpui::Rgba,
    p: &Palette,
    top_rule: bool,
) -> Div {
    monolith_cell(p)
        .flex_1()
        .justify_center()
        .when(top_rule, |d| d.border_t_1().border_color(p.rule))
        .child(eyebrow(label, eyebrow_color))
        .child(
            div()
                .text_size(px(15.5))
                .font_weight(FontWeight::BOLD)
                .text_color(p.text)
                .child(value.to_string()),
        )
        .child(div().text_size(px(11.5)).text_color(p.subtext).child(detail.to_string()))
}
