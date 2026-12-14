//! How the titlebar fits the window's width. The tabs are never cut: first the search pill becomes
//! an icon, Open Screen becomes Screen and the actions tighten, then the tabs take a row of their own
//! under the titlebar.
//!
//! Widths are worked out from the labels, a little wide on purpose, so a mode is left before
//! anything in it would be clipped. Where everything fits (the Windows app's five tabs at its
//! default width and up) the titlebar is drawn as it always was.

use super::{Chrome, SIDEBAR_WIDTH};
use crate::model::{AppModel, MachineStatus};

/// Space left between the tabs and the actions, which is also where the window is dragged.
pub const DRAG_GAP: f32 = 24.0;
pub const DRAG_GAP_TIGHT: f32 = 12.0;
/// The actions' gap and a button's side padding, as drawn and when tightened.
pub const GAP: f32 = 6.0;
pub const GAP_TIGHT: f32 = 4.0;
pub const BUTTON_PAD: f32 = 11.0;
pub const BUTTON_PAD_TIGHT: f32 = 8.0;
/// A tab's side padding, as drawn and when tightened beside the actions (on their own row the
/// tabs keep theirs).
pub const TAB_PAD: f32 = 10.0;
pub const TAB_PAD_TIGHT: f32 = 5.0;
/// The ··· button and the search icon are squares of this side.
pub const SQUARE: f32 = 28.0;
/// What the screen's button says, and when tightened.
pub const SCREEN: &str = "Open Screen";
pub const SCREEN_TIGHT: &str = "Screen";
/// Height of the tabs' own row, when they have one.
pub const TAB_ROW_HEIGHT: f32 = 40.0;

/// How the titlebar is laid out at this width.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fit {
    /// Search is an icon, the buttons are tighter and closer together.
    pub tight: bool,
    /// The tabs are on a row of their own under the titlebar.
    pub tab_row: bool,
}

impl Fit {
    pub const FULL: Self = Self { tight: false, tab_row: false };
}

/// A label's width, a little more than the UI font draws it (measured: about 0.53 of the size per
/// character at 12 px for the tabs' and buttons' words).
fn text_w(text: &str, size: f32) -> f32 {
    text.chars().count() as f32 * size * 0.6
}

/// The traffic lights and sidebar toggle leave room for one word.
pub fn brand(status: Option<&MachineStatus>) -> &'static str {
    if status == Some(&MachineStatus::Paused) { "Paused" } else { "Guesthouse" }
}

fn buttons_w(n: usize) -> f32 {
    match n {
        0 => 0.0,
        n => n as f32 * 32.0 + (n as f32 - 1.0) * 4.0,
    }
}

/// The tab strip: its padding and border, each tab's label and padding, the gaps between.
pub fn tabs_w(model: &AppModel, tight: bool) -> f32 {
    let tabs = model.tabs();
    let pad = if tight { TAB_PAD_TIGHT } else { TAB_PAD };
    let labels: f32 = tabs.iter().map(|t| text_w(t.label(), 12.0) + 2.0 * pad).sum();
    8.0 + labels + 2.0 * tabs.len().saturating_sub(1) as f32
}

/// Search and, with a machine chosen, Start or Stop, Open Screen and ···. Counted on Overview too,
/// whose card has the two in their place: the tabs keep theirs from tab to tab.
fn actions_w(model: &AppModel, tight: bool) -> f32 {
    let (gap, pad) = if tight { (GAP_TIGHT, BUTTON_PAD_TIGHT) } else { (GAP, BUTTON_PAD) };
    let search = if tight {
        SQUARE
    } else {
        let shortcut = if cfg!(target_os = "macos") { "⌘K" } else { "Ctrl+K" };
        10.0 + text_w("Search", 12.0) + 8.0 + 10.0 + text_w(shortcut, 10.5) + 10.0 + 2.0
    };
    let Some(m) = model.current_machine() else {
        return search;
    };
    let button = |label: &str| text_w(label, 12.5) + 2.0 * pad + 2.0;
    let power = if m.can_stop { button(&m.stop_label) } else { button("Start") };
    search + power + button(if tight { SCREEN_TIGHT } else { SCREEN }) + SQUARE + 3.0 * gap
}

/// The window's buttons on the right, with their margins, or the distance kept from the edge.
fn caption_w(chrome: &Chrome) -> f32 {
    #[cfg(windows)]
    if !super::APP_BUTTONS_ON_WINDOWS {
        return 6.0 + 3.0 * 36.0;
    }
    match chrome.buttons.right.len() {
        0 => 12.0,
        n => buttons_w(n) + 16.0,
    }
}

/// The sidebar's width, or with it closed, what its header holds.
fn left_w(model: &AppModel, chrome: &Chrome, left_buttons: bool) -> f32 {
    if model.sidebar_open {
        return SIDEBAR_WIDTH;
    }
    let buttons = if left_buttons && !chrome.buttons.left.is_empty() {
        buttons_w(chrome.buttons.left.len()) + 8.0
    } else {
        0.0
    };
    let version =
        if model.title_version.is_empty() { 0.0 } else { 8.0 + 12.0 + text_w(&model.title_version, 10.5) };
    let left_pad = if cfg!(target_os = "macos") { 88.0 } else { 24.0 };
    left_pad
        + buttons
        + 26.0
        + 8.0
        + text_w(brand(model.current_machine().map(|m| &m.status)), 13.0)
        + version
}

/// The layout for a window this wide (its content, inside any shadow).
pub fn fit(model: &AppModel, chrome: &Chrome, left_buttons: bool) -> Fit {
    let main = chrome.width - left_w(model, chrome, left_buttons);
    let fixed = 14.0 + caption_w(chrome);
    if fixed + tabs_w(model, false) + DRAG_GAP + actions_w(model, false) <= main {
        return Fit::FULL;
    }
    if fixed + tabs_w(model, true) + DRAG_GAP_TIGHT + actions_w(model, true) <= main {
        return Fit { tight: true, tab_row: false };
    }
    let tight = fixed + DRAG_GAP + actions_w(model, false) > main;
    Fit { tight, tab_row: true }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::MachineVm;
    use crate::window_buttons::{ButtonLayout, WindowButton};

    #[test]
    fn paused_fits_beside_the_mac_sidebar_toggle() {
        let title = brand(Some(&MachineStatus::Paused));
        assert!(title.contains("Paused"));
        assert!(text_w(title, 13.0) <= SIDEBAR_WIDTH - 88.0 - 26.0 - 8.0);
        assert_eq!(brand(Some(&MachineStatus::Running)), "Guesthouse");
        assert_eq!(brand(None), "Guesthouse");
    }

    fn linux_model(sidebar: bool) -> AppModel {
        let mut model = AppModel {
            sidebar_open: sidebar,
            tabs: Some(crate::areas::placement::tabs()),
            title_version: "v0.16.2".into(),
            ..AppModel::default()
        };
        model.machines.push(MachineVm {
            name: "w11".into(),
            can_stop: true,
            stop_label: "Shut Down".into(),
            ..MachineVm::default()
        });
        model.selected_machine = Some("w11".into());
        model
    }

    /// What the titlebar has in a new window: 1160 wide, less the shadow drawn at each side.
    #[cfg(target_os = "linux")]
    const DEFAULT_WIDTH: f32 = 1160.0 - 2.0 * crate::client_frame::INSET;

    fn chrome(buttons: &ButtonLayout, width: f32) -> Chrome<'_> {
        Chrome { buttons, maximized: false, corner: gpui::px(0.0), width }
    }

    #[test]
    fn eight_tabs_never_scroll_from_the_smallest_window_up() {
        let close = ButtonLayout { left: vec![], right: vec![WindowButton::Close] };
        let all = ButtonLayout::default();
        for buttons in [&close, &all] {
            for sidebar in [true, false] {
                let model = linux_model(sidebar);
                for width in (900..=2000).step_by(20) {
                    let c = chrome(buttons, width as f32);
                    let f = fit(&model, &c, true);
                    let main = width as f32 - left_w(&model, &c, true);
                    // In the titlebar or on their own row, the tabs fit in the space they get.
                    let room =
                        if f.tab_row { main - 28.0 } else { main - 14.0 - caption_w(&c) - DRAG_GAP_TIGHT };
                    let tabs = tabs_w(&model, f.tight && !f.tab_row);
                    assert!(tabs <= room, "width {width}, sidebar {sidebar}: {f:?}");
                }
            }
        }
    }

    // A Linux window: on Windows the caption strip's width does not follow the button layout.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_default_window_keeps_one_row() {
        let close = ButtonLayout { left: vec![], right: vec![WindowButton::Close] };
        assert_eq!(
            fit(&linux_model(true), &chrome(&close, DEFAULT_WIDTH), true),
            Fit { tight: true, tab_row: false }
        );
        assert!(fit(&linux_model(true), &chrome(&close, 900.0), true).tab_row);
    }

    // A desktop that says nothing of its buttons gets all three, which take more of the row.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_default_window_keeps_one_row_with_every_window_button_too() {
        let all = ButtonLayout::default();
        assert_eq!(all.right.len(), 3);
        let one_row = Fit { tight: true, tab_row: false };
        let mut model = linux_model(true);
        assert_eq!(fit(&model, &chrome(&all, DEFAULT_WIDTH), true), one_row, "running, Shut Down");
        model.machines[0].stop_label = "Force Off".into();
        assert_eq!(fit(&model, &chrome(&all, DEFAULT_WIDTH), true), one_row);
        model.machines[0].can_stop = false;
        assert_eq!(fit(&model, &chrome(&all, DEFAULT_WIDTH), true), one_row, "off, Start");
    }

    #[test]
    fn five_tabs_at_the_windows_default_width_draw_as_before() {
        let mut model = linux_model(true);
        model.tabs = None;
        let all = ButtonLayout::default();
        assert_eq!(fit(&model, &chrome(&all, 1160.0), false), Fit::FULL);
        assert_eq!(fit(&model, &chrome(&all, 1600.0), false), Fit::FULL);
    }
}
