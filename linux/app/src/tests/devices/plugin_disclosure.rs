//! Collapsing one plugin must never move the controls of another.
use super::*;

#[test]
fn settings_stay_with_their_plugin_after_a_refresh() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    act(&mut app, UiAction::SelectTab(TabId::Plugins));
    app.update(Message::Tick);
    run_jobs(&mut app);
    for id in ["first", "second"] {
        let text = format!("{WATCHER}{SETTINGS}").replace("watcher", id);
        let path = scratch.write(&format!("download/{id}/plugin.toml"), text);
        guesthouse_app_core::plugins::install(&app.context, path.parent().unwrap()).unwrap();
        crate::actions::devices::plugins::read(&mut app);
        run_jobs(&mut app);
        act(&mut app, devices(DevicesAction::PluginOn(id.into())));
        act(&mut app, devices(DevicesAction::Answer(true)));
        for _ in 0..3 {
            run_jobs(&mut app);
        }
    }
    let visible = |app: &App, n| switch(&plugins_card(app), DevicesSwitch::PluginSetting(n));
    assert!(visible(&app, 0).is_none() && visible(&app, 3).is_none());
    act(&mut app, devices(DevicesAction::TogglePluginSettings("second".into())));
    assert!(visible(&app, 0).is_none());
    assert_eq!(visible(&app, 3), Some((true, true)));
    act(&mut app, devices(DevicesAction::Toggle(DevicesSwitch::PluginSetting(3))));
    for _ in 0..3 {
        run_jobs(&mut app);
    }
    assert_eq!(visible(&app, 3), Some((false, true)));
    act(&mut app, devices(DevicesAction::TogglePluginSettings("first".into())));
    assert_eq!(visible(&app, 0), Some((true, true)));
    assert_eq!(visible(&app, 3), Some((false, true)));
    assert!(!app.areas.devices.plugins.expanded.contains(&("ubuntu".into(), "first".into())));
}
