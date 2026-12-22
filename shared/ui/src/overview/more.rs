//! Under the machine's screen: what a running machine takes of this computer, and the rows fewer
//! people need.

use super::side::{Way, log_way, way_row};
use crate::areas::PageCx;
use crate::areas::dialogs::{DialogsAction, MacUiAction};
use crate::components::{BtnKind, DivWhenExt, clickable_btn, section, setting_row, surface};
use crate::model::{ConsoleVm, MachineVm, ResourceMonitorVm, UiAction, UseRowVm};
use gpui::{AnyElement, Div, FontWeight, IntoElement, ParentElement, Styled, div, px, relative};

/// The cards under the screen, `left_over` the ways in that had no room beside it.
pub(super) fn render_more(m: &MachineVm, left_over: Vec<Way>, cx: &PageCx) -> Vec<AnyElement> {
    let mut out = Vec::new();
    if !m.use_rows.is_empty() {
        out.push(render_use(&m.use_rows, cx).into_any_element());
    }
    let mut rows = section("Connect and Look Inside", cx.p);
    if let Some(console) = &m.console {
        rows = rows.child(console_row(console, cx));
    }
    for way in left_over.into_iter().chain([log_way(m)]) {
        rows = rows.child(way_row(way, true, cx).border_t_1().border_color(cx.p.rule));
    }
    out.push(rows.into_any_element());
    if let Some(monitor) = &m.resource_monitor {
        out.push(render_monitor(monitor, cx));
    }
    out
}

/// What the machine takes of the processor, memory, storage and card now, side by side.
fn render_use(rows: &[UseRowVm], cx: &PageCx) -> Div {
    let p = cx.p;
    let mut strip = surface(p).w_full().flex().flex_wrap();
    for row in rows {
        strip = strip.child(
            div()
                .flex_1()
                .min_w(px(170.0))
                .px(px(18.0))
                .py(px(13.0))
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(div().text_size(px(12.5)).text_color(p.muted).child(row.label.clone()))
                .child(div().text_size(px(15.0)).font_weight(FontWeight::SEMIBOLD).child(row.value.clone()))
                .children(row.percent.map(|percent| bar(percent, cx)))
                .when(!row.note.is_empty(), |d| {
                    d.child(div().text_size(px(12.0)).text_color(p.muted).child(row.note.clone()))
                }),
        );
    }
    strip
}

fn bar(percent: u8, cx: &PageCx) -> Div {
    let full = f32::from(percent.min(100)) / 100.0;
    div()
        .w_full()
        .h(px(5.0))
        .rounded_full()
        .bg(cx.p.surface0)
        .child(div().h_full().w(relative(full)).rounded_full().bg(cx.p.accent))
}

fn console_row(console: &ConsoleVm, cx: &PageCx) -> Div {
    let p = cx.p;
    let button = |id: &'static str, label: &str, kind, enabled, action| {
        clickable_btn(id, label, kind, enabled, p, cx.on(action))
    };
    let mut controls = div().flex().items_center().gap(px(6.0));
    if !console.open {
        controls = controls.child(button(
            "ov-con-open",
            "Open",
            BtnKind::Secondary,
            console.can_open,
            UiAction::OpenConsole,
        ));
    } else {
        controls = controls
            .child(if console.ended {
                button("ov-con-again", "Reconnect", BtnKind::Primary, true, UiAction::ReconnectConsole)
            } else {
                button("ov-con-show", "Show", BtnKind::Secondary, true, UiAction::OpenConsole)
            })
            .child(button("ov-con-close", "Close", BtnKind::Secondary, true, UiAction::CloseConsole));
    }
    let about = if console.open && !console.status.is_empty() {
        format!("{} · {}", console.status, console.about)
    } else {
        console.about.clone()
    };
    setting_row("Console", &about, controls.into_any_element(), p)
}

/// The host's card and memory (Mac).
fn render_monitor(monitor: &ResourceMonitorVm, cx: &PageCx) -> AnyElement {
    let p = cx.p;
    let refresh = UiAction::Dialogs(DialogsAction::Mac(MacUiAction::RefreshTelemetry));
    let figure = |words: &str| div().text_color(p.subtext).child(words.to_owned()).into_any_element();
    let mut rows = section("Graphics Card and Memory", p).right(clickable_btn(
        "ov-mon-refresh",
        "Refresh",
        BtnKind::Secondary,
        true,
        p,
        cx.on(refresh),
    ));
    if !monitor.gpu_name.is_empty() {
        rows = rows.child(setting_row("Graphics Card", &monitor.gpu_name, figure(&monitor.gpu_memory), p));
    }
    let about = monitor.pvg_memory.as_deref().unwrap_or("");
    rows.child(setting_row("Memory", about, figure(&monitor.host_memory), p)).into_any_element()
}
