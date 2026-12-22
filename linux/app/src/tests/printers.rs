//! No discovery process, guest or physical printer needed for these model checks.
use super::{act, app_with, machines};
use crate::actions::devices::printers::{self, Reply};
use guesthouse_app_core::network::Mode;
use guesthouse_app_core::printers::Installed;
use guesthouse_app_core::process_stat::Seen;
use guesthouse_app_core::tasks::State;
use guesthouse_app_core::testing::Scratch;
use guesthouse_ui::UiAction;
use guesthouse_ui::areas::devices::{DevicesAction, DevicesRow};

#[test]
fn printer_selection_is_bound_to_one_list_and_one_windows_boot() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    let card = |a: &crate::app::App| crate::view_model::build(a).machines[0].areas.devices.printers.clone();
    assert!(card(&app).is_none());
    let folder = app.context.processes.join("41");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("stat"), "41 (qemu) S 1 41 41 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 171 1 2")
        .unwrap();
    let qemu = Seen::now(&app.context, 41).unwrap();
    app.entry_mut("w11").unwrap().status.qemu = Some(qemu);
    app.entry_mut("w11").unwrap().status.state = State::Running;
    let open = UiAction::Devices(DevicesAction::Printers);
    // Without a network the guest can't reach CUPS: no card, and the action does nothing.
    app.entry_mut("w11").unwrap().machine.network_mode = Mode::None;
    assert!(card(&app).is_none());
    act(&mut app, open.clone());
    assert!(app.areas.devices.printers.panel.is_none());
    for mode in [Mode::Nat, Mode::Bridged] {
        app.entry_mut("w11").unwrap().machine.network_mode = mode;
        assert!(card(&app).is_some(), "{mode:?}");
    }
    app.entry_mut("w11").unwrap().machine.network_mode = Mode::Nat;
    assert_eq!(card(&app).unwrap().rows.len(), 1);
    act(&mut app, open.clone());
    let uri = "ipps://host.local:631/printers/Desk";
    let id = app.areas.devices.printers.panel.as_ref().unwrap().generation;
    printers::received(&mut app, id, Ok(Reply::List { local: Ok(vec![uri.into()]), installed: vec![] }));
    let rows = card(&app).unwrap().rows;
    assert_eq!(rows.len(), 2);
    let DevicesRow::Note(ref p) = rows[1] else { panic!() };
    assert_eq!(p.subtitle, uri);
    assert_eq!(p.buttons[0].label, "Add to Windows");
    let choose = UiAction::Devices(p.buttons[0].action.clone());
    act(&mut app, open.clone());
    act(&mut app, open);
    let new = app.areas.devices.printers.panel.as_ref().unwrap().generation;
    assert_ne!(new, id);
    printers::received(&mut app, new, Ok(Reply::List { local: Ok(vec![uri.into()]), installed: vec![] }));
    act(&mut app, choose);
    printers::add(&mut app, new, "ipps://host.local/printers/Other".into());
    assert!(!app.jobs.whats().iter().any(|name| name == "add shared printer"));
    printers::add(&mut app, new, uri.into());
    assert!(app.jobs.whats().iter().any(|name| name == "add shared printer"));
    let item = Installed { uri: uri.into(), receipt: "b".repeat(32) };
    printers::received(&mut app, new, Ok(Reply::Added(item.clone())));
    let rows = card(&app).unwrap().rows;
    assert_eq!(rows.len(), 2);
    let DevicesRow::Note(ref p) = rows[1] else { panic!() };
    assert_eq!(p.buttons.len(), 1);
    assert_eq!(p.buttons[0].label, "Remove from Windows");
    let remove = UiAction::Devices(p.buttons[0].action.clone());
    act(&mut app, remove.clone());
    assert!(
        matches!(card(&app).unwrap().rows.last(), Some(DevicesRow::Question(q)) if q.title.contains("Desk") && q.body.contains("Linux"))
    );
    act(&mut app, UiAction::Devices(DevicesAction::Answer(false)));
    assert!(!app.jobs.whats().iter().any(|j| j == "remove shared printer"));
    assert_eq!(card(&app).unwrap().rows.len(), 2);
    act(&mut app, remove.clone());
    act(&mut app, UiAction::Devices(DevicesAction::Printers));
    act(&mut app, UiAction::Devices(DevicesAction::Printers));
    let refreshed = app.areas.devices.printers.panel.as_ref().unwrap().generation;
    printers::received(
        &mut app,
        refreshed,
        Ok(Reply::List { local: Err("CUPS offline".into()), installed: vec![item.clone()] }),
    );
    act(&mut app, UiAction::Devices(DevicesAction::Answer(true)));
    act(&mut app, remove);
    printers::remove(&mut app, refreshed, &"c".repeat(32));
    assert!(!app.jobs.whats().iter().any(|j| j == "remove shared printer"));
    let rows = card(&app).unwrap().rows;
    let DevicesRow::Note(ref p) = rows[1] else { panic!() };
    act(&mut app, UiAction::Devices(p.buttons[0].action.clone()));
    act(&mut app, UiAction::Devices(DevicesAction::Answer(true)));
    assert!(app.jobs.whats().iter().any(|j| j == "remove shared printer"));
    printers::received(&mut app, refreshed, Ok(Reply::Removed(item.receipt.clone())));
    assert_eq!(card(&app).unwrap().rows.len(), 1);
    app.entry_mut("w11").unwrap().status.qemu = None;
    printers::received(&mut app, refreshed, Ok(Reply::Added(item)));
    assert!(app.areas.devices.printers.panel.is_none());
}
