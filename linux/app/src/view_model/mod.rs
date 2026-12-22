//! The `AppModel` the window draws, built from the app's state after each batch of messages. Nothing
//! here reads a file or waits: what it shows was read by a job. Each area fills its own part
//! (`view_model/AREA.rs`), registered once in the lists below.

pub mod devices;
pub mod dialogs;
pub mod display;
mod library;
mod memory;
mod modals;
pub mod network;
pub mod new_machine;
mod specs;
pub mod storage;
mod taking;

use crate::app::App;
use guesthouse_app_core::updates::VERSION;
use guesthouse_ui::{AppModel, HostText, ServiceView, TabId, ToastVm};

/// The tabs of a machine's page on Linux, in their order: the placement table's
/// (`shared/ui/src/areas/placement.rs`). A machine is offered those it has cards on.
pub fn tabs() -> Vec<TabId> {
    guesthouse_ui::areas::placement::tabs()
}

/// Shows Overview where the tab that was open isn't offered for the machine now shown.
pub fn keep_to_offered_tabs(app: &mut App) {
    if !build(app).tabs().contains(&app.tab) {
        app.tab = TabId::Overview;
    }
}

pub fn build(app: &App) -> AppModel {
    let mut machines: Vec<_> = app.machines.iter().map(|entry| library::machine_vm(app, entry)).collect();
    // Each machine area fills its part of each machine.
    for (vm, entry) in machines.iter_mut().zip(&app.machines) {
        display::fill(app, entry, &mut vm.areas.display);
        storage::fill(app, entry, &mut vm.areas.storage);
        network::fill(app, entry, &mut vm.areas.network);
        devices::fill(app, entry, &mut vm.areas.devices);
    }
    let mut model = AppModel {
        title_version: format!("v{VERSION}"),
        machine_bar: app.machine_bar,
        all_machines: app.all_machines,
        active_tab: app.tab,
        selected_machine: app.current().map(|entry| entry.machine.id.clone()),
        service: if app.loaded { ServiceView::Ready } else { ServiceView::Connecting },
        machines,
        news: app.news.clone(),
        news_button: crate::app::updates::offer_button(app),
        news_busy: app.updates.updating,
        more_menu_open: app.more_menu_open,
        page_to_end: app.page_to_end,
        theme: app.look.theme,
        accent: app.look.accent,
        backdrop: app.look.backdrop,
        custom_theme: app.look.custom.clone(),
        toast: app.toast.as_ref().map(|toast| ToastVm { message: toast.text.clone(), is_error: toast.bad }),
        palette: modals::palette(app),
        settings: modals::settings(app),
        dialog: modals::dialog(app),
        should_close: app.window.closing,
        attention: app.window.attention,
        attention_token: app.window.attention_token.clone(),
        host: HostText::linux(),
        tabs: Some(tabs()),
        path_request: app.areas.path.as_ref().map(|(request, _)| request.clone()),
        areas_only: true,
        ..AppModel::default()
    };
    // A tab the areas give the machine shown no card on isn't offered for it.
    model.tabs =
        Some(model.current_machine().map(guesthouse_ui::areas::placement::tabs_for).unwrap_or_else(tabs));
    // Each app area fills its part of the model.
    new_machine::fill(app, &mut model.areas.new_machine);
    dialogs::fill(app, &mut model.areas.dialogs);
    model
}
