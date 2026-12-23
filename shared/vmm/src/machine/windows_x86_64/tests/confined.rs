// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The same guests in a process that has confined itself, each in a child of its own, as there is no way back.

use std::io;
use std::process::{Command, Output, Stdio};

use super::*;
use crate::hypervisor::whp::tests::load_the_window_system;

/// What the child is to do, and in which folder.
const CASE: &str = "GUESTHOUSE_TEST_CONFINED_CASE";
const FOLDER: &str = "GUESTHOUSE_TEST_CONFINED_FOLDER";
const CHILD: &str = "machine::windows_x86_64::tests::confined::child";
/// How long one may take, with a guest that hangs for as long as it is let.
const LIMIT: Duration = Duration::from_secs(120);

/// Runs this program's own `child` test for one case, and returns what it said.
fn in_a_child(case: &str, folder: &Path) -> Output {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([CHILD, "--exact", "--nocapture", "--test-threads=1"])
        .envs([(CASE, case.as_ref()), (FOLDER, folder.as_os_str())])
        .env_remove("GUESTHOUSE_TEST_CONSOLE")
        .env_remove("GUESTHOUSE_JAIL")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let started = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if started.elapsed() > LIMIT {
            child.kill().unwrap();
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    child.wait_with_output().unwrap()
}

fn passes_in_a_child(case: &str, folder: &Path) -> String {
    let output = in_a_child(case, folder);
    let said = String::from_utf8_lossy(&[output.stdout, output.stderr].concat()).into_owned();
    assert!(output.status.success(), "{case} ended with {} and said:\n{said}", output.status);
    said
}

/// Does nothing unless a test here started this process for it.
#[test]
fn child() {
    let Some(case) = std::env::var_os(CASE) else { return };
    let folder = PathBuf::from(std::env::var_os(FOLDER).unwrap());
    let place = Place { folder: &folder, confined: true };
    match case.to_str().unwrap() {
        "restart" => copies_and_restarts(place, HypervMode::Off),
        "restart on a VMBus" => copies_and_restarts(place, HypervMode::On),
        "pause" => pauses_go_unnoticed(place, HypervMode::Off, ""),
        "pause on a VMBus" => pauses_go_unnoticed(place, HypervMode::On, ""),
        "throwaway" => copies_to_nowhere(place, HypervMode::Off),
        "firmware" => {
            let (end, wrote) = run_firmware(place);
            assert_eq!(end, ExitReason::PowerOff);
            println!("wrote {wrote:?}.");
        }
        "whole" => assert_eq!(run_whole(&folder), Ok(ExitReason::PowerOff)),
        "without a part" => {
            load_the_window_system();
            let refused = run_whole(&folder).unwrap_err();
            assert!(refused.contains("it can still call the window system"), "{refused}");
        }
        case => panic!("{case}"),
    }
    is_confined(&folder);
}

/// What `guesthouse-vmm` does with `--require-sandbox 1`, on the firmware's files.
fn run_whole(folder: &Path) -> Result<ExitReason, String> {
    Machine::run(MachineConfig {
        cpus: 1,
        memory_mb: 64,
        no_net: true,
        code_path: folder.join("code.fd"),
        vars_path: folder.join("vars.fd"),
        console_log: Some(folder.join("console.log")),
        require_sandbox: true,
        ..MachineConfig::default()
    })
}

/// That what ran before this really was. The jail's own tests try all the rest.
fn is_confined(folder: &Path) {
    let made = std::fs::write(folder.join("new"), "");
    assert_eq!(made.map_err(|e| e.kind()), Err(io::ErrorKind::PermissionDenied));
    let started = Command::new(std::env::current_exe().unwrap()).arg("--list").output();
    assert!(started.is_err(), "it can start a program");
}

/// With a kernel, where this PC can boot one. A child that didn't would not be confined either, and fail.
fn boots_in_a_child(case: &str) {
    let (_turn, folder) = (one_at_a_time(), tempfile::tempdir().unwrap());
    if can_run() {
        passes_in_a_child(case, folder.path());
    }
}

#[test]
fn a_confined_machine_copies_half_a_disk_restarts_and_copies_the_rest() {
    boots_in_a_child("restart");
    boots_in_a_child("restart on a VMBus");
}

#[test]
fn a_confined_machine_does_not_notice_a_pause() {
    boots_in_a_child("pause");
    boots_in_a_child("pause on a VMBus");
}

#[test]
fn a_confined_machine_writes_to_a_throwaway_disk() {
    boots_in_a_child("throwaway");
}

#[test]
fn confined_firmware_keeps_its_variable_for_the_next_process() {
    finds_its_variable_after_a_reset(|folder| {
        let said = passes_in_a_child("firmware", folder);
        let wrote = std::fs::read(folder.join("console.log")).unwrap();
        assert!(said.contains(&format!("wrote {wrote:?}.")), "{said}");
        (ExitReason::PowerOff, wrote)
    });
}

#[test]
fn a_required_sandbox_is_whole_or_the_guest_does_not_start() {
    if WhpPartition::available().is_err() {
        skipped("no hypervisor");
        return;
    }
    let (_turn, folder) = (one_at_a_time(), tempfile::tempdir().unwrap());
    std::fs::write(folder.path().join("code.fd"), firmware()).unwrap();
    std::fs::write(folder.path().join("vars.fd"), [0xff; 4096]).unwrap();

    let said = passes_in_a_child("without a part", folder.path());
    assert!(said.contains("sandbox=partial cannot=[start programs, "), "{said}");
    assert!(said.contains("still_can=[call the window system ("), "{said}");
    assert_eq!(std::fs::read(folder.path().join("console.log")).unwrap(), b"", "the guest ran");

    let said = passes_in_a_child("whole", folder.path());
    assert!(said.contains("guesthouse-vmm: sandbox=applied cannot=[start programs, "), "{said}");
    assert_eq!(std::fs::read(folder.path().join("console.log")).unwrap(), [0xff, b'V']);
}
