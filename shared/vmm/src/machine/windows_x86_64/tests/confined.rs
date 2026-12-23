// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The same guests in a process that has confined itself, each in a child of its own, as there is no way back.
//! Some are started as the service starts one too, in the machine's own container.

use std::ffi::OsStr;
use std::io::{self, Read, Seek};
use std::process::{Command, Stdio};

use super::*;
use crate::devices::BuiltinTpm2Backend;
use crate::hypervisor::whp::tests::load_the_window_system;
use crate::storage::{BlockFlushMode, open_raw_backend};
use guesthouse_jail::windows::{Handles, Jail};

mod whole;

const CHILD: &str = "machine::windows_x86_64::tests::confined::child";
/// Before what the child is to do, in its arguments. The test runner takes them for the names of more tests,
/// and has none by them.
const CASE: &str = "confined-case=";
const FOLDER: &str = "confined-folder=";
/// How long one may take, with a guest that hangs for as long as it is let.
const LIMIT: Duration = Duration::from_secs(120);
/// For what the program has beside the guest's memory.
const MEMORY: usize = 256 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Start {
    /// As the user starts one.
    Plain,
    /// In a container that is let at the files in the folder.
    Contained,
    /// The same after the machine lost its ID, and so in another container.
    UnderAnotherId,
}

/// A machine of this run alone, whose container shares nothing with that of another run.
fn machine() -> u128 {
    u128::from_be_bytes(*b"gh_vmm_test\0\0\0\0\0") + u128::from(std::process::id())
}

/// The arguments with which this program does nothing but one case of its `child` test.
fn for_child(case: &str, folder: &Path) -> [String; 6] {
    [
        CHILD.to_owned(),
        "--exact".into(),
        "--nocapture".into(),
        "--test-threads=1".into(),
        format!("{CASE}{case}"),
        format!("{FOLDER}{}", folder.display()),
    ]
}

/// Runs this program's own `child` test for one case, and returns what it said.
fn passes_in_a_child(case: &str, folder: &Path, start: Start) -> String {
    let program = std::env::current_exe().unwrap();
    let arguments = for_child(case, folder);
    let mut said = tempfile::tempfile().unwrap();
    let [out, err] = [said.try_clone().unwrap(), said.try_clone().unwrap()];
    let started = Instant::now();
    let ended = match start {
        Start::Plain => {
            let mut child = Command::new(program);
            let mut child =
                child.args(arguments).stdin(Stdio::null()).stdout(out).stderr(err).spawn().unwrap();
            loop {
                if let Some(status) = child.try_wait().unwrap() {
                    break status.code();
                }
                if started.elapsed() > LIMIT {
                    child.kill().unwrap();
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        Start::Contained | Start::UnderAnotherId => {
            // Windows gives no process an odd number, so that no other run has this one.
            let id = machine() + u128::from(start == Start::UnderAnotherId);
            let mut jail = Jail::for_machine(id, MEMORY);
            for file in std::fs::read_dir(folder).unwrap() {
                jail = jail.changes_alone(&file.unwrap().path());
            }
            // Where the test's kernel is. Nothing else of this process's environment gets there.
            for name in ["ProgramFiles", "GUESTHOUSE_TEST_KERNEL"] {
                if let Some(value) = std::env::var_os(name) {
                    jail = jail.variable(name, value);
                }
            }
            let arguments = arguments.each_ref().map(OsStr::new);
            let handles = Handles { stdin: None, stdout: Some(out.into()), stderr: Some(err.into()) };
            let child = jail.spawn(&program, &arguments, handles).unwrap();
            loop {
                if let Some(code) = child.try_wait().unwrap() {
                    break Some(code as i32);
                }
                if started.elapsed() > LIMIT {
                    child.kill().unwrap();
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    };
    let mut text = Vec::new();
    said.rewind().unwrap();
    said.read_to_end(&mut text).unwrap();
    let text = String::from_utf8_lossy(&text).into_owned();
    assert_eq!(ended, Some(0), "{case}, {start:?}, said:\n{text}");
    let container = if start == Start::Plain { "container=no" } else { "container=yes" };
    assert!(text.contains(container), "{case}, {start:?}, said:\n{text}");
    text
}

/// Does nothing unless a test here started this process for it.
#[test]
fn child() {
    let given = |name: &str| std::env::args().find_map(|given| given.strip_prefix(name).map(str::to_owned));
    let (Some(case), Some(folder)) = (given(CASE), given(FOLDER).map(PathBuf::from)) else { return };
    let place = Place { folder: &folder, confined: true };
    match case.as_str() {
        "restart" => copies_and_restarts(place, HypervMode::Off),
        "restart on a VMBus" => copies_and_restarts(place, HypervMode::On),
        "pause" => pauses_go_unnoticed(place, HypervMode::Off, ""),
        "pause on a VMBus" => pauses_go_unnoticed(place, HypervMode::On, ""),
        "throwaway" => copies_to_nowhere(place, HypervMode::Off),
        "trim" => trims(&folder),
        "tpm" => {
            let (end, log) = tpm::run_in(place, kernel().unwrap(), true);
            assert_eq!(end, ExitReason::PowerOff, "{log}");
            println!("left and found {:?}.", tpm::left_and_found(&log));
        }
        "firmware" => {
            let (end, wrote) = run_firmware(place);
            assert_eq!(end, ExitReason::PowerOff);
            println!("wrote {wrote:?}.");
        }
        "whole" if applied().contained() => assert_eq!(run_whole(&folder), Ok(ExitReason::PowerOff)),
        "whole" => {
            let refused = run_whole(&folder).unwrap_err();
            assert!(refused.contains("it can still read what the user can"), "{refused}");
            assert!(refused.ends_with("started in a container of its own"), "{refused}");
        }
        "whole stack" => whole::child(&folder),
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
    // The user's own files are out of reach only of a program that was started in a container.
    let theirs = std::fs::read(std::env::current_exe().unwrap());
    assert_eq!(theirs.is_err(), applied().contained());
}

/// With a kernel, where this PC can boot one. A child that didn't would not be confined either, and fail.
fn boots_in_a_child(case: &str, starts: &[Start]) {
    if !can_run() {
        return;
    }
    let _turn = one_at_a_time();
    for &start in starts {
        let folder = tempfile::tempdir().unwrap();
        // The files that it is let at have to be there.
        for name in FILES {
            std::fs::write(folder.path().join(name), "").unwrap();
        }
        passes_in_a_child(case, folder.path(), start);
        leaves_nothing_more_in(folder.path());
    }
}

#[test]
fn a_confined_machine_copies_half_a_disk_restarts_and_copies_the_rest() {
    boots_in_a_child("restart", &[Start::Plain, Start::Contained]);
    boots_in_a_child("restart on a VMBus", &[Start::Plain, Start::Contained]);
}

#[test]
fn a_confined_machine_does_not_notice_a_pause() {
    boots_in_a_child("pause", &[Start::Plain, Start::Contained]);
    boots_in_a_child("pause on a VMBus", &[Start::Plain, Start::Contained]);
}

/// Not in a container, where it can't make the file for what the guest writes.
#[test]
fn a_confined_machine_writes_to_a_throwaway_disk() {
    boots_in_a_child("throwaway", &[Start::Plain]);
}

const MIB: usize = 1 << 20;

fn trims(folder: &Path) {
    let path = folder.join("to.img");
    let (disk, _) = open_raw_backend(&path, "trimmed".into(), BlockFlushMode::Full, false, false).unwrap();
    confine();
    disk.discard(0, MIB as u64).unwrap();
    disk.write_zeroes(MIB as u64, MIB as u64, true).unwrap();
    disk.flush().unwrap();
}

/// A disk that takes up space only where something was written, which Windows can free, but not for a program
/// in a container. There a guest's discard does nothing, and its zeros are written out.
#[test]
fn a_confined_guest_can_trim_its_disk() {
    for start in [Start::Plain, Start::Contained] {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("to.img");
        std::fs::write(&path, vec![0x11; 3 * MIB]).unwrap();
        crate::os::set_sparse(&File::options().write(true).open(&path).unwrap()).unwrap();
        passes_in_a_child("trim", folder.path(), start);
        let left = std::fs::read(&path).unwrap();
        let discarded = if start == Start::Contained { 0x11 } else { 0 };
        for (at, byte) in [discarded, 0, 0x11].into_iter().enumerate() {
            assert!(left[at * MIB..][..MIB].iter().all(|&found| found == byte), "{start:?}, MiB {at}");
        }
    }
}

/// The container's line stays in the TPM's file when the machine ends. It keeps no later start out, wherever
/// that runs, and lets no container at the file that the machine isn't in any more.
#[test]
fn a_machine_keeps_its_tpm_in_a_container_out_of_it_and_in_another() {
    if !can_run() {
        return;
    }
    let (_turn, folder) = (one_at_a_time(), tempfile::tempdir().unwrap());
    let state = folder.path().join("tpm.state");
    BuiltinTpm2Backend::make_state(&state).unwrap();
    for name in ["console.log", "initrd"] {
        std::fs::write(folder.path().join(name), "").unwrap();
    }
    let ways = [Start::Contained, Start::Plain, Start::Contained, Start::UnderAnotherId, Start::Plain];
    for (n, &start) in ways.iter().enumerate() {
        let said = passes_in_a_child("tpm", folder.path(), start);
        let expected = format!("left and found ({}, 1).", usize::from(n == 0));
        assert!(said.contains(&expected), "start {n}, {start:?}: {said}");
    }
    // The first restarts once on the way.
    assert_eq!(tpm::starts(folder.path()), (ways.len() as u32 + 2, true));
}

fn firmware_in_a_child(start: Start) {
    finds_its_variable_after_a_reset(|folder| {
        std::fs::write(folder.join("console.log"), "").unwrap();
        let said = passes_in_a_child("firmware", folder, start);
        let wrote = std::fs::read(folder.join("console.log")).unwrap();
        assert!(said.contains(&format!("wrote {wrote:?}.")), "{said}");
        (ExitReason::PowerOff, wrote)
    });
}

#[test]
fn confined_firmware_keeps_its_variable_for_the_next_process() {
    firmware_in_a_child(Start::Plain);
    firmware_in_a_child(Start::Contained);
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

    let said = passes_in_a_child("without a part", folder.path(), Start::Plain);
    assert!(said.contains("sandbox=partial container=no cannot=[start programs, "), "{said}");
    assert!(said.contains("still_can=[call the window system ("), "{said}");
    assert_eq!(std::fs::read(folder.path().join("console.log")).unwrap(), b"", "the guest ran");

    let said = passes_in_a_child("whole", folder.path(), Start::Plain);
    assert!(said.contains("sandbox=partial container=no cannot=[start programs, "), "{said}");
    assert_eq!(std::fs::read(folder.path().join("console.log")).unwrap(), b"", "the guest ran");

    // The second one finds what the first wrote.
    for wrote in [&[b'R', 0xff, b'R', b'V'][..], b"RV"] {
        let said = passes_in_a_child("whole", folder.path(), Start::Contained);
        assert!(said.contains("guesthouse-vmm: sandbox=applied container=yes "), "{said}");
        assert_eq!(std::fs::read(folder.path().join("console.log")).unwrap(), wrote);
    }
}
