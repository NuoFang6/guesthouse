//! The app's Settings, a page of its own: how it looks, what it does by itself, its updates, its
//! files and its help. The rows only one host has come from that host's part of the model.

use crate::areas::PageCx;
use crate::areas::dialogs::{DialogsAction, MacSettingsVm, MacUiAction, PreferencesVm};
use crate::color_picker::{Picker, render_picker};
use crate::components::{
    BtnKind, DivWhenExt, Section, clickable_btn, row_note, section, segmented, setting_row, text_field_box,
    toggle_switch,
};
use crate::local::{Local, MenuKind};
use crate::menu::under;
use crate::model::UiAction;
use crate::text_input::TextFieldId;
use crate::theme::{AccentColor, BackdropMode, ThemeFlavor, parse_hex_rgb, with_alpha};
use gpui::{
    Anchor, AnyElement, CursorStyle, Div, InteractiveElement, IntoElement, ParentElement, Role, SharedString,
    StatefulInteractiveElement, Styled, div, px,
};

const SWATCH: f32 = 30.0;
/// Room for `#RRGGBB` and the field's edges.
const HEX: f32 = 98.0;

pub(crate) fn render_settings(cx: &PageCx) -> Div {
    let groups = [appearance(cx), general(cx), updates(cx), files_and_tools(cx), help(cx)];
    div().w_full().min_w_0().flex().flex_col().gap(px(18.0)).children(groups)
}

fn mac(action: MacUiAction) -> UiAction {
    UiAction::Dialogs(DialogsAction::Mac(action))
}

fn switch(id: &'static str, title: &str, about: &str, on: bool, action: UiAction, cx: &PageCx) -> Div {
    let control = toggle_switch(id, on, true, cx.p, cx.on(action));
    setting_row(title, about, control.into_any_element(), cx.p)
}

fn button(id: &'static str, label: &str, enabled: bool, action: UiAction, cx: &PageCx) -> AnyElement {
    clickable_btn(id, label, BtnKind::Secondary, enabled, cx.p, cx.on(action)).into_any_element()
}

/// One choice of `all`, `now` the chosen one.
fn choice<T: Copy + PartialEq>(
    id: &str,
    title: &str,
    all: &[(T, &str)],
    now: T,
    action: impl Fn(T) -> UiAction,
    cx: &PageCx,
) -> Div {
    let labels: Vec<&str> = all.iter().map(|(_, label)| *label).collect();
    let chosen = all.iter().position(|(value, _)| *value == now);
    let control = segmented(id, &labels, chosen, true, cx.p, |n| cx.on(action(all[n].0)));
    setting_row(title, "", control.into_any_element(), cx.p)
}

fn appearance(cx: &PageCx) -> Section {
    let (p, model) = (cx.p, cx.model);
    let themes = [ThemeFlavor::System, ThemeFlavor::Light, ThemeFlavor::Dark, ThemeFlavor::Custom];
    let themes = themes.map(|theme| (theme, theme.label()));
    let accents = [AccentColor::Blue, AccentColor::Mauve, AccentColor::Lavender];
    let accents = accents.map(|accent| (accent, accent.label()));
    let backdrops = [BackdropMode::FrostedGlass, BackdropMode::Subtle, BackdropMode::Solid];
    let backdrops = backdrops.map(|backdrop| (backdrop, backdrop.label()));

    let mut rows = section("Appearance", p).child(choice(
        "st-theme",
        "Theme",
        &themes,
        model.theme,
        UiAction::SetTheme,
        cx,
    ));
    if model.theme == ThemeFlavor::Custom {
        rows = rows.children(custom_colors(cx));
    } else {
        rows = rows.child(choice("st-accent", "Accent", &accents, model.accent, UiAction::SetAccent, cx));
    }
    rows.child(choice("st-backdrop", "Backdrop", &backdrops, model.backdrop, UiAction::SetBackdrop, cx))
        .children(model.host.backdrop_note.as_ref().map(|note| row_note(note, p)))
        .child(switch(
            "st-bar",
            "Machine Bar",
            "Shows your machines along the bottom of each machine's page. When it is off, switch from the \
             title bar.",
            model.machine_bar,
            UiAction::ToggleMachineBar,
            cx,
        ))
}

/// The custom theme's rows: a start to change, and its four colours.
fn custom_colors(cx: &PageCx) -> Vec<Div> {
    let colors = &cx.model.custom_theme;
    let preset = |id: &str| UiAction::ApplyCustomThemePreset(id.to_owned());
    let start = div()
        .flex()
        .gap(px(6.0))
        .child(button("st-start-dark", "Dark", true, preset("dark"), cx))
        .child(button("st-start-light", "Light", true, preset("light"), cx));
    let words = if colors.hard_to_read() { "Hard to read on this background." } else { "" };
    vec![
        setting_row("Start From", "Fills in the four colors below.", start.into_any_element(), cx.p),
        color("Background", "", TextFieldId::CustomBgColor, &colors.bg, cx),
        color("Cards", "", TextFieldId::CustomSurfaceColor, &colors.surface, cx),
        color("Text", words, TextFieldId::CustomTextColor, &colors.text, cx),
        color("Accent", "Main buttons and highlights.", TextFieldId::CustomAccentColor, &colors.accent, cx),
    ]
}

/// A colour's row: its swatch, which opens the picker, and its field.
fn color(title: &str, about: &str, field: TextFieldId, hex: &str, cx: &PageCx) -> Div {
    let p = cx.p;
    let rgb = parse_hex_rgb(hex);
    let id = title.to_lowercase();
    let open = cx.picker.filter(|picker| picker.field == field && cx.menu == Some(MenuKind::Color));
    let change = if open.is_some() {
        Local::CloseMenu
    } else {
        Local::Picker(Picker::new(field, rgb.unwrap_or(0x808080)))
    };
    let swatch = div()
        .id(SharedString::from(format!("st-swatch-{id}")))
        .role(Role::Button)
        .aria_label(format!("Choose {id} color"))
        .size(px(SWATCH))
        .flex_shrink_0()
        .rounded_full()
        .bg(rgb.map_or(p.surface0, |rgb| with_alpha(rgb, 1.0)))
        .border_1()
        .border_color(p.border_strong)
        .cursor(CursorStyle::PointingHand)
        .on_click(cx.go(change));
    let swatch = under(swatch, SWATCH, Anchor::TopRight, open.map(|picker| render_picker(picker, cx)));
    let on_focus = cx.on_focus.clone();
    let field = text_field_box(
        format!("st-hex-{id}"),
        field,
        hex,
        "#RRGGBB",
        cx.focus,
        p,
        move |field, window, app| on_focus(field, window, app),
    )
    .w(px(HEX))
    .h(px(SWATCH))
    .text_size(px(13.0))
    .when(rgb.is_none(), |d| d.border_color(p.red));
    let control = div().flex().items_center().gap(px(10.0)).child(swatch).child(field);
    setting_row(title, about, control.into_any_element(), p)
}

fn general(cx: &PageCx) -> Section {
    let (model, areas) = (cx.model, &cx.model.areas.dialogs);
    section("General", cx.p)
        .child(switch(
            "st-autostart",
            &model.host.autostart_title,
            &model.host.autostart_note,
            model.settings.autostart,
            UiAction::ToggleAppAutostart,
            cx,
        ))
        .children(areas.preferences.as_ref().map(|prefs| linux_rows(prefs, cx)).into_iter().flatten())
        .children(areas.mac_settings.as_ref().map(|prefs| mac_rows(prefs, cx)).into_iter().flatten())
}

/// The Linux app's own switches.
fn linux_rows(prefs: &PreferencesVm, cx: &PageCx) -> Vec<Div> {
    let on = UiAction::Dialogs;
    vec![
        switch(
            "st-tray",
            "Keep Running in the Tray",
            "Closing the window leaves Guesthouse in the tray.",
            prefs.tray,
            on(DialogsAction::ToggleTray),
            cx,
        ),
        switch(
            "st-notify",
            "Notifications",
            "When a machine starts, is installed or stops by itself while the window isn't in front, and when \
             there is a new version.",
            prefs.notifications,
            on(DialogsAction::ToggleNotifications),
            cx,
        ),
        // The screen's key to capture the mouse is `app_core::screen::keys::CAPTURE_KEYS`.
        switch(
            "st-guest-keys",
            "Send Shortcuts to the Machine",
            "Such as Alt+Tab and Super, while its screen has the keyboard. Turn it off for a window manager \
             run by its shortcuts, such as Hyprland or Sway. Typing still goes to the machine, and \
             Ctrl+Alt+M hands it the shortcuts with the mouse until it's pressed again.",
            prefs.shortcuts_to_guest,
            on(DialogsAction::ToggleShortcutsToGuest),
            cx,
        ),
    ]
}

/// The Mac app's own.
fn mac_rows(prefs: &MacSettingsVm, cx: &PageCx) -> Vec<Div> {
    let quits = [(0, "Ask"), (1, "Keep Running"), (2, "Shut Down")];
    let quit =
        segmented("st-quit", &quits.map(|(_, label)| label), Some(prefs.quit_behavior), true, cx.p, |n| {
            cx.on(mac(MacUiAction::SetQuitBehavior(quits[n].0)))
        });
    vec![
        switch(
            "st-menubar",
            "Menu Bar Item",
            "Shows a Guesthouse icon in the menu bar while machines run.",
            prefs.menu_bar_item,
            mac(MacUiAction::ToggleMenuBarItem),
            cx,
        ),
        switch(
            "st-notify",
            "Notifications",
            "When a machine starts, installs or stops in the background.",
            prefs.notifications,
            mac(MacUiAction::ToggleNotifications),
            cx,
        ),
        switch(
            "st-shortcuts",
            "Send Shortcuts to the Machine",
            "Turned off, Command shortcuts stay on this Mac unless a game has the pointer.",
            prefs.shortcuts_to_guest,
            mac(MacUiAction::ToggleShortcutsToGuest),
            cx,
        ),
        setting_row(
            "When Quitting Guesthouse",
            "For running machines set to Default in Advanced.",
            quit.into_any_element(),
            cx.p,
        ),
    ]
}

fn updates(cx: &PageCx) -> Section {
    let (p, st) = (cx.p, &cx.model.settings);
    let (label, action, kind) = match st.update_action.as_deref() {
        Some("download") => ("Download Update", UiAction::DownloadUpdate, BtnKind::Primary),
        Some("apply") => ("Install and Restart", UiAction::ApplyUpdate, BtnKind::Primary),
        _ => ("Check Now", UiAction::LookForUpdate, BtnKind::Secondary),
    };
    let mut controls = div().flex().flex_wrap().justify_end().gap(px(6.0));
    if st.release_notes_version.is_some() {
        controls = controls.child(button("st-notes", "Release Notes", true, UiAction::OpenReleaseNotes, cx));
    }
    if st.can_later_update {
        controls = controls.child(button("st-later", "Later", true, UiAction::LaterUpdate, cx));
    }
    if st.can_cancel_update {
        controls = controls.child(button("st-cancel", "Cancel", true, UiAction::CancelUpdate, cx));
    }
    let controls = controls.child(clickable_btn("st-update", label, kind, !st.update_busy, p, cx.on(action)));

    let mut rows = section("Updates", p).child(setting_row(
        "Guesthouse",
        &st.update_status,
        controls.into_any_element(),
        p,
    ));
    if st.installed {
        let about = if st.look_env_disabled {
            "Turned off by GUESTHOUSE_UPDATE_CHECK=0."
        } else {
            "On startup and once a day while open."
        };
        let auto = toggle_switch(
            "st-auto-update",
            st.look_by_itself,
            !st.look_env_disabled,
            p,
            cx.on(UiAction::ToggleAutoUpdate),
        );
        let labels: Vec<&str> = st.when_out_options.iter().map(|(_, label)| label.as_str()).collect();
        let chosen = st.when_out_options.iter().position(|(id, _)| *id == st.when_out);
        let when = segmented("st-when", &labels, chosen, true, p, |n| {
            cx.on(UiAction::SetWhenOut(st.when_out_options[n].0.clone()))
        });
        rows = rows.child(setting_row("Check Automatically", about, auto.into_any_element(), p));
        // The Mac app has one way only to update.
        if !st.when_out_options.is_empty() {
            rows = rows.child(setting_row(
                "When an Update Is Out",
                "Running machines are never stopped without asking.",
                when.into_any_element(),
                p,
            ));
        }
    }
    rows.children(cx.model.areas.dialogs.mac_settings.as_ref().map(|prefs| {
        switch(
            "st-nightly",
            "Nightly Builds",
            "Made from the newest source each night.",
            prefs.nightly_updates,
            mac(MacUiAction::ToggleNightlyUpdates),
            cx,
        )
    }))
}

fn files_and_tools(cx: &PageCx) -> Section {
    let (p, model) = (cx.p, cx.model);
    let mut rows = section("Files and Tools", p);
    if let Some(prefs) = &model.areas.dialogs.mac_settings {
        let known = !prefs.machines_folder.is_empty();
        let show = button("st-folder", "Show in Finder", known, mac(MacUiAction::ShowMachinesInFinder), cx);
        rows = rows.child(setting_row("Machines Folder", &prefs.machines_folder, show, p));
        if let Some(path) = &prefs.guesthouse_vm_path {
            let copy = button("st-cli", "Copy PATH Command", true, mac(MacUiAction::CopyCliPath), cx);
            rows = rows.child(setting_row("Command-Line Tool", path, copy, p));
        }
    }
    let config = &model.settings.mcp_config_json;
    let copy = button("st-mcp", "Copy Config", !config.is_empty(), UiAction::CopyText(config.clone()), cx);
    rows.child(setting_row(&model.host.mcp_settings_title, &model.host.mcp_settings_note, copy, p))
}

fn help(cx: &PageCx) -> Section {
    let (p, model) = (cx.p, cx.model);
    let controls = div()
        .flex()
        .gap(px(6.0))
        .child(button("st-licenses", "Licenses", true, UiAction::OpenLicences, cx))
        .child(button("st-report", "Send Report…", true, UiAction::OpenReport, cx));
    let mut about = model.settings.app_version.clone();
    if let Some(prefs) = &model.areas.dialogs.mac_settings {
        about = format!("{about} · VMM: {} · Agent: {}", prefs.vmm_status, prefs.agent_route);
    }
    section("Help", p).child(setting_row("About Guesthouse", &about, controls.into_any_element(), p))
}
