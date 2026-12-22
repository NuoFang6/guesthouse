// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Renaming a machine from the Machine card.

use std::sync::Arc;

use guesthouse_ui::areas::devices::{DevicesAction, DevicesField, DevicesRow, FieldVm};
use guesthouse_ui::{TextFieldId, UiAction};

use super::{make_test_app, write_test_machine};
use crate::app::App;
use crate::app::message::AppMsg;
use crate::shell::native::MockShell;

fn file_of(app: &App, id: &str) -> serde_json::Value {
    let text = std::fs::read_to_string(app.machines_dir().join(id).join("machine.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

/// Machine `id`'s Name row on the Machine card.
fn name_row(app: &App, id: &str) -> FieldVm {
    let model = app.build_model();
    let vm = model.machines.into_iter().find(|vm| vm.id == id).unwrap();
    vm.areas
        .devices
        .machine
        .unwrap()
        .rows
        .into_iter()
        .find_map(|row| match row {
            DevicesRow::Field(field) if field.field == DevicesField::Name => Some(field),
            _ => None,
        })
        .unwrap()
}

fn rename_to(app: &mut App, name: &str) {
    app.handle_message(AppMsg::Ui(UiAction::TextChanged {
        field: TextFieldId::Devices(DevicesField::Name),
        value: name.into(),
    }));
    app.handle_message(AppMsg::Ui(UiAction::Devices(DevicesAction::Rename)));
}

#[test]
fn a_machine_is_renamed_from_its_machine_card_with_the_cores_rules() {
    let tmp = tempfile::tempdir().unwrap();
    write_test_machine(tmp.path(), "lin", "Fedora", "linux");
    write_test_machine(tmp.path(), "win", "Windows", "windows");
    let mut app = make_test_app(tmp.path(), Arc::new(MockShell::new()));
    app.selected = Some("lin".into());
    let row = name_row(&app, "lin");
    assert_eq!((row.value.as_str(), row.button.enabled, row.error), ("Fedora", false, None));

    // Typed: the button wakes; Enter in the field asks the same as the button.
    app.handle_message(AppMsg::Ui(UiAction::TextChanged {
        field: TextFieldId::Devices(DevicesField::Name),
        value: "Fedora Work".into(),
    }));
    let row = name_row(&app, "lin");
    assert_eq!((row.value.as_str(), row.button.enabled), ("Fedora Work", true));
    assert_eq!(name_row(&app, "win").value, "Windows", "what is typed is for one machine");

    // A good name: machine.json says it, the library shows it, the id and folder stay.
    rename_to(&mut app, "  Fedora Work ");
    assert_eq!(file_of(&app, "lin")["name"], "Fedora Work");
    assert_eq!(file_of(&app, "lin")["cores"], 4, "every other setting stays");
    assert_eq!(app.current().unwrap().machine.name, "Fedora Work");
    assert_eq!(app.current().unwrap().machine.id, "lin");
    let row = name_row(&app, "lin");
    assert_eq!((row.value.as_str(), row.button.enabled, row.error), ("Fedora Work", false, None));

    // Bad names: the core's words under the row, the typed name kept, the file as it was.
    for (bad, said) in
        [("   ", "Give the machine a name"), ("Windows", "already exists"), (&*"x".repeat(61), "longer")]
    {
        rename_to(&mut app, bad);
        let row = name_row(&app, "lin");
        assert!(row.error.as_deref().is_some_and(|error| error.contains(said)), "{bad:?}: {:?}", row.error);
        assert_eq!(row.value, bad, "what was typed stays to be mended");
        assert_eq!(file_of(&app, "lin")["name"], "Fedora Work");
    }
    // Typing again takes the problem away.
    app.handle_message(AppMsg::Ui(UiAction::TextChanged {
        field: TextFieldId::Devices(DevicesField::Name),
        value: "Fedora".into(),
    }));
    assert_eq!(name_row(&app, "lin").error, None);

    // A running machine can be renamed: only the name changes, which the agent never writes.
    app.machines.iter_mut().find(|m| m.machine.id == "lin").unwrap().state = "running".into();
    assert!(name_row(&app, "lin").button.enabled);
    rename_to(&mut app, "Fedora Running");
    assert_eq!(file_of(&app, "lin")["name"], "Fedora Running");

    // While the agent installs it, its steps write the same file: not then.
    app.machines.iter_mut().find(|m| m.machine.id == "lin").unwrap().state = "installing".into();
    app.handle_message(AppMsg::Ui(UiAction::TextChanged {
        field: TextFieldId::Devices(DevicesField::Name),
        value: "Fedora Later".into(),
    }));
    assert!(!name_row(&app, "lin").button.enabled);
    app.handle_message(AppMsg::Ui(UiAction::Devices(DevicesAction::Rename)));
    assert_eq!(file_of(&app, "lin")["name"], "Fedora Running");
    assert!(name_row(&app, "lin").error.unwrap().contains("install"));
}
