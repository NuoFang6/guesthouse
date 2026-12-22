// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Top-level `UiAction` dispatcher routing GPUI intents to `App` and area modules.

pub mod apps;
pub mod devices;
pub mod dialogs;
pub mod display;
pub mod library;
pub mod network;
pub mod new_machine;
pub mod start;
pub mod storage;
pub mod work;

use guesthouse_core::install::state::Phase as InstallPhase;
use guesthouse_core::protocol::Op;
use guesthouse_ui::areas::devices::DevicesAction;
use guesthouse_ui::{TabId, TextFieldId, UiAction};

use crate::app::App;
use crate::shell::prefs::{AppSurface, AppThemeMode};

#[derive(Default)]
pub struct AreaState {
    pub apps: apps::State,
    pub display: display::DisplayState,
    pub storage: storage::StorageState,
    pub network: network::NetworkState,
    pub devices: devices::DevicesState,
    pub new_machine: new_machine::NewMachineState,
    pub dialogs: dialogs::DialogsState,
    pub work: work::WorkState,
    pub start: start::StartState,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathFor {
    Dialogs(dialogs::PathFor),
    Storage(storage::PathFor),
    Network(network::PathFor),
    NewMachine(new_machine::PathFor),
}

/// Processes one `UiAction` sent by `shared/ui`.
pub fn act(app: &mut App, action: UiAction) {
    match action {
        UiAction::MinimizeWindow | UiAction::MaximizeOrRestoreWindow => {}
        UiAction::CloseWindow => {
            if !work::hold_close(app) && app.should_allow_close() {
                app.closing.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        }
        UiAction::ToggleSidebar => app.sidebar_open = !app.sidebar_open,
        UiAction::SelectMachine(id) => {
            app.more_menu_open = false;
            if app.entry(&id).is_some() {
                app.selected = Some(id.clone());
                crate::view_model::keep_to_offered_tabs(app);
                if app.tab == TabId::Apps {
                    apps::look(app);
                } else if app.tab == TabId::Display {
                    app.refresh_caches_async();
                }
                storage::refresh_snapshots(app, &id);
                network::refresh_interfaces(app);
            }
        }
        UiAction::SelectTab(TabId::Plugins) => {}
        UiAction::SelectTab(tab) => {
            app.more_menu_open = false;
            app.tab = tab;
            // The ready page of a finished install stands in place of every tab until it is left.
            // Choosing a tab leaves it, as "Show the Machine" does; otherwise the tabs do nothing.
            let ready_page = app.current().is_some_and(|c| {
                c.install.as_ref().is_some_and(|i| i.state == InstallPhase::Done)
                    && !app.seen_installs.contains(&c.machine.id)
            });
            if ready_page {
                dialogs::mark_install_seen(app);
            }
            if let Some(id) = app.current_id() {
                match tab {
                    TabId::Apps => apps::look(app),
                    TabId::Display => app.refresh_caches_async(),
                    TabId::Storage => storage::refresh_snapshots(app, &id),
                    TabId::Network | TabId::Sharing => network::refresh_interfaces(app),
                    _ => {}
                }
            }
        }
        UiAction::StartMachine(id) => {
            let target = (!id.is_empty()).then_some(id).or_else(|| app.current_id());
            if let Some(id) = target {
                app.start_machine(&id);
            }
        }
        UiAction::StopMachine(id) => {
            let target = (!id.is_empty()).then_some(id).or_else(|| app.current_id());
            if let Some(id) = target {
                let stalled = app.entry(&id).is_some_and(|e| {
                    matches!(e.state.as_str(), "unresponsive" | "stopping_stalled" | "stopping")
                });
                if stalled {
                    app.force_off_machine(&id);
                } else {
                    app.shutdown_machine(&id);
                }
            }
        }
        UiAction::OpenScreen(id) => {
            let target = (!id.is_empty()).then_some(id).or_else(|| app.current_id());
            if let Some(id) = target {
                app.open_screen(&id);
            }
        }
        UiAction::OpenNewMachine => {
            app.more_menu_open = false;
            new_machine::open(app);
        }
        UiAction::OpenSettings => {
            app.more_menu_open = false;
            app.settings_open = true;
        }
        UiAction::OpenReport => {
            app.more_menu_open = false;
            app.areas.dialogs.open = Some(crate::view_model::dialogs::OpenSheet::Report);
        }
        UiAction::CancelInstall(id) => {
            app.agent.send(Op::InstallCancel { machine: id });
        }
        UiAction::OpenRemoteDesktop => {
            app.shell.open_url("rdp://full%20address=s:127.0.0.1:3389");
        }
        UiAction::ShowSignIn => {
            if let Some(id) = app.current_id()
                && app.revealed_credentials.remove(&id).is_none()
            {
                let pw = app
                    .entry(&id)
                    .and_then(|entry| entry.install.as_ref())
                    .and_then(|info| library::saved_password(app, info))
                    .unwrap_or_default();
                app.revealed_credentials.insert(id, pw);
            }
        }
        UiAction::AskDeleteMachine(_) => {
            app.tab = TabId::Advanced;
            devices::act(app, DevicesAction::Remove);
        }
        UiAction::ToggleMoreMenu => app.more_menu_open = !app.more_menu_open,
        UiAction::CloseMoreMenu => app.more_menu_open = false,
        UiAction::OpenPalette => {
            app.more_menu_open = false;
            app.palette_open = true;
            app.palette_query.clear();
            app.palette_selected = 0;
        }
        UiAction::PaletteMove(delta) => {
            let cur = app.palette_selected as i32;
            app.palette_selected = (cur + delta).max(0) as usize;
        }
        UiAction::PaletteRunSelected => {
            if let Some(id) = current_palette_key(app) {
                app.palette_open = false;
                run_palette_command(app, &id);
            }
        }
        UiAction::PaletteRunKey(key) => {
            app.palette_open = false;
            run_palette_command(app, &key);
        }
        UiAction::CloseModal => {
            app.palette_open = false;
            app.settings_open = false;
            app.dialog = None;
            if app.areas.start.asked.is_some() {
                start::answered(app, false);
            }
            app.more_menu_open = false;
            app.areas.dialogs.open = None;
            if !app.areas.new_machine.creating {
                app.areas.new_machine.close();
            }
        }
        UiAction::SetTheme(flavor) => {
            use guesthouse_ui::ThemeFlavor;
            app.prefs.theme = match flavor {
                ThemeFlavor::System => AppThemeMode::System,
                ThemeFlavor::Light => AppThemeMode::Light,
                ThemeFlavor::Dark => AppThemeMode::Dark,
                ThemeFlavor::Custom => AppThemeMode::Custom,
            };
            app.prefs.save(&app.support_dir, app.shell.as_ref(), app.custom_support_dir);
        }
        UiAction::SetAccent(accent) => {
            app.prefs.accent = accent;
            app.prefs.save(&app.support_dir, app.shell.as_ref(), app.custom_support_dir);
        }
        UiAction::SetBackdrop(mode) => {
            use guesthouse_ui::BackdropMode;
            app.prefs.surface = match mode {
                BackdropMode::FrostedGlass => AppSurface::Frosted,
                BackdropMode::Subtle => AppSurface::Subtle,
                BackdropMode::Solid => AppSurface::Solid,
            };
            app.prefs.save(&app.support_dir, app.shell.as_ref(), app.custom_support_dir);
        }
        UiAction::ToggleAutoUpdate => {
            app.prefs.auto_check_updates = !app.prefs.auto_check_updates;
            app.prefs.save(&app.support_dir, app.shell.as_ref(), app.custom_support_dir);
        }
        UiAction::LookForUpdate => {
            app.check_driver_releases(true);
            let ver = app.shell.bundle_info().version;
            app.updates.start_check(
                ver,
                app.prefs.skipped_version.clone(),
                app.nightly_updates,
                app.tx.clone(),
            );
        }
        UiAction::ApplyUpdate | UiAction::DownloadUpdate => {
            let bundle = app.shell.bundle_info();
            app.updates.start_install(
                bundle.version,
                app.nightly_updates,
                std::path::PathBuf::from(bundle.bundle_path),
                app.machines_dir(),
                app.tx.clone(),
            );
        }
        UiAction::RetryService => app.agent.reconnect(),
        UiAction::RunAssignOwner => {
            app.shell.open_url("x-apple.systempreferences:com.apple.LoginItems-Settings.extension");
        }
        UiAction::CopyText(text) => app.set_toast(format!("Copied: {text}"), false),
        UiAction::TextChanged { field, value } => match field {
            TextFieldId::PaletteSearch => {
                app.palette_query = value;
                app.palette_selected = 0;
            }
            TextFieldId::Dialogs(df) => dialogs::set_field(app, df, value),
            TextFieldId::Display(df) => display::set_field(app, df, value),
            TextFieldId::Storage(sf) => storage::set_field(app, sf, value),
            TextFieldId::Network(nf) => network::set_field(app, nf, value),
            TextFieldId::Devices(df) => devices::set_field(app, df, value),
            TextFieldId::NewMachine(nf) => new_machine::set_field(app, nf, value),
            TextFieldId::CustomBgColor => {
                app.prefs.custom_colors.bg = value;
                app.prefs.save(&app.support_dir, app.shell.as_ref(), app.custom_support_dir);
            }
            TextFieldId::CustomSurfaceColor => {
                app.prefs.custom_colors.surface = value;
                app.prefs.save(&app.support_dir, app.shell.as_ref(), app.custom_support_dir);
            }
            TextFieldId::CustomTextColor => {
                app.prefs.custom_colors.text = value;
                app.prefs.save(&app.support_dir, app.shell.as_ref(), app.custom_support_dir);
            }
            TextFieldId::CustomAccentColor => {
                app.prefs.custom_colors.accent = value;
                app.prefs.save(&app.support_dir, app.shell.as_ref(), app.custom_support_dir);
            }
            _ => {}
        },
        UiAction::Display(da) => display::act(app, da),
        UiAction::Storage(sa) => storage::act(app, sa),
        UiAction::Network(na) => network::act(app, na),
        UiAction::Devices(da) => devices::act(app, da),
        UiAction::NewMachine(na) => new_machine::act(app, na),
        UiAction::Dialogs(da) => dialogs::act(app, da),
        UiAction::PathsChosen { id, paths } => match app.clear_path_if(id) {
            Some(PathFor::Dialogs(who)) => dialogs::chosen_path(app, who, paths),
            Some(PathFor::Storage(who)) => storage::chosen_path(app, who, paths),
            Some(PathFor::Network(who)) => network::chosen_path(app, who, paths),
            Some(PathFor::NewMachine(who)) => new_machine::chosen_path(app, who, paths),
            None => {}
        },
        UiAction::PathsFailed { id, why } => {
            if app.clear_path_if(id).is_some() {
                app.set_toast(why, true);
            }
        }
        UiAction::ConfirmDialog => start::answered(app, true),
        UiAction::CancelDialog => start::answered(app, false),
        UiAction::DismissToast => app.toast = None,
        UiAction::DismissNews => app.updates.news_banner = None,
        _ => {}
    }
}

fn current_palette_key(app: &App) -> Option<String> {
    let model = app.build_model();
    model.palette.entries.get(model.palette.selected).map(|e| e.key.clone())
}

pub fn tab_from_name(name: &str) -> Option<TabId> {
    match name.to_lowercase().as_str() {
        "overview" => Some(TabId::Overview),
        "hardware" => Some(TabId::Hardware),
        "display" => Some(TabId::Display),
        "storage" => Some(TabId::Storage),
        "network" => Some(TabId::Network),
        "sharing" => Some(TabId::Sharing),
        "advanced" => Some(TabId::Advanced),
        _ => None,
    }
}

fn run_palette_command(app: &mut App, id: &str) {
    if let Some(m_id) = id.strip_prefix("machine:") {
        if app.entry(m_id).is_some() {
            app.selected = Some(m_id.to_string());
        }
    } else if let Some(m_id) = id.strip_prefix("continue:") {
        app.continue_machine(m_id.into());
    } else if let Some(m_id) = id.strip_prefix("screen:") {
        app.open_screen(m_id);
    } else if let Some(m_id) = id.strip_prefix("toggle:") {
        let running = app.entry(m_id).is_some_and(|e| e.is_running());
        if running {
            app.shutdown_machine(m_id);
        } else {
            app.start_machine(m_id);
        }
    } else if let Some(tab_name) = id.strip_prefix("tab:") {
        if let Some(tab) = tab_from_name(tab_name) {
            app.tab = tab;
        }
    } else if id == "cmd:new" {
        new_machine::open(app);
    } else if id == "cmd:settings" {
        app.settings_open = true;
    } else if id == "cmd:kosm-monitor" {
        if let Some(contents) =
            std::env::current_exe().ok().and_then(|exe| exe.ancestors().nth(2).map(std::path::Path::to_owned))
        {
            let launcher = contents.join("Resources/Kosmodrom/Kosmodrom Monitor.command");
            app.shell.show_in_finder(&launcher.to_string_lossy());
        }
    } else if id == "cmd:log" {
        app.areas.dialogs.log_read += 1;
        app.areas.dialogs.open = Some(crate::view_model::dialogs::OpenSheet::Log);
    } else if id == "cmd:about" {
        app.areas.dialogs.open = Some(crate::view_model::dialogs::OpenSheet::About);
    } else if id == "cmd:shortcuts" {
        app.areas.dialogs.open = Some(crate::view_model::dialogs::OpenSheet::Shortcuts);
    } else if id == "cmd:report" {
        app.areas.dialogs.open = Some(crate::view_model::dialogs::OpenSheet::Report);
    }
}
