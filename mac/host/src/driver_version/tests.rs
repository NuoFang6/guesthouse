// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
use super::*;
use crate::driver_update::published_version;
use crate::install::driver::{MANIFEST_NAME, REQUIRED, fetch_package};
use crate::install::fake::FakeNetwork;
use crate::install::plan::Plan;
use crate::install::state::{InstallInfo, Source};

fn world(name: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let root = std::env::temp_dir().join(format!("gh-dv-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let machine = root.join("Machines/w");
    fs::create_dir_all(&machine).unwrap();
    (root, machine)
}

/// A support folder that has kept a released Windows package (the stand-in's, version 0.0.0).
fn with_package(root: &Path) {
    fetch_package(&mut FakeNetwork, &root.join("Downloads")).unwrap();
}

/// The install record of a machine of `guest`.
fn installed_as(machine: &Path, guest: Guest) {
    let info = InstallInfo::new("w", &Plan::for_guest(guest), Source::Download);
    state::save(machine, &info).unwrap();
}

/// The version the site last said is published for the package folder `folder`.
fn published(root: &Path, folder: &str, version: &str) {
    let dir = root.join("Downloads").join(folder);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("published-version.txt"), format!("{version}\n")).unwrap();
}

#[test]
fn with_no_released_package_known_nothing_is_said() {
    let (root, machine) = world("none");
    installed_as(&machine, Guest::Ubuntu);
    record_reported(&machine, "0.1.0").unwrap();
    assert_eq!(state(&root, &machine), DriverState::Unknown);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn an_older_reported_version_is_old_and_a_same_or_newer_one_is_current() {
    let (root, machine) = world("old");
    with_package(&root);
    installed_as(&machine, Guest::Windows);
    assert_eq!(published_version(&root, Guest::Windows).as_deref(), Some("0.0.0"));
    // The stand-in's version is older than the one reported.
    record_reported(&machine, "0.1.0").unwrap();
    assert_eq!(state(&root, &machine), DriverState::Current);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_linux_machine_is_judged_by_the_linux_package_not_the_windows_one() {
    let (root, machine) = world("linux");
    // The Windows package's numbers are far ahead of the Linux package's.
    published(&root, "windows-setup", "0.3.98");
    published(&root, "linux-driver", "0.1.9");
    installed_as(&machine, Guest::Ubuntu);
    record_reported(&machine, "0.1.9").unwrap();
    assert_eq!(state(&root, &machine), DriverState::Current);
    record_reported(&machine, "0.1.8").unwrap();
    assert_eq!(
        state(&root, &machine),
        DriverState::Old { reported: "0.1.8".into(), released: "0.1.9".into() }
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_guest_driver_newer_than_the_published_one_is_current() {
    let (root, machine) = world("newer");
    published(&root, "linux-driver", "0.1.9");
    installed_as(&machine, Guest::Ubuntu);
    // 0.1.10 is newer than 0.1.9, though it sorts before it as text.
    record_reported(&machine, "0.1.10").unwrap();
    assert_eq!(state(&root, &machine), DriverState::Current);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn nothing_is_said_while_a_request_waits_for_the_next_start() {
    let (root, machine) = world("waiting");
    installed_as(&machine, Guest::Windows);
    published(&root, "windows-setup", "0.3.108");
    record_reported(&machine, "0.3.98").unwrap();
    assert!(matches!(state(&root, &machine), DriverState::Old { .. }));
    // The person pressed Update Driver: the request is on the stick until the start that takes it.
    let waiting = r#"{"action":"update","version":"0.3.108","request":"1-update","made_at":1}"#;
    fs::write(machine.join("driver-update.json"), waiting).unwrap();
    assert_eq!(state(&root, &machine), DriverState::Unknown);
    // Taken back, or done and the guest still older: it is said again.
    fs::remove_file(machine.join("driver-update.json")).unwrap();
    assert!(matches!(state(&root, &machine), DriverState::Old { .. }));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_machine_with_no_install_record_is_not_judged() {
    let (root, machine) = world("norecord");
    published(&root, "windows-setup", "0.3.98");
    record_reported(&machine, "0.1.0").unwrap();
    assert_eq!(state(&root, &machine), DriverState::Unknown);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn the_comparison_is_by_number_not_by_text() {
    let (root, machine) = world("numbers");
    let package = root.join("Downloads/windows-setup/0.10.0");
    fs::create_dir_all(&package).unwrap();
    let mut files = Vec::new();
    for name in REQUIRED {
        fs::write(package.join(name), name).unwrap();
        files.push(format!(
            r#"{{"name":"p-{name}","as":"{name}","sha256":"{}"}}"#,
            crate::install::fetch::sha256_of(&package.join(name)).unwrap()
        ));
    }
    fs::write(
        package.join(MANIFEST_NAME),
        format!(r#"{{"version":"0.10.0","files":[{}]}}"#, files.join(",")),
    )
    .unwrap();
    installed_as(&machine, Guest::Windows);
    record_reported(&machine, "0.9.0").unwrap();
    assert_eq!(
        state(&root, &machine),
        DriverState::Old { reported: "0.9.0".into(), released: "0.10.0".into() }
    );
    record_reported(&machine, "0.10.0").unwrap();
    assert_eq!(state(&root, &machine), DriverState::Current);
    // A machine whose install left the driver out is missing it, when nothing was reported.
    fs::remove_file(machine.join(REPORTED_FILE)).unwrap();
    assert_eq!(state(&root, &machine), DriverState::Unknown, "the driver step is not failed, nothing to say");
    let mut info = InstallInfo::new("w", &Plan::for_guest(Guest::Windows), Source::Download);
    info.start_step(Step::InstallDriver, 0);
    info.fail(Step::InstallDriver, None, "turned away");
    state::save(&machine, &info).unwrap();
    assert_eq!(state(&root, &machine), DriverState::Missing { released: "0.10.0".into() });
    let _ = fs::remove_dir_all(root);
}

#[test]
fn only_a_version_is_kept() {
    let (root, machine) = world("keep");
    assert!(record_reported(&machine, "new").is_err());
    assert!(record_reported(&machine, "0.1").is_err());
    assert_eq!(reported_version(&machine), None);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn the_answer_for_the_app_says_the_versions() {
    assert_eq!(answer(&DriverState::Unknown), r#"{"state":"unknown"}"#);
    let old = answer(&DriverState::Old { reported: "0.9.0".into(), released: "0.10.0".into() });
    assert!(old.contains(r#""state":"old""#) && old.contains("0.10.0"));
}

#[test]
fn normalizes_three_and_four_part_driver_versions() {
    assert_eq!(normalize_reported("0.3.222").as_deref(), Some("0.3.222"));
    assert_eq!(normalize_reported(" 0.3.222.0\n").as_deref(), Some("0.3.222"));
    assert_eq!(normalize_reported("0.3.222.5").as_deref(), Some("0.3.222"));
    assert_eq!(normalize_reported("0.3").as_deref(), None);
    assert_eq!(normalize_reported("0.3.222.x").as_deref(), None);
}
