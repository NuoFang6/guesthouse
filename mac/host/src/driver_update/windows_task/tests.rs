// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
use super::*;
use crate::driver_update::report::{self, Outcome};

/// Whether a `@NAME@` placeholder was left in a script. PowerShell's own `@(...)` and `@arguments`
/// are not placeholders.
fn has_placeholder(script: &str) -> bool {
    script.split('@').skip(1).any(|after| {
        let name = after.bytes().take_while(|b| b.is_ascii_uppercase() || *b == b'_').count();
        name > 0 && after.as_bytes().get(name) == Some(&b'@')
    })
}

#[test]
fn the_one_time_command_is_this_and_nothing_longer() {
    assert_eq!(
        ONE_TIME_COMMAND,
        r#"powershell -ExecutionPolicy Bypass -File "$((Get-Volume -FileSystemLabel RUXN).DriveLetter):\guesthouse-start.ps1" -Register"#
    );
    assert!(ONE_TIME_COMMAND.contains(STICK_LABEL));
    assert!(ONE_TIME_COMMAND.contains(START_TASK_FILE));
}

#[test]
fn the_task_registers_itself_to_run_at_every_start_as_system() {
    let script = start_task_script();
    assert!(script.starts_with("# Guesthouse's start-time task"));
    assert!(script.contains("param([switch]$Register)"));
    assert!(script.contains("New-ScheduledTaskTrigger -AtStartup"));
    assert!(script.contains("-User 'SYSTEM' -RunLevel Highest"));
    assert!(script.contains(&format!("-ExecutionTimeLimit (New-TimeSpan -Minutes {TASK_LIMIT_MINUTES})")));
    assert!(script.contains(r"$Self = Join-Path $Folder 'guesthouse-start.ps1'"));
    assert!(!has_placeholder(&script), "every placeholder is filled");
}

#[test]
fn the_task_waits_a_bounded_time_for_the_stick_and_otherwise_does_nothing() {
    let script = start_task_script();
    assert!(script.contains(&format!("$StickWaitSeconds = {STICK_WAIT_SECONDS}")));
    assert!(script.contains("for ($i = 0; $i -lt $StickWaitSeconds; $i++)"));
    assert!(script.contains("Get-Volume -FileSystemLabel 'RUXN'"));
    assert!(script.contains("if (-not $d) { exit 0 }"));
}

#[test]
fn the_task_never_takes_a_mounted_disc_image_for_the_stick() {
    // Anyone signed in to Windows may mount an ISO, whatever its label, and the task is SYSTEM.
    let script = start_task_script();
    let find = script.split("function Find-Stick").nth(1).unwrap().split("\n}\n").next().unwrap();
    assert!(find.contains("Where-Object { $_.DriveLetter -and $_.DriveType -ne 'CD-ROM' }"), "{find}");
    assert_eq!(script.matches("Get-Volume -FileSystemLabel").count(), 1, "one way to find the stick");
}

#[test]
fn the_task_runs_each_listed_entry_once_and_passes_on_only_that_entrys_result() {
    let script = start_task_script();
    assert!(script.contains(r"$runFile = '{0}:\GHRUN.TXT' -f $d"));
    assert!(script.contains(r"'{0}:\GHSTAT.TXT' -f $d"));
    assert!(script.contains(r#"$result -cne "guesthouse: $name""#));
    // A final result from an earlier start means done; a restart means check again.
    assert!(script.contains(r#"$_.StartsWith("$result ok ") -or $_.StartsWith("$result failed ")"#));
    assert!(script.contains("$arguments += '-AfterRestart'"));
    assert!(script.contains(r#"Where-Object { $_.StartsWith("$result ") }"#));
    assert!(script.contains(r#"$line = "$result failed 0xnoresult""#));
    assert!(script.contains(&format!("Say $d 'guesthouse: start task {START_TASK_VERSION}'")));
    assert!(script.contains("shutdown.exe /r"));
    // The task never turns Windows off.
    assert!(!script.contains("/s ") && !script.contains("Stop-Computer"));
}

#[test]
fn the_drivers_entry_checks_the_store_and_the_running_version_before_it_says_ok() {
    let script = graphics_driver_script("0.3.107");
    assert!(script.contains("$Want = '0.3.107'"));
    assert!(script.contains("$Result = 'guesthouse: graphics-driver'"));
    assert!(
        script.contains(
            r"-FilePath ('{0}:\guesthouse-guest-setup.exe' -f $Drive) -ArgumentList '--silent' -Wait"
        )
    );
    assert!(script.contains("-Filter 'ruxnwddm-full.inf_*'"));
    assert!(script.contains("DriverVer"));
    assert!(script.contains("VEN_1AF4&DEV_10F1"));
    assert!(!script.contains("VEN_106B"));
    assert!(script.contains(&format!("$problem -eq {NEEDS_RESTART_PROBLEM}")));
    assert!(script.contains(&format!("$code -ne {RESTART_PENDING_EXIT}")));
    let ok = script.find(r#""$Result ok $Want""#).unwrap();
    let store = script.find("if (-not (Test-InStore))").unwrap();
    assert!(
        store < script.rfind(r#""$Result ok $Want""#).unwrap() && ok < store,
        "after a restart only the check runs"
    );
    assert!(script.contains(r#""$Result restart $Want""#));
    assert!(script.contains("0xnostore $now"), "a failure says the version still in place");
    assert!(!has_placeholder(&script), "every placeholder is filled");
}

#[test]
fn every_line_the_drivers_entry_can_say_is_one_the_mac_reads() {
    for (line, outcome) in [
        ("guesthouse: graphics-driver ok 0.3.107", Outcome::Installed { version: Some("0.3.107".into()) }),
        ("guesthouse: graphics-driver restart 0.3.107", Outcome::NeedsRestart { version: "0.3.107".into() }),
        (
            "guesthouse: graphics-driver failed 0x800b0109 0.3.103",
            Outcome::Failed { code: "0x800b0109".into(), still: Some("0.3.103".into()) },
        ),
        (
            "guesthouse: graphics-driver failed 0xnotloaded",
            Outcome::Failed { code: "0xnotloaded".into(), still: None },
        ),
        (
            "guesthouse: graphics-driver failed 0xproblem-1",
            Outcome::Failed { code: "0xproblem-1".into(), still: None },
        ),
    ] {
        assert_eq!(report::parse(line, false).outcome, Some(outcome), "{line}");
    }
}

#[test]
fn the_version_function_keeps_three_of_the_inf_versions_four_numbers() {
    let function = driver_version_function();
    assert!(function.starts_with("function Get-GuesthouseDriverVersion {"));
    assert!(function.contains(r"'^(\d+)\.(\d+)\.(\d+)'"));
    assert!(function.contains("Win32_PnPSignedDriver"));
}

#[test]
fn the_task_keeps_its_folder_for_system_and_administrators_before_it_looks_for_a_stick() {
    // ProgramData lets every account add files to a new folder, and SYSTEM runs this one's scripts.
    let script = start_task_script();
    let lock = script.find("icacls.exe $dir /inheritance:r").expect("the folder is locked");
    assert!(script.contains(crate::guest_channel::scripts::WIN_LOCK_FOLDER));
    assert!(lock < script.find("Copy-Item").unwrap());
    assert!(lock < script.find("$d = Find-Stick").unwrap(), "also at a start with no stick");
    assert!(lock > script.find("if ($Register) {").unwrap(), "after the folder is made");
    for rule in ["'*S-1-5-18:(OI)(CI)F'", "'*S-1-5-32-544:(OI)(CI)F'", "'*S-1-5-32-545:(OI)(CI)RX'"] {
        assert!(script.contains(rule), "{rule}");
    }
    assert!(!script.contains("S-1-1-0") && !script.contains("Everyone"), "nobody else is named");
}
