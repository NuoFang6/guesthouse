//! What a machine keeps of its plugins is written as the goldens have it, and a plugin that changed or
//! asks for more waits for the user again.

mod common;

use guesthouse_plugins_core::{
    APP_FILE, AppPlugins, AskAgain, Capability, MACHINE_FILE, MachinePlugins, Manifest, SettingValue,
    settings_now,
};
use std::fs;

fn manifest(name: &str) -> Manifest {
    Manifest::parse(&common::read(&format!("{name}.plugin.toml"))).unwrap()
}

#[test]
fn a_machines_file_is_written_and_read_as_the_golden_has_it() {
    let folder = common::folder("machine");
    let full = manifest("full");
    let payload = manifest("payload-only");
    let mut record = MachinePlugins::read(&folder);
    assert_eq!(record, MachinePlugins::default());
    record.agree(&full, &"1".repeat(64));
    record.agree(&payload, &"2".repeat(64));
    let values = &mut record.plugins.get_mut("pad-bridge").unwrap().settings;
    values.insert("pads".into(), SettingValue::Text("off".into()));
    values.insert("poll_hz".into(), SettingValue::Number(5));
    record.take_off(&payload);
    record.write(&folder).unwrap();
    common::holds(MACHINE_FILE, &fs::read_to_string(folder.join(MACHINE_FILE)).unwrap());
    assert_eq!(MachinePlugins::read(&folder), record);
    record.agree(&payload, &"2".repeat(64));
    assert!(record.remove_from_guest.is_empty());
    fs::write(folder.join(MACHINE_FILE), "not json").unwrap();
    assert_eq!(MachinePlugins::read(&folder), MachinePlugins::default());
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn the_apps_file_is_written_as_the_golden_has_it() {
    let folder = common::folder("app");
    let file = folder.join(APP_FILE);
    let mut app = AppPlugins::default();
    app.settings.entry("pad-bridge".into()).or_default().insert("rumble".into(), SettingValue::Toggle(false));
    app.write(&file).unwrap();
    common::holds(APP_FILE, &fs::read_to_string(&file).unwrap());
    assert_eq!(AppPlugins::read(&file), app);
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn settings_are_the_kept_value_its_row_takes_or_the_default() {
    let full = manifest("full");
    let mut machine = MachinePlugins::default();
    machine.agree(&full, "x");
    let values = &mut machine.plugins.get_mut("pad-bridge").unwrap().settings;
    values.insert("pads".into(), SettingValue::Text("off".into()));
    // Below the row's min, as an older version of the plugin may have let it be.
    values.insert("poll_hz".into(), SettingValue::Number(5));
    // A machine value for an app setting is not the one used.
    values.insert("rumble".into(), SettingValue::Toggle(false));
    values.insert("gone".into(), SettingValue::Number(1));
    let mut app = AppPlugins::default();
    app.settings
        .entry("pad-bridge".into())
        .or_default()
        .insert("greeting".into(), SettingValue::Text("hi".into()));
    let now = settings_now(&full, &app, &machine);
    let now: Vec<(&str, &SettingValue)> = now.iter().map(|(key, value)| (key.as_str(), value)).collect();
    assert_eq!(
        now,
        [
            ("greeting", &SettingValue::Text("hello".into())),
            ("pads", &SettingValue::Text("off".into())),
            ("poll_hz", &SettingValue::Number(250)),
            ("rumble", &SettingValue::Toggle(true)),
        ]
    );
}

#[test]
fn a_plugin_runs_only_as_the_user_agreed_to_it() {
    let echo = manifest("echo");
    let mut machine = MachinePlugins::default();
    assert_eq!(machine.asks_again(&echo, "a"), Some(AskAgain::NotAdded));
    machine.agree(&echo, "a");
    assert_eq!(machine.asks_again(&echo, "a"), None);
    assert_eq!(machine.asks_again(&echo, "b"), Some(AskAgain::Changed));
    let mut more = echo.clone();
    more.capabilities.extend(["watch-screen".to_owned(), "show-screen".to_owned()]);
    let asks = machine.asks_again(&more, "a").unwrap();
    assert_eq!(asks, AskAgain::AsksForMore(vec![Capability::WatchScreen, Capability::ShowScreen]));
    assert_eq!(
        asks.sentence("Echo"),
        "Echo now asks for watch-screen and show-screen as well, so it waits for you to say yes again."
    );
    assert_eq!(
        AskAgain::Changed.sentence("Echo"),
        "Echo has changed since you said yes to it, so it waits for you to say yes again."
    );
    assert_eq!(AskAgain::NotAdded.sentence("Echo"), "Echo hasn't been added to this machine.");
}

#[test]
fn a_capability_a_newer_build_granted_is_kept_and_grants_nothing_here() {
    let text = "{\"plugins\": {\"echo\": {\"enabled\": true, \"version\": \"0.1.0\", \"folder_sha256\": \"a\", \
                \"granted\": [\"events\", \"guest-port\", \"read-minds\"]}}}";
    let folder = common::folder("newer");
    fs::write(folder.join(MACHINE_FILE), text).unwrap();
    let machine = MachinePlugins::read(&folder);
    assert_eq!(machine.plugins["echo"].granted, ["events", "guest-port", "read-minds"]);
    assert_eq!(machine.asks_again(&manifest("echo"), "a"), None);
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn switching_to_a_host_only_update_keeps_pending_guest_cleanup() {
    let guest = manifest("payload-only");
    let mut host = manifest("echo");
    host.id.clone_from(&guest.id);
    let mut machine = MachinePlugins::default();
    machine.agree(&guest, "a");
    machine.agree(&host, "b");
    assert_eq!(machine.remove_from_guest, [guest.id.as_str()]);
    machine.take_off(&host);
    assert_eq!(machine.remove_from_guest, [guest.id.as_str()]);
    machine.agree(&guest, "c");
    assert!(machine.remove_from_guest.is_empty());
    machine.take_off(&host);
    assert_eq!(machine.remove_from_guest, [guest.id.as_str()]);
}
