//! Whose app the preview is: each host's words, its tabs, and what only it shows.

use super::{devices, display, network, new_machine, storage};
use guesthouse_ui::{
    AppModel, ConsoleVm, HostText, TabId, UseRowVm,
    areas::{
        dialogs::{MacSettingsVm, PreferencesVm},
        placement,
    },
};

/// Turns the made-up library into `host`'s: `macos` or `mac`, `linux`, or else the Windows app's.
pub fn dress(model: &mut AppModel, host: &str) {
    match host {
        "mac" | "macos" => mac(model),
        "linux" => linux(model),
        _ => windows(model),
    }
}

fn mac(model: &mut AppModel) {
    areas(model, true);
    // As the Mac app has them: no plugins, and Osmose for a Windows machine only.
    let windows = model.current_machine().is_some_and(|m| m.system_label.contains("Windows"));
    let mut tabs = placement::tabs();
    tabs.retain(|tab| *tab != TabId::Plugins && (windows || *tab != TabId::Apps));
    model.tabs = Some(tabs);
    model.host = HostText::macos();
    model.areas.dialogs.hide_run_setup = true;
    model.areas.dialogs.mac_settings = Some(MacSettingsVm {
        menu_bar_item: true,
        notifications: true,
        machines_folder: "~/Library/Application Support/Guesthouse/Machines".to_owned(),
        vmm_status: "ready".to_owned(),
        agent_route: "running".to_owned(),
        guesthouse_vm_path: Some("/Applications/Guesthouse.app/Contents/MacOS/guesthouse-vm".to_owned()),
        ..MacSettingsVm::default()
    });
}

fn linux(model: &mut AppModel) {
    areas(model, false);
    model.host = HostText::linux();
    model.areas.dialogs.preferences =
        Some(PreferencesVm { tray: true, notifications: true, shortcuts_to_guest: true });
    let row = |label: &str, value: &str, percent| UseRowVm {
        label: label.to_owned(),
        value: value.to_owned(),
        note: String::new(),
        percent,
    };
    for m in model.machines.iter_mut().filter(|m| m.status.is_active()) {
        m.use_rows = vec![
            row("Processor", "12% of 8 cores", Some(12)),
            row("Memory", "9.6 of 16 GB", Some(60)),
            row("Storage", "41 of 128 GB", Some(32)),
            row("Graphics", "23%", Some(23)),
        ];
    }
}

fn windows(model: &mut AppModel) {
    model.host = HostText::windows();
    for m in &mut model.machines {
        m.console = Some(ConsoleVm { can_open: m.status.is_active(), ..ConsoleVm::default() });
        m.power_menu.clear();
        m.specs.graphics = "RTX 5090, shared".to_owned();
        m.rdp_note = match m.can_rdp {
            true => "172.28.144.12, Pro editions only".to_owned(),
            false => "Once it has an address".to_owned(),
        };
    }
    if !model.new_machine.open {
        model.new_machine.systems = new_machine::systems();
    }
}

/// The tabs and the main menu of the hosts whose pages are the areas'.
fn areas(model: &mut AppModel, mac: bool) {
    model.tabs = Some(placement::tabs());
    model.areas_only = true;
    model.areas.dialogs.menu = true;
    model.areas.dialogs.keys = true;
    for m in &mut model.machines {
        display::dress(m, mac);
        devices::dress(m, mac);
        network::dress(m, mac);
        storage::dress(m, mac);
    }
}
