//! The made-up model the preview shows. States, by `GUESTHOUSE_APP_PREVIEW`:
//!
//! - `running` (also the default): a running Windows machine's page.
//! - `home`: a machine that is off. `linux`: a running Linux machine. `paused`, `stopping`,
//!   `tight` (off, with too little memory left for it), `long` (a name that doesn't fit).
//! - `installing`: a machine being set up. `empty`: no machines yet. `notices`: two lines over a
//!   machine's page, one of them too long for it.
//! - `away`: the service not answering. `connecting`: not yet. `owner`: a machine that needs an owner.
//! - `new`: New Machine. `new-linux`: New Machine on a Linux system.
//! - `settings`: the app's settings. `report`: the problem report.
//! - `palette`: the command palette. `delete`: the question before a machine is deleted.
//! - `more`: the app's menu. `toast`: a message at the bottom. `news`: a newer release's banner.
//! - `staged`: changes not saved yet (the Windows app's Hardware).
//! - `choose-folder`: the host asks for a folder; the desktop's chooser opens over the window.
//!
//! - `all`: All Machines.
//!
//! The areas' files list more states of theirs: `devices.rs`, `dialogs.rs`, `display.rs`,
//! `network.rs`, `new_machine.rs`, `storage.rs` and `windows.rs`.
//!
//! `GUESTHOUSE_APP_HOST` is whose app it is, `mac`, `linux` or `windows`: its words, its tabs and what
//! its areas show. Left out, it is this computer's. `GUESTHOUSE_APP_MACHINES` is `one`, `several` or
//! `many`, and `GUESTHOUSE_APP_BAR` `off` hides the machine bar. `GUESTHOUSE_APP_THEME` is `light`,
//! `dark`, or `custom` or `custom-light`, a theme of the user's own made from the dark one or the light
//! one, with `GUESTHOUSE_APP_ACCENT`, such as `#ff6a00`, as its accent.

mod devices;
mod dialogs;
mod display;
mod host;
mod machines;
mod network;
mod new_machine;
mod sheets;
mod storage;
mod windows;

use guesthouse_ui::{
    AppModel, BackdropMode, CustomThemeColors, DialogKind, DialogVm, MachineStatus, PathKind, PathRequest,
    ServiceView, TabId, ThemeFlavor, ToastVm, model::OverviewBannerVm,
};
use machines::{linux, windows_machine};

/// The model the variables name.
pub fn model_from_env() -> AppModel {
    let read = |name: &str| std::env::var(format!("GUESTHOUSE_APP_{name}")).unwrap_or_default();
    let state = read("PREVIEW");
    let machines = machines::library(&read("MACHINES"));
    let mut model = AppModel {
        title_version: "0.22.0".to_owned(),
        machine_bar: read("BAR") != "off",
        service: ServiceView::Ready,
        selected_machine: machines.first().map(|m| m.key().to_owned()),
        machines,
        settings: sheets::settings(),
        theme: match read("THEME").as_str() {
            "light" => ThemeFlavor::Light,
            "dark" => ThemeFlavor::Dark,
            "custom" | "custom-light" => ThemeFlavor::Custom,
            _ => ThemeFlavor::System,
        },
        custom_theme: custom_theme(read("THEME") == "custom-light", read("ACCENT")),
        backdrop: match read("BACKDROP").as_str() {
            "subtle" => BackdropMode::Subtle,
            "solid" => BackdropMode::Solid,
            _ => BackdropMode::FrostedGlass,
        },
        active_tab: match read("SECTION").as_str() {
            "Sharing" | "Remote View" => TabId::Sharing,
            "Hardware" => TabId::Hardware,
            "Network" => TabId::Network,
            "Storage" => TabId::Storage,
            "Display" => TabId::Display,
            "Devices" => TabId::Devices,
            "Apps" => TabId::Apps,
            "Plugins" => TabId::Plugins,
            "Advanced" => TabId::Advanced,
            _ => TabId::Overview,
        },
        ..AppModel::default()
    };
    stage(&mut model, &state);
    let host = read("HOST");
    host::dress(&mut model, if host.is_empty() { std::env::consts::OS } else { &host });
    dialogs::stage(&mut model, &state);
    new_machine::stage(&mut model, &state);
    model
}

fn custom_theme(light: bool, accent: String) -> CustomThemeColors {
    let mut colors = if light { CustomThemeColors::light_preset() } else { CustomThemeColors::dark_preset() };
    if !accent.is_empty() {
        colors.accent = accent;
    }
    colors
}

/// Puts `m` first and shows it.
fn show(model: &mut AppModel, m: guesthouse_ui::MachineVm) {
    model.selected_machine = Some(m.key().to_owned());
    model.machines.insert(0, m);
}

fn stage(model: &mut AppModel, state: &str) {
    match state {
        "home" => {
            let off = model.machines.iter().find(|m| m.status == MachineStatus::Off);
            model.selected_machine = off.map(|m| m.key().to_owned());
        }
        "linux" => show(model, linux("Fedora", MachineStatus::Running)),
        "paused" => show(model, windows_machine("Studio", MachineStatus::Paused)),
        "stopping" => show(model, windows_machine("Studio", MachineStatus::Stopping)),
        "long" => {
            show(model, windows_machine("The machine for the tax papers of 2026", MachineStatus::Running))
        }
        "tight" => {
            let mut m = windows_machine("Studio", MachineStatus::Off);
            if let Some(memory) = &mut m.memory {
                memory.others = 26 << 10;
            }
            show(model, m);
        }
        "installing" => {
            let mut m = windows_machine(
                "Studio",
                MachineStatus::Installing { percent: Some(41), label: String::new() },
            );
            m.install_step = Some("Windows setup: copying files (41%)".to_owned());
            m.install_detail = Some("Its first boot sets it up without the card.".to_owned());
            m.can_cancel_install = true;
            m.can_screen = true;
            show(model, m);
        }
        "notices" => {
            let notice = |title: &str, detail: &str, button: &str| OverviewBannerVm {
                title: title.to_owned(),
                detail: detail.to_owned(),
                action_label: button.to_owned(),
                is_error: button.is_empty(),
                ..OverviewBannerVm::default()
            };
            let mut m = windows_machine("Studio", MachineStatus::Running);
            m.overview_banners = vec![
                notice(
                    "Windows was updated",
                    "Guesthouse Tools in it are older than this app's.",
                    "Update Tools",
                ),
                notice(
                    "The guest refused its new token",
                    "It keeps the old one until Guesthouse Tools are installed again in it, and until then \
                     what asks for the new one is turned away. Its screen and its network work as before.",
                    "",
                ),
            ];
            show(model, m);
        }
        "empty" => {
            model.machines.clear();
            model.selected_machine = None;
        }
        "connecting" => model.service = ServiceView::Connecting,
        "away" => {
            model.service = ServiceView::ServiceAway {
                reason: "The Guesthouse service isn't answering.".to_owned(),
                retry_label: "Try Again".to_owned(),
            };
        }
        "owner" => {
            model.service = ServiceView::NeedsOwner {
                note: "Machines need an owner on this computer before they can start.".to_owned(),
                action_label: "Set Up".to_owned(),
                busy: false,
            };
        }
        "new" | "new-linux" => model.new_machine = sheets::new_machine(state == "new-linux"),
        "all" => model.all_machines = true,
        "settings" => model.settings.open = true,
        "report" => model.report = sheets::report(),
        "palette" => model.palette = sheets::palette(),
        "delete" => {
            model.dialog = Some(DialogVm {
                title: "Delete Test Bench?".to_owned(),
                body: "Its disk and snapshots are removed. This can't be undone.".to_owned(),
                confirm_label: "Delete".to_owned(),
                cancel_label: "Cancel".to_owned(),
                destructive: true,
                confirm_enabled: true,
                kind: DialogKind::DeleteMachine("Test Bench".to_owned()),
            });
        }
        "more" => model.more_menu_open = true,
        "toast" => {
            model.toast =
                Some(ToastVm { message: "Snapshot \"Before update\" taken.".to_owned(), is_error: false });
        }
        "news" => {
            model.news = Some("Guesthouse 0.23.0 is out.".to_owned());
            model.news_button = Some("Update".to_owned());
        }
        "staged" => {
            if let Some(m) = model.machines.first_mut() {
                m.hardware.dirty = true;
            }
        }
        "choose-folder" => {
            model.path_request = Some(PathRequest::new(
                1,
                PathKind::Open { folders: true, multiple: false, accept: Some("Share".to_owned()) },
            ));
        }
        _ => {}
    }
}
