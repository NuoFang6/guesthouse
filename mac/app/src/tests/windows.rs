// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Settings that had no window: a Linux machine's TSO and memory give-back switches.

use std::sync::Arc;

use guesthouse_ui::UiAction;
use guesthouse_ui::areas::devices::{DevicesAction, DevicesRow, DevicesSwitch, SwitchVm};

use super::{make_test_app, write_test_machine};
use crate::app::App;
use crate::app::message::AppMsg;
use crate::shell::native::MockShell;

fn file_of(app: &App, id: &str) -> serde_json::Value {
    let text = std::fs::read_to_string(app.machines_dir().join(id).join("machine.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

/// The switch `key` of machine `id`'s Processor & Memory card, as the window gets it.
fn processor_switch(app: &App, id: &str, key: DevicesSwitch) -> Option<SwitchVm<DevicesSwitch>> {
    let model = app.build_model();
    let vm = model.machines.into_iter().find(|vm| vm.id == id)?;
    vm.areas.devices.processor?.rows.into_iter().find_map(|row| match row {
        DevicesRow::Switch(switch) if switch.key == key => Some(switch),
        _ => None,
    })
}

fn toggle(app: &mut App, key: DevicesSwitch) {
    app.handle_message(AppMsg::Ui(UiAction::Devices(DevicesAction::Toggle(key))));
}

#[test]
fn tso_and_memory_give_back_are_set_from_the_processor_card_of_a_linux_machine() {
    let tmp = tempfile::tempdir().unwrap();
    write_test_machine(tmp.path(), "lin", "Fedora", "linux");
    write_test_machine(tmp.path(), "win", "Windows", "windows");
    let mut app = make_test_app(tmp.path(), Arc::new(MockShell::new()));
    app.selected = Some("lin".into());

    for key in [DevicesSwitch::Tso, DevicesSwitch::MemoryGiveBack] {
        let row = processor_switch(&app, "lin", key).expect("a Linux machine has the row");
        assert!(!row.on && row.can_edit, "{key:?} off by default, and can be set");
        assert!(!row.subtitle.contains("next start"), "a stopped machine takes it at its start");
        assert!(processor_switch(&app, "win", key).is_none(), "a Windows machine has no {key:?}");
    }
    let file = file_of(&app, "lin");
    assert!(file.get("tso").is_none() && file.get("memory_give_back").is_none(), "defaults stay");

    toggle(&mut app, DevicesSwitch::Tso);
    assert_eq!(file_of(&app, "lin")["tso"], true);
    assert!(app.current().unwrap().machine.tso);
    assert!(processor_switch(&app, "lin", DevicesSwitch::Tso).unwrap().on);
    assert!(app.current().unwrap().machine.launch.as_ref().unwrap().tso, "the next start asks for it");

    toggle(&mut app, DevicesSwitch::MemoryGiveBack);
    assert_eq!(file_of(&app, "lin")["memory_give_back"], true);
    assert!(app.current().unwrap().machine.memory_give_back);
    assert!(processor_switch(&app, "lin", DevicesSwitch::MemoryGiveBack).unwrap().on);

    // While it runs: the switch still works and says that it counts from the next start.
    app.machines.iter_mut().find(|m| m.machine.id == "lin").unwrap().state = "running".into();
    let row = processor_switch(&app, "lin", DevicesSwitch::Tso).unwrap();
    assert!(row.can_edit && row.subtitle.contains("next start"), "{}", row.subtitle);
    toggle(&mut app, DevicesSwitch::Tso);
    assert_eq!(file_of(&app, "lin")["tso"], false);
    assert_eq!(file_of(&app, "lin")["memory_give_back"], true, "the other switch stays");

    // While the agent installs it, its steps write the file: the switches wait.
    app.machines.iter_mut().find(|m| m.machine.id == "lin").unwrap().state = "installing".into();
    assert!(!processor_switch(&app, "lin", DevicesSwitch::MemoryGiveBack).unwrap().can_edit);
    toggle(&mut app, DevicesSwitch::MemoryGiveBack);
    assert_eq!(file_of(&app, "lin")["memory_give_back"], true, "nothing written while installing");
}
