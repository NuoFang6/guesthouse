//! session.ps1, which the host's scripts reach the users' desktops with, over a stand-in for
//! Guesthouse's program: a shell script that writes down what it was asked and answers from a file. On
//! Windows the program's own tests run it with the program (guest/windows/app/tests/session.rs).
#![cfg(unix)]

use crate::{Said, Scratch, guest_script, quote, run, shell};
use std::fs;
use std::os::unix::fs::PermissionsExt;

/// A guest with that program, or without it.
struct Guest(Scratch);

impl Guest {
    fn new() -> Self {
        let scratch = Scratch::new();
        fs::create_dir_all(scratch.path("pf/Guesthouse")).unwrap();
        fs::create_dir_all(scratch.path("pd/Guesthouse/keys")).unwrap();
        Self(scratch)
    }

    fn answering(answer: &str, code: i32) -> Self {
        let guest = Self::new();
        let (scratch, program) = (&guest.0, guest.0.path("pf/Guesthouse/guesthouse-guest.exe"));
        fs::write(scratch.path("answer"), answer).unwrap();
        let folder = scratch.path("").display().to_string();
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{folder}asked'\ncat > '{folder}input'\ncat '{folder}answer'\nexit {code}\n"
        );
        fs::write(&program, script).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        guest
    }

    fn run(&self, script: &str) -> Said {
        let said = run(
            shell().unwrap(),
            &format!(
                "$ErrorActionPreference = 'Stop'\n[Console]::OutputEncoding = [Text.Encoding]::UTF8\n\
                 $env:ProgramFiles = {}\n$env:ProgramData = {}\n. {}\n{script}",
                quote(&self.0.path("pf")),
                quote(&self.0.path("pd")),
                quote(&guest_script("session.ps1"))
            ),
        );
        assert_eq!(said.code, Some(0), "{said}");
        said
    }

    fn asked(&self) -> Vec<String> {
        let asked = fs::read_to_string(self.0.path("asked")).unwrap_or_default();
        asked.lines().map(str::to_owned).collect()
    }
}

/// As linux/app-core's desktop.rs and older hosts read the answer.
const HOST: &str = "if ($r.Ran) { \"session user $($r.User)\"; $r.Output } elseif ($r.Nobody) { 'nobody' } else { \"not run: $($r.Trouble)\" }";

#[test]
fn a_script_s_output_comes_back_whole_with_whose_it_was() {
    if shell().is_none() {
        return;
    }
    let guest = Guest::answering("ran 2 7\nWIN\\Zoë\nscreen 1920x1080\r\n\r\nran 1 0\n✓", 0);
    let file = r"C:\Program Files\Guesthouse\display.ps1";
    let said = guest.run(&format!("$r = Invoke-SessionScript -File '{file}' -Seconds 25\n{HOST}\n\"code $($r.Code) session $($r.Session)\""));
    let lines = ["session user WIN\\Zoë", "screen 1920x1080", "ran 1 0", "✓", "code 7 session 2"];
    assert_eq!(said.lines(), lines, "{said}");
    assert_eq!(guest.asked(), ["in-session script 25"]);
    assert_eq!(fs::read_to_string(guest.0.path("input")).unwrap(), file);
}

/// share-start.ps1 names the time and plugin-payload.ps1 gives it second. A command goes on the
/// program's input, so no quote in it and no length matters.
#[test]
fn a_command_goes_as_it_is() {
    if shell().is_none() {
        return;
    }
    let guest = Guest::answering("ran 1 0\nWIN\\Al\n", 0);
    let said = guest.run(
        "$map = \"'é' `\"two`\" words`n\" + ('x' * 50000)\n[void](Invoke-SessionCommand $map -Seconds 20)\n$r = Invoke-SessionCommand $map 10\n\"$($r.Ran) [$($r.Output)] $($r.Code)\"",
    );
    assert_eq!(said.lines(), ["True [] 0"], "{said}");
    assert_eq!(guest.asked(), ["in-session command 20", "in-session command 10"]);
    let input = fs::read_to_string(guest.0.path("input")).unwrap();
    assert_eq!(input, format!("'é' \"two\" words\n{}", "x".repeat(50_000)));
}

#[test]
fn what_did_not_run_is_told_apart_as_the_host_reads_it() {
    if shell().is_none() {
        return;
    }
    let ask = format!("$r = Invoke-SessionScript -File 'x' -Seconds 5\n{HOST}");
    for (answer, code, told) in [
        ("nobody\nnobody is logged in", 0, "nobody"),
        ("not\nthe service didn't answer", 0, "not run: the service didn't answer"),
        ("", 64, "not run: guesthouse-guest.exe doesn't know this (64): update Guesthouse Tools"),
    ] {
        let said = Guest::answering(answer, code).run(&ask);
        assert_eq!(said.last(), told, "{said}");
    }
    let said = Guest::new().run(&ask);
    let missing = "not run: guesthouse-guest.exe is missing, which the next start of the VM puts back";
    assert_eq!(said.last(), missing, "{said}");
}

/// The host reads the last line. Both ends keep to one deadline, which the stop used some of.
#[test]
fn a_helper_is_stopped_and_started_inside_the_hosts_wait() {
    if shell().is_none() {
        return;
    }
    let key = "00112233445566778899aabbccddeeff";
    let guest = Guest::answering(&format!("started {key}"), 0);
    let said = guest.run(
        "$helperDeadline = New-HelperDeadline 40\nStop-ViewerHelper files 2000 $helperDeadline\n\
         Start-ViewerHelper -Name files -Port 8767 -Deadline $helperDeadline -Tell:$true\n\
         Start-ViewerHelper -Name clipboard -Port 8766 -Deadline $helperDeadline -Sta\n\
         $late = New-HelperDeadline 5\nStart-ViewerHelper -Name files -Port 8767 -Deadline $late\n\
         [void](Send-SessionRequest 'quit')",
    );
    assert_eq!(said.lines(), vec![format!("started {key}"); 3], "{said}");
    let asked = guest.asked();
    let left = |line: &str, at: usize| line.split(' ').nth(at).unwrap().parse::<u32>().unwrap();
    assert!(asked[0].starts_with("in-session stop files 2000 "), "{asked:?}");
    assert!(asked[1].starts_with("in-session start files 8767 ") && asked[1].ends_with(" tell"), "{asked:?}");
    assert!(asked[2].starts_with("in-session start clipboard 8766 ") && asked[2].split(' ').count() == 5);
    let times = [left(&asked[0], 4), left(&asked[1], 4), left(&asked[2], 4)];
    assert!(times[0] <= 35_000 && times[0] > 25_000, "{times:?}");
    assert!(times.windows(2).all(|pair| pair[1] < pair[0]), "{times:?}");
    assert_eq!(asked[3], "in-session start files 8767 0", "none left is none");
    assert_eq!(asked[4], "in-session quit");
}

#[test]
fn a_helper_that_can_not_be_asked_for_says_so_and_a_stop_throws_nothing() {
    if shell().is_none() {
        return;
    }
    let said = Guest::new().run(
        "Stop-ViewerHelper files\n[void](Send-SessionRequest 'quit')\n\"user [$(Get-SessionUser)]\"\n\"key [$(Get-ViewerHelperKey files)]\"\nStart-ViewerHelper -Name files -Port 8767",
    );
    let why = "not started: guesthouse-guest.exe is missing, which the next start of the VM puts back";
    assert_eq!(said.lines(), ["user []", "key []", why], "{said}");
}

#[test]
fn the_user_and_a_helpers_key_are_read() {
    if shell().is_none() {
        return;
    }
    let guest = Guest::answering("WIN\\Al", 0);
    fs::write(guest.0.path("pd/Guesthouse/keys/clipboard.key"), "00aa\r\n").unwrap();
    let said = guest.run("Get-SessionUser\nGet-ViewerHelperKey clipboard");
    assert_eq!(said.lines(), [r"WIN\Al", "00aa"], "{said}");
    assert_eq!(guest.asked(), ["in-session user"]);
}
