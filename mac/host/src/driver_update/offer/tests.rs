// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
use super::*;

/// A Windows machine Guesthouse installed with its driver, off, nothing waiting, task reported.
fn windows<'a>() -> Facts<'a> {
    Facts {
        guest: Some(Guest::Windows),
        install_finished: true,
        install_put_driver_in: Some(true),
        start_task: true,
        ..Facts::default()
    }
}

fn shown(facts: &Facts) -> Vec<(Action, Option<&'static str>)> {
    offers(facts).into_iter().map(|o| (o.action, o.off_because)).collect()
}

#[test]
fn update_is_offered_only_when_the_published_version_is_newer() {
    let older = Facts { installed: Some("0.3.103"), published: Some("0.3.107"), ..windows() };
    assert_eq!(shown(&older), [(Action::Update, None), (Action::Reinstall, None)]);
    let same = Facts { installed: Some("0.3.107"), published: Some("0.3.107"), ..windows() };
    assert_eq!(shown(&same), [(Action::Reinstall, None)]);
    let newer_in_guest = Facts { installed: Some("0.3.110"), published: Some("0.3.107"), ..windows() };
    assert_eq!(shown(&newer_in_guest), [(Action::Reinstall, Some(NEWER_IN_GUEST))]);
    let unknown_published = Facts { installed: Some("0.3.103"), ..windows() };
    assert_eq!(shown(&unknown_published), [(Action::Reinstall, None)]);
}

#[test]
fn install_is_offered_when_the_install_left_the_driver_out_and_reinstall_when_no_version_is_known() {
    let left_out = Facts { install_put_driver_in: Some(false), published: Some("0.3.107"), ..windows() };
    assert_eq!(shown(&left_out), [(Action::Install, None)]);
    let put_in_unreported = Facts { published: Some("0.3.107"), ..windows() };
    assert_eq!(shown(&put_in_unreported), [(Action::Reinstall, None)]);
}

#[test]
fn a_running_machine_a_waiting_request_or_an_unfinished_install_turns_the_buttons_off() {
    let base = Facts { installed: Some("0.3.103"), published: Some("0.3.107"), ..windows() };
    let running = Facts { running: true, ..base.clone() };
    assert!(offers(&running).iter().all(|o| o.off_because == Some(RUNNING)));
    let waiting = Facts { pending: true, running: true, ..base.clone() };
    assert!(
        offers(&waiting).iter().all(|o| o.off_because == Some(WAITING)),
        "waiting says more than running"
    );
    let installing = Facts { install_finished: false, ..base };
    assert!(offers(&installing).iter().all(|o| o.off_because == Some(INSTALL_NOT_FINISHED)));
}

#[test]
fn a_machine_guesthouse_did_not_install_has_reinstall_off_and_says_why() {
    let other = Facts { running: false, ..Facts::default() };
    assert_eq!(shown(&other), [(Action::Reinstall, Some(NOT_INSTALLED_HERE))]);
    assert!(!needs_one_time_command(&other));
}

#[test]
fn an_older_linux_guest_cannot_reinstall_the_version_it_has_but_can_take_a_newer_one() {
    let linux = Facts {
        guest: Some(Guest::Ubuntu),
        install_finished: true,
        install_put_driver_in: Some(true),
        installed: Some("0.1.9"),
        published: Some("0.1.9"),
        ..Facts::default()
    };
    assert_eq!(shown(&linux), [(Action::Reinstall, Some(SAME_VERSION_ON_OLDER_LINUX))]);
    let newer_out = Facts { published: Some("0.1.10"), ..linux.clone() };
    assert_eq!(shown(&newer_out), [(Action::Update, None), (Action::Reinstall, None)]);
    let with_task = Facts { start_task: true, ..linux };
    assert_eq!(shown(&with_task), [(Action::Reinstall, None)]);
    assert!(!needs_one_time_command(&with_task));
}

#[test]
fn an_older_windows_guest_keeps_its_buttons_and_needs_the_one_time_command() {
    let older = Facts { start_task: false, installed: None, ..windows() };
    assert_eq!(shown(&older), [(Action::Reinstall, None)]);
    assert!(needs_one_time_command(&older));
    assert!(!needs_one_time_command(&windows()));
}

#[test]
fn an_action_is_known_by_its_name() {
    for action in [Action::Install, Action::Update, Action::Reinstall] {
        assert_eq!(Action::from_name(action.name()), Some(action));
    }
    assert_eq!(Action::from_name("Update"), None);
}
