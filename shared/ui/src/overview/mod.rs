//! A machine's Overview: its name and what can be done with it, its screen, and beside that what it
//! is made of, the memory it takes and the ways in. All of it fits the smallest window; what fewer
//! people need comes under it.

mod log_sheet;
mod masthead;
mod more;
mod notices;
mod side;
mod stage;

pub(crate) use log_sheet::{log_opened, render_log};
pub(crate) use masthead::stop_button;
pub(crate) use side::gigabytes;

use crate::areas::PageCx;
use crate::local::NEWS;
use crate::model::{MachineStatus, MachineVm, UiAction};
use gpui::{AnyElement, Div, ParentElement, Styled, div, px};
use notices::Notices;
use std::sync::Arc;

/// The page. `sections` are the areas' cards on it.
pub(crate) fn render_overview(m: &MachineVm, sections: Vec<AnyElement>, cx: &PageCx) -> Div {
    let news = if cx.model.news.is_some() { NEWS } else { 0.0 };
    let notices = Notices::of(m, news, cx.room);
    let above = news + notices.height(cx.room);
    let height = cx.room.stage(above);
    let (side, left_over) = side::render_side(m, height, cx);
    let gap = cx.room.gap();

    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(gap))
        .children(notices.render(cx))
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

/// The picture of its screen that `m`'s card shows: only an active or paused machine's, and that of one
/// whose installer runs inside it.
pub(crate) fn drawn_preview(m: &MachineVm) -> Option<&Arc<gpui::Image>> {
    let installs = matches!(m.status, MachineStatus::Installing { .. });
    let shows = m.status.is_active() || m.status == MachineStatus::Paused || installs;
    m.preview_image.as_ref().filter(|_| shows)
}

/// The one its Overview shows. How far along an installation is stands there in its picture's place.
pub(crate) fn stage_preview(m: &MachineVm) -> Option<&Arc<gpui::Image>> {
    drawn_preview(m).filter(|_| !matches!(m.status, MachineStatus::Installing { .. }))
}

/// The guest may be waiting for confirmation of the power button press.
pub(crate) fn stopping_screen(m: &MachineVm) -> Option<UiAction> {
    (m.status == MachineStatus::Stopping && m.can_screen).then(|| UiAction::OpenScreen(m.key().to_owned()))
}

#[test]
fn a_machine_s_picture_is_only_drawn_while_it_can_be_true() {
    let mut m = MachineVm::default();
    let mut drawn = |status| {
        m.status = status;
        m.preview_image = Some(Arc::new(gpui::Image::empty()));
        (drawn_preview(&m).is_some(), stage_preview(&m).is_some())
    };
    assert_eq!(drawn(MachineStatus::Running), (true, true));
    assert_eq!(drawn(MachineStatus::Paused), (true, true));
    assert_eq!(drawn(MachineStatus::Installing { percent: Some(25), label: String::new() }), (true, false));
    assert_eq!(drawn(MachineStatus::Off), (false, false));
    assert_eq!(drawn(MachineStatus::NeedsSetup { label: "Install failed".into() }), (false, false));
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
