// SPDX-License-Identifier: GPL-2.0-or-later
//! Assembles the complete `AppModel` from `App` state after each event batch.

pub mod devices;
pub mod dialogs;
pub mod display;
pub mod library;
pub mod network;
pub mod new_machine;
pub mod storage;

use std::path::PathBuf;

use guesthouse_mcp_core::config::{bundled_mcp_binary_name, find_bundled_mcp, mcp_config_json};
use guesthouse_ui::model::SettingsVm;
use guesthouse_ui::{AppModel, BackdropMode, HostText, ServiceView, TabId, ThemeFlavor, ToastVm};

use crate::app::App;
use crate::app::palette::{PaletteInput, build_palette};
use crate::shell::prefs::{AppSurface, AppThemeMode};

pub fn tabs(app: &App) -> Vec<TabId> {
    let windows = app.current().is_some_and(|e| e.machine.kind == guesthouse_core::launch::WINDOWS);
    guesthouse_ui::areas::placement::tabs()
        .into_iter()
        .filter(|t| *t != TabId::Plugins && (windows || *t != TabId::Apps))
        .collect()
}

pub fn keep_to_offered_tabs(app: &mut App) {
    if !tabs(app).contains(&app.tab) {
        app.tab = TabId::Overview;
    }
}

pub fn build(app: &App) -> AppModel {
    let mut machines: Vec<_> = app.machines.iter().map(|entry| library::machine_vm(app, entry)).collect();

    for (vm, entry) in machines.iter_mut().zip(&app.machines) {
        display::fill(app, entry, &mut vm.areas.display);
        storage::fill(app, entry, &mut vm.areas.storage);
        network::fill(app, entry, &mut vm.areas.network);
        devices::fill(app, entry, &mut vm.areas.devices);
    }

    let theme = match app.prefs.theme {
        AppThemeMode::System => ThemeFlavor::System,
        AppThemeMode::Light => ThemeFlavor::Light,
        AppThemeMode::Dark => ThemeFlavor::Dark,
        AppThemeMode::Custom => ThemeFlavor::Custom,
    };
    let backdrop = match app.prefs.surface {
        AppSurface::Frosted => BackdropMode::FrostedGlass,
        AppSurface::Subtle => BackdropMode::Subtle,
        AppSurface::Solid => BackdropMode::Solid,
    };

    let active = app.current().and_then(|current| machines.iter().find(|m| m.id == current.machine.id));
    let palette = build_palette(PaletteInput {
        query: &app.palette_query,
        open: app.palette_open,
        selected: app.palette_selected,
        machines: &machines,
        active_machine: active,
    });

    let bundle = app.shell.bundle_info();
    let mcp = find_bundled_mcp(None).unwrap_or_else(|| PathBuf::from(bundled_mcp_binary_name()));
    let service = if app.agent_needs_approval {
        ServiceView::NeedsOwner {
            note: "Allow Guesthouse in System Settings → Login Items so it can start machines.".into(),
            action_label: "Open Login Items".into(),
            busy: false,
        }
    } else if app.agent_connected {
        ServiceView::Ready
    } else if let Some(err) = &app.agent_error {
        ServiceView::ServiceAway { reason: err.clone(), retry_label: "Reconnect".into() }
    } else {
        ServiceView::Connecting
    };

    let mut model = AppModel {
        title_version: format!("v{}", bundle.version),
        sidebar_open: app.sidebar_open,
        active_tab: app.tab,
        selected_machine: app.current().map(|e| e.machine.id.clone()),
        service,
        machines,
        news: app.updates.news_banner.clone(),
        news_button: app.updates.available.as_ref().map(|_| "Install Update…".into()),
        news_busy: app.updates.downloading,
        more_menu_open: app.more_menu_open,
        page_to_end: app.page_to_end,
        theme,
        accent: app.prefs.accent,
        custom_theme: app.prefs.custom_colors.clone(),
        backdrop,
        toast: app.toast.as_ref().map(|(msg, bad, _)| ToastVm { message: msg.clone(), is_error: *bad }),
        palette,
        settings: SettingsVm {
            open: app.settings_open,
            installed: true,
            autostart: app.at_login,
            look_by_itself: app.prefs.auto_check_updates,
            update_status: app.updates.status_line(&bundle.version),
            update_action: app.updates.available.as_ref().map(|_| "apply".into()),
            update_busy: app.updates.checking || app.updates.downloading,
            release_notes_version: app.updates.available.as_ref().map(|u| u.version.clone()),
            mcp_config_json: mcp_config_json(&mcp),
            app_version: format!("Guesthouse {}", bundle.version),
            ..SettingsVm::default()
        },
        dialog: app.dialog.clone(),
        should_close: app.closing.load(std::sync::atomic::Ordering::Relaxed),
        host: HostText::macos(),
        tabs: Some(tabs(app)),
        path_request: app.path.as_ref().map(|(req, _)| req.clone()),
        areas_only: true,
        ..AppModel::default()
    };
    new_machine::fill(app, &mut model.areas.new_machine);
    dialogs::fill(app, &mut model.areas.dialogs);
    model
}
