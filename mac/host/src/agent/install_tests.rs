// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1

use super::{Agent, Config, InstallConfig};
use crate::install::plan::{Guest, Plan};
use crate::install::state::{self, InstallInfo, Phase, Source};
use crate::store;
use std::fs::{self, OpenOptions};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::thread;
use std::time::Duration;

fn test_config(machines: &Path) -> Config {
    Config {
        machines: machines.to_path_buf(),
        qemu: None,
        native_vmm: None,
        rmhost: None,
        pvg_host: None,
        share: None,
        vdec: None,
        install: InstallConfig { fake: true, ..InstallConfig::default() },
        signed: false,
        shutdown_timeout: Duration::from_secs(1),
        second_press_after: Duration::from_secs(1),
        start_timeout: Duration::from_secs(1),
    }
}

fn write_running_install(machines: &Path, id: &str) -> Vec<u8> {
    let folder = machines.join(id);
    fs::create_dir_all(&folder).unwrap();
    let mut info = InstallInfo::new(id, &Plan::for_guest(Guest::Ubuntu), Source::Download);
    info.resume();
    state::save(&folder, &info).unwrap();
    fs::read(folder.join("install.json")).unwrap()
}

#[test]
fn for_one_start_does_not_resume_running_installs() {
    let dir = tempfile::tempdir().unwrap();
    let machines = dir.path().join("Machines");
    let before = write_running_install(&machines, "u1");

    let agent = Agent::for_one_start(test_config(&machines));
    thread::sleep(Duration::from_millis(150));

    assert!(agent.installs().is_empty(), "for_one_start must not load or spawn installs");
    let after = fs::read(machines.join("u1").join("install.json")).unwrap();
    assert_eq!(after, before, "install.json must remain untouched");
}

#[test]
fn resume_installs_skips_machine_when_install_lock_is_held() {
    let dir = tempfile::tempdir().unwrap();
    let machines = dir.path().join("Machines");
    let before = write_running_install(&machines, "u1");
    let run_dir = store::run_folder(&machines, "u1");
    store::make_run_folder_private(&run_dir).unwrap();
    let lock_file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(run_dir.join("install.lock"))
        .unwrap();
    // SAFETY: `lock_file` is an open file descriptor owned by this test.
    let rc = unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    assert_eq!(rc, 0, "test must acquire install.lock");

    let _agent = Agent::new(test_config(&machines));
    thread::sleep(Duration::from_millis(150));

    let after = fs::read(machines.join("u1").join("install.json")).unwrap();
    assert_eq!(after, before, "install.json must remain untouched while install.lock is held");
    let loaded = state::load(&machines.join("u1")).unwrap();
    assert_eq!(loaded.state, Phase::Running);
    drop(lock_file);
}
