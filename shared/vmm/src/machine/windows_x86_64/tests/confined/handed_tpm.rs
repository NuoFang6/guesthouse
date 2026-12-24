// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The full TPM of a VMM in a container. Whoever starts the VMM starts it before, which is this test here and
//! otherwise the service, and only its pipes get into the container.

use std::os::windows::fs::OpenOptionsExt;

use guesthouse_jail::windows::Jailed;
use guesthouse_tpm::windows::{BesideVmm, open_alone, start};

use super::super::tpm::{STORED, full_tpm, left_and_found, run_with, starts};
use super::*;

/// What the VMM is told of the TPM, and what it isn't: where the state is.
const HANDLES: &str = "GH_VMM_TEST_TPM_HANDLES";
const STATE: &str = "GH_VMM_TEST_TPM_STATE";

/// The VMM's process.
pub(super) fn child(place: Place, then_restart: bool) {
    let state = PathBuf::from(std::env::var_os(STATE).unwrap());
    let is_kept_from_the_state = || {
        for options in [File::options().read(true), File::options().write(true)] {
            let opened = options.share_mode(7).open(&state).map(drop);
            assert_eq!(opened.map_err(|e| e.kind()), Err(io::ErrorKind::PermissionDenied));
        }
    };
    is_kept_from_the_state();
    let handles = std::env::var(HANDLES).unwrap();
    let tpm = MachineConfig { tpm_handles: Some(handles.clone()), ..MachineConfig::default() };
    let (end, log) = run_with(place, kernel().unwrap(), then_restart, tpm);
    is_kept_from_the_state();
    assert_eq!(end, ExitReason::PowerOff, "{log}");
    // The numbers may be other handles' by now.
    assert!(crate::os::tpm_handles(&handles).is_err());
    println!("left and found {:?}.", left_and_found(&log));
}

/// A machine whose TPM's state is where its container isn't let at.
struct Handed {
    program: PathBuf,
    folder: tempfile::TempDir,
    elsewhere: tempfile::TempDir,
}

/// One start of it. The VMM first, as the TPM waits for its end.
struct Started {
    vmm: Jailed,
    tpm: BesideVmm,
    said: File,
}

impl Handed {
    fn new() -> Option<Self> {
        let program = full_tpm()?;
        if !can_run() {
            return None;
        }
        let (folder, elsewhere) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        for name in ["console.log", "initrd"] {
            std::fs::write(folder.path().join(name), "").unwrap();
        }
        let handed = Self { program, folder, elsewhere };
        Tpm(Some(&handed.program)).make_state(&handed.state());
        Some(handed)
    }

    fn state(&self) -> PathBuf {
        self.elsewhere.path().join("tpm.state")
    }

    fn start(&self, case: &str) -> Started {
        let state = open_alone(&self.state()).unwrap();
        let (tpm, for_vmm) = start(&self.program, state).unwrap().for_vmm().unwrap();
        let (handles, option) = for_vmm.into_parts();
        let mut jail = Jail::for_machine(machine(), MEMORY).variable(HANDLES, option);
        jail = jail.variable(STATE, self.state());
        for file in std::fs::read_dir(self.folder.path()).unwrap() {
            jail = jail.changes_alone(&file.unwrap().path());
        }
        for name in ["ProgramFiles", "GUESTHOUSE_TEST_KERNEL"] {
            if let Some(value) = std::env::var_os(name) {
                jail = jail.variable(name, value);
            }
        }
        let (said, [out, err]) = for_its_words();
        let standard = Handles { stdin: None, stdout: Some(out.into()), stderr: Some(err.into()) };
        let arguments = for_child(case, self.folder.path());
        let program = std::env::current_exe().unwrap();
        let vmm = jail.spawn_with(&program, &arguments.each_ref().map(OsStr::new), standard, handles);
        Started { vmm: vmm.unwrap(), tpm, said }
    }

    /// How often the guest left something in the TPM and found it there, in one start to its own end.
    fn runs_through(&self) -> String {
        let started = self.start("handed tpm");
        started.until("the VMM goes on", || started.vmm.try_wait().unwrap().is_some());
        let words = started.words();
        assert_eq!(started.vmm.wait().unwrap(), 0, "{words}");
        assert!(words.contains("container=yes"), "{words}");
        // The machine's end waits for that of its TPM.
        assert!(started.tpm.has_ended(), "{words}");
        let found = words.split_once("left and found ").and_then(|(_, after)| after.split_once('.'));
        found.unwrap_or_else(|| panic!("{words}")).0.to_owned()
    }

    /// A start whose guest has left something in the TPM, and waits.
    fn waits(&self) -> Started {
        let started = self.start("handed tpm, waits");
        let console = self.folder.path().join("console.log");
        let log = || String::from_utf8_lossy(&std::fs::read(&console).unwrap()).into_owned();
        started.until("the guest leaves nothing in the TPM", || {
            // It never ends by itself once it has.
            assert_eq!(started.vmm.try_wait().unwrap(), None, "{}\n{}", started.words(), log());
            log().contains(STORED.trim_end())
        });
        started
    }
}

impl Started {
    fn words(&self) -> String {
        String::from_utf8_lossy(&all_of(&self.said)).into_owned()
    }

    fn until(&self, what: &str, is_so: impl Fn() -> bool) {
        let since = Instant::now();
        while !is_so() {
            assert!(since.elapsed() < LIMIT, "{what}:\n{}", self.words());
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

#[test]
fn a_vmm_in_its_container_has_the_full_tpm_by_the_numbers_of_its_handles() {
    let Some(handed) = Handed::new() else { return };
    let _turn = one_at_a_time();
    // The guest restarts within the first one, and finds it there again in another VMM.
    assert_eq!(handed.runs_through(), "(1, 1)");
    assert_eq!(handed.runs_through(), "(0, 1)");
    let (times, orderly) = starts(handed.elsewhere.path(), Tpm(Some(&handed.program)));
    assert_eq!((times, orderly), (3, true));
}

#[test]
fn a_killed_vmm_leaves_no_tpm_behind_and_takes_nothing_from_it() {
    let Some(handed) = Handed::new() else { return };
    let _turn = one_at_a_time();
    let started = handed.waits();
    assert!(!started.tpm.has_ended());
    started.vmm.kill().unwrap();
    // By itself, as the pipe with its requests has closed. Nobody here does anything for it.
    started.until("the TPM goes on without its VMM", || started.tpm.has_ended());
    drop(started);
    std::fs::write(handed.folder.path().join("console.log"), "").unwrap();
    assert_eq!(handed.runs_through(), "(0, 1)");
}

#[test]
fn a_vmm_in_its_container_goes_on_when_its_tpm_dies() {
    let Some(handed) = Handed::new() else { return };
    let _turn = one_at_a_time();
    let started = handed.waits();
    started.tpm.kill().unwrap();
    started.until("the VMM doesn't notice", || {
        started.words().contains("the TPM has ended. The guest has none")
    });
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(started.vmm.try_wait().unwrap(), None, "{}", started.words());
    started.vmm.kill().unwrap();
}

/// Without the VMM's end nothing else tells the TPM to go.
#[test]
fn whoever_started_a_tpm_ends_it_when_it_lets_go_of_it() {
    let Some(handed) = Handed::new() else { return };
    let state = open_alone(&handed.state()).unwrap();
    let (tpm, for_vmm) = start(&handed.program, state).unwrap().for_vmm().unwrap();
    assert!(!tpm.has_ended());
    drop(tpm);
    assert!(for_vmm.process.has_ended());
    // And its file is free at once.
    drop(open_alone(&handed.state()).unwrap());
}
