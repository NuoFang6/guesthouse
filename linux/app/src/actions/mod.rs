//! What the window's actions do. The shell's own (the library, the window, the app's settings, the
//! palette, questions) are answered here; each area's go to its own file, `actions/AREA.rs`, with its
//! text fields, the paths it asked for, and its jobs' answers. Every area is registered once in each
//! list below, so adding to an area touches only its own files: `linux/app/README.md`.

pub mod devices;
pub mod dialogs;
pub mod display;
pub mod network;
pub mod new_machine;
pub mod storage;

use crate::app::{App, Message};
use crate::shell;
use guesthouse_ui::{CustomThemeColors, FileFilter, PathKind, PathRequest, TextFieldId, UiAction};
use std::path::PathBuf;

/// What each area keeps between messages, in `App::areas`.
#[derive(Default)]
#[allow(dead_code, reason = "each area's registration, there before the area uses it (README.md)")]
pub struct AreaState {
    pub display: display::DisplayState,
    pub storage: storage::StorageState,
    pub network: network::NetworkState,
    pub devices: devices::DevicesState,
    pub new_machine: new_machine::NewMachineState,
    pub dialogs: dialogs::DialogsState,
    /// The chooser open now, and the area it answers.
    pub path: Option<(PathRequest, PathFor)>,
    path_ids: u64,
}

/// Which area asked for a chooser, with what for, in its own words.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code, reason = "each area's registration, there before the area uses it (README.md)")]
pub enum PathFor {
    Display(display::PathFor),
    Storage(storage::PathFor),
    Network(network::PathFor),
    Devices(devices::PathFor),
    NewMachine(new_machine::PathFor),
    Dialogs(dialogs::PathFor),
}

impl App {
    /// Opens the desktop's chooser; what is chosen goes to the area `asker` names.
    #[allow(dead_code, reason = "each area's registration, there before the area uses it (README.md)")]
    pub fn choose_paths(&mut self, kind: PathKind, asker: PathFor) {
        self.areas.path_ids += 1;
        self.areas.path = Some((PathRequest::new(self.areas.path_ids, kind), asker));
    }

    /// As `choose_paths`, with the chooser's title and the kind of file it offers first, as the GTK
    /// app's choosers had them.
    pub fn choose_paths_as(
        &mut self,
        kind: PathKind,
        title: &str,
        filter: Option<FileFilter>,
        asker: PathFor,
    ) {
        self.areas.path_ids += 1;
        let request = PathRequest {
            title: Some(title.to_owned()),
            filters: filter.into_iter().collect(),
            ..PathRequest::new(self.areas.path_ids, kind)
        };
        self.areas.path = Some((request, asker));
    }
}

/// Answers an action from the window.
pub fn act(app: &mut App, action: UiAction) {
    match action {
        // The window does these itself.
        UiAction::MinimizeWindow | UiAction::MaximizeOrRestoreWindow => {}
        // The window closes itself; what that means is `WindowClosed`'s.
        UiAction::CloseWindow => {}
        UiAction::ToggleMachineBar => {
            app.more_menu_open = false;
            app.toggle_machine_bar();
        }
        UiAction::SelectMachine(id) => {
            app.more_menu_open = false;
            app.show_machine();
            if app.entry(&id).is_some() {
                app.selected = Some(id);
                crate::view_model::keep_to_offered_tabs(app);
            }
        }
        UiAction::SelectTab(tab) => {
            app.more_menu_open = false;
            app.show_machine();
            app.tab = tab;
        }
        UiAction::ShowAllMachines(on) => {
            app.more_menu_open = false;
            app.show_all_machines(on);
        }
        // All Machines has these for every machine, not only the one chosen.
        UiAction::StartMachine(id) => app.start_machine(&id),
        UiAction::StopMachine(id) => app.stop_machine(&id),
        UiAction::OpenScreen(id) => app.open_screen(&id),
        UiAction::ActivationToken(token) => app.activation_token = Some(token),
        UiAction::ToggleMoreMenu => app.more_menu_open = !app.more_menu_open,
        UiAction::CloseMoreMenu => app.more_menu_open = false,
        UiAction::OpenNewMachine => new_machine::open(app),
        // A page, which a sheet over it would hide.
        UiAction::OpenSettings => {
            app.more_menu_open = false;
            app.settings_open |= !dialogs::sheet_open(app);
        }
        UiAction::OpenReport => dialogs::open_report(app),
        UiAction::AskDeleteMachine(_) => devices::ask_remove(app),
        // A question lies over the palette too, so it is answered first.
        UiAction::OpenPalette if app.question.is_some() => app.more_menu_open = false,
        UiAction::OpenPalette => {
            app.more_menu_open = false;
            app.palette = Some(Default::default());
        }
        UiAction::PaletteMove(by) => app.palette_move(by),
        UiAction::PaletteRunSelected => app.palette_run_selected(),
        UiAction::PaletteRunKey(key) => app.palette_run(&key),
        UiAction::CloseModal => close_modal(app),
        UiAction::ConfirmDialog => app.answered(true),
        UiAction::CancelDialog => app.answered(false),
        UiAction::DismissToast => app.toast = None,
        UiAction::DismissNews => app.news = None,
        // The window has put it on the clipboard (Linux); nothing more to do.
        UiAction::CopyText(_) => app.toast("Copied."),
        UiAction::ShowSignIn => app.show_sign_in(),
        UiAction::SetTheme(theme) => app.prefer(|look| look.theme = theme),
        UiAction::SetAccent(accent) => app.prefer(|look| look.accent = accent),
        UiAction::SetBackdrop(backdrop) => app.prefer(|look| look.backdrop = backdrop),
        UiAction::ApplyCustomThemePreset(id) => {
            let colors = if id == "light" {
                CustomThemeColors::light_preset()
            } else {
                CustomThemeColors::dark_preset()
            };
            app.recolor(|custom| *custom = colors);
        }
        UiAction::ToggleAppAutostart => {
            let wanted = !app.starts_at_login;
            match shell::login::set_starts_at_login(&app.context.paths, wanted) {
                Ok(()) => app.starts_at_login = wanted,
                Err(error) => app.problem(format!("Could not change what starts at login: {error}")),
            }
        }
        UiAction::LookForUpdate => app.check_for_updates(true),
        UiAction::ApplyUpdate | UiAction::DownloadUpdate => app.ask_to_update(),
        UiAction::OpenReleaseNotes => {
            if let Some(version) = app.updates.newer.clone() {
                open(app, &format!("https://github.com/ruxnlabs/guesthouse/releases/tag/v{version}"));
            }
        }
        UiAction::OpenLicences => {
            open(app, "https://github.com/ruxnlabs/guesthouse/blob/main/THIRD-PARTY.md")
        }
        UiAction::TextChanged { field, value } => typed(app, field, value),
        UiAction::PathsChosen { id, paths } => chosen(app, id, paths),
        UiAction::PathsFailed { id, why } => {
            if app.areas.path.as_ref().is_some_and(|(request, _)| request.id == id) {
                app.areas.path = None;
                app.problem(why);
            }
        }
        // Each area's own.
        UiAction::Display(action) => display::act(app, action),
        UiAction::Storage(action) => storage::act(app, action),
        UiAction::Network(action) => network::act(app, action),
        UiAction::Devices(action) => devices::act(app, action),
        UiAction::NewMachine(action) => new_machine::act(app, action),
        UiAction::Dialogs(action) => dialogs::act(app, action),
        // The Windows app's own pages, which this app doesn't list: the Windows tabs (Sharing,
        // Hardware, its Network and Storage), its console, service, New Machine and report.
        _ => {}
    }
}

/// Closes the one thing on top, in the order the window draws them, and what is under it stays: a
/// question, the palette, New Machine, the Dialogs area's sheet, and Settings, which is a page. New
/// Machine closes its topmost part by itself, and stays while it makes a machine.
fn close_modal(app: &mut App) {
    app.more_menu_open = false;
    if app.question.take().is_some() || app.palette.take().is_some() {
        return;
    }
    if app.areas.new_machine.is_open() {
        new_machine::close(app);
    } else if app.areas.dialogs.open.is_some() {
        dialogs::close(app);
    } else {
        app.leave_settings();
    }
}

fn open(app: &mut App, what: &str) {
    if let Err(error) = shell::open_in_desktop(what) {
        app.problem(format!("{what} could not be opened: {error}"));
    }
}

fn typed(app: &mut App, field: TextFieldId, value: String) {
    match field {
        TextFieldId::PaletteSearch => {
            if let Some(palette) = app.palette.as_mut() {
                palette.query = value;
                palette.at = 0;
            }
        }
        TextFieldId::CustomBgColor => app.recolor(|custom| custom.bg = value),
        TextFieldId::CustomSurfaceColor => app.recolor(|custom| custom.surface = value),
        TextFieldId::CustomTextColor => app.recolor(|custom| custom.text = value),
        TextFieldId::CustomAccentColor => app.recolor(|custom| custom.accent = value),
        TextFieldId::Display(field) => display::typed(app, field, value),
        TextFieldId::Storage(field) => storage::typed(app, field, value),
        TextFieldId::Network(field) => network::typed(app, field, value),
        TextFieldId::Devices(field) => devices::typed(app, field, value),
        TextFieldId::NewMachine(field) => new_machine::typed(app, field, value),
        TextFieldId::Dialogs(field) => dialogs::typed(app, field, value),
        _ => {}
    }
}

/// A chooser closed: what was chosen goes to the area that asked. Nothing if it was cancelled.
fn chosen(app: &mut App, id: u64, paths: Vec<PathBuf>) {
    let Some((request, asker)) = app.areas.path.take() else { return };
    if request.id != id {
        app.areas.path = Some((request, asker));
        return;
    }
    match asker {
        PathFor::Display(what) => display::chosen(app, what, paths),
        PathFor::Storage(what) => storage::chosen(app, what, paths),
        PathFor::Network(what) => network::chosen(app, what, paths),
        PathFor::Devices(what) => devices::chosen(app, what, paths),
        PathFor::NewMachine(what) => new_machine::chosen(app, what, paths),
        PathFor::Dialogs(what) => dialogs::chosen(app, what, paths),
    }
}

/// An area's job answered.
pub fn took(app: &mut App, message: Message) {
    match message {
        Message::Display(msg) => display::took(app, msg),
        Message::Storage(msg) => storage::took(app, msg),
        Message::Network(msg) => network::took(app, msg),
        Message::Devices(msg) => devices::took(app, msg),
        Message::NewMachine(msg) => new_machine::took(app, msg),
        Message::Dialogs(msg) => dialogs::took(app, msg),
        _ => {}
    }
}

impl App {
    /// Overview's Show: the account's name and password, read from its file now.
    fn show_sign_in(&mut self) {
        let shown = self.current().map(|entry| entry.machine.id.clone());
        if shown.as_deref().and_then(|id| self.sign_in(id)).is_some() {
            self.sign_in_shown = shown;
        } else {
            self.toast("This machine has no account that Guesthouse made.");
        }
    }
}
