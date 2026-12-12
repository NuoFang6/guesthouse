//! Mac-specific rows inside the shared Settings sheet (`DialogsArea::mac_settings`).

use super::super::dialogs::{DialogsAction, DialogsField, MacSettingsVm, MacUiAction};
use super::Emit;
use super::note;
use crate::components::{BtnKind, clickable_btn, setting_row, text_field_box, toggle_switch};
use crate::model::{AppModel, UiAction};
use crate::text_input::{FieldFocus, TextFieldId};
use crate::theme::Palette;
use gpui::{AnyElement, IntoElement, ParentElement, SharedString, Styled, div, px};

fn mac_act(action: MacUiAction) -> UiAction {
    UiAction::Dialogs(DialogsAction::Mac(action))
}

/// Renders Mac General, Paths, QEMU, Agent, and Updates extras inside the shared Settings sheet.
pub(crate) fn mac_settings_rows(
    mac: &MacSettingsVm,
    _model: &AppModel,
    focus: &FieldFocus,
    p: &Palette,
    on_focus_field: impl Fn(TextFieldId, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
    emit: impl Fn() -> Emit + Copy,
) -> Vec<AnyElement> {
    let switch = |id: &'static str, on: bool, action: MacUiAction| {
        let emit = emit();
        toggle_switch(id, on, true, p, move |_, w, cx| emit(mac_act(action.clone()), w, cx))
            .into_any_element()
    };

    let mut quit_row = div().flex().items_center().gap(px(4.0));
    for (idx, label) in ["Ask", "Keep Running", "Shut Down All"].iter().enumerate() {
        let active = mac.quit_behavior == idx;
        let e = emit();
        quit_row = quit_row.child(clickable_btn(
            SharedString::from(format!("st-mac-quit-{idx}")),
            label,
            if active { BtnKind::Primary } else { BtnKind::Secondary },
            true,
            p,
            move |_, w, cx| e(mac_act(MacUiAction::SetQuitBehavior(idx)), w, cx),
        ));
    }

    let e_finder = emit();
    let e_qemu = emit();
    let e_cli = emit();
    let e_nightly = emit();

    let mut rows = vec![
        setting_row(
            "Menu bar item",
            "Show a Guesthouse icon in the menu bar while machines run",
            switch("st-mac-menubar", mac.menu_bar_item, MacUiAction::ToggleMenuBarItem),
            p,
        )
        .into_any_element(),
        setting_row(
            "When quitting Guesthouse",
            "What to do if virtual machines are still running",
            quit_row.into_any_element(),
            p,
        )
        .into_any_element(),
        setting_row(
            "Notifications",
            "When a machine starts, installs or stops in the background",
            switch("st-mac-notify", mac.notifications, MacUiAction::ToggleNotifications),
            p,
        )
        .into_any_element(),
        setting_row(
            "Send desktop shortcuts to the machine",
            "Keep Command shortcuts on this Mac unless pointer is taken for games",
            switch("st-mac-shortcuts", mac.shortcuts_to_guest, MacUiAction::ToggleShortcutsToGuest),
            p,
        )
        .into_any_element(),
        setting_row(
            "Look for nightly builds",
            "Nightly builds are made from the newest source each night",
            clickable_btn(
                "st-mac-nightly",
                if mac.nightly_updates { "Nightly: On" } else { "Nightly: Off" },
                if mac.nightly_updates { BtnKind::Primary } else { BtnKind::Secondary },
                true,
                p,
                move |_, w, cx| e_nightly(mac_act(MacUiAction::ToggleNightlyUpdates), w, cx),
            )
            .into_any_element(),
            p,
        )
        .into_any_element(),
        setting_row(
            "Machines folder",
            &mac.machines_folder,
            clickable_btn(
                "st-mac-finder",
                "Show in Finder",
                BtnKind::Secondary,
                !mac.machines_folder.is_empty(),
                p,
                move |_, w, cx| e_finder(mac_act(MacUiAction::ShowMachinesInFinder), w, cx),
            )
            .into_any_element(),
            p,
        )
        .into_any_element(),
        setting_row(
            "QEMU path",
            "Leave empty to find automatically",
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(div().w(px(210.0)).child(text_field_box(
                    "st-mac-qemu",
                    TextFieldId::Dialogs(DialogsField::MacQemuPath),
                    &mac.qemu_path,
                    "Found automatically",
                    focus,
                    p,
                    on_focus_field.clone(),
                )))
                .child(clickable_btn(
                    "st-mac-qemu-choose",
                    "Choose…",
                    BtnKind::Secondary,
                    true,
                    p,
                    move |_, w, cx| e_qemu(mac_act(MacUiAction::ChooseQemu), w, cx),
                ))
                .into_any_element(),
            p,
        )
        .into_any_element(),
        note(&format!("QEMU: {} · Agent: {}", mac.qemu_status, mac.agent_route), p).into_any_element(),
    ];

    if let Some(cli) = &mac.guesthouse_vm_path {
        rows.push(
            setting_row(
                "Command-line tool (guesthouse-vm)",
                cli,
                clickable_btn(
                    "st-mac-cli",
                    "Copy PATH Command",
                    BtnKind::Secondary,
                    true,
                    p,
                    move |_, w, cx| e_cli(mac_act(MacUiAction::CopyCliPath), w, cx),
                )
                .into_any_element(),
                p,
            )
            .into_any_element(),
        );
    }
    rows
}
