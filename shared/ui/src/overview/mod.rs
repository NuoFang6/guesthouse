//! A machine's Overview: its name and what can be done with it, its screen, and beside that what it
//! is made of, the memory it takes and the ways in. All of it fits the smallest window; what fewer
//! people need comes under it.

mod log_sheet;
mod masthead;
mod more;
mod side;
mod stage;

pub(crate) use log_sheet::render_log;
pub(crate) use masthead::stop_button;
pub(crate) use side::gigabytes;

use crate::areas::PageCx;
use crate::areas::dialogs::{DialogsAction, MacUiAction};
use crate::components::{BtnKind, DivWhenExt, clickable_btn};
use crate::local::NEWS;
use crate::model::{MachineStatus, MachineVm, OverviewBannerVm, UiAction};
use gpui::{AnyElement, Div, FontWeight, ParentElement, Styled, div, px};
use std::sync::Arc;

/// The height of a line over the page, with the space under it.
const BANNER: f32 = 66.0;

/// The page. `sections` are the areas' cards on it.
pub(crate) fn render_overview(m: &MachineVm, sections: Vec<AnyElement>, cx: &PageCx) -> Div {
    let banners = m.overview_banners.len() + usize::from(m.needs_restart_banner.is_some());
    let news = if cx.model.news.is_some() { NEWS } else { 0.0 };
    let above = banners as f32 * BANNER + news;
    let height = cx.room.stage(above);
    let (side, left_over) = side::render_side(m, height, cx);
    let gap = cx.room.gap();

    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(gap))
        .children(m.overview_banners.iter().enumerate().map(|(n, banner)| render_banner(n, banner, cx)))
        .children(
            m.needs_restart_banner
                .as_ref()
                .map(|words| render_banner(m.overview_banners.len(), &restart_banner(words), cx)),
        )
        .child(masthead::render_masthead(m, cx))
        .child(
            div()
                .w_full()
                .h(px(height))
                .flex_shrink_0()
                .flex()
                .gap(px(if cx.room.narrow() { 14.0 } else { 16.0 }))
                .child(stage::render_stage(m, cx))
                .child(side),
        )
        .child(
            div()
                .w_full()
                .min_w_0()
                // It starts where the window ends, so that nothing of it shows behind the machine bar.
                .mt(px(cx.room.fold(above) - gap))
                .flex()
                .flex_col()
                .gap(px(18.0))
                .children(more::render_more(m, left_over, cx))
                .children(sections),
        )
}

fn restart_banner(words: &str) -> OverviewBannerVm {
    OverviewBannerVm { title: words.to_owned(), ..OverviewBannerVm::default() }
}

/// A line over the page about this machine, with what settles it.
fn render_banner(n: usize, banner: &OverviewBannerVm, cx: &PageCx) -> Div {
    let p = cx.p;
    let action = UiAction::Dialogs(DialogsAction::Mac(MacUiAction::OverviewBanner(banner.action_id.clone())));
    div()
        .w_full()
        .flex_shrink_0()
        .min_h(px(BANNER - cx.room.gap()))
        .rounded(px(24.0))
        .bg(if banner.is_error { p.red_bg } else { p.amber_bg })
        .pl(px(20.0))
        .pr(px(10.0))
        .py(px(8.0))
        .flex()
        .items_center()
        .gap(px(12.0))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if banner.is_error { p.red } else { p.amber })
                        .child(banner.title.clone()),
                )
                .when(!banner.detail.is_empty(), |d| {
                    d.child(div().text_size(px(12.5)).text_color(p.subtext).child(banner.detail.clone()))
                }),
        )
        .when(!banner.action_label.is_empty(), |d| {
            d.child(clickable_btn(
                format!("ov-banner-btn-{n}"),
                &banner.action_label,
                BtnKind::Secondary,
                true,
                p,
                cx.on(action),
            ))
        })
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
