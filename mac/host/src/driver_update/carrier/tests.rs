// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
use super::*;

#[test]
fn the_list_names_the_request_and_each_entry_with_its_file_and_result_line() {
    let text = text("1764460800-update", &[GRAPHICS_DRIVER]).unwrap();
    assert_eq!(
        text,
        "# Guesthouse: what this machine's start-time task runs from this disk.\r\n\
         request 1764460800-update\r\n\
         run\tgraphics-driver\tguesthouse-graphics-driver.ps1\tguesthouse: graphics-driver\r\n"
    );
}

#[test]
fn a_list_for_linux_carries_only_the_request() {
    let text = text("1764460800-reinstall", &[]).unwrap();
    assert!(text.ends_with("request 1764460800-reinstall\r\n"));
}

#[test]
fn a_request_or_entry_that_the_guests_checks_would_refuse_is_refused_here() {
    assert!(text("1764460800 update", &[]).is_err());
    assert!(text("../x", &[]).is_err());
    assert!(text(&"1".repeat(41), &[]).is_err());
    let bad_file = Entry { name: "clipboard", file: "clip.exe" };
    assert!(text("1-install", &[bad_file]).is_err());
    let bad_name = Entry { name: "Clipboard", file: "clip.ps1" };
    assert!(text("1-install", &[bad_name]).is_err());
    assert_eq!(request_id(17, "install"), "17-install");
    assert!(is_request(&request_id(1_764_460_800, "reinstall")));
}
