//! The machine's screen on its Overview: its picture while it runs, a play button while it is off,
//! and how far along it is while it is being installed. A click does the obvious thing.

use super::{drawn_preview, stopping_screen};
use crate::areas::PageCx;
use crate::areas::dialogs::{DialogsAction, MacUiAction, PowerAsk};
use crate::components::DivWhenExt;
use crate::icon_tiles;
use crate::icons;
use crate::model::{MachineStatus, MachineVm, UiAction};
use gpui::{
    AnyElement, CursorStyle, Div, FontWeight, InteractiveElement, IntoElement, ObjectFit, ParentElement,
    Rgba, Role, Stateful, StatefulInteractiveElement, Styled, StyledImage, div, img, px, relative, rgba,
};

/// A screen is dark whatever the theme is.
const GLASS: u32 = 0x0a0a0bff;
const WORDS: u32 = 0xffffffff;
const FAINT: u32 = 0xffffffa8;
const RADIUS: f32 = 20.0;
const PLAY: f32 = 72.0;

/// What a click on the screen does now.
fn click(m: &MachineVm) -> Option<UiAction> {
    let key = m.key().to_owned();
    let resume = m.power_menu.iter().any(|entry| entry.ask == PowerAsk::Continue && entry.enabled);
    match m.status {
        MachineStatus::Paused if resume => {
            Some(UiAction::Dialogs(DialogsAction::Mac(MacUiAction::Power(key, PowerAsk::Continue))))
        }
        MachineStatus::Stopping => stopping_screen(m),
        _ if m.can_start => Some(UiAction::StartMachine(key)),
        _ => m.can_screen.then_some(UiAction::OpenScreen(key)),
    }
}

/// What a screen reader says a click does.
fn click_label(m: &MachineVm) -> String {
    match m.status {
        MachineStatus::Paused => format!("Continue {}", m.name),
        _ if m.can_start => format!("Start {}", m.name),
        _ => format!("Open the screen of {}", m.name),
    }
}

pub(super) fn render_stage(m: &MachineVm, cx: &PageCx) -> Stateful<Div> {
    let p = cx.p;
    let accent = p.accent;
    let action = click(m);
    let picture = drawn_preview(m);
    let paused = m.status == MachineStatus::Paused;
    let screen = div()
        .id("machine-screen")
        .role(Role::Button)
        .aria_label(click_label(m))
        .flex_1()
        .min_w_0()
        .h_full()
        .relative()
        .rounded(px(RADIUS))
        // Not behind a picture: it would darken the edge's line.
        .when(picture.is_none(), |d| d.bg(rgba(GLASS)))
        .border_1()
        .border_color(p.border)
        .flex()
        .items_center()
        .justify_center()
        .children(picture.map(|picture| {
            img(picture.clone())
                .absolute()
                .inset_0()
                .size_full()
                // Inside the edge's line, so that no corner of the picture shows past it.
                .rounded(px(RADIUS - 1.0))
                .object_fit(ObjectFit::Cover)
        }))
        // Darkened, a still picture reads as not running.
        .when(picture.is_some() && paused, |d| {
            d.child(div().absolute().inset_0().rounded(px(RADIUS - 1.0)).bg(rgba(0x0a0a0b99)))
        })
        .children(over(m, picture.is_some()))
        .children(m.preview_age.as_ref().filter(|_| picture.is_some()).map(|age| badge(age)));
    match action {
        Some(action) => screen
            .cursor(CursorStyle::PointingHand)
            .hover(move |s| s.border_color(accent))
            .on_click(cx.on(action)),
        None => screen,
    }
}

/// How old the picture is, where the host's can be.
fn badge(words: &str) -> Div {
    div()
        .absolute()
        .left(px(14.0))
        .bottom(px(14.0))
        .h(px(26.0))
        .px(px(12.0))
        .rounded_full()
        .bg(rgba(0x0e0e10b8))
        .flex()
        .items_center()
        .text_size(px(12.5))
        .text_color(rgba(WORDS))
        .child(words.to_owned())
}

/// What stands on the screen: nothing on a running machine's picture.
fn over(m: &MachineVm, picture: bool) -> Option<AnyElement> {
    let words = match &m.status {
        MachineStatus::Installing { percent, label } => return Some(installing(m, *percent, label)),
        MachineStatus::Paused => return Some(play("Paused").into_any_element()),
        MachineStatus::Off if m.can_start => return Some(play("Click to start").into_any_element()),
        _ if picture => return None,
        MachineStatus::Off => "Off".to_owned(),
        MachineStatus::Starting => "Starting…".to_owned(),
        MachineStatus::Stopping => "Shutting down…".to_owned(),
        MachineStatus::Running if m.can_screen => "Click to open its screen".to_owned(),
        MachineStatus::Running if m.no_screen => "This machine has no screen".to_owned(),
        MachineStatus::Running => "Its screen shows once setup finishes".to_owned(),
        MachineStatus::NeedsSetup { label } => label.clone(),
    };
    Some(column().child(tile(m)).child(words).into_any_element())
}

fn column() -> Div {
    div()
        .relative()
        .px(px(24.0))
        .flex()
        .flex_col()
        .items_center()
        .gap(px(14.0))
        .text_center()
        .text_size(px(15.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgba(WORDS))
}

fn tile(m: &MachineVm) -> gpui::Img {
    img(icon_tiles::tile(m.icon, 60.0)).size(px(60.0))
}

fn play(words: &'static str) -> Div {
    column()
        .child(
            div()
                .size(px(PLAY))
                .rounded_full()
                .bg(rgba(0xfffffff0))
                .flex()
                .items_center()
                .justify_center()
                .child(img(icons::play(26.0, ink())).size(px(26.0))),
        )
        .child(words)
}

/// The play button's triangle, the same in every theme as the button is.
fn ink() -> Rgba {
    rgba(0x181a28ff)
}

fn installing(m: &MachineVm, percent: Option<u8>, label: &str) -> AnyElement {
    let step = m.install_step.clone().unwrap_or_else(|| label.to_owned());
    let bar = percent.map(|percent| {
        div().w(px(220.0)).h(px(5.0)).rounded_full().bg(rgba(0xffffff38)).child(
            div().h_full().w(relative(f32::from(percent.min(100)) / 100.0)).rounded_full().bg(rgba(WORDS)),
        )
    });
    column()
        .max_w(px(460.0))
        .child(tile(m))
        .children(bar)
        .child(step)
        .children(m.install_detail.clone().map(|detail| {
            div().text_size(px(13.0)).font_weight(FontWeight::NORMAL).text_color(rgba(FAINT)).child(detail)
        }))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::PowerEntryVm;

    #[test]
    fn a_click_on_the_screen_starts_opens_or_continues() {
        let mut m = MachineVm { id: "a".into(), can_start: true, ..MachineVm::default() };
        assert_eq!(click(&m), Some(UiAction::StartMachine("a".into())));
        (m.can_start, m.can_screen, m.status) = (false, true, MachineStatus::Running);
        assert_eq!(click(&m), Some(UiAction::OpenScreen("a".into())));
        m.status = MachineStatus::Paused;
        assert_eq!(click(&m), Some(UiAction::OpenScreen("a".into())), "a host without Continue");
        m.power_menu =
            vec![PowerEntryVm { label: "Continue".into(), ask: PowerAsk::Continue, enabled: true }];
        assert!(matches!(click(&m), Some(UiAction::Dialogs(_))));
        (m.can_screen, m.status) = (false, MachineStatus::Starting);
        assert_eq!(click(&m), None);
    }
}
