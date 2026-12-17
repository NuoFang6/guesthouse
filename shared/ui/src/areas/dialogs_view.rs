//! The Dialogs area, drawn: its modal (`dialogs_sheets.rs`, `dialogs_report.rs`), the Settings
//! sheet's Linux rows, and the GTK app's main menu in the more menu.

#[path = "dialogs_mac.rs"]
mod mac;
#[path = "dialogs_report.rs"]
mod report;
#[path = "dialogs_sheets.rs"]
mod sheets;

pub(crate) use mac::mac_settings_rows;

use super::dialogs::{DialogsAction, DialogsArea, DialogsSheet};
use super::{Emit, PageCx};
use crate::components::{BtnKind, clickable_btn, setting_row, toggle_switch};
use crate::model::UiAction;
use crate::theme::Palette;
use gpui::{
    AnyElement, Div, FontWeight, InteractiveElement, IntoElement, MouseButton, ParentElement, Stateful,
    StatefulInteractiveElement, Styled, div, px,
};

const NOTIFICATIONS_NOTE: &str = "Only while the window isn't in front: a machine that has started, has been \
                                  installed or has stopped by itself, and a new version of Guesthouse.";
/// The GTK app's, with its screen's key to capture the mouse (`app_core::screen::keys::CAPTURE_KEYS`).
const SHORTCUTS_NOTE: &str = "Whenever a machine's screen has the keyboard, the desktop's shortcuts go to the \
                              guest. Turned off, your desktop keeps them, as a window manager run by its \
                              shortcuts, such as Hyprland or Sway, needs. Typing still goes to the guest, and \
                              Ctrl+Alt+M hands it the shortcuts with the mouse until it's pressed again.";

/// The area's modal, when one of its sections is open.
pub(crate) fn modal(area: &DialogsArea, cx: &PageCx) -> Option<Div> {
    let sheet = match area.open.as_ref()? {
        DialogsSheet::About(about) => sheets::about(about, cx),
        DialogsSheet::Log(log) => sheets::log(log, cx),
        DialogsSheet::PluginDetails(details) => sheets::plugin_details(details, cx),
        DialogsSheet::Shortcuts(keys) => sheets::shortcuts(keys, cx),
        DialogsSheet::Report(report) => report::report(report, cx),
    };
    Some(div().child(sheet))
}

/// A sheet as the window's others are: `title` and a close button over what the caller adds.
pub(super) fn sheet(id: &'static str, title: &str, width: f32, cx: &PageCx) -> Stateful<Div> {
    let p = cx.p;
    div()
        .id(id)
        .w(px(width))
        .max_h(px(640.0))
        .rounded(px(14.0))
        .bg(p.modal_bg)
        .shadow_xl()
        .border_1()
        .border_color(p.border_strong)
        .p(px(20.0))
        .flex()
        .flex_col()
        .gap(px(10.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(|_, _, cx| cx.stop_propagation())
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(16.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(p.text)
                        .child(title.to_owned()),
                )
                .child(clickable_btn(
                    format!("{id}-close"),
                    "×",
                    BtnKind::Ghost,
                    true,
                    p,
                    cx.on(UiAction::CloseModal),
                )),
        )
}

/// A group's title over its rows, as the GTK app's preference groups have.
pub(super) fn group_title(title: &str, p: &Palette) -> Div {
    div()
        .pt(px(6.0))
        .text_size(px(12.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(p.subtext)
        .child(title.to_owned())
}

/// Words under a row that say more about it.
pub(super) fn note(text: &str, p: &Palette) -> Div {
    div().pb(px(8.0)).text_size(px(11.5)).text_color(p.muted).child(text.to_owned())
}

/// The Settings sheet's rows from the GTK app's Preferences that it lacks, under Start at Login.
pub(crate) fn settings_rows(
    area: &DialogsArea,
    p: &Palette,
    emit: impl Fn() -> Emit + Copy,
) -> Vec<AnyElement> {
    let Some(prefs) = &area.preferences else { return Vec::new() };
    let switch = |id: &'static str, on: bool, action: DialogsAction| {
        let emit = emit();
        toggle_switch(id, on, true, p, move |_, w, cx| emit(UiAction::Dialogs(action.clone()), w, cx))
            .into_any_element()
    };
    vec![
        setting_row(
            "Keep Running in the Tray",
            "Closing the window leaves the app in the tray",
            switch("st-tray", prefs.tray, DialogsAction::ToggleTray),
            p,
        )
        .into_any_element(),
        setting_row(
            "Notifications",
            "When a machine starts, installs or stops",
            switch("st-notify", prefs.notifications, DialogsAction::ToggleNotifications),
            p,
        )
        .into_any_element(),
        note(NOTIFICATIONS_NOTE, p).into_any_element(),
        setting_row(
            "Send Desktop Shortcuts to the Guest",
            "Such as Alt+Tab and Super",
            switch("st-guest-keys", prefs.shortcuts_to_guest, DialogsAction::ToggleShortcutsToGuest),
            p,
        )
        .into_any_element(),
        note(SHORTCUTS_NOTE, p).into_any_element(),
    ]
}

/// The GTK app's main menu, in its three sections, for the more menu; `below` the more menu's own.
pub(crate) fn menu_entries(
    below: bool,
    hide_run_setup: bool,
    p: &Palette,
    emit: impl Fn() -> Emit + Copy,
) -> Vec<AnyElement> {
    let dialogs = UiAction::Dialogs;
    let mut middle = vec![
        ("menu-log", "Show Log", dialogs(DialogsAction::OpenLog)),
        ("menu-report", "Send Report…", UiAction::OpenReport),
        ("menu-updates", "Check for Updates", UiAction::LookForUpdate),
    ];
    if !hide_run_setup {
        middle.insert(0, ("menu-setup", "Run Setup Again", dialogs(DialogsAction::RunSetup)));
    }
    let sections = [
        vec![
            ("menu-import", "Import Machine…", dialogs(DialogsAction::Import)),
            ("menu-settings", "Settings", UiAction::OpenSettings),
        ],
        middle,
        vec![
            ("menu-keys", "Keyboard Shortcuts", dialogs(DialogsAction::OpenShortcuts)),
            ("menu-about", "About Guesthouse", dialogs(DialogsAction::OpenAbout)),
        ],
    ];
    let mut out = Vec::new();
    for (n, section) in sections.into_iter().enumerate() {
        if n > 0 || below {
            out.push(div().h(px(1.0)).mx(px(4.0)).my(px(2.0)).bg(p.border).into_any_element());
        }
        for (id, label, action) in section {
            let emit = emit();
            out.push(
                clickable_btn(id, label, BtnKind::Ghost, true, p, move |_, w, cx| {
                    emit(action.clone(), w, cx)
                })
                .into_any_element(),
            );
        }
    }
    out
}
