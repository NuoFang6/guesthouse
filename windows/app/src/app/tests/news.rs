//! A newer Guesthouse that's out, as the window says it over every page.

use super::window::{after, two};
use super::*;
use crate::update::{
    DownloadError, Effect, Fake, Fetched, INSTALLER_CANCELLED, Input, Phase, Updates, release_file,
};
use guesthouse_ui::{AppModel, UiAction};

const NOW: u64 = 1_795_000_000;
const NEWER: &str = "99.0.0";

/// The app once it has looked and found `NEWER` out, with nothing downloaded.
fn found() -> Main {
    let mut main = test_main(Vec::new());
    main.updater = Arc::new(Fake::finding(Fetched::Unreached));
    main.updates = Updates::new(true, guesthouse_control::WINDOWS_VERSION).with_stand_in_key();
    let [Effect::Fetch { attempt }] = main.updates.step(Input::Look, NOW)[..] else { panic!() };
    let fetched = Fetched::Text(release_file(NEWER));
    main.updates.step(Input::Looked { attempt, fetched }, NOW);
    main
}

/// The same, with it downloading, and the download's number.
fn downloading() -> (Main, u64) {
    let mut main = found();
    let [Effect::Download { attempt, .. }] = main.updates.step(Input::Download, NOW)[..] else { panic!() };
    (main, attempt)
}

/// The same, with it downloaded and checked.
fn ready() -> Main {
    let (mut main, attempt) = downloading();
    main.updates.step(Input::Downloaded { attempt, result: Ok(()) }, NOW);
    main.updates.step(Input::Hashed { attempt, result: Ok("ab".repeat(32)) }, NOW);
    assert!(main.updates.ready());
    main
}

fn news(model: &AppModel) -> (&str, Option<&str>, bool) {
    (model.news.as_deref().unwrap_or_default(), model.news_button.as_deref(), model.news_busy)
}

#[test]
fn a_newer_version_is_said_over_the_page_with_its_next_step() {
    let now = guesthouse_control::WINDOWS_VERSION;
    let main = found();
    let out = format!("Guesthouse {NEWER} is out. You have {now}.");
    assert_eq!(news(&view_model::build(&main)), (out.as_str(), Some("Download Update"), false));

    let (mut main, attempt) = downloading();
    let words = format!("Downloading Guesthouse {NEWER}.");
    assert_eq!(news(&view_model::build(&main)), (words.as_str(), None, false));
    main.updates.step(Input::Progress { attempt, got: 30, total: Some(120) }, NOW);
    let words = format!("Downloading Guesthouse {NEWER} (25%).");
    assert_eq!(news(&view_model::build(&main)), (words.as_str(), None, false));

    let words = format!("Guesthouse {NEWER} is ready to install.");
    assert_eq!(news(&view_model::build(&ready())), (words.as_str(), Some("Install and Restart"), false));
}

#[test]
fn an_update_that_failed_says_why_and_can_be_tried_again() {
    let (mut main, attempt) = downloading();
    main.updates.step(Input::Downloaded { attempt, result: Err(DownloadError::Unreached) }, NOW);
    let model = view_model::build(&main);
    let (words, button, busy) = news(&model);
    assert!(words.starts_with("The update wasn't downloaded. "), "{words}");
    assert_eq!((button, busy), (Some("Download Update"), false));

    let mut main = ready();
    let [Effect::Launch { attempt, .. }] = main.updates.step(Input::Install, NOW)[..] else { panic!() };
    let model = view_model::build(&main);
    let (words, button, busy) = news(&model);
    assert_eq!((words, button), (format!("Installing Guesthouse {NEWER}.").as_str(), None));
    assert!(busy, "it can't be put aside while the installer runs");
    main.updates.step(Input::InstallerEnded { attempt, code: INSTALLER_CANCELLED }, NOW);
    let model = view_model::build(&main);
    let (words, button, busy) = news(&model);
    assert!(words.starts_with(&format!("Guesthouse {NEWER} wasn't installed. ")), "{words}");
    assert_eq!((button, busy), (Some("Install and Restart"), false));
    // Settings says why too, as it's the only one to once the news is put aside.
    assert!(words.ends_with(&model.settings.update_status), "{}", model.settings.update_status);
    assert_ne!(model.settings.update_status, format!("{NEWER} ready to install"));
    assert_eq!(model.settings.update_action.as_deref(), Some("apply"));
}

#[test]
fn the_news_button_downloads_and_only_then_installs() {
    let mut main = found();
    after(&mut main, [UiAction::ApplyUpdate]);
    assert!(matches!(main.updates.phase, Phase::Downloading { .. }));
    after(&mut main, [UiAction::ApplyUpdate]);
    assert!(matches!(main.updates.phase, Phase::Downloading { .. }), "a second press changes nothing");

    let mut main = ready();
    after(&mut main, [UiAction::ApplyUpdate]);
    assert!(matches!(main.updates.phase, Phase::Installing { .. }));
    // Machines that run aren't stopped without asking.
    let mut main = ready();
    let Ok(status) = main.seen.clone() else { panic!("the service answers") };
    main.take_status(Ok(crate::bridge::Status { machines: two(), ..status }));
    let model = after(&mut main, [UiAction::ApplyUpdate]);
    assert!(main.updates.ready() && model.dialog.is_some());
}

#[test]
fn news_put_aside_is_left_to_settings() {
    for put_aside in [UiAction::DismissNews, UiAction::LaterUpdate] {
        let mut main = found();
        main.tell("Copied.", false);
        let model = after(&mut main, [put_aside]);
        assert_eq!(news(&model), ("", None, false));
        assert!(model.toast.is_some(), "a message isn't the news");
        assert_eq!(model.settings.update_status, format!("{NEWER} available"));
        // Not said again by the download, which Settings starts.
        let model = after(&mut main, [UiAction::DownloadUpdate]);
        assert_eq!(news(&model), ("", None, false));
    }
    // Clicking a message away leaves the news.
    let mut main = found();
    main.tell("Copied.", false);
    let model = after(&mut main, [UiAction::DismissToast]);
    assert!(model.toast.is_none() && model.news.is_some());
}

#[test]
fn an_app_with_nothing_newer_has_no_news() {
    let mut main = found();
    main.updates = Updates::new(true, guesthouse_control::WINDOWS_VERSION).with_stand_in_key();
    assert_eq!(news(&view_model::build(&main)), ("", None, false));
    main.updates = Updates::new(false, guesthouse_control::WINDOWS_VERSION);
    assert_eq!(news(&view_model::build(&main)), ("", None, false));
}
