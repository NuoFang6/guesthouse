//! How the titlebar fits the window's width without clipping numbered pill tabs or window controls.

use super::Chrome;
use crate::model::{AppModel, MachineStatus};

pub const DRAG_GAP: f32 = 20.0;
pub const DRAG_GAP_TIGHT: f32 = 10.0;
pub const GAP: f32 = 6.0;
pub const GAP_TIGHT: f32 = 4.0;
pub const TAB_PAD: f32 = 11.0;
pub const TAB_PAD_TIGHT: f32 = 7.0;
pub const SQUARE: f32 = 28.0;
pub const TAB_ROW_HEIGHT: f32 = 40.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fit {
    pub tight: bool,
    pub tab_row: bool,
}

impl Fit {
    pub const FULL: Self = Self { tight: false, tab_row: false };
}

fn text_w(text: &str, size: f32) -> f32 {
    text.chars().count() as f32 * size * 0.6
}

pub fn brand(status: Option<&MachineStatus>) -> &'static str {
    if status == Some(&MachineStatus::Paused) { "Paused" } else { "Guesthouse" }
}

fn buttons_w(n: usize) -> f32 {
    match n {
        0 => 0.0,
        n => n as f32 * 32.0 + (n as f32 - 1.0) * 4.0,
    }
}

pub fn tabs_w(model: &AppModel, tight: bool) -> f32 {
    let tabs = model.tabs();
    let pad = if tight { TAB_PAD_TIGHT } else { TAB_PAD };
    let num_w = if tight { 0.0 } else { 20.0 };
    let labels: f32 = tabs.iter().map(|t| text_w(t.label(), 12.0) + num_w + 2.0 * pad).sum();
    8.0 + labels + 2.0 * tabs.len().saturating_sub(1) as f32
}

/// Only Search and `···` live on the right of the titlebar (zero duplicated machine buttons, #1049).
fn actions_w(model: &AppModel, tight: bool) -> f32 {
    let gap = if tight { GAP_TIGHT } else { GAP };
    let search = if tight {
        SQUARE
    } else {
        let shortcut = if cfg!(target_os = "macos") { "⌘K" } else { "Ctrl+K" };
        22.0 + text_w("Search", 12.0) + 8.0 + text_w(shortcut, 10.5)
    };
    let more = if model.current_machine().is_some() || model.areas.dialogs.menu { SQUARE + gap } else { 0.0 };
    search + more
}

fn caption_w(chrome: &Chrome) -> f32 {
    #[cfg(windows)]
    if !super::APP_BUTTONS_ON_WINDOWS {
        return 8.0 + 3.0 * 46.0;
    }
    match chrome.buttons.right.len() {
        0 => 12.0,
        n => buttons_w(n) + 16.0,
    }
}

fn left_w(model: &AppModel, chrome: &Chrome, left_buttons: bool, tight: bool) -> f32 {
    let buttons = if left_buttons && !chrome.buttons.left.is_empty() {
        buttons_w(chrome.buttons.left.len()) + 8.0
    } else {
        0.0
    };
    let version = if !tight && !model.title_version.is_empty() {
        8.0 + 16.0 + text_w(&model.title_version, 10.5)
    } else {
        0.0
    };
    let fleet = if !model.machines.is_empty() { 112.0 } else { 0.0 };
    let left_pad = if cfg!(target_os = "macos") { 86.0 } else { 22.0 };
    left_pad
        + buttons
        + 28.0
        + 8.0
        + text_w(brand(model.current_machine().map(|m| &m.status)), 14.0)
        + version
        + fleet
}

pub fn fit(model: &AppModel, chrome: &Chrome, left_buttons: bool) -> Fit {
    let avail_full = chrome.width - left_w(model, chrome, left_buttons, false) - caption_w(chrome);
    if tabs_w(model, false) + 2.0 * DRAG_GAP + actions_w(model, false) <= avail_full {
        return Fit::FULL;
    }
    let avail_tight = chrome.width - left_w(model, chrome, left_buttons, true) - caption_w(chrome);
    if tabs_w(model, true) + 2.0 * DRAG_GAP_TIGHT + actions_w(model, true) <= avail_tight {
        return Fit { tight: true, tab_row: false };
    }
    let tight = DRAG_GAP + actions_w(model, false) > avail_full;
    Fit { tight, tab_row: true }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::MachineVm;
    use crate::window_buttons::{ButtonLayout, WindowButton};

    fn linux_model() -> AppModel {
        let mut model = AppModel {
            tabs: Some(crate::areas::placement::tabs()),
            title_version: "v0.20.1".into(),
            ..AppModel::default()
        };
        model.machines.push(MachineVm { name: "w11".into(), ..MachineVm::default() });
        model.selected_machine = Some("w11".into());
        model
    }

    fn chrome(buttons: &ButtonLayout, width: f32) -> Chrome<'_> {
        Chrome { buttons, maximized: false, corner: gpui::px(0.0), width }
    }

    #[test]
    fn eight_tabs_never_clip_across_window_widths() {
        let close = ButtonLayout { left: vec![], right: vec![WindowButton::Close] };
        let all = ButtonLayout::default();
        for buttons in [&close, &all] {
            let model = linux_model();
            for width in (900..=2000).step_by(20) {
                let c = chrome(buttons, width as f32);
                let f = fit(&model, &c, true);
                let room = if f.tab_row {
                    width as f32 - 28.0
                } else {
                    width as f32
                        - left_w(&model, &c, true, f.tight)
                        - caption_w(&c)
                        - actions_w(&model, f.tight)
                };
                let tabs = tabs_w(&model, f.tight && !f.tab_row);
                assert!(tabs <= room, "width {width}: {f:?} tabs={tabs} room={room}");
            }
        }
    }

    #[test]
    fn five_windows_tabs_stay_on_one_row_at_default_width() {
        let mut model = linux_model();
        model.tabs = None;
        let all = ButtonLayout::default();
        assert!(!fit(&model, &chrome(&all, 1160.0), false).tab_row);
        assert_eq!(fit(&model, &chrome(&all, 1600.0), false), Fit::FULL);
    }
}
