//! take-over-display.ps1, alone and as the console's work runs it (console.ps1), over a stand-in for
//! Guesthouse's program: a shell script that writes down what it was asked and says a line. On Windows
//! the program's own tests run the script with the program (guest/windows/app/tests/take_over.rs).
#![cfg(unix)]

use crate::{Said, Scratch, guest_script, quote, run, shell};
use std::fs;
use std::os::unix::fs::PermissionsExt;

const SAYS: &str = "2026-12-11T20:42:56 our display's device is none, leaving things as they are";

/// A guest with the display driver's script, at the size its install left, and a program that ends with
/// this code, if any.
fn guest(program: Option<i32>) -> Scratch {
    let guest = Scratch::new();
    fs::create_dir_all(guest.path("pf/Guesthouse/idd")).unwrap();
    fs::create_dir_all(guest.path("pd/Guesthouse")).unwrap();
    let script = guest_script("../drivers/windows-display/setup/take-over-display.ps1");
    fs::copy(script, guest.path("pf/Guesthouse/idd/take-over-display.ps1")).unwrap();
    fs::write(guest.path("pd/Guesthouse/take-over.txt"), "2560 1440 120\r\n").unwrap();
    if let Some(code) = program {
        let program = guest.path("pf/Guesthouse/guesthouse-guest.exe");
        let asked = guest.path("asked").display().to_string();
        let says = if code == 0 { format!("echo \"{SAYS}\"") } else { "echo usage >&2".into() };
        fs::write(&program, format!("#!/bin/sh\necho \"$*\" >> '{asked}'\n{says}\nexit {code}\n")).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    }
    guest
}

fn asks(guest: &Scratch, script: &str) -> Said {
    let folders = format!(
        "$env:ProgramFiles = {}\n$env:ProgramData = {}",
        quote(&guest.path("pf")),
        quote(&guest.path("pd"))
    );
    let said = run(shell().unwrap(), &format!("{folders}\n{script}"));
    assert_eq!(said.code, Some(0), "{said}");
    said
}

fn asked(guest: &Scratch) -> String {
    fs::read_to_string(guest.path("asked")).unwrap_or_default()
}

fn take_over(guest: &Scratch) -> String {
    format!("& {}", quote(&guest.path("pf/Guesthouse/idd/take-over-display.ps1")))
}

#[test]
fn the_program_takes_over_at_the_size_it_is_given() {
    if shell().is_none() {
        return;
    }
    let guest = guest(Some(0));
    let said = asks(&guest, &format!("$said = @({} 1280 720 60)\n$said", take_over(&guest)));
    assert_eq!(said.lines(), [SAYS], "{said}");
    asks(&guest, &take_over(&guest));
    assert_eq!(asked(&guest), "take-over 1280 720 60\ntake-over 1920 1080 60\n");
}

#[test]
fn the_console_s_work_has_it_done_at_the_size_the_install_left() {
    if shell().is_none() {
        return;
    }
    let guest = guest(Some(0));
    let said = asks(&guest, &format!("& {}", quote(&guest_script("console.ps1"))));
    assert_eq!(said.lines(), [SAYS], "{said}");
    assert_eq!(asked(&guest), "take-over 2560 1440 120\n");
}

/// A guest whose tools couldn't be updated: the displays stay, and the console's log says why.
#[test]
fn a_program_that_is_missing_or_too_old_is_said() {
    if shell().is_none() {
        return;
    }
    for (program, why) in [
        (None, "guesthouse-guest.exe is missing, leaving the displays as they are"),
        (Some(64), "guesthouse-guest.exe can't take over the displays (64): update Guesthouse Tools"),
    ] {
        let guest = guest(program);
        let said = asks(&guest, &take_over(&guest));
        let lines = said.lines();
        assert!(lines.len() == 1 && lines[0].ends_with(why), "{said}");
    }
}
