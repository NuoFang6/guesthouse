//! Overview tab showing the hero status card, 4 summary tiles, and live activity log.

use crate::areas::SharedEmit;
use crate::areas::dialogs::{DialogsAction, MacUiAction, PowerAsk};
use crate::components::{
    BtnKind, DivWhenExt, card, card_header, clickable_btn, notice_banner, pill_badge, setting_row,
};
use crate::model::{AppModel, ConsoleVm, MachineStatus, MachineVm, ResourceMonitorVm, UiAction};
use crate::theme::{Palette, with_alpha};
use gpui::{
    CursorStyle, Div, FontWeight, InteractiveElement, IntoElement, ListAlignment, ListState, ObjectFit,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, StyledImage, div, img, list, px, rgba,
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

fn stat_tile(label: &str, value: &str, detail: &str, p: &Palette) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .rounded(px(10.0))
        .bg(p.card_bg)
        .border_1()
        .border_color(p.border)
        .p(px(12.0))
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(div().text_size(px(11.0)).text_color(p.muted).child(label.to_string()))
        .child(
            div()
                .text_size(px(14.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text)
                .child(value.to_string()),
        )
        .child(div().text_size(px(11.5)).text_color(p.subtext).child(detail.to_string()))
}

/// Renders the Overview tab for the selected machine.
pub fn render_overview(
    _model: &AppModel,
    m: &MachineVm,
    p: &Palette,
    emit_clone: impl Fn() -> Box<dyn Fn(UiAction, &mut gpui::Window, &mut gpui::App)> + Copy,
) -> Div {
    let hero = render_hero_preview(m, p, emit_clone);

    let grid = div()
        .w_full()
        .flex()
        .gap(px(10.0))
        .child(stat_tile("Graphics", &m.graphics_summary, &m.graphics_detail, p))
        .child(stat_tile("Compute", &m.compute_summary, &m.compute_detail, p))
        .child(stat_tile("Network", &m.network_summary, &m.network_detail, p))
        .child(stat_tile("Access", &m.access_summary, &m.access_detail, p));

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
                .h(px(200.0))
                .overflow_hidden()
                .rounded(px(8.0))
                .bg(p.well_bg)
                .border_1()
                .border_color(p.border)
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
                        .mb(px(4.0))
                        .text_size(px(12.0))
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
                .max_h(px(200.0))
                .overflow_y_scroll()
                .overflow_x_hidden()
                .rounded(px(8.0))
                .bg(p.well_bg)
                .border_1()
                .border_color(p.border)
                .p(px(12.0))
                .flex()
                .flex_col()
                .gap(px(4.0));
            // A click on a line copies it; Copy in the header copies them all.
            for (n, line) in lines.iter().enumerate() {
                let e_line = emit_clone();
                let copied = line.clone();
                body = body.child(
                    crate::components::copy_line(("activity-line", n), line, p, move |_, w, cx| {
                        e_line(UiAction::CopyText(copied.clone()), w, cx)
                    })
                    .text_size(px(12.0))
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
            .h(px(200.0))
            .overflow_y_scroll()
            .overflow_x_hidden()
            .rounded(px(8.0))
            .bg(p.well_bg)
            .border_1()
            .border_color(p.border)
            .p(px(12.0))
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(div().text_size(px(12.0)).text_color(p.muted).child("No recent machine activity yet."))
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
        act_right =
            act_right.child(div().text_size(px(11.0)).text_color(p.muted).child("Live session state"));
    }

    let activity = card(p)
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text)
                        .child("Activity Log"),
                )
                .child(act_right),
        )
        .child(log_body);

    let mut col = div().w_full().min_w_0().flex().flex_col().gap(px(12.0));
    for (idx, banner) in m.overview_banners.iter().enumerate() {
        let e_banner = emit_clone();
        let action_id = banner.action_id.clone();
        let mut row = div()
            .id(SharedString::from(format!("ov-banner-{idx}")))
            .w_full()
            .rounded(px(10.0))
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
        col = col.child(row);
    }
    if let Some(banner) = &m.needs_restart_banner {
        col = col.child(notice_banner(banner, false, p));
    }
    // A machine with nothing to connect with (a plain VM on Linux) has no card for it.
    let has_connect = m.console.is_some()
        || (m.is_windows && (m.can_rdp || !m.rdp_note.is_empty()))
        || (!m.is_windows && !m.ssh_lines.is_empty())
        || m.credentials.is_some()
        || !m.no_account;
    let taking = (!m.use_rows.is_empty()).then(|| crate::overview_use::render_use(&m.use_rows, p));
    col = col
        .child(hero)
        .child(grid)
        .children(taking)
        .children(has_connect.then_some(connect_card))
        .child(activity);
    if let Some(mon) = &m.resource_monitor {
        col = col.child(render_resource_monitor(mon, p, emit_clone));
    }
    col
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
                    .text_size(px(12.5))
                    .text_color(p.subtext)
                    .child(mon.gpu_memory.clone())
                    .into_any_element(),
                p,
            ))
        })
        .child(setting_row(
            "Host memory",
            mon.pvg_memory.as_deref().unwrap_or(""),
            div().text_size(px(12.5)).text_color(p.subtext).child(mon.host_memory.clone()).into_any_element(),
            p,
        ))
}

/// The Console row: open the machine's console in a window of its own, show it, or reconnect.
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

/// The screen preview the Overview draws for `m`: only an active machine's shows.
pub(crate) fn drawn_preview(m: &MachineVm) -> Option<&Arc<gpui::Image>> {
    m.preview_image.as_ref().filter(|_| m.status.is_active() || m.status == MachineStatus::Paused)
}

// The guest may be waiting for confirmation of the power button press.
fn stopping_screen(m: &MachineVm) -> Option<UiAction> {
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

fn render_hero_preview(
    m: &MachineVm,
    p: &Palette,
    emit_clone: impl Fn() -> Box<dyn Fn(UiAction, &mut gpui::Window, &mut gpui::App)> + Copy,
) -> Div {
    let name_stop = m.key().to_owned();
    let name_start = m.key().to_owned();
    let name_screen = m.key().to_owned();
    let name_card = m.key().to_owned();
    let name_cancel = m.key().to_owned();
    let e_stop = emit_clone();
    let e_start = emit_clone();
    let e_screen = emit_clone();
    let e_card = emit_clone();
    let e_cancel = emit_clone();

    let paused = m.status == MachineStatus::Paused;
    if m.status.is_active() || paused {
        let mut status_row = div().flex().items_center().flex_wrap().gap(px(8.0)).child(pill_badge(
            &m.status.label(),
            if paused { p.amber } else { p.green },
            if paused { p.amber_bg } else { p.green_bg },
            !paused,
        ));
        if let Some(age) = &m.preview_age {
            status_row = status_row.child(
                div()
                    .px(px(9.0))
                    .py(px(3.0))
                    .rounded_full()
                    .bg(p.surface0)
                    .border_1()
                    .border_color(p.border)
                    .text_size(px(11.0))
                    .text_color(p.subtext)
                    .child(age.clone()),
            );
        }

        let mut screen_frame = div()
            .id("hero-preview-frame")
            .w(px(368.0))
            .h(px(207.0))
            .flex_shrink_0()
            .rounded(px(10.0))
            .border_1()
            .border_color(p.border_strong)
            .overflow_hidden()
            .bg(if m.is_windows { rgba(0x0b1020ff) } else { rgba(0x0d1720ff) })
            .when(m.can_screen, |d| {
                d.cursor(CursorStyle::PointingHand)
                    .hover(|s| s.border_color(p.accent).opacity(0.95))
                    .on_click(move |_, w, cx| e_card(UiAction::OpenScreen(name_card.clone()), w, cx))
            });

        if let Some(preview) = drawn_preview(m) {
            screen_frame = screen_frame.child(
                div()
                    .size_full()
                    .bg(rgba(0x050608ff))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(img(preview.clone()).size_full().object_fit(ObjectFit::Cover)),
            );
        } else {
            screen_frame = screen_frame.child(
                div()
                    .size_full()
                    .p(px(14.0))
                    .flex()
                    .flex_col()
                    .justify_between()
                    .child(
                        div()
                            .w(px(180.0))
                            .rounded(px(7.0))
                            .bg(rgba(0x161824d8))
                            .border_1()
                            .border_color(rgba(0xffffff22))
                            .p(px(10.0))
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgba(0xf2f4f8ff))
                                    .child(m.graphics_summary.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(rgba(0xb8bcc8ff))
                                    .child(m.compute_summary.clone()),
                            ),
                    )
                    .child(div().text_size(px(11.0)).text_color(rgba(0x9095a5ff)).child(if paused {
                        "Paused"
                    } else if m.can_screen {
                        "Waiting for screen preview…"
                    } else {
                        "Screen connects once guest setup finishes"
                    })),
            );
        }

        let mut action_row = div().flex().flex_wrap().items_center().gap(px(8.0));
        if let Some(entry) =
            m.power_menu.iter().find(|e| matches!(e.ask, PowerAsk::Pause | PowerAsk::Continue))
        {
            let emit = emit_clone();
            let action = UiAction::Dialogs(DialogsAction::Mac(MacUiAction::Power(m.key().into(), entry.ask)));
            action_row = action_row.child(clickable_btn(
                "ov-pause",
                &entry.label,
                if paused { BtnKind::Primary } else { BtnKind::Secondary },
                entry.enabled,
                p,
                move |_, w, cx| emit(action.clone(), w, cx),
            ));
        }
        let action_row = action_row
            .child(clickable_btn(
                "ov-open-screen",
                "Open Screen",
                if paused { BtnKind::Secondary } else { BtnKind::Primary },
                m.can_screen,
                p,
                move |_, w, cx| e_screen(UiAction::OpenScreen(name_screen.clone()), w, cx),
            ))
            .when(m.can_stop, |d| {
                d.child(clickable_btn(
                    "ov-stop",
                    &m.stop_label,
                    BtnKind::Secondary,
                    true,
                    p,
                    move |_, w, cx| e_stop(UiAction::StopMachine(name_stop.clone()), w, cx),
                ))
            });

        let info_col = div()
            .flex_1()
            .min_w_0()
            .h(px(207.0))
            .py(px(4.0))
            .flex()
            .flex_col()
            .justify_between()
            .child(status_row)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_size(px(24.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(p.text)
                            .child(m.name.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(13.0))
                            .text_color(p.subtext)
                            .child(format!("{} · {}", m.system_label, m.graphics_summary)),
                    )
                    .when(m.can_screen, |d| {
                        d.child(div().pt(px(2.0)).text_size(px(11.5)).text_color(p.muted).child(if paused {
                            "Continue to interact with this machine"
                        } else {
                            "Click preview or Open Screen to interact"
                        }))
                    }),
            )
            .child(action_row);

        return card(p)
            .child(div().w_full().flex().items_center().gap(px(20.0)).child(screen_frame).child(info_col));
    }

    if let MachineStatus::Installing { percent, label } = &m.status {
        let pct = percent.unwrap_or(20).clamp(4, 100);
        let step = m.install_step.clone().unwrap_or_else(|| label.clone());
        return card(p)
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(pill_badge(&m.status.label(), p.amber, p.amber_bg, true))
                    .when(m.can_cancel_install, |d| {
                        d.child(clickable_btn(
                            "ov-cancel-install",
                            "Cancel Install",
                            BtnKind::Danger,
                            true,
                            p,
                            move |_, w, cx| e_cancel(UiAction::CancelInstall(name_cancel.clone()), w, cx),
                        ))
                    }),
            )
            .child(
                div()
                    .rounded(px(8.0))
                    .bg(p.surface0)
                    .p(px(12.0))
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text)
                            .child(step),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(6.0))
                            .rounded_full()
                            .bg(p.surface1)
                            .overflow_hidden()
                            .child(div().h_full().w(gpui::relative(f32::from(pct) / 100.0)).bg(p.accent)),
                    ),
            )
            .child(
                div().w_full().flex().items_end().justify_between().child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(22.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(p.text)
                                .child(m.name.clone()),
                        )
                        .child(
                            div()
                                .text_size(px(12.5))
                                .text_color(p.subtext)
                                .child(format!("{} · {}", m.system_label, m.graphics_summary)),
                        ),
                ),
            );
    }

    let status_fg = if m.status.is_busy_or_warning() { p.amber } else { p.muted };
    let status_bg = if m.status.is_busy_or_warning() { p.amber_bg } else { p.surface0 };
    let hero_btn = if m.can_stop {
        clickable_btn("ov-stop", &m.stop_label, BtnKind::Secondary, true, p, move |_, w, cx| {
            e_stop(UiAction::StopMachine(name_stop.clone()), w, cx)
        })
    } else {
        clickable_btn("ov-start", "Start Machine", BtnKind::Primary, m.can_start, p, move |_, w, cx| {
            e_start(UiAction::StartMachine(name_start.clone()), w, cx)
        })
    };

    card(p)
        .child(
            div()
                .w_full()
                .h(px(74.0))
                .rounded(px(9.0))
                .bg(with_alpha(if p.is_dark { 0x050507 } else { 0xdce0e8 }, 0.65))
                .border_1()
                .border_color(p.border)
                .px(px(14.0))
                .flex()
                .items_center()
                .justify_between()
                .child(pill_badge(&m.status.label(), status_fg, status_bg, false))
                .child(div().text_size(px(12.0)).text_color(p.muted).child(match m.status {
                    MachineStatus::Stopping => "The screen preview ends as the machine stops",
                    _ => "Start this machine to open its screen preview",
                })),
        )
        .child(
            div()
                .w_full()
                .pt(px(4.0))
                .flex()
                .items_end()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(22.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(p.text)
                                .child(m.name.clone()),
                        )
                        .child(
                            div()
                                .text_size(px(12.5))
                                .text_color(p.subtext)
                                .child(format!("{} · {}", m.system_label, m.graphics_summary)),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .gap(px(8.0))
                        .children(stopping_screen(m).map(|action| {
                            clickable_btn(
                                "ov-open-screen",
                                "Open Screen",
                                BtnKind::Primary,
                                true,
                                p,
                                move |_, w, cx| e_screen(action.clone(), w, cx),
                            )
                        }))
                        .child(hero_btn),
                ),
        )
}
