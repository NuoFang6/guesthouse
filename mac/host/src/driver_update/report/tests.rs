// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
use super::*;

#[test]
fn each_result_shape_is_read_and_the_last_one_counts() {
    let said = "guesthouse: start task 1\n\
                guesthouse: graphics-driver restart 0.3.107\n\
                guesthouse: start task 1\n\
                guesthouse: graphics-driver ok 0.3.107\n";
    let heard = parse(said, false);
    assert_eq!(heard.start_task, Some(1));
    assert_eq!(heard.outcome, Some(Outcome::Installed { version: Some("0.3.107".into()) }));
    assert_eq!(heard.installed_version(), Some("0.3.107"));
}

#[test]
fn a_failure_keeps_its_code_and_the_version_still_in_place() {
    let heard = parse("guesthouse: graphics-driver failed 0x800b0109 0.3.103\n", false);
    assert_eq!(
        heard.outcome,
        Some(Outcome::Failed { code: "0x800b0109".into(), still: Some("0.3.103".into()) })
    );
    assert_eq!(heard.installed_version(), Some("0.3.103"));
    let none_in_place = parse("guesthouse: graphics-driver failed 0xnostore\n", false);
    assert_eq!(none_in_place.outcome, Some(Outcome::Failed { code: "0xnostore".into(), still: None }));
    assert_eq!(none_in_place.installed_version(), None);
}

#[test]
fn the_status_files_padding_and_windows_line_endings_are_not_part_of_a_line() {
    let said = "guesthouse: graphics-driver ok 0.3.107\r\n\0\0\0\0";
    assert_eq!(parse(said, false).installed_version(), Some("0.3.107"));
}

#[test]
fn anything_not_exactly_one_of_our_lines_is_passed_over() {
    for line in [
        "guesthouse: graphics-driver ok 0.3",
        "guesthouse: graphics-driver ok 0.3.107 extra",
        "guesthouse: graphics-driver ok 0.3.107.0",
        "guesthouse: graphics-driver ok v0.3.107",
        "guesthouse: graphics-driver installed 0.3.107",
        "guesthouse: graphics-driver failed 0x800B0109 0.3.103",
        "guesthouse: graphics-driver failed ../../etc 0.3.103",
        "guesthouse: graphics-driver failed 0xthisiswaytoolongforacode1 0.3.103",
        "guesthouse:  graphics-driver ok 0.3.107",
        "say guesthouse: graphics-driver ok 0.3.107",
        "guesthouse: clipboard ok 0.3.107",
        "guesthouse: start task one",
        "guesthouse: start task",
    ] {
        assert_eq!(parse(line, true), Heard::default(), "{line}");
    }
    let long = format!("guesthouse: graphics-driver failed {} 0.3.103", "a".repeat(200));
    assert_eq!(parse(&long, true), Heard::default());
}

#[test]
fn an_older_linux_guests_words_count_only_when_asked_for_and_when_nothing_newer_was_said() {
    let older = "guesthouse: driver installed\n";
    assert_eq!(parse(older, false).outcome, None);
    assert_eq!(parse(older, true).outcome, Some(Outcome::Installed { version: None }));
    let failed = "guesthouse: driver failed packages\n";
    assert_eq!(parse(failed, true).outcome, Some(Outcome::Failed { code: "packages".into(), still: None }));
}

#[test]
fn the_packages_own_code_replaces_the_services_exit_code() {
    let said = "guesthouse: driver failed headers\n\
                guesthouse: driver failed exit-1\n\
                guesthouse: graphics-driver failed exit-1 0.1.8\n";
    assert_eq!(
        parse(said, true).outcome,
        Some(Outcome::Failed { code: "headers".into(), still: Some("0.1.8".into()) })
    );
}

#[test]
fn a_first_start_says_the_version_in_place() {
    let said = format!("{} 0.3.103\nguesthouse: first start ok\n", version_line_start());
    let heard = parse(&said, false);
    assert_eq!(heard.version.as_deref(), Some("0.3.103"));
    assert_eq!(heard.outcome, None);
    assert_eq!(heard.installed_version(), Some("0.3.103"));
}
