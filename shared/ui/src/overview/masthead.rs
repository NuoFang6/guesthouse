//! The head of a machine's Overview: its name, its state, and what can be done with it now.

use super::stopping_screen;
use crate::areas::PageCx;
use crate::areas::dialogs::{DialogsAction, MacUiAction, PowerAsk};
use crate::components::{BtnKind, chip, icon_btn, large_btn, menu_btn, state_chip};
use crate::icons::Icon;
use crate::local::{Local, MenuKind};
use crate::menu::with_menu;
use crate::model::{MachineStatus, MachineVm, UiAction};
use gpui::{
    AnyElement, CursorStyle, Div, FontWeight, InteractiveElement, IntoElement, ParentElement, Stateful,
    StatefulInteractiveElement, Styled, div, px,
};

const BUTTON: f32 = 34.0;

pub(super) fn render_masthead(m: &MachineVm, cx: &PageCx) -> Div {
    let p = cx.p;
    let made_of = [&m.system_label, &m.graphics_summary, &m.graphics_detail]
        .into_iter()
        .filter(|words| !words.is_empty())
        .cloned()
        .collect::<Vec<_>>()
        .join(" · ");
    div()
        .w_full()
        .min_h(px(cx.room.head()))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(16.0))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap(px(12.0))
                        .child(
                            div()
                                .min_w_0()
                                .text_size(px(if cx.room.short() { 25.0 } else { 28.0 }))
                                .line_height(px(if cx.room.short() { 29.0 } else { 33.0 }))
                                .font_weight(FontWeight::SEMIBOLD)
                                .truncate()
                                .child(m.name.clone()),
                        )
                        .child(state_chip(m, m.status.label(), p))
                        .children(problems(m, cx)),
                )
                .child(div().mt(px(3.0)).truncate().text_color(p.muted).child(made_of)),
        )
        .child(div().flex_shrink_0().flex().items_center().gap(px(8.0)).children(actions(m, cx)))
}

/// How many lines of the log say something went wrong; a click opens it.
fn problems(m: &MachineVm, cx: &PageCx) -> Option<Stateful<Div>> {
    let words = match m.log_problem_count {
        0 => return None,
        1 => "1 problem".to_owned(),
        n => format!("{n} problems"),
    };
    let p = cx.p;
    let hover = p.surface1;
    Some(
        chip(p)
            .id("ov-problems")
            .bg(p.red_bg)
            .text_color(p.red)
            .cursor(CursorStyle::PointingHand)
            .hover(move |s| s.bg(hover))
            .on_click(cx.go(Local::Log(true)))
            .child(words),
    )
}

/// The machine's buttons, the one that matters now last. Everything else is in its `···` menu.
fn actions(m: &MachineVm, cx: &PageCx) -> Vec<AnyElement> {
    let p = cx.p;
    let key = || m.key().to_owned();
    let mut row = vec![more_button(cx).into_any_element()];
    let screen = |kind| {
        let open = cx.on(UiAction::OpenScreen(key()));
        large_btn("ov-open-screen", "Open Screen", kind, m.can_screen, p, open).into_any_element()
    };

    if matches!(m.status, MachineStatus::Installing { .. }) {
        if m.can_cancel_install {
            let cancel = cx.on(UiAction::CancelInstall(key()));
            row.push(
                large_btn("ov-cancel-install", "Cancel Install", BtnKind::Secondary, true, p, cancel)
                    .into_any_element(),
            );
        } else if m.can_stop {
            row.push(stop_button(m, cx));
        }
        if m.can_screen {
            let watch = cx.on(UiAction::OpenScreen(key()));
            row.push(
                large_btn("ov-open-screen", "Watch It Install", BtnKind::Primary, true, p, watch)
                    .into_any_element(),
            );
        }
        return row;
    }

    if m.can_stop {
        row.push(stop_button(m, cx));
    }
    let resume = m.power_menu.iter().find(|entry| entry.ask == PowerAsk::Continue);
    if let Some(entry) = resume.filter(|_| m.status == MachineStatus::Paused) {
        let action = UiAction::Dialogs(DialogsAction::Mac(MacUiAction::Power(key(), entry.ask)));
        row.push(screen(BtnKind::Secondary));
        row.push(
            large_btn("ov-pause", &entry.label, BtnKind::Primary, entry.enabled, p, cx.on(action))
                .into_any_element(),
        );
    } else if m.no_screen && m.status.is_active() {
        // SSH and the console are its ways in.
    } else if m.status.is_active() || m.status == MachineStatus::Paused || stopping_screen(m).is_some() {
        row.push(screen(BtnKind::Primary));
    } else if !m.can_stop {
        let start = cx.on(UiAction::StartMachine(key()));
        row.push(
            large_btn("ov-start", "Start Machine", BtnKind::Primary, m.can_start, p, start)
                .into_any_element(),
        );
    }
    row
}

fn more_button(cx: &PageCx) -> Div {
    let open = cx.menu == Some(MenuKind::Machine);
    let button = icon_btn(
        "ov-more",
        Icon::More,
        "More for this machine",
        BUTTON,
        open,
        cx.p,
        cx.go(Local::Menu(MenuKind::Machine)),
    )
    .aria_expanded(open);
    with_menu(button, BUTTON, MenuKind::Machine, cx)
}

/// Shut Down: with every way to stop the machine in a menu where the host gives them, else at once.
pub(crate) fn stop_button(m: &MachineVm, cx: &PageCx) -> AnyElement {
    if m.power_menu.is_empty() {
        let stop = cx.on(UiAction::StopMachine(m.key().to_owned()));
        return large_btn("ov-stop", &m.stop_label, BtnKind::Secondary, true, cx.p, stop).into_any_element();
    }
    let open = cx.menu == Some(MenuKind::Power);
    let button = menu_btn("ov-power", &m.stop_label, open, cx.p, cx.go(Local::Menu(MenuKind::Power)));
    with_menu(button, BUTTON, MenuKind::Power, cx).into_any_element()
}
