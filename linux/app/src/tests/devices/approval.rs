//! Opt-in and revocation in the plugin review.

use super::*;

#[test]
fn always_approve_is_optional_scoped_and_revocable() {
    use std::io::Write;
    use zip::{ZipWriter, write::SimpleFileOptions};
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    act(&mut app, UiAction::SelectTab(TabId::Plugins));
    app.update(Message::Tick);
    run_jobs(&mut app);
    let choose = |app: &mut App, payload: &[u8]| {
        let file = scratch.path("repeat.zip");
        let mut writer = ZipWriter::new(std::fs::File::create(&file).unwrap());
        writer.start_file("plugin.toml", SimpleFileOptions::default()).unwrap();
        writer.write_all(WATCHER.as_bytes()).unwrap();
        writer.start_file("NOTICE", SimpleFileOptions::default()).unwrap();
        writer.write_all(payload).unwrap();
        writer.finish().unwrap();
        act(app, devices(DevicesAction::AddPluginZip));
        let req = crate::view_model::build(app).path_request.unwrap();
        act(app, UiAction::PathsChosen { id: req.id, paths: vec![file] });
        for _ in 0..3 {
            run_jobs(app);
        }
    };
    choose(&mut app, b"v1");
    assert!(question(&plugins_card(&app)).is_some());
    let pending = |app: &App, expected| {
        matches!(plugins_card(app).rows.first(),
        Some(DevicesRow::PluginReview { trust, .. }) if *trust == expected)
    };
    assert!(pending(&app, false));
    act(&mut app, devices(DevicesAction::ToggleReviewTrust));
    assert!(pending(&app, true));
    act(&mut app, devices(DevicesAction::Answer(false)));
    assert!(note(&plugins_card(&app), "plugin-watcher").is_none());
    choose(&mut app, b"v1");
    assert!(pending(&app, false));
    act(&mut app, devices(DevicesAction::ToggleReviewTrust));
    act(&mut app, devices(DevicesAction::Answer(true)));
    for _ in 0..3 {
        run_jobs(&mut app);
    }
    choose(&mut app, b"v1");
    assert!(question(&plugins_card(&app)).is_none());
    let trusted = |app: &App| {
        plugins_card(app)
            .rows
            .iter()
            .any(|r| matches!(r, DevicesRow::PluginTrust { id, trusted: true, .. } if id == "watcher"))
    };
    assert!(trusted(&app));
    choose(&mut app, b"changed");
    assert!(question(&plugins_card(&app)).is_some());
    act(&mut app, devices(DevicesAction::Answer(false)));
    act(&mut app, devices(DevicesAction::SetPluginTrust { id: "watcher".to_owned(), trust: false }));
    for _ in 0..3 {
        run_jobs(&mut app);
    }
    assert!(!trusted(&app));
    act(&mut app, devices(DevicesAction::SetPluginTrust { id: "watcher".to_owned(), trust: true }));
    assert!(pending(&app, true));
    act(&mut app, devices(DevicesAction::Answer(false)));
    assert!(!trusted(&app));
    choose(&mut app, b"v1");
    assert!(question(&plugins_card(&app)).is_some());
}
