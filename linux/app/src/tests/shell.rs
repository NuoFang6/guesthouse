//! The shell: the window closed with and without the tray, a second start, buttons not ported yet.

use super::{act, app_with, machines};
use crate::app::{App, Message};
use crate::instance::Asked;
use guesthouse_app_core::screen::app_request::AppRequest;
use guesthouse_app_core::testing::Scratch;
use guesthouse_ui::{TabId, UiAction};

#[test]
fn closing_the_window_without_a_tray_ends_the_app() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    app.update(Message::WindowClosed);
    assert!(app.done);
}

#[test]
fn a_request_for_the_window_while_it_is_open_leaves_it_open_and_asks_for_attention() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    let before = crate::view_model::build(&app).attention;
    app.update(Message::Asked(Asked { request: AppRequest::Window, token: None }));
    let model = crate::view_model::build(&app);
    assert!(!model.should_close && !app.done && app.window.open);
    assert_eq!(model.attention, before + 1);
    // The tray's Show does the same.
    app.update(Message::Tray(crate::shell::tray::TrayAsk::Show));
    assert!(!crate::view_model::build(&app).should_close && !app.done);
}

/// A second start passes on the desktop's token, without which Wayland leaves the open window behind
/// what is in front; an ask without one, as the tray's, doesn't reuse an earlier one.
#[test]
fn a_second_start_gives_the_window_its_token_to_come_forward_with() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    let token = Some("kwin-1234".to_owned());
    app.update(Message::Asked(Asked { request: AppRequest::Window, token: token.clone() }));
    assert_eq!(crate::view_model::build(&app).attention_token, token);
    app.update(Message::Tray(crate::shell::tray::TrayAsk::Show));
    assert_eq!(crate::view_model::build(&app).attention_token, None);
}

/// A screen that closes, by its close button, because its machine shut down or was forced off, or
/// on an error, asks nothing of the app now: what the app sees is only its machine going off.
#[test]
fn a_machine_that_goes_off_under_its_screen_leaves_the_window_and_the_app_as_they_were() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    for error in ["", "The VM stopped: QEMU said the card is in use."] {
        let entry = app.entry_mut("w11").unwrap();
        entry.status.state = guesthouse_app_core::tasks::State::Running;
        entry.status.slot = Some(1);
        // The look finds nothing running in the scratch store: the machine is off.
        app.update(Message::Tick);
        super::run_jobs(&mut app);
        app.entry_mut("w11").unwrap().status.error = error.to_owned();
        let model = crate::view_model::build(&app);
        assert!(!model.should_close && !app.done && app.window.open && !app.window.asked);
        assert_eq!(app.entry("w11").unwrap().status.state, guesthouse_app_core::tasks::State::Off);
        assert!(model.machines[0].can_start || !model.machines[0].can_stop);
    }
}

#[test]
fn settings_asked_while_open_keeps_the_app_and_shows_display_for_that_machine() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    app.update(Message::Asked(Asked { request: AppRequest::Settings("ubuntu".into()), token: None }));
    let model = crate::view_model::build(&app);
    assert!(!model.should_close && !app.done && app.window.open);
    assert_eq!((model.selected_machine.as_deref(), model.shown_tab()), (Some("ubuntu"), TabId::Display));
}

#[test]
fn a_report_asked_while_open_keeps_the_app() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    app.update(Message::Asked(Asked { request: AppRequest::Report, token: None }));
    assert!(!crate::view_model::build(&app).should_close && !app.done && app.window.open);
}

#[test]
fn a_report_asked_from_a_screen_opens_over_what_is_only_read_and_says_when_it_can_t() {
    use guesthouse_ui::areas::dialogs::{DialogsAction, DialogsSheet};
    let report = || Message::Asked(Asked { request: AppRequest::Report, token: None });
    let opened =
        |app: &App| matches!(crate::view_model::build(app).areas.dialogs.open, Some(DialogsSheet::Report(_)));
    for over in [DialogsAction::OpenAbout, DialogsAction::OpenShortcuts] {
        let scratch = Scratch::new();
        let mut app = app_with(&scratch, machines(&scratch));
        act(&mut app, UiAction::Dialogs(over));
        app.update(report());
        assert!(opened(&app) && app.toast.is_none());
        // Asked for again, the one being written stays.
        app.update(report());
        assert!(opened(&app) && app.toast.is_none());
    }
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    act(&mut app, UiAction::OpenNewMachine);
    app.update(report());
    assert!(!opened(&app) && app.areas.new_machine.is_open());
    assert!(app.toast.as_ref().is_some_and(|toast| toast.text.contains("send the report")));
}

#[test]
fn settings_for_a_machine_opens_its_display_tab() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    act(&mut app, UiAction::OpenSettings);
    app.update(Message::Asked(Asked { request: AppRequest::Settings("ubuntu".into()), token: None }));
    let model = crate::view_model::build(&app);
    assert!(!model.settings.open, "the machine's page, not the app's Settings");
    assert_eq!(model.selected_machine.as_deref(), Some("ubuntu"));
    assert_eq!(model.shown_tab(), TabId::Display);
}

#[test]
fn settings_opens_the_shared_page_with_linux_s_rows() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    let model = act(&mut app, UiAction::OpenSettings);
    assert!(model.settings.open);
    assert!(!model.settings.installed);
    assert_eq!(model.host.autostart_title, "Start at Login");
}

#[test]
fn the_theme_is_remembered() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    act(&mut app, UiAction::SetTheme(guesthouse_ui::ThemeFlavor::Light));
    let saved = crate::shell::prefs::look(&app.prefs());
    assert_eq!(saved.theme, guesthouse_ui::ThemeFlavor::Light);
}

#[test]
fn look_only_starts_nothing_by_itself_but_a_click_still_acts() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    app.look_only = true;
    app.start();
    let asked = app.jobs.whats();
    assert_eq!(asked, ["read the store", "look for an update"], "no HDR note, no pairing closed");
    // A paused VM, seen twice, is resumed by a look; not in look-only.
    let paused = app.entry("w11").unwrap().machine.clone();
    app.watch.paused_before.insert("w11".into());
    let mut statuses = std::collections::BTreeMap::new();
    statuses.insert("w11".to_owned(), guesthouse_app_core::tasks::Status::default());
    app.update(Message::Looked(Box::new(crate::app::refresh::Report {
        statuses,
        paused: vec![paused],
        left: Default::default(),
        rebooted: Vec::new(),
        checked: true,
        saved: Vec::new(),
        vm_running: false,
        deleted: Vec::new(),
        pictures: Default::default(),
        ram: None,
        counters: Default::default(),
        waiting: Default::default(),
        tools_owed: Default::default(),
        logs: Default::default(),
        writes_at_look: app.writes,
    })));
    assert!(!app.jobs.whats().iter().any(|what| what.starts_with("resume")));
    act(&mut app, UiAction::Display(guesthouse_ui::areas::display::DisplayAction::ChooseScreenSize(1)));
    assert!(app.jobs.whats().contains(&"screen size w11".to_owned()));
}

#[test]
fn a_check_that_cannot_tell_says_what_failed_when_it_knows() {
    use crate::app::updates::UpdateMsg;
    use guesthouse_app_core::updates::Found;
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    let why = "Couldn't find out the latest release: this PC couldn't check pkg.ruxn.com's certificate.";
    app.update(Message::Updates(UpdateMsg::Looked {
        found: Found::CantTell,
        why: Some(why.into()),
        asked: true,
    }));
    assert_eq!(app.toast.as_ref().map(|toast| toast.text.as_str()), Some(why));
    app.update(Message::Updates(UpdateMsg::Looked { found: Found::CantTell, why: None, asked: true }));
    assert!(app.toast.as_ref().is_some_and(|toast| toast.text.ends_with("Are you online?")));
}

#[test]
fn unchanged_ticks_do_not_resend_identical_models_and_reopen_resends() {
    use std::sync::{Arc, Mutex, mpsc};
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    app.look_only = true;
    app.window.open = true;

    let (tx_in, rx_in) = mpsc::channel();
    let (tx_out, rx_out) = mpsc::channel();
    let models = Arc::new(Mutex::new(Some(tx_out)));

    let handle = std::thread::spawn(move || crate::app::run(app, rx_in, models));

    // Initial tick pushes the first snapshot; five more identical ticks push nothing.
    for _ in 0..6 {
        tx_in.send(Message::Tick).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let first = rx_out.recv_timeout(std::time::Duration::from_secs(2)).expect("initial model");
    assert!(
        rx_out.try_recv().is_err(),
        "unchanged ticks should not push duplicate AppModels to the GPUI window"
    );

    // Reopening the window forces a fresh snapshot even though the model did not change.
    tx_in.send(Message::WindowOpened).unwrap();
    let reopened = rx_out.recv_timeout(std::time::Duration::from_secs(2)).expect("reopened model");
    assert_eq!(first, reopened);

    drop(tx_in);
    handle.join().unwrap();
}
