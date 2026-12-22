// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Top-level `UiAction` dispatcher routing GPUI intents to `App` and area modules.

pub mod apps;
pub mod devices;
pub mod dialogs;
pub mod display;
pub mod library;
pub mod look;
pub mod network;
pub mod new_machine;
pub mod start;
pub mod storage;
pub mod work;

use guesthouse_core::install::state::Phase as InstallPhase;
use guesthouse_core::protocol::Op;
use guesthouse_ui::areas::devices::DevicesAction;
use guesthouse_ui::areas::storage::StorageAsk;
use guesthouse_ui::{DialogKind, TabId, TextFieldId, UiAction};

use crate::app::App;
use crate::app::palette::{ALL_MACHINES, MACHINE_BAR};
use crate::view_model::dialogs::OpenSheet;
use crate::view_model::library::shows_install_page;

/// The licenses of what comes with Guesthouse.
const LICENSES: &str = "https://github.com/ruxnlabs/guesthouse/blob/main/THIRD-PARTY.md";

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
        UiAction::ToggleMachineBar => look::toggle_machine_bar(app),
        UiAction::SelectMachine(id) => {
            app.more_menu_open = false;
            app.show_page(false);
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
            app.show_page(false);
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
        UiAction::ShowAllMachines(all) => {
            app.more_menu_open = false;
            app.show_page(all);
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
            if app.dialog.is_none() {
                new_machine::open(app);
            }
        }
        UiAction::OpenSettings => {
            app.more_menu_open = false;
            dialogs::open_settings(app);
        }
        UiAction::OpenReport => dialogs::open_report(app),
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
            app.show_page(false);
            // The question is on that page. An install's page stands in for every tab, so there it is
            // asked over the page, and the person stays where they are.
            if !app.current().is_some_and(|entry| shows_install_page(app, entry)) {
                app.tab = TabId::Advanced;
            }
            devices::act(app, DevicesAction::Remove);
        }
        UiAction::ToggleMoreMenu => app.more_menu_open = !app.more_menu_open,
        UiAction::CloseMoreMenu => app.more_menu_open = false,
        // A question lies over the palette too, so it is answered first.
        UiAction::OpenPalette if app.dialog.is_some() => app.more_menu_open = false,
        UiAction::OpenPalette => {
            app.more_menu_open = false;
            app.palette_open = true;
            app.palette_query.clear();
            app.palette_selected = 0;
        }
        UiAction::PaletteMove(delta) => {
            // From the entry the list marks, which stops at its last one.
            let palette = app.build_model().palette;
            let last = palette.entries.len().saturating_sub(1);
            app.palette_selected = palette.selected.saturating_add_signed(delta as isize).min(last);
        }
        UiAction::PaletteRunSelected => {
            // With the palette closed there is no entry, so Enter pressed twice runs one once.
            let palette = app.build_model().palette;
            let marked = palette.entries.into_iter().nth(palette.selected);
            if let Some(marked) = marked.filter(|entry| entry.enabled) {
                app.palette_open = false;
                run_palette_command(app, &marked.key);
            }
        }
        UiAction::PaletteRunKey(key) => {
            app.palette_open = false;
            run_palette_command(app, &key);
        }
        UiAction::CloseModal => {
            app.more_menu_open = false;
            close_top(app);
        }
        UiAction::SetTheme(flavor) => look::set_theme(app, flavor),
        UiAction::SetAccent(accent) => look::set_accent(app, accent),
        UiAction::SetBackdrop(mode) => look::set_backdrop(app, mode),
        UiAction::ApplyCustomThemePreset(preset) => look::start_from(app, &preset),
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
        UiAction::OpenReleaseNotes => {
            // The address comes with the update's own file: nothing but a web page is opened.
            let page = app.updates.available.as_ref().and_then(|offer| offer.notes.clone());
            if let Some(page) = page.filter(|page| page.starts_with("https://")) {
                app.shell.open_url(&page);
            }
        }
        UiAction::OpenLicences => app.shell.open_url(LICENSES),
        UiAction::RetryService => app.agent.reconnect(),
        UiAction::RunAssignOwner => {
            app.shell.open_url("x-apple.systempreferences:com.apple.LoginItems-Settings.extension");
        }
        // What was copied isn't said: it can be a password, or a whole log.
        UiAction::CopyText(_) => app.set_toast("Copied.", false),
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
            TextFieldId::CustomBgColor
            | TextFieldId::CustomSurfaceColor
            | TextFieldId::CustomTextColor
            | TextFieldId::CustomAccentColor => look::set_color(app, field, value),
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
        UiAction::ConfirmDialog => answered(app, true),
        UiAction::CancelDialog => answered(app, false),
        UiAction::DismissToast => app.toast = None,
        UiAction::DismissNews => app.updates.news_banner = None,
        _ => {}
    }
}

/// Whether a sheet or a question is over the page.
fn sheet_open(app: &App) -> bool {
    app.palette_open || app.dialog.is_some() || app.areas.dialogs.open.is_some() || app.areas.new_machine.open
}

/// Takes back what was asked about machine `id` while it was off: its delete, and what Storage asks.
/// A snapshot stays asked, as one that runs can have it taken.
pub(crate) fn drop_questions(app: &mut App, id: &str) {
    let id = app.entry(id).map_or_else(|| id.to_owned(), |entry| entry.machine.id.clone());
    if app.dialog.as_ref().is_some_and(|asked| asked.kind == DialogKind::DeleteMachine(id.clone())) {
        app.dialog = None;
    }
    app.areas.devices.confirm_remove.take_if(|asked| *asked == id);
    app.areas
        .storage
        .asking
        .take_if(|(asked, ask)| *asked == id && !matches!(ask, StorageAsk::TakeSnapshot { .. }));
}

/// `drop_questions` of each machine asked about that is not off any more, or is gone.
pub(crate) fn drop_stale_questions(app: &mut App) {
    let remove = app.areas.devices.confirm_remove.clone();
    let storage = app.areas.storage.asking.as_ref().map(|(id, _)| id.clone());
    for id in remove.into_iter().chain(storage) {
        if !app.machines.iter().any(|entry| entry.machine.id == id && entry.is_off()) {
            drop_questions(app, &id);
        }
    }
}

/// The answer to the question over the page: a machine's delete, or what a start asks first.
fn answered(app: &mut App, yes: bool) {
    let kind = app.dialog.take().map(|dialog| dialog.kind);
    if let Some(DialogKind::DeleteMachine(_)) = kind {
        devices::act(app, DevicesAction::Answer(yes));
    } else {
        start::answered(app, yes);
    }
}

/// Closes the one thing on top, in the order the window draws them, and what is under it stays.
/// Settings is a page, so it goes last. New Machine stays while it makes one, to say how that went.
fn close_top(app: &mut App) {
    if app.dialog.is_some() {
        answered(app, false);
    } else if app.palette_open {
        app.palette_open = false;
    } else if app.areas.new_machine.open {
        if !app.areas.new_machine.creating {
            app.areas.new_machine.close();
        }
    } else if app.areas.dialogs.open.is_some() {
        app.areas.dialogs.open = None;
    } else {
        app.settings_open = false;
    }
}

impl App {
    /// Shows a machine's page because of something other than a click on it: a machine just made, a
    /// second launch, a shortcut. All Machines and Settings, pages too, make way, also when the
    /// machine was the selected one already.
    pub(crate) fn show_machine(&mut self, id: &str) {
        self.selected = Some(id.to_owned());
        self.show_page(false);
    }

    /// Shows `all` the machines, or the selected machine's page. Settings is over both, and closes.
    fn show_page(&mut self, all: bool) {
        self.settings_open = false;
        self.all_machines = all;
    }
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
        "osmose" | "apps" => Some(TabId::Apps),
        _ => None,
    }
}

fn run_palette_command(app: &mut App, id: &str) {
    if let Some(m_id) = id.strip_prefix("machine:") {
        act(app, UiAction::SelectMachine(m_id.to_owned()));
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
            act(app, UiAction::SelectTab(tab));
        }
    } else if id == ALL_MACHINES {
        act(app, UiAction::ShowAllMachines(true));
    } else if id == MACHINE_BAR {
        look::toggle_machine_bar(app);
    } else if id == "cmd:kosm-monitor" {
        if let Some(contents) =
            std::env::current_exe().ok().and_then(|exe| exe.ancestors().nth(2).map(std::path::Path::to_owned))
        {
            let launcher = contents.join("Resources/Kosmodrom/Kosmodrom Monitor.command");
            app.shell.show_in_finder(&launcher.to_string_lossy());
        }
    } else if id == "cmd:new" {
        new_machine::open(app);
    } else if id == "cmd:settings" {
        dialogs::open_settings(app);
    } else if id == "cmd:log" {
        dialogs::open_sheet(app, OpenSheet::Log);
    } else if id == "cmd:about" {
        dialogs::open_sheet(app, OpenSheet::About);
    } else if id == "cmd:shortcuts" {
        dialogs::open_sheet(app, OpenSheet::Shortcuts);
    } else if id == "cmd:report" {
        dialogs::open_report(app);
    }
}
