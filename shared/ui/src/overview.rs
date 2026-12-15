//! Overview tab uniting the GPU Stage (masthead, lit monitor, 1px hairline telemetry spine),
//! live Resources strip, Connect & Access, and monospace Activity Log.

use crate::areas::SharedEmit;
use crate::areas::dialogs::{DialogsAction, MacUiAction};
use crate::components::{
    BtnKind, DivWhenExt, card, card_header, clickable_btn, eyebrow, notice_banner, pill_badge, setting_row,
};
use crate::model::{AppModel, ConsoleVm, MachineStatus, MachineVm, ResourceMonitorVm, UiAction};
use crate::overview_stage::{render_masthead, render_stage};
use crate::theme::{Palette, monospace_family};
use gpui::{
    ClickEvent, Div, FontWeight, InteractiveElement, IntoElement, ListAlignment, ListState, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, div, list, px,
};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

/// Activity logs longer than this use a virtualized list so scrolling Overview stays cheap.
const VIRTUAL_ACTIVITY_LINES: usize = 12;

struct ActivityLogCache {
    machine_id: String,
    lines: Arc<Vec<String>>,
    list: ListState,
}

impl Default for ActivityLogCache {
    fn default() -> Self {
        Self {
            machine_id: String::new(),
            lines: Arc::new(Vec::new()),
            list: ListState::new(0, ListAlignment::Top, px(80.0)),
        }
    }
}

thread_local! {
    static ACTIVITY_LOG: RefCell<ActivityLogCache> = RefCell::new(ActivityLogCache::default());
}

fn cached_activity_lines(machine_id: &str, lines: &[String]) -> (Arc<Vec<String>>, ListState) {
    ACTIVITY_LOG.with(|slot| {
        let mut cache = slot.borrow_mut();
        if cache.machine_id != machine_id || cache.lines.as_slice() != lines {
            cache.machine_id.clear();
            cache.machine_id.push_str(machine_id);
            cache.lines = Arc::new(lines.to_vec());
            cache.list.reset(cache.lines.len());
        } else if cache.list.item_count() != cache.lines.len() {
            cache.list.reset(cache.lines.len());
        }
        (Arc::clone(&cache.lines), cache.list.clone())
    })
}

/// Renders the Overview tab for the selected machine.
pub fn render_overview(
    _model: &AppModel,
    m: &MachineVm,
    p: &Palette,
    power_menu_open: bool,
    on_toggle_power: impl Fn(&ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
    emit_clone: impl Fn() -> Box<dyn Fn(UiAction, &mut gpui::Window, &mut gpui::App)> + Copy,
) -> Div {
    let masthead = render_masthead(m, p, power_menu_open, on_toggle_power, emit_clone);
    let stage = render_stage(m, p, emit_clone);
    let connect = render_connect_card(m, p, emit_clone);
    let activity = render_activity_card(m, p, emit_clone);

    let mut col = div().w_full().min_w_0().flex().flex_col().gap(px(16.0));
    for (idx, banner) in m.overview_banners.iter().enumerate() {
        col = col.child(render_overview_banner(idx, banner, p, emit_clone));
    }
    if let Some(banner) = &m.needs_restart_banner {
        col = col.child(notice_banner(banner, false, p));
    }
    let taking = (!m.use_rows.is_empty()).then(|| crate::overview_use::render_use(&m.use_rows, p));

    col = col.child(masthead).child(stage).children(taking).children(connect).child(activity);
    if let Some(mon) = &m.resource_monitor {
        col = col.child(render_resource_monitor(mon, p, emit_clone));
    }
    col
}

fn render_overview_banner(
    idx: usize,
    banner: &crate::model::OverviewBannerVm,
    p: &Palette,
    emit_clone: impl Fn() -> Box<dyn Fn(UiAction, &mut gpui::Window, &mut gpui::App)> + Copy,
) -> gpui::Stateful<Div> {
    let e_banner = emit_clone();
    let action_id = banner.action_id.clone();
    let mut row = div()
        .id(SharedString::from(format!("ov-banner-{idx}")))
        .w_full()
        .rounded(px(12.0))
        .bg(if banner.is_error { p.red_bg } else { p.amber_bg })
        .border_1()
        .border_color(if banner.is_error { p.red } else { p.amber })
        .px(px(14.0))
        .py(px(10.0))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text)
                        .child(banner.title.clone()),
                )
                .when(!banner.detail.is_empty(), |d| {
                    d.child(div().text_size(px(12.0)).text_color(p.subtext).child(banner.detail.clone()))
                }),
        );
    if !banner.action_label.is_empty() {
        row = row.child(clickable_btn(
            SharedString::from(format!("ov-banner-btn-{idx}")),
            &banner.action_label,
            BtnKind::Secondary,
            true,
            p,
            move |_, w, cx| {
                e_banner(
                    UiAction::Dialogs(DialogsAction::Mac(MacUiAction::OverviewBanner(action_id.clone()))),
                    w,
                    cx,
                )
            },
        ));
    }
    row
}

fn render_connect_card(
    m: &MachineVm,
    p: &Palette,
    emit_clone: impl Fn() -> Box<dyn Fn(UiAction, &mut gpui::Window, &mut gpui::App)> + Copy,
) -> Option<Div> {
    let has_connect = m.console.is_some()
        || (m.is_windows && (m.can_rdp || !m.rdp_note.is_empty()))
        || (!m.is_windows && !m.ssh_lines.is_empty())
        || m.credentials.is_some()
        || !m.no_account;
    if !has_connect {
        return None;
    }

    let e_rdp = emit_clone();
    let e_signin = emit_clone();
    let mut connect_card = card(p).child(card_header("Connect & Access", None, p));

    if let Some(console) = &m.console {
        connect_card = connect_card.child(console_row(console, p, emit_clone));
    }
    if m.is_windows && (m.can_rdp || !m.rdp_note.is_empty()) {
        connect_card = connect_card.child(setting_row(
            "Remote Desktop",
            &m.rdp_note,
            clickable_btn("ov-rdp", "Remote Desktop", BtnKind::Secondary, m.can_rdp, p, move |_, w, cx| {
                e_rdp(UiAction::OpenRemoteDesktop, w, cx)
            })
            .into_any_element(),
            p,
        ));
    } else if !m.ssh_lines.is_empty() {
        for (idx, (heading, cmd)) in m.ssh_lines.iter().enumerate() {
            let cmd_copy = cmd.clone();
            let e_cp = emit_clone();
            connect_card = connect_card.child(setting_row(
                heading,
                cmd,
                clickable_btn(
                    SharedString::from(format!("ov-ssh-{idx}")),
                    "Copy",
                    BtnKind::Secondary,
                    true,
                    p,
                    move |_, w, cx| e_cp(UiAction::CopyText(cmd_copy.clone()), w, cx),
                )
                .into_any_element(),
                p,
            ));
        }
    }

    if let Some(creds) = &m.credentials {
        let user_cp = creds.user.clone();
        let pass_cp = creds.password.clone();
        let e_cu = emit_clone();
        let e_cp = emit_clone();
        connect_card = connect_card
            .child(setting_row(
                "Sign-in user",
                &creds.user,
                clickable_btn("ov-copy-user", "Copy", BtnKind::Secondary, true, p, move |_, w, cx| {
                    e_cu(UiAction::CopyText(user_cp.clone()), w, cx)
                })
                .into_any_element(),
                p,
            ))
            .child(setting_row(
                "Password",
                &creds.password,
                clickable_btn("ov-copy-pass", "Copy", BtnKind::Secondary, true, p, move |_, w, cx| {
                    e_cp(UiAction::CopyText(pass_cp.clone()), w, cx)
                })
                .into_any_element(),
                p,
            ));
    } else if !m.no_account {
        connect_card = connect_card.child(setting_row(
            "User and password",
            "The guest administrator credentials generated for this machine.",
            clickable_btn("ov-show-creds", "Show", BtnKind::Secondary, true, p, move |_, w, cx| {
                e_signin(UiAction::ShowSignIn, w, cx)
            })
            .into_any_element(),
            p,
        ));
    }
    Some(connect_card)
}

fn render_activity_card(
    m: &MachineVm,
    p: &Palette,
    emit_clone: impl Fn() -> Box<dyn Fn(UiAction, &mut gpui::Window, &mut gpui::App)> + Copy,
) -> Div {
    let cached_activity =
        (!m.activity_lines.is_empty()).then(|| cached_activity_lines(m.key(), &m.activity_lines));

    let log_body = if let Some((lines, list_state)) = &cached_activity {
        if lines.len() > VIRTUAL_ACTIVITY_LINES {
            let list_lines = Arc::clone(lines);
            let e_base = emit_clone();
            let emit: SharedEmit = Rc::new(move |action, w, cx| e_base(action, w, cx));
            let palette = *p;
            div()
                .id("activity-log-scroll")
                .w_full()
                .min_w_0()
                .h(px(220.0))
                .overflow_hidden()
                .rounded(px(10.0))
                .bg(p.well_bg)
                .border_1()
                .border_color(p.rule)
                .p(px(12.0))
                .child(
                    list(list_state.clone(), move |ix, _, _| {
                        let line = &list_lines[ix];
                        let copied = line.clone();
                        let emit_line = Rc::clone(&emit);
                        crate::components::copy_line(
                            ("activity-line", ix),
                            line,
                            &palette,
                            move |_, w, cx| emit_line(UiAction::CopyText(copied.clone()), w, cx),
                        )
                        .mb(px(3.0))
                        .font_family(monospace_family())
                        .text_size(px(11.5))
                        .text_color(palette.text)
                        .into_any_element()
                    })
                    .size_full(),
                )
        } else {
            let mut body = div()
                .id("activity-log-scroll")
                .w_full()
                .min_w_0()
                .max_h(px(220.0))
                .overflow_y_scroll()
                .overflow_x_hidden()
                .rounded(px(10.0))
                .bg(p.well_bg)
                .border_1()
                .border_color(p.rule)
                .p(px(12.0))
                .flex()
                .flex_col()
                .gap(px(3.0));
            for (n, line) in lines.iter().enumerate() {
                let e_line = emit_clone();
                let copied = line.clone();
                body = body.child(
                    crate::components::copy_line(("activity-line", n), line, p, move |_, w, cx| {
                        e_line(UiAction::CopyText(copied.clone()), w, cx)
                    })
                    .font_family(monospace_family())
                    .text_size(px(11.5))
                    .text_color(p.text),
                );
            }
            body
        }
    } else {
        div()
            .id("activity-log-scroll")
            .w_full()
            .min_w_0()
            .h(px(120.0))
            .rounded(px(10.0))
            .bg(p.well_bg)
            .border_1()
            .border_color(p.rule)
            .p(px(12.0))
            .flex()
            .items_center()
            .child(
                div()
                    .font_family(monospace_family())
                    .text_size(px(11.5))
                    .text_color(p.muted)
                    .child("No runtime log entries yet."),
            )
    };

    let e_watch = emit_clone();
    let mut act_right = div().flex().items_center().gap(px(8.0));
    for (n, (label, action_id)) in m.activity_buttons.iter().enumerate() {
        let emit = emit_clone();
        let action = UiAction::Dialogs(DialogsAction::Mac(MacUiAction::OverviewBanner(action_id.clone())));
        act_right = act_right.child(clickable_btn(
            SharedString::from(format!("ov-log-btn-{n}")),
            label,
            BtnKind::Secondary,
            true,
            p,
            move |_, w, cx| emit(action.clone(), w, cx),
        ));
    }
    if let Some((lines, _)) = cached_activity {
        let e_all = emit_clone();
        act_right = act_right.child(clickable_btn(
            "ov-copy-log",
            "Copy",
            BtnKind::Secondary,
            true,
            p,
            move |_, w, cx| e_all(UiAction::CopyText(lines.join("\n")), w, cx),
        ));
    }
    if m.log_problem_count > 0 {
        let lbl = if m.log_problem_count == 1 {
            "1 problem".to_owned()
        } else {
            format!("{} problems", m.log_problem_count)
        };
        act_right = act_right.child(pill_badge(&lbl, p.red, p.red_bg, true));
    }
    if m.can_watch_again {
        act_right = act_right.child(clickable_btn(
            "ov-watch-again",
            "Watch Again",
            BtnKind::Secondary,
            true,
            p,
            move |_, w, cx| e_watch(UiAction::WatchAgainLog, w, cx),
        ));
    } else {
        act_right = act_right.child(eyebrow("Live runtime log", p.muted));
    }

    card(p)
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text)
                        .child("Activity Log"),
                )
                .child(act_right),
        )
        .child(log_body)
}

fn render_resource_monitor(
    mon: &ResourceMonitorVm,
    p: &Palette,
    emit_clone: impl Fn() -> Box<dyn Fn(UiAction, &mut gpui::Window, &mut gpui::App)> + Copy,
) -> Div {
    let e_ref = emit_clone();
    card(p)
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .child(card_header("Host GPU & Memory Share", None, p))
                .child(clickable_btn(
                    "ov-mon-refresh",
                    "Refresh",
                    BtnKind::Ghost,
                    true,
                    p,
                    move |_, w, cx| {
                        e_ref(UiAction::Dialogs(DialogsAction::Mac(MacUiAction::RefreshTelemetry)), w, cx)
                    },
                )),
        )
        .when(!mon.gpu_name.is_empty(), |c| {
            c.child(setting_row(
                "GPU",
                &mon.gpu_name,
                div()
                    .font_family(monospace_family())
                    .text_size(px(12.0))
                    .text_color(p.subtext)
                    .child(mon.gpu_memory.clone())
                    .into_any_element(),
                p,
            ))
        })
        .child(setting_row(
            "Host memory",
            mon.pvg_memory.as_deref().unwrap_or(""),
            div()
                .font_family(monospace_family())
                .text_size(px(12.0))
                .text_color(p.subtext)
                .child(mon.host_memory.clone())
                .into_any_element(),
            p,
        ))
}

fn console_row(
    console: &ConsoleVm,
    p: &Palette,
    emit_clone: impl Fn() -> Box<dyn Fn(UiAction, &mut gpui::Window, &mut gpui::App)> + Copy,
) -> Div {
    let e_console = emit_clone();
    let e_reconn = emit_clone();
    let e_close_con = emit_clone();

    let console_ctrl = if console.open {
        div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .child(if console.ended {
                clickable_btn("ov-con-reconn", "Reconnect", BtnKind::Primary, true, p, move |_, w, cx| {
                    e_reconn(UiAction::ReconnectConsole, w, cx)
                })
            } else {
                clickable_btn("ov-con-show", "Show", BtnKind::Secondary, true, p, move |_, w, cx| {
                    e_console(UiAction::OpenConsole, w, cx)
                })
            })
            .child(clickable_btn("ov-con-close", "Close", BtnKind::Ghost, true, p, move |_, w, cx| {
                e_close_con(UiAction::CloseConsole, w, cx)
            }))
            .into_any_element()
    } else {
        clickable_btn(
            "ov-con-open",
            "Open Console",
            BtnKind::Secondary,
            console.can_open,
            p,
            move |_, w, cx| e_console(UiAction::OpenConsole, w, cx),
        )
        .into_any_element()
    };

    let console_sub = if console.open && !console.status.is_empty() {
        format!("{} · {}", console.status, console.about)
    } else {
        console.about.clone()
    };
    setting_row("Console", &console_sub, console_ctrl, p)
}

/// The screen preview the Overview draws for `m`: only an active or paused machine's shows.
pub(crate) fn drawn_preview(m: &MachineVm) -> Option<&Arc<gpui::Image>> {
    m.preview_image.as_ref().filter(|_| m.status.is_active() || m.status == MachineStatus::Paused)
}

/// The guest may be waiting for confirmation of the power button press.
pub(crate) fn stopping_screen(m: &MachineVm) -> Option<UiAction> {
    (m.status == MachineStatus::Stopping && m.can_screen).then(|| UiAction::OpenScreen(m.key().to_owned()))
}

#[test]
fn a_stopping_machine_can_still_show_the_guests_shutdown_prompt() {
    let mut m = MachineVm {
        id: "guest".into(),
        status: MachineStatus::Stopping,
        can_screen: true,
        ..MachineVm::default()
    };
    assert_eq!(stopping_screen(&m), Some(UiAction::OpenScreen("guest".into())));
    m.can_screen = false;
    assert_eq!(stopping_screen(&m), None);
    m.status = MachineStatus::Off;
    m.can_screen = true;
    assert_eq!(stopping_screen(&m), None);
}
