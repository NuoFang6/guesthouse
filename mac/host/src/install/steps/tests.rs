// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
#![allow(clippy::field_reassign_with_default)]
mod express;
mod windows_iso;

use super::*;
use crate::install::fake::{FakeGuest as Control, FakeNetwork as Network};
use crate::install::plan::Plan;
use crate::install::runner::Runner;
use crate::install::state::{Choice, Phase, StepStatus};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use crate::install::fake::{DEBIAN_BYTES, FEDORA_BYTES, UBUNTU_BYTES};

const PASSWORD: &str = "k7mn-p3xq-ab9d-w4ht";

struct World {
    root: PathBuf,
    machines: PathBuf,
    /// What the install is given as the account's password; none to try the missing case.
    password: Option<String>,
}

impl World {
    fn new(name: &str) -> World {
        let root = std::env::temp_dir().join(format!("gh-steps-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let machines = root.join("Machines");
        fs::create_dir_all(machines.join("m")).unwrap();
        fs::write(
            machines.join("m").join(MACHINE_FILE),
            r#"{"name":"m","kind":"linux","cores":4,"memory_mb":6144,"disk":"disk.img","firmware_code":"code.fd","firmware_vars":"vars.fd"}"#,
        )
        .unwrap();
        // QEMU's firmware, one file compressed as the lab keeps it.
        let firmware = root.join("firmware");
        fs::create_dir_all(&firmware).unwrap();
        fs::write(firmware.join("edk2-aarch64-code.fd"), b"code").unwrap();
        fs::write(firmware.join("edk2-arm-vars.fd"), b"vars").unwrap();
        World { root, machines, password: Some(PASSWORD.into()) }
    }

    fn setup(&self, guest: Guest, driver: bool) -> Setup {
        let driver_dir = self.root.join("driver");
        if driver {
            fs::create_dir_all(&driver_dir).unwrap();
            for name in driver::REQUIRED {
                fs::write(driver_dir.join(name), "x").unwrap();
            }
        }
        Setup {
            machines: self.machines.clone(),
            id: "m".into(),
            guest,
            disk_gb: 1,
            mac_user: "nick".into(),
            account: None,
            downloads: self.root.join("Downloads"),
            password: self.password.clone(),
            driver_dir: driver.then_some(driver_dir),
            // The room on this Mac is not what these tests are about (one test sets it on, with a
            // disk no Mac has), so they pass on a full disk too.
            check_space: false,
            firmware_dirs: vec![self.root.join("firmware")],
            desktop: Default::default(),
            remote_access: Default::default(),
            keep_windows_auto_logon: false,
            lean: false,
        }
    }

    fn big_iso(&self) -> String {
        let path = self.root.join("Win11_arm64.iso");
        File::create(&path).unwrap().set_len(2_000_000_001).unwrap();
        path.display().to_string()
    }
}

fn run(
    world: &World,
    guest: Guest,
    source: Source,
    control: &mut Control,
    driver: bool,
    info: Option<InstallInfo>,
) -> InstallInfo {
    run_on(world, guest, source, control, driver, info, &mut Network)
}

fn run_on(
    world: &World,
    guest: Guest,
    source: Source,
    control: &mut Control,
    driver: bool,
    info: Option<InstallInfo>,
    network: &mut dyn Transport,
) -> InstallInfo {
    let setup = world.setup(guest, driver);
    let mut steps = RealSteps { setup, transport: network, control };
    let mut changed = |_: &InstallInfo| {};
    let clock = || 0;
    let mut runner = Runner {
        folder: world.machines.join("m"),
        info: info.unwrap_or_else(|| InstallInfo::new("m", &Plan::for_guest(guest), source)),
        cancel: Arc::new(AtomicBool::new(false)),
        clock: &clock,
        changed: &mut changed,
    };
    runner.run(&mut steps);
    runner.info
}

fn machine_file(world: &World) -> serde_json::Value {
    serde_json::from_str(&fs::read_to_string(world.machines.join("m").join(MACHINE_FILE)).unwrap()).unwrap()
}

#[test]
fn ubuntu_is_downloaded_checked_installed_and_stops_at_the_driver_when_it_could_not_be_downloaded() {
    let world = World::new("ubuntu");
    let mut control = Control::default();
    control.says = vec![(60_000, ubuntu::FINISHED.into())];
    control.stops_at = Some(90_000);
    let info = run(&world, Guest::Ubuntu, Source::Download, &mut control, false, None);

    // The download was kept, checked, and named in the machine's file for the installer to boot.
    let file = machine_file(&world);
    let installer = file["installer"].as_str().unwrap();
    assert!(installer.ends_with("ubuntu/ubuntu-26.04-live-server-arm64.iso"));
    assert_eq!(fs::read(installer).unwrap(), UBUNTU_BYTES);
    // The disk is sparse at its size, with QEMU's firmware beside it.
    let folder = world.machines.join("m");
    assert_eq!(fs::metadata(folder.join("disk.img")).unwrap().len(), 1024 * 1024 * 1024);
    assert_eq!(fs::read(folder.join("code.fd")).unwrap(), b"code");
    // The answers went on a CIDATA disc with the account named after the Mac's user.
    let (label, text) = &control.discs[0];
    assert_eq!(label, "CIDATA");
    assert!(text.contains("username: 'nick'") && text.contains("instance-id: guesthouse-m"));
    // Once the system is installed the disc, with the password in it, is gone.
    assert!(file.get("answer_disc").is_none());
    assert!(!folder.join("answers.iso").exists());

    // It stopped at the driver step, saying why the package was not got, with its choices.
    assert_eq!(info.state, Phase::Failed);
    let failure = info.failure.clone().unwrap();
    assert_eq!((failure.step, failure.code.as_deref()), (Step::InstallDriver, Some("driver_download")));
    assert!(failure.reason.contains("could not be downloaded"), "{}", failure.reason);
    assert!(
        failure.reason.contains("is not somewhere the stand-in knows"),
        "the reason is kept: {}",
        failure.reason
    );
    assert!(!failure.reason.contains("not packaged"));
    assert!(failure.choices.contains(&Choice::OpenWithoutDriver));
    assert!(failure.choices.contains(&Choice::TryAgain));

    // Open without it: the first start boots the disk alone and the install is done.
    let mut after = info;
    assert!(after.open_without_driver());
    let mut control = Control { now: 200_000, ..Control::default() };
    let done = run(&world, Guest::Ubuntu, Source::Download, &mut control, false, Some(after));
    assert_eq!(done.state, Phase::Done);
    assert_eq!(done.status_of(Step::InstallDriver), StepStatus::Skipped);
    let file = machine_file(&world);
    assert!(file.get("installer").is_none() && file.get("answer_disc").is_none());
    assert_eq!(control.started, ["m"]);
    let _ = fs::remove_dir_all(world.root);
}

#[test]
fn windows_is_installed_from_a_chosen_file_with_our_answers_and_the_driver_on_a_stick() {
    let world = World::new("windows");
    let iso = world.big_iso();
    let mut control = Control::default();
    control.says = vec![
        (120_000, windows::marker::SYSTEM_INSTALLED.into()),
        (180_000, windows::marker::DRIVER_INSTALLED.into()),
        (400_000, windows::marker::FIRST_START.into()),
    ];
    let info = run(&world, Guest::Windows, Source::File { path: iso.clone() }, &mut control, true, None);
    assert_eq!(info.state, Phase::Done, "{:?}", info.failure);
    let (label, text) = &control.discs[0];
    assert_eq!(label, "GPUPV_SETUP");
    assert!(text.contains("<Name>nick</Name>") && text.contains(windows::FIRST_LOGON_FILE));
    assert!(text.contains(PASSWORD), "the answers have the password");
    let mut files = control.stick_files.clone();
    files.sort();
    let mut wanted: Vec<&str> = driver::REQUIRED.to_vec();
    wanted.push(windows::FIRST_LOGON_FILE);
    wanted.push(windows::SIGN_IN_FILE);
    wanted.push(windows::FIRST_START_FILE);
    wanted.push(crate::driver_update::windows_task::START_TASK_FILE);
    wanted.push(windows::STATUS_FILE);
    wanted.push(windows::CLIPBOARD_SOURCE_FILE);
    wanted.push(windows::CLIPBOARD_INSTALL_FILE);
    wanted.push(windows::REMOVE_FILE);
    wanted.push(windows::OSMOSE_LOGON_FILE);
    wanted.push(crate::driver_update::carrier::VIRTIO_SERIAL.file);
    wanted.push(crate::driver_update::carrier::CLIPBOARD_HELPER.file);
    wanted.push(crate::guest_channel::scripts::WIN_AGENT_FILE);
    wanted.push(crate::guest_channel::scripts::WIN_INSTALL_FILE);
    wanted.sort();
    assert_eq!(files, wanted);
    for name in [
        windows::FIRST_LOGON_FILE,
        windows::SIGN_IN_FILE,
        windows::FIRST_START_FILE,
        windows::STATUS_FILE,
        windows::CLIPBOARD_SOURCE_FILE,
        windows::CLIPBOARD_INSTALL_FILE,
        windows::REMOVE_FILE,
        windows::OSMOSE_LOGON_FILE,
        crate::driver_update::carrier::VIRTIO_SERIAL.file,
        crate::driver_update::carrier::CLIPBOARD_HELPER.file,
        crate::guest_channel::scripts::WIN_AGENT_FILE,
        crate::guest_channel::scripts::WIN_INSTALL_FILE,
    ] {
        assert!(!world.machines.join("m").join(name).exists(), "{name} only on the stick");
    }
    // Nothing of the answers, and so no password, stays on the Mac once the disc is out.
    assert!(!world.machines.join("m").join("answers.iso").exists());
    assert!(!world.machines.join("m").join("answers").exists());
    // The stick is attached while the installer runs and gone from the finished machine.
    let file = machine_file(&world);
    assert!(file.get("stick").is_none() && file.get("installer").is_none());
    assert_eq!(control.started, ["m"], "Windows installs and restarts itself in one run");
    // A disc that says nothing of its languages: Setup is left to ask, not stopped.
    assert!(!text.contains("SetupUILanguage"));
    let _ = fs::remove_dir_all(world.root);
}

#[test]
fn a_system_install_starts_from_an_empty_disk_and_fresh_firmware_variables() {
    // As Try Again found them after a Windows install that stopped: Setup's half-done copy on
    // the disk, and the old boot manager in the variables.
    let world = World::new("fresh");
    let iso = world.big_iso();
    let folder = world.machines.join("m");
    fs::write(folder.join("disk.img"), b"$WINDOWS.~BT from the last try").unwrap();
    fs::write(folder.join("vars.fd"), b"Windows Boot Manager").unwrap();
    let mut control = Control::default();
    control.says = vec![
        (120_000, windows::marker::SYSTEM_INSTALLED.into()),
        (180_000, windows::marker::DRIVER_INSTALLED.into()),
        (400_000, windows::marker::FIRST_START.into()),
    ];
    let info = run(&world, Guest::Windows, Source::File { path: iso }, &mut control, true, None);
    assert_eq!(info.state, Phase::Done, "{:?}", info.failure);
    let disk = fs::read(folder.join("disk.img")).unwrap();
    assert_eq!(disk.len() as u64, 1024 * 1024 * 1024);
    assert!(disk.iter().all(|byte| *byte == 0), "nothing of the last try is left");
    assert_eq!(fs::read(folder.join("vars.fd")).unwrap(), b"vars");
    let _ = fs::remove_dir_all(world.root);
}

#[test]
fn the_answers_name_setups_language_from_the_discs_own_list() {
    let world = World::new("language");
    let iso = world.big_iso();
    let mut control = Control::default();
    // Microsoft's English disc of build 26300, as the Studio read it on 2026-11-28.
    let lang_ini =
        b"\r\n[Available UI Languages]\r\nen-us = 3\r\n\r\n[Fallback Languages]\r\nen-us = en-us\r\n";
    control.windows_disc = vec![(windows::LANGUAGES_FILE.into(), lang_ini.to_vec())];
    control.says = vec![
        (120_000, windows::marker::SYSTEM_INSTALLED.into()),
        (180_000, windows::marker::DRIVER_INSTALLED.into()),
        (400_000, windows::marker::FIRST_START.into()),
    ];
    let info = run(&world, Guest::Windows, Source::File { path: iso }, &mut control, true, None);
    assert_eq!(info.state, Phase::Done, "{:?}", info.failure);
    let (_, text) = &control.discs[0];
    assert!(text.contains("<SetupUILanguage><UILanguage>en-US</UILanguage></SetupUILanguage>"), "{text}");
    let _ = fs::remove_dir_all(world.root);
}

#[test]
fn windows_needs_a_chosen_installer_and_says_so_and_a_chosen_one_goes_on() {
    let world = World::new("choose");
    let mut control = Control::default();
    let mut info = run(&world, Guest::Windows, Source::Download, &mut control, true, None);
    let failure = info.failure.clone().unwrap();
    assert_eq!((failure.step, failure.code.as_deref()), (Step::Fetch, Some("choose_installer")));
    assert_eq!(failure.choices, [Choice::TryAgain, Choice::ChooseInstaller]);
    assert!(failure.reason.contains("Microsoft"));
    assert!(control.started.is_empty());

    assert!(info.choose_installer(&world.big_iso()));
    control.says = vec![
        (1_000, windows::marker::SYSTEM_INSTALLED.into()),
        (2_000, windows::marker::DRIVER_INSTALLED.into()),
        (3_000, windows::marker::FIRST_START.into()),
    ];
    let done = run(&world, Guest::Windows, Source::Download, &mut control, true, Some(info));
    assert_eq!(done.state, Phase::Done, "{:?}", done.failure);
    let _ = fs::remove_dir_all(world.root);
}

#[test]
fn a_chosen_file_that_is_not_an_installer_is_refused_before_anything_starts() {
    let world = World::new("bad");
    let mut control = Control::default();
    let small = world.root.join("tiny.iso");
    fs::write(&small, "x").unwrap();
    let info = run(
        &world,
        Guest::Windows,
        Source::File { path: small.display().to_string() },
        &mut control,
        true,
        None,
    );
    let failure = info.failure.unwrap();
    assert_eq!((failure.step, failure.code.as_deref()), (Step::Fetch, Some("bad_installer")));
    assert!(failure.reason.contains("too small"));
    let _ = fs::remove_dir_all(world.root);
}

#[test]
fn the_answers_disc_is_gone_however_the_system_step_ends() {
    let gone = |world: &World| {
        let folder = world.machines.join("m");
        !folder.join("answers.iso").exists() && machine_file(world).get("answer_disc").is_none()
    };
    // The guest never says it finished.
    let world = World::new("answers-timeout");
    let mut control = Control::default();
    let info = run(&world, Guest::Windows, Source::File { path: world.big_iso() }, &mut control, true, None);
    assert_eq!(info.failure.map(|failure| failure.step), Some(Step::InstallSystem));
    assert_eq!(control.discs.len(), 1, "the disc was made");
    assert!(gone(&world));
    let _ = fs::remove_dir_all(world.root);
    // The machine fails.
    let world = World::new("answers-failed");
    let mut control = Control { fails: Some("QEMU stopped".into()), ..Control::default() };
    let info = run(&world, Guest::Ubuntu, Source::Download, &mut control, false, None);
    assert_eq!(info.failure.map(|failure| failure.step), Some(Step::InstallSystem));
    assert!(gone(&world));
    let _ = fs::remove_dir_all(world.root);
    // The install is stopped while the system step runs.
    let world = World::new("answers-stopped");
    let mut control = Control::default();
    let mut steps = RealSteps {
        setup: world.setup(Guest::Ubuntu, false),
        transport: &mut Network,
        control: &mut control,
    };
    let cancel = Arc::new(AtomicBool::new(false));
    let stop = Arc::clone(&cancel);
    let mut changed = |info: &InstallInfo| {
        if info.status_of(Step::InstallSystem) == StepStatus::Running {
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    };
    let clock = || 0;
    let mut runner = Runner {
        folder: world.machines.join("m"),
        info: InstallInfo::new("m", &Plan::for_guest(Guest::Ubuntu), Source::Download),
        cancel,
        clock: &clock,
        changed: &mut changed,
    };
    runner.run(&mut steps);
    assert_eq!(runner.info.state, Phase::Cancelled);
    assert_eq!(control.discs.len(), 1, "the disc was made");
    assert!(gone(&world));
    let _ = fs::remove_dir_all(world.root);
    // The system installed, and the driver step failed after it.
    let world = World::new("answers-driver");
    let mut control = Control::default();
    control.says = vec![
        (1_000, windows::marker::SYSTEM_INSTALLED.into()),
        (2_000, format!("{} 0x800b0109", windows::marker::DRIVER_FAILED)),
    ];
    let info = run(&world, Guest::Windows, Source::File { path: world.big_iso() }, &mut control, true, None);
    assert_eq!(info.failure.map(|failure| failure.step), Some(Step::InstallDriver));
    assert!(gone(&world));
    let _ = fs::remove_dir_all(world.root);
}

#[test]
fn a_driver_windows_turns_away_gives_its_code_and_the_choice_to_go_on_without() {
    let world = World::new("driver");
    let mut control = Control::default();
    control.says = vec![
        (1_000, windows::marker::SYSTEM_INSTALLED.into()),
        (2_000, format!("{} 0x800b0109", windows::marker::DRIVER_FAILED)),
    ];
    let info = run(&world, Guest::Windows, Source::File { path: world.big_iso() }, &mut control, true, None);
    let failure = info.failure.clone().unwrap();
    assert_eq!((failure.step, failure.code.as_deref()), (Step::InstallDriver, Some("0x800b0109")));
    assert!(failure.reason.contains("0x800b0109"));
    assert!(failure.choices.contains(&Choice::OpenWithoutDriver));
    // Choosing Open without driver completes immediately without waiting for a driver reboot.
    let mut after = info;
    assert!(after.open_without_driver());
    let done =
        run(&world, Guest::Windows, Source::File { path: world.big_iso() }, &mut control, true, Some(after));
    assert_eq!(done.state, Phase::Done, "{:?}", done.failure);
    assert_eq!(done.status_of(Step::InstallDriver), StepStatus::Skipped);
    let _ = fs::remove_dir_all(world.root);
}

#[test]
fn windows_display_failure_keeps_the_stick_for_a_successful_sign_in_and_retry() {
    let world = World::new("display-retry");
    let source = Source::File { path: world.big_iso() };
    let mut control = Control::default();
    control.says = vec![
        (1_000, windows::marker::SYSTEM_INSTALLED.into()),
        (2_000, windows::marker::DRIVER_INSTALLED.into()),
        (4_000, format!("{} save display topology returned 31", windows::marker::DISPLAY_FAILED)),
    ];
    let mut info = run(&world, Guest::Windows, source.clone(), &mut control, true, None);
    let error = info.failure.as_ref().unwrap();
    assert_eq!(error.step, Step::FirstStart);
    assert!(error.reason.contains("returned 31"));
    assert_eq!(machine_file(&world)["stick"], "stick.img");
    assert!(info.retry());
    control.says.push((control.now + 3_000, windows::marker::FIRST_START.into()));
    let done = run(&world, Guest::Windows, source, &mut control, true, Some(info));
    assert_eq!(done.state, Phase::Done, "{:?}", done.failure);
    assert!(machine_file(&world).get("stick").is_none());
    let _ = fs::remove_dir_all(world.root);
}

#[test]
fn too_little_room_says_how_much_to_free() {
    let error = room_for(20, 12_400_000_000).unwrap_err();
    assert_eq!(error.code.as_deref(), Some("no_space"));
    assert!(
        error.message.contains("needs 20 GB") && error.message.contains("free 8 GB"),
        "{}",
        error.message
    );
    assert!(room_for(20, 24_000_000_000).is_ok());
}

#[test]
fn a_guest_that_never_finishes_times_out_and_one_that_fails_says_why() {
    let world = World::new("timeout");
    let mut control = Control::default();
    let info = run(&world, Guest::Windows, Source::File { path: world.big_iso() }, &mut control, true, None);
    let failure = info.failure.unwrap();
    assert_eq!((failure.step, failure.code.as_deref()), (Step::InstallSystem, Some("timeout")));

    let world = World::new("failed");
    let mut control =
        Control { fails: Some("QEMU stopped: the disk image is not there".into()), ..Control::default() };
    let info = run(&world, Guest::Windows, Source::File { path: world.big_iso() }, &mut control, true, None);
    assert!(info.failure.unwrap().reason.contains("the disk image is not there"));
    let _ = fs::remove_dir_all(world.root);
}

#[test]
fn without_a_lab_folder_windows_fetches_the_published_package_and_puts_it_on_the_stick() {
    let world = World::new("nodriver");
    let mut control = Control::default();
    control.says = vec![
        (120_000, windows::marker::SYSTEM_INSTALLED.into()),
        (180_000, windows::marker::DRIVER_INSTALLED.into()),
        (400_000, windows::marker::FIRST_START.into()),
    ];
    let info = run(&world, Guest::Windows, Source::File { path: world.big_iso() }, &mut control, false, None);
    assert_eq!(info.state, Phase::Done, "{:?}", info.failure);
    let mut files = control.stick_files.clone();
    files.sort();
    let mut wanted: Vec<&str> = driver::REQUIRED.to_vec();
    wanted.push(windows::FIRST_LOGON_FILE);
    wanted.push(windows::SIGN_IN_FILE);
    wanted.push(windows::FIRST_START_FILE);
    wanted.push(crate::driver_update::windows_task::START_TASK_FILE);
    wanted.push(windows::STATUS_FILE);
    wanted.push(windows::CLIPBOARD_SOURCE_FILE);
    wanted.push(windows::CLIPBOARD_INSTALL_FILE);
    wanted.push(windows::REMOVE_FILE);
    wanted.push(windows::OSMOSE_LOGON_FILE);
    wanted.push(crate::driver_update::carrier::VIRTIO_SERIAL.file);
    wanted.push(crate::driver_update::carrier::CLIPBOARD_HELPER.file);
    wanted.push(crate::guest_channel::scripts::WIN_AGENT_FILE);
    wanted.push(crate::guest_channel::scripts::WIN_INSTALL_FILE);
    wanted.sort();
    assert_eq!(files, wanted);
    for name in [
        windows::FIRST_LOGON_FILE,
        windows::SIGN_IN_FILE,
        windows::FIRST_START_FILE,
        windows::STATUS_FILE,
        windows::CLIPBOARD_SOURCE_FILE,
        windows::CLIPBOARD_INSTALL_FILE,
        windows::REMOVE_FILE,
        windows::OSMOSE_LOGON_FILE,
        crate::driver_update::carrier::VIRTIO_SERIAL.file,
        crate::driver_update::carrier::CLIPBOARD_HELPER.file,
        crate::guest_channel::scripts::WIN_AGENT_FILE,
        crate::guest_channel::scripts::WIN_INSTALL_FILE,
    ] {
        assert!(!world.machines.join("m").join(name).exists(), "{name} only on the stick");
    }
    let _ = fs::remove_dir_all(world.root);
}

#[test]
fn an_install_without_its_password_stops_before_the_machine_is_started() {
    for guest in [Guest::Windows, Guest::Ubuntu, Guest::Debian, Guest::Fedora] {
        let mut world = World::new("nopassword");
        world.password = None;
        let mut control = Control::default();
        let info = run(
            &world,
            guest,
            Source::File {
                path: if guest == Guest::Windows {
                    world.big_iso()
                } else {
                    let path = world.root.join("u.iso");
                    fs::write(&path, "x").unwrap();
                    path.display().to_string()
                },
            },
            &mut control,
            true,
            None,
        );
        let failure = info.failure.unwrap();
        assert_eq!((failure.step, failure.code.as_deref()), (Step::InstallSystem, Some("password_missing")));
        assert!(failure.choices.contains(&Choice::TryAgain));
        assert!(control.started.is_empty());
        let _ = fs::remove_dir_all(world.root);
    }
}

#[test]
fn the_machines_file_is_edited_by_key_and_nothing_else_moves() {
    let world = World::new("keys");
    let folder = world.machines.join("m");
    set_keys(&folder, &[("installer", Some("/a.iso")), ("nothing", None)]).unwrap();
    assert_eq!(machine_file(&world)["installer"], "/a.iso");
    set_keys(&folder, &[("installer", None)]).unwrap();
    let file = machine_file(&world);
    assert!(file.get("installer").is_none());
    assert_eq!(file["cores"], 4);
    let _ = fs::remove_dir_all(world.root);
}

#[test]
fn firmware_is_found_in_the_first_folder_that_has_both_files_and_its_absence_is_said() {
    let world = World::new("firmware");
    let (code, vars) = find_firmware(&[world.root.join("empty"), world.root.join("firmware")]).unwrap();
    assert_eq!((code, vars), (b"code".to_vec(), b"vars".to_vec()));
    assert_eq!(find_firmware(&[world.root.join("empty")]).unwrap_err().code.as_deref(), Some("no_firmware"));
    let _ = fs::remove_dir_all(world.root);
}

#[test]
fn firmware_is_looked_for_in_the_prefix_and_beside_a_qemu_run_from_its_build_folder() {
    let world = World::new("firmware-beside");
    let installed = world.root.join("prefix/bin/qemu-system-aarch64");
    assert_eq!(
        firmware_dirs_of(&installed),
        vec![
            world.root.join("prefix/share/qemu"),
            world.root.join("prefix/bin/pc-bios"),
            world.root.join("prefix/Resources/firmware"),
            world.root.join("prefix/Resources/qemu")
        ]
    );
    // A QEMU in its build folder, as ours is: the firmware is in pc-bios beside it.
    let build = world.root.join("qemu-build");
    fs::create_dir_all(build.join("pc-bios")).unwrap();
    fs::write(build.join("pc-bios/edk2-aarch64-code.fd"), b"code").unwrap();
    fs::write(build.join("pc-bios/edk2-aarch64-vars.fd"), b"vars").unwrap();
    let found = find_firmware(&firmware_dirs_of(&build.join("qemu-system-aarch64"))).unwrap();
    assert_eq!(found, (b"code".to_vec(), b"vars".to_vec()));
    let _ = fs::remove_dir_all(world.root);
}

#[test]
fn a_qemu_in_an_app_bundle_finds_its_firmware_in_the_bundles_resources() {
    let world = World::new("firmware-bundle");
    let qemu = world.root.join("Guesthouse.app/Contents/Helpers/qemu-system-aarch64");
    let resources = world.root.join("Guesthouse.app/Contents/Resources/qemu");
    fs::create_dir_all(&resources).unwrap();
    fs::write(resources.join("edk2-aarch64-code.fd"), b"code").unwrap();
    fs::write(resources.join("edk2-aarch64-vars.fd"), b"vars").unwrap();
    let found = find_firmware(&firmware_dirs_of(&qemu)).unwrap();
    assert_eq!(found, (b"code".to_vec(), b"vars".to_vec()));
    let _ = fs::remove_dir_all(world.root);
}

#[test]
fn try_again_at_the_driver_step_fetches_the_package_again() {
    use crate::install::fake::FakeSite;
    let world = World::new("again");
    let mut control = Control::default();
    control.says = vec![(60_000, ubuntu::FINISHED.into())];
    control.stops_at = Some(90_000);
    // The first time the file site has no Linux package: the install stops at the driver step.
    let first = run(&world, Guest::Ubuntu, Source::Download, &mut control, false, None);
    assert_eq!(first.failure.as_ref().and_then(|f| f.code.as_deref()), Some("driver_download"));
    // The site has it now, and gives no length to a HEAD. Try Again fetches it and goes on.
    let mut again = first;
    assert!(again.retry());
    let mut control = Control { now: 200_000, ..Control::default() };
    let mut site = FakeSite { no_length: true, ..Default::default() };
    let second = run_on(&world, Guest::Ubuntu, Source::Download, &mut control, false, Some(again), &mut site);
    assert!(
        second.failure.as_ref().is_none_or(|f| f.code.as_deref() != Some("driver_download")),
        "{:?}",
        second.failure
    );
    assert!(control.stick_files.iter().any(|name| name == driver::LINUX_SCRIPT), "{:?}", control.stick_files);
    let _ = fs::remove_dir_all(world.root);
}

#[test]
fn debian_is_downloaded_unpacked_into_its_disk_set_up_by_its_seed_and_stops_at_the_driver() {
    let world = World::new("debian");
    let mut control = Control::default();
    control.says = vec![(60_000, ubuntu::FINISHED.into())];
    control.stops_at = Some(90_000);
    let info = run(&world, Guest::Debian, Source::Download, &mut control, false, None);

    // The image was kept and checked against its SHA-512, and named as the disk's source, not as
    // a disc to start from.
    let file = machine_file(&world);
    assert!(file.get("installer").is_none());
    let image = file["disk_image"].as_str().unwrap();
    assert!(image.ends_with("debian/debian-13-generic-arm64.tar.xz"));
    assert_eq!(fs::read(image).unwrap(), DEBIAN_BYTES);
    // The disk is the image's disk, made as large as asked; no installer's kernel.
    let folder = world.machines.join("m");
    assert_eq!(control.extracted, [debian::DISK_IN_IMAGE]);
    let disk = fs::read(folder.join("disk.img")).unwrap();
    assert!(disk.starts_with(b"pretend this is disk.raw"));
    assert_eq!(disk.len(), 1024 * 1024 * 1024);
    assert!(!folder.join("disk.img.part").exists());
    assert!(file.get("installer_kernel").is_none());
    // cloud-init's answers and the setup on a CIDATA disc.
    let (label, text) = &control.discs[0];
    assert_eq!(label, "CIDATA");
    assert!(text.contains("#cloud-config") && text.contains("  - name: 'nick'"));
    assert!(text.contains("trixie-backports") && text.contains(&format!("nick:{PASSWORD}")));
    assert!(text.contains("instance-id: guesthouse-m-"));

    // It stopped at the driver step, naming Debian, with its choices.
    assert_eq!(info.state, Phase::Failed);
    let failure = info.failure.clone().unwrap();
    assert_eq!((failure.step, failure.code.as_deref()), (Step::InstallDriver, Some("driver_download")));
    assert!(failure.reason.contains("for Debian could not be downloaded"), "{}", failure.reason);
    assert!(failure.reason.contains(driver::LINUX_DEBIAN_BASE_URL), "{}", failure.reason);
    assert!(failure.choices.contains(&Choice::OpenWithoutDriver));

    // Open without it: done, and the image is no longer named.
    let mut after = info;
    assert!(after.open_without_driver());
    let mut control = Control { now: 200_000, ..Control::default() };
    let done = run(&world, Guest::Debian, Source::Download, &mut control, false, Some(after));
    assert_eq!(done.state, Phase::Done);
    let file = machine_file(&world);
    assert!(file.get("disk_image").is_none() && file.get("answer_disc").is_none());
    let _ = fs::remove_dir_all(world.root);
}

#[test]
fn a_debian_disk_smaller_than_its_image_is_refused_and_leaves_no_disk() {
    let world = World::new("debian-small");
    let folder = world.machines.join("m");
    let image = world.root.join("image.tar.xz");
    fs::write(&image, b"x").unwrap();
    set_keys(&folder, &[(DISK_IMAGE_KEY, Some(&image.display().to_string()))]).unwrap();
    let mut control = Control::default();
    let mut steps = RealSteps {
        setup: world.setup(Guest::Debian, false),
        transport: &mut Network,
        control: &mut control,
    };
    // Smaller than the stand-in's unpacked disk: no disk at all.
    steps.setup.disk_gb = 0;
    let error = steps.fresh_disk().unwrap_err();
    assert!(error.message.contains("more than the 0 GB disk"), "{}", error.message);
    assert!(!folder.join("disk.img").exists() && !folder.join("disk.img.part").exists());
    let _ = fs::remove_dir_all(world.root);
}

#[test]
fn fedora_is_found_by_its_checksum_file_copied_into_its_disk_and_set_up_by_its_seed() {
    let world = World::new("fedora");
    let mut control = Control::default();
    control.says = vec![(60_000, ubuntu::FINISHED.into())];
    control.stops_at = Some(90_000);
    let info = run(&world, Guest::Fedora, Source::Download, &mut control, false, None);

    let file = machine_file(&world);
    assert!(file.get("installer").is_none());
    let image = file["disk_image"].as_str().unwrap();
    assert!(image.ends_with("fedora/Fedora-Cloud-Base-Generic-45-1.4.aarch64.qcow2"));
    assert_eq!(fs::read(image).unwrap(), FEDORA_BYTES);
    // QEMU made the disk from the qcow2 image, as large as asked.
    assert_eq!(control.extracted, ["qcow2"]);
    let disk = world.machines.join("m").join("disk.img");
    assert_eq!(fs::metadata(&disk).unwrap().len(), 1024 * 1024 * 1024);
    // cloud-init's answers with Fedora's groups and its own setup, on a CIDATA disc.
    let (label, text) = &control.discs[0];
    assert_eq!(label, "CIDATA");
    assert!(text.contains("groups: [adm, audio, video, wheel]") && text.contains("localectl"));
    assert!(!text.contains("trixie-backports"));

    assert_eq!(info.state, Phase::Failed);
    let failure = info.failure.clone().unwrap();
    assert_eq!(failure.step, Step::InstallDriver);
    assert!(failure.reason.contains("for Fedora could not be downloaded"), "{}", failure.reason);
    assert!(failure.reason.contains(driver::LINUX_FEDORA_BASE_URL), "{}", failure.reason);
    let _ = fs::remove_dir_all(world.root);
}

include!("tests/boot_prompt.rs");

#[test]
fn a_disk_that_wrote_nothing_for_minutes_is_said_and_one_that_writes_is_not() {
    let world = World::new("quiet");
    let mut control = Control::default();
    control.written = vec![(0, 1_000), (60_000, 5_000)];
    let mut network = Network;
    let mut steps = windows_steps(&world, &mut network, &mut control);
    let mut last = None;
    // Written at the start and a minute in: not quiet yet, however the bytes read.
    assert_eq!(steps.quiet_minutes(&mut last), None);
    steps.control.sleep_ms(120_000);
    assert_eq!(steps.quiet_minutes(&mut last), None, "written a minute in, one minute ago");
    steps.control.sleep_ms(6 * 60_000);
    assert_eq!(
        steps.quiet_minutes(&mut last),
        Some(6),
        "the same bytes for six minutes since it was last seen to change"
    );
    // It writes again: the hint is gone.
    steps.control.sleep_ms(1_000);
    drop(steps);
    control.written.push((control.now, 9_000));
    let mut steps = windows_steps(&world, &mut network, &mut control);
    assert_eq!(steps.quiet_minutes(&mut last), None);
    // A machine that cannot say says nothing.
    drop(steps);
    control.written.clear();
    let mut steps = windows_steps(&world, &mut network, &mut control);
    assert_eq!(steps.quiet_minutes(&mut None), None);
    let _ = fs::remove_dir_all(world.root);
}

#[test]
fn both_guests_get_the_firmware_found_in_the_bundle_layout() {
    use crate::install::steps::firmware_dirs_of;
    for guest in [Guest::Windows, Guest::Ubuntu] {
        let world = World::new(if guest == Guest::Windows { "rom-win" } else { "rom-linux" });
        // The layout of the app: the QEMU in Contents/Helpers, its data in Contents/Resources/qemu.
        let app = world.root.join("Guesthouse.app/Contents");
        fs::create_dir_all(app.join("Helpers")).unwrap();
        fs::create_dir_all(app.join("Resources/qemu")).unwrap();
        for (name, text) in [("edk2-aarch64-code.fd", "code"), ("edk2-aarch64-vars.fd", "vars")] {
            fs::write(app.join("Resources/qemu").join(name), text).unwrap();
        }
        let mut setup = world.setup(guest, true);
        setup.firmware_dirs = firmware_dirs_of(&app.join("Helpers/qemu-system-aarch64"));
        let mut control = Control::default();
        let mut network = Network;
        let mut steps = RealSteps { setup, transport: &mut network, control: &mut control };
        steps.make_disk().unwrap();
        let folder = world.machines.join("m");
        assert_eq!(fs::read(folder.join("code.fd")).unwrap(), b"code");
        assert_eq!(fs::read(folder.join("vars.fd")).unwrap(), b"vars");
        assert!(machine_file(&world).get("option_rom").is_none());
        let _ = fs::remove_dir_all(world.root);
    }
}

#[test]
fn a_driver_folder_counts_only_for_the_guest_whose_files_it_holds() {
    let world = World::new("folders");
    let mut network = Network;
    let mut control = Control::default();
    // The folder of a Windows package, as the setting names it.
    let windows = world.setup(Guest::Windows, true);
    let steps = RealSteps { setup: windows, transport: &mut network, control: &mut control };
    assert!(steps.lab_folder(driver::SETUP).is_some());
    assert!(steps.lab_folder(driver::LINUX_SCRIPT).is_none(), "Windows' files are not a Linux package");
    // A Linux package in it: the Windows install does not take it, and falls to the published one.
    let linux_folder = world.root.join("linux-package");
    fs::create_dir_all(&linux_folder).unwrap();
    fs::write(linux_folder.join(driver::LINUX_SCRIPT), "#!/bin/sh\n").unwrap();
    let mut setup = world.setup(Guest::Windows, false);
    setup.driver_dir = Some(linux_folder);
    let mut control = Control::default();
    let steps = RealSteps { setup, transport: &mut network, control: &mut control };
    assert!(steps.lab_folder(driver::SETUP).is_none(), "a Linux package is not a Windows install's");
    assert!(steps.lab_folder(driver::LINUX_SCRIPT).is_some());
    let _ = fs::remove_dir_all(world.root);
}

#[test]
fn answers_are_private_and_cleaned_up_even_when_preparation_stops() {
    use std::os::unix::fs::PermissionsExt;
    let world = World::new("answers-private");
    let folder = world.machines.join("m");
    let mut guest = Control::default();
    let mut steps =
        RealSteps { setup: world.setup(Guest::Windows, false), transport: &mut Network, control: &mut guest };
    assert!(steps.start_installer(false).is_err());
    assert!(!folder.join("answers").exists());
    steps.setup = world.setup(Guest::Debian, false);
    steps.start_installer(false).unwrap();
    assert_eq!(fs::metadata(folder.join("answers.iso")).unwrap().permissions().mode() & 0o777, 0o600);
    assert!(!folder.join("answers").exists());
    // File cleanup must still run if saving the detached state fails.
    fs::remove_file(folder.join(MACHINE_FILE)).unwrap();
    assert!(steps.forget_answers().is_err());
    assert!(!folder.join("answers.iso").exists());
    fs::remove_dir_all(world.root).unwrap();
}

#[test]
fn cloud_config_keeps_names_and_norwegian_keyboard_codes_as_strings() {
    let keyboard = Some(crate::keyboard_layout::Xkb { layout: "no", variant: "" });
    let (user, host, desktop) = ("null", "2026", ubuntu::Desktop::Gnome);
    let text = ubuntu::user_data(user, host, "UTC", desktop, keyboard);
    assert!(text.contains("username: 'null'") && text.contains("hostname: '2026'"));
    assert!(text.contains("layout: 'no'"));
    for data in [debian::user_data, fedora::user_data] {
        let text = data(user, host, "UTC", desktop, keyboard);
        assert!(text.contains("name: 'null'") && text.contains("hostname: '2026'"));
        assert!(text.contains(" null gnome no "));
    }
    for meta in [ubuntu::meta_data("2026"), debian::meta_data("2026", 1)] {
        assert!(meta.contains("local-hostname: '2026'"));
    }
}

#[test]
fn linux_driver_media_contains_only_the_signed_release() {
    use crate::install::fake::FakeSite;
    let world = World::new("linux-release");
    let setup = world.setup(Guest::Ubuntu, false);
    let mut site = FakeSite::default();
    let dir = driver::fetch_package_of(&driver::LINUX, &mut site, &setup.downloads).unwrap();
    fs::write(dir.join("notes.txt"), "local notes").unwrap();
    let mut control =
        Control { says: vec![(5_000, ubuntu::marker::DRIVER_INSTALLED.into())], ..Default::default() };
    let mut steps = RealSteps { setup, transport: &mut site, control: &mut control };
    steps.linux_driver(&mut |_| true).unwrap();
    control.stick_files.sort();
    assert_eq!(control.stick_files, [driver::LINUX.manifest, driver::LINUX_SCRIPT]);
    assert!(driver::release_files(&driver::LINUX, &dir, &[]).is_none());
    fs::write(dir.join(driver::LINUX_SCRIPT), "incomplete").unwrap();
    assert!(driver::release_files(&driver::LINUX, &dir, &site.release_keys()).is_none());
    fs::remove_dir_all(world.root).unwrap();
}

/// The stand-in's network as the real one is checked: its made-up lists carry no publisher's signature.
struct Unsigned;

impl Transport for Unsigned {
    fn head(&mut self, url: &str) -> Result<fetch::Head, fetch::FetchError> {
        Network.head(url)
    }

    fn get_from(
        &mut self,
        url: &str,
        _from: u64,
        _out: &mut dyn std::io::Write,
        _progress: &mut dyn FnMut(u64) -> bool,
    ) -> Result<(), fetch::FetchError> {
        panic!("nothing is downloaded on the word of an unsigned list: {url}")
    }

    fn text(&mut self, url: &str) -> Result<String, fetch::FetchError> {
        if url.ends_with(ubuntu::SUMS_SIGNATURE_FILE) {
            return Ok(include_str!("../testdata/ubuntu-26.04-arm64-SHA256SUMS.gpg").to_owned());
        }
        Network.text(url)
    }
}

#[test]
fn a_list_of_checksums_its_publisher_did_not_sign_downloads_nothing() {
    for (guest, name) in [(Guest::Ubuntu, "unsigned-ubuntu"), (Guest::Fedora, "unsigned-fedora")] {
        let world = World::new(name);
        let mut control = Control::default();
        let info = run_on(&world, guest, Source::Download, &mut control, false, None, &mut Unsigned);
        assert_eq!(info.state, Phase::Failed);
        let failure = info.failure.clone().unwrap();
        assert_eq!(failure.code.as_deref(), Some("unsigned_checksums"), "{}", failure.reason);
        assert!(failure.reason.contains("nothing was downloaded"), "{}", failure.reason);
        assert!(control.started.is_empty(), "no machine starts");
        let _ = fs::remove_dir_all(world.root);
    }
}
