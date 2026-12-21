// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! The whole way, with the stand-in file site: a request fetched, checked and put on a stick, the
//! guest's report read, and the stick taken off.
use super::*;
use crate::install::fake::{FAKE_DRIVER_VERSION, FAKE_LINUX_VERSION, FakeNetwork, FakeSite};
use crate::install::plan::Plan;
use crate::install::state::{InstallInfo, Source};
use crate::install::windows::{STATUS_BYTES, STATUS_FILE};
use crate::store::MACHINE_FILE;
use request::{Last, STICK_IMAGE};

struct World {
    root: PathBuf,
    support: PathBuf,
    folder: PathBuf,
    run: PathBuf,
}

impl World {
    /// A machine Guesthouse installed with `guest`, its driver put in, and off.
    fn new(name: &str, guest: Guest) -> World {
        let root = std::env::temp_dir().join(format!("gh-du-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let support = root.join("Support");
        let folder = support.join("Machines/m");
        let run = support.join("Run/m");
        fs::create_dir_all(&folder).unwrap();
        fs::create_dir_all(&run).unwrap();
        fs::write(folder.join(MACHINE_FILE), r#"{"name":"m","kind":"windows","disk":"disk.img"}"#).unwrap();
        let mut info = InstallInfo::new("m", &Plan::for_guest(guest), Source::Download);
        for step in Step::ALL {
            info.finish_step(step);
        }
        info.state = Phase::Done;
        state::save(&folder, &info).unwrap();
        World { root, support, folder, run }
    }

    fn machine(&self) -> Machine<'_> {
        Machine { support: &self.support, folder: &self.folder, run_folder: &self.run }
    }

    fn machine_file(&self) -> serde_json::Value {
        serde_json::from_str(&fs::read_to_string(self.folder.join(MACHINE_FILE)).unwrap()).unwrap()
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// A stick maker that keeps the names it was given and the list's text.
#[derive(Default)]
struct Sticks {
    names: Vec<String>,
    run_file: String,
    status_bytes: usize,
}

impl Sticks {
    fn maker(&mut self) -> impl FnMut(&Path, &[PathBuf]) -> Result<(), String> + '_ {
        |image, files| {
            for file in files {
                let name = file.file_name().unwrap().to_string_lossy().into_owned();
                if name == carrier::RUN_FILE {
                    self.run_file = fs::read_to_string(file).unwrap();
                }
                if name == STATUS_FILE {
                    self.status_bytes = fs::read(file).unwrap().iter().filter(|b| **b == 0).count();
                }
                self.names.push(name);
            }
            fs::write(image, b"stick").map_err(|e| e.to_string())
        }
    }
}

#[test]
fn a_windows_reinstall_fetches_the_signed_package_and_puts_it_on_the_next_starts_stick() {
    let world = World::new("win-ask", Guest::Windows);
    let mut sticks = Sticks::default();
    let pending =
        ask(&world.machine(), Action::Reinstall, false, &mut FakeNetwork, 1_764_460_800, &mut sticks.maker())
            .unwrap();
    assert_eq!(pending.version, FAKE_DRIVER_VERSION);
    assert_eq!(pending.request, "1764460800-reinstall");
    for name in driver::REQUIRED {
        assert!(sticks.names.iter().any(|n| n == name), "{name} is on the stick");
    }
    for name in [carrier::RUN_FILE, windows_task::START_TASK_FILE, carrier::GRAPHICS_DRIVER.file, STATUS_FILE]
    {
        assert!(sticks.names.iter().any(|n| n == name), "{name} is on the stick");
    }
    assert!(!sticks.names.iter().any(|n| n == driver::MANIFEST_NAME), "Windows' manifest stays on the Mac");
    assert_eq!(sticks.status_bytes, STATUS_BYTES);
    assert!(sticks.run_file.contains("request 1764460800-reinstall\r\n"));
    assert!(sticks.run_file.contains("run\tgraphics-driver\t"));
    assert_eq!(world.machine_file()["stick"], STICK_IMAGE);
    assert!(world.folder.join(STICK_IMAGE).is_file());
    assert!(!world.folder.join("driver-update-files").exists(), "the stick's own files are not left behind");
    assert_eq!(request::pending(&world.folder), Some(pending));
    assert_eq!(published_version(&world.support, Guest::Windows).as_deref(), Some(FAKE_DRIVER_VERSION));
}

#[test]
fn a_package_whose_manifest_no_release_key_signed_is_refused_and_nothing_is_attached() {
    struct Unsigned;
    impl Transport for Unsigned {
        fn release_keys(&self) -> Vec<&'static str> {
            Vec::new()
        }
        fn head(
            &mut self,
            url: &str,
        ) -> Result<crate::install::fetch::Head, crate::install::fetch::FetchError> {
            FakeNetwork.head(url)
        }
        fn get_from(
            &mut self,
            url: &str,
            from: u64,
            out: &mut dyn std::io::Write,
            progress: &mut dyn FnMut(u64) -> bool,
        ) -> Result<(), crate::install::fetch::FetchError> {
            FakeNetwork.get_from(url, from, out, progress)
        }
        fn text(&mut self, url: &str) -> Result<String, crate::install::fetch::FetchError> {
            FakeNetwork.text(url)
        }
    }
    let world = World::new("win-unsigned", Guest::Windows);
    let mut sticks = Sticks::default();
    let refused = ask(&world.machine(), Action::Reinstall, false, &mut Unsigned, 1, &mut sticks.maker());
    assert!(refused.unwrap_err().contains("not signed by a Guesthouse release key"));
    assert!(sticks.names.is_empty());
    assert!(world.machine_file().get("stick").is_none());
    assert_eq!(request::pending(&world.folder), None);
}

#[test]
fn nothing_is_asked_of_a_running_machine_or_one_guesthouse_did_not_install() {
    let world = World::new("win-running", Guest::Windows);
    let mut sticks = Sticks::default();
    let running = ask(&world.machine(), Action::Reinstall, true, &mut FakeNetwork, 1, &mut sticks.maker());
    assert_eq!(running.unwrap_err(), offer::RUNNING);
    let not_offered = ask(&world.machine(), Action::Update, false, &mut FakeNetwork, 1, &mut sticks.maker());
    assert!(not_offered.unwrap_err().contains("Update Driver is not offered"));
    fs::remove_file(world.folder.join(state::STATE_FILE)).unwrap();
    let other = ask(&world.machine(), Action::Reinstall, false, &mut FakeNetwork, 1, &mut sticks.maker());
    assert_eq!(other.unwrap_err(), offer::NOT_INSTALLED_HERE);
    assert!(sticks.names.is_empty());
}

#[test]
fn a_windows_result_ends_the_request_only_once_the_machine_is_off() {
    let world = World::new("win-settle", Guest::Windows);
    let mut sticks = Sticks::default();
    let pending =
        ask(&world.machine(), Action::Reinstall, false, &mut FakeNetwork, 1, &mut sticks.maker()).unwrap();
    let said = "guesthouse: start task 1\nguesthouse: graphics-driver ok 0.3.107\n";
    let while_running = request::settle(&world.folder, Guest::Windows, &pending, said, true);
    assert!(matches!(while_running, Stage::Ended(Last { installed: true, .. })));
    assert_eq!(world.machine_file()["stick"], STICK_IMAGE, "QEMU still holds the stick");
    let off = request::settle(&world.folder, Guest::Windows, &pending, said, false);
    assert!(matches!(off, Stage::Ended(_)));
    assert!(world.machine_file().get("stick").is_none());
    assert!(!world.folder.join(STICK_IMAGE).exists());
    assert_eq!(request::pending(&world.folder), None);
    assert_eq!(driver_version::reported_version(&world.folder).as_deref(), Some("0.3.107"));
    assert_eq!(request::start_task(&world.folder), Some(1));
    let page = status(&world.machine(), false);
    assert_eq!(page["installed"], "0.3.107");
    assert_eq!(page["message"], "Driver 0.3.107 went in.", "the version the guest says it runs");
    assert!(page["command"].is_null());
}

#[test]
fn a_failed_update_says_the_driver_still_in_place_and_keeps_its_version() {
    let world = World::new("win-failed", Guest::Windows);
    driver_version::record_reported(&world.folder, "0.0.0").unwrap();
    request::keep_heard(&world.folder, &report::parse("guesthouse: start task 1", false));
    let mut sticks = Sticks::default();
    let pending =
        ask(&world.machine(), Action::Reinstall, false, &mut FakeNetwork, 1, &mut sticks.maker()).unwrap();
    let said = "guesthouse: graphics-driver failed 0x800b0109 0.0.0\n";
    request::settle(&world.folder, Guest::Windows, &pending, said, false);
    assert_eq!(driver_version::reported_version(&world.folder).as_deref(), Some("0.0.0"));
    let page = status(&world.machine(), false);
    assert_eq!(
        page["message"],
        "Driver 0.0.0 did not go in (0x800b0109). The driver that was there, 0.0.0, is still in place."
    );
    assert_eq!(page["offers"][0]["enabled"], true, "it can be tried again");
}

#[test]
fn a_restart_result_keeps_the_stick_for_the_start_that_checks_it() {
    let world = World::new("win-restart", Guest::Windows);
    let mut sticks = Sticks::default();
    let pending =
        ask(&world.machine(), Action::Reinstall, false, &mut FakeNetwork, 1, &mut sticks.maker()).unwrap();
    let said = "guesthouse: graphics-driver restart 0.0.0\n";
    assert_eq!(request::settle(&world.folder, Guest::Windows, &pending, said, false), Stage::NeedsRestart);
    assert_eq!(world.machine_file()["stick"], STICK_IMAGE);
    assert!(request::pending(&world.folder).is_some());
}

#[test]
fn an_older_windows_machine_is_told_plainly_and_shown_the_command_once_the_stick_is_on() {
    let world = World::new("win-older", Guest::Windows);
    let before = status(&world.machine(), false);
    assert_eq!(before["message"], words::OLDER_WINDOWS);
    assert!(before["command"].is_null(), "no stick yet, so no command");
    let mut sticks = Sticks::default();
    ask(&world.machine(), Action::Reinstall, false, &mut FakeNetwork, 1, &mut sticks.maker()).unwrap();
    // The stand-in stick is not FAT, so the guest has said nothing.
    let waiting = status(&world.machine(), false);
    assert_eq!(waiting["command"], windows_task::ONE_TIME_COMMAND);
    assert_eq!(waiting["pending"]["stage"], "waiting");
    assert!(
        waiting["message"].as_str().unwrap().starts_with("This machine was installed before driver updates")
    );
    assert!(waiting["offers"].as_array().unwrap().iter().all(|o| o["enabled"] == false));
    cancel(&world.machine(), false).unwrap();
    assert!(world.machine_file().get("stick").is_none());
    assert!(status(&world.machine(), false)["pending"].is_null());
}

#[test]
fn a_linux_update_is_read_from_the_serial_log_of_the_start_that_carried_it() {
    let world = World::new("linux", Guest::Ubuntu);
    driver_version::record_reported(&world.folder, "0.0.0").unwrap();
    assert_eq!(
        look_for_published(&world.support, Guest::Ubuntu, &mut FakeSite::default()).unwrap(),
        FAKE_LINUX_VERSION
    );
    let page = status(&world.machine(), false);
    assert_eq!(page["offers"][0]["action"], "update");
    let mut sticks = Sticks::default();
    let pending =
        ask(&world.machine(), Action::Update, false, &mut FakeSite::default(), 1, &mut sticks.maker())
            .unwrap();
    assert_eq!(pending.version, FAKE_LINUX_VERSION);
    assert!(sticks.names.iter().any(|n| n == driver::LINUX.manifest), "Linux's manifest goes to the guest");
    assert!(sticks.names.iter().any(|n| n == driver::LINUX_SCRIPT));
    assert!(!sticks.names.iter().any(|n| n == windows_task::START_TASK_FILE));
    assert!(sticks.run_file.ends_with("request 1-update\r\n"));
    // A log from before the request says nothing about it.
    fs::write(world.run.join("serial.log"), "guesthouse: driver installed\n").unwrap();
    let old_log = Pending { made_at: u64::MAX, ..pending.clone() };
    assert_eq!(request::guest_said(Guest::Ubuntu, &world.folder, &world.run, &old_log), "");
    // An older service says only that it worked.
    let said = request::guest_said(Guest::Ubuntu, &world.folder, &world.run, &pending);
    request::settle(&world.folder, Guest::Ubuntu, &pending, &said, false);
    assert_eq!(driver_version::reported_version(&world.folder).as_deref(), Some(FAKE_LINUX_VERSION));
    assert!(world.machine_file().get("stick").is_none());
}

#[test]
fn an_install_keeps_the_version_and_start_task_its_first_start_reported() {
    let world = World::new("note", Guest::Windows);
    let said = format!(
        "guesthouse: driver installed\nguesthouse: start task 1\n{} 0.3.107\nguesthouse: first start ok\n",
        report::version_line_start()
    );
    note_install(&world.folder, &said);
    assert_eq!(driver_version::reported_version(&world.folder).as_deref(), Some("0.3.107"));
    assert_eq!(request::start_task(&world.folder), Some(1));
    let page = status(&world.machine(), false);
    assert_eq!(page["installed"], "0.3.107");
    assert!(page["message"].is_null());
}

#[test]
fn a_machine_that_never_reported_shows_no_version() {
    let world = World::new("unreported", Guest::Windows);
    note_install(&world.folder, "guesthouse: first start ok\nguesthouse: graphics-driver version 0.3\n");
    assert!(status(&world.machine(), false)["installed"].is_null());
}

#[test]
fn a_helper_too_old_for_the_clock_is_said_on_the_driver_page_until_a_new_one_reports() {
    let world = World::new("old-helper", Guest::Fedora);
    assert!(status(&world.machine(), true)["message"].is_null());
    crate::guest_channel::record_helper(&world.folder, 1);
    assert_eq!(
        status(&world.machine(), true)["message"],
        "This machine's guest helper is older than this Guesthouse, so Fedora's clock can stay behind after the Mac sleeps. A newer driver package brings the new one."
    );
    // A helper that sets the clock but cannot write the disks out before a snapshot is not named:
    // the snapshot says that itself.
    crate::guest_channel::record_helper(&world.folder, crate::guest_channel::CLOCK_HELPER);
    assert!(status(&world.machine(), true)["message"].is_null());
    crate::guest_channel::record_helper(&world.folder, crate::guest_channel::HELPER_VERSION);
    assert!(status(&world.machine(), true)["message"].is_null());
    assert!(words::old_helper(Guest::Windows).ends_with("A newer Guesthouse brings the new one."));
}

#[test]
fn waiting_wording_notes_restart_is_only_if_needed() {
    assert_eq!(
        words::waiting("0.3.211", "Windows", true),
        "Driver 0.3.211 is going in during this start. Windows restarts once by itself if needed."
    );
    assert_eq!(
        words::waiting("0.3.211", "Windows", false),
        "Driver 0.3.211 goes in at the machine's next start. Windows restarts once by itself if needed."
    );
}

mod clipboard;

#[test]
fn a_release_withdrawn_since_the_offer_cannot_downgrade_the_guest() {
    let world = World::new("withdrawn", Guest::Windows);
    driver_version::record_reported(&world.folder, "0.3.229").unwrap();
    keep_published(&world.support, package_of(Guest::Windows), "0.3.230").unwrap();
    let mut sticks = Sticks::default();
    let result = ask(&world.machine(), Action::Update, false, &mut FakeNetwork, 1, &mut sticks.maker());
    assert!(result.is_err());
    assert!(sticks.names.is_empty());
    assert!(request::pending(&world.folder).is_none());
    let page = status(&world.machine(), false);
    assert_eq!(page["published"], FAKE_DRIVER_VERSION);
    assert_eq!(page["offers"][0]["reason"], offer::NEWER_IN_GUEST);
}

#[test]
fn fedora_fetches_its_own_signed_manifest_then_prepares_the_update_while_off() {
    let world = World::new("fedora-update", Guest::Fedora);
    let mut site = FakeSite::default();
    driver_version::record_reported(&world.folder, "0.0.0").unwrap();
    assert_eq!(look_for_published(&world.support, Guest::Fedora, &mut site).unwrap(), FAKE_LINUX_VERSION);
    assert!(published_version(&world.support, Guest::Ubuntu).is_none());
    assert!(request::pending(&world.folder).is_none());
    assert_eq!(status(&world.machine(), true)["offers"][0]["enabled"], false);
    assert_eq!(status(&world.machine(), false)["offers"][0]["action"], "update");
    let mut sticks = Sticks::default();
    let pending = ask(&world.machine(), Action::Update, false, &mut site, 1, &mut sticks.maker()).unwrap();
    assert_eq!(pending.version, FAKE_LINUX_VERSION);
    assert!(sticks.names.iter().any(|name| name == driver::LINUX_FEDORA.manifest));
}

#[test]
fn the_click_checks_the_host_before_fetching_payload_and_allows_an_informed_choice() {
    let world = World::new("mac-advice", Guest::Fedora);
    let mut site = FakeSite { macos_features_from: Some("0.12.0"), ..Default::default() };
    driver_version::record_reported(&world.folder, "0.0.0").unwrap();
    look_for_published(&world.support, Guest::Fedora, &mut site).unwrap();
    let mut sticks = Sticks::default();
    let host = MacHost { version: "0.9.9", displayed_advice: None };
    let notice =
        ask_on_mac(&world.machine(), Action::Update, host, &mut site, 1, &mut sticks.maker()).unwrap_err();
    assert!(notice.contains("0.12.0") && notice.contains(FAKE_LINUX_VERSION));
    assert!(!downloads(&world.support).join(LINUX_FEDORA.folder).join(FAKE_LINUX_VERSION).exists());
    assert!(request::pending(&world.folder).is_none());
    let text =
        fs::read_to_string(downloads(&world.support).join(LINUX_FEDORA.folder).join(VERIFIED_MANIFEST))
            .unwrap();
    let release = driver::Manifest::parse_signed(&LINUX_FEDORA, &text, &site.release_keys()).unwrap();
    for host in ["0.12.0", "0.12.1", "unknown"] {
        assert_eq!(host_advice(&release, host, None), None);
    }
    assert_eq!(host_advice(&release, "0.9.9", Some("9.0.0")), None);
    assert_eq!(host_advice(&release, "0.9.9", Some(FAKE_LINUX_VERSION)).as_ref(), Some(&notice));
    let host = MacHost { version: "0.9.9", displayed_advice: Some(&notice) };
    assert!(ask_on_mac(&world.machine(), Action::Update, host, &mut site, 2, &mut sticks.maker()).is_ok());
}
