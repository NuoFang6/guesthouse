// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Asked before it hurts: a start is judged for memory and disk first (`actions::start`), with
//! stand-in facts for the Mac, and only a clear check, or Start Anyway, sends `Op::Start`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use guesthouse_core::protocol::{MachineState, Response};
use guesthouse_ui::{TabId, UiAction};

use crate::actions::start::{DiskFacts, HostFacts};
use crate::agent::{AgentEvent, AgentPacket};
use crate::app::App;
use crate::app::message::AppMsg;
use crate::args::{AgentMode, LaunchOptions, SecondLaunchAsk};
use crate::shell::native::MockShell;

const GB: i64 = 1_000_000_000;

/// A 16 GB Mac with 12 GB free and a nearly empty 64 GB disk on a volume with 200 GB free:
/// nothing in the way, and nothing known of the driver.
fn roomy() -> HostFacts {
    HostFacts {
        host_mb: 16384,
        available_mb: Some(12288),
        disk: Some(DiskFacts { size_bytes: 64 * GB, on_disk_bytes: GB, free_bytes: 200 * GB }),
        driver: None,
    }
}

/// A machine folder as `write_test_machine` makes it, with the memory and kind given.
fn machine(support: &Path, id: &str, name: &str, kind: &str, memory_mb: u64, give_back: bool) {
    let dir = support.join("Machines").join(id);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("disk.img"), vec![0u8; 4096]).unwrap();
    std::fs::write(dir.join("code.fd"), vec![0u8; 64]).unwrap();
    std::fs::write(dir.join("vars.fd"), vec![0u8; 64]).unwrap();
    let settings = serde_json::json!({
        "name": name, "kind": kind, "cores": 4, "memory_mb": memory_mb, "disk": "disk.img",
        "firmware_code": "code.fd", "firmware_vars": "vars.fd", "memory_give_back": give_back,
    });
    std::fs::write(dir.join("machine.json"), settings.to_string()).unwrap();
}

struct Rig {
    app: App,
    rx: Receiver<AppMsg>,
    shell: Arc<MockShell>,
}

impl Rig {
    fn new(support: &Path, facts: HostFacts) -> Self {
        Self::with(support, facts, LaunchOptions::default())
    }

    fn with(support: &Path, facts: HostFacts, opts: LaunchOptions) -> Self {
        let (tx, rx) = mpsc::channel();
        let opts = LaunchOptions {
            agent_mode: Some(AgentMode::Socket),
            fake_agent: Some(PathBuf::from("/nonexistent/fake-agent")),
            ..opts
        };
        let shell = Arc::new(MockShell::new());
        let mut app =
            App::new(&opts, support.to_path_buf(), true, shell.clone(), tx, Arc::new(AtomicUsize::new(0)));
        app.agent_connected = true;
        app.areas.start.facts = Some(facts);
        Self { app, rx, shell }
    }

    /// The agent says machine `id` is in `state`.
    fn agent_says(&mut self, id: &str, state: &str) {
        let line = MachineState { machine: id.into(), state: state.into(), ..Default::default() };
        self.app.handle_message(AppMsg::Agent(AgentEvent::Packet(Box::new(AgentPacket::State(line)))));
    }

    /// Handles messages as the loop does until the checks' result is in.
    /// The wait is for all of them together: the machine cache's refreshes keep coming meanwhile.
    fn checked(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let msg = self.rx.recv_timeout(left).expect("the checks came back");
            let done = matches!(msg, AppMsg::Work(_));
            self.app.handle_message(msg);
            if done {
                return;
            }
        }
    }

    /// Lets the machine cache's refresh that the app's start began come in: it replaces the
    /// driver offers a test puts in. Nothing after it reloads the list, so no other follows.
    fn settle(&mut self) {
        let mut seen = false;
        loop {
            let wait = if seen { Duration::from_millis(300) } else { Duration::from_secs(10) };
            let Ok(msg) = self.rx.recv_timeout(wait) else {
                assert!(seen, "the machine cache came back");
                return;
            };
            seen |= matches!(msg, AppMsg::DriverInfo(_));
            self.app.handle_message(msg);
        }
    }

    fn act(&mut self, action: UiAction) {
        self.app.handle_message(AppMsg::Ui(action));
    }

    /// The machines a start was sent for.
    fn starts(&self) -> Vec<String> {
        self.app
            .agent
            .sent
            .lock()
            .unwrap()
            .iter()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .filter(|req| req["op"] == "start")
            .map(|req| req["machine"].as_str().unwrap().to_owned())
            .collect()
    }

    /// The dialog's title, body and buttons, if one is up.
    fn dialog(&self) -> Option<(String, String, String, String)> {
        let d = self.app.build_model().dialog?;
        Some((d.title, d.body, d.cancel_label, d.confirm_label))
    }
}

#[test]
fn too_little_headroom_with_another_machine_live_is_explained_and_nothing_starts() {
    let tmp = tempfile::tempdir().unwrap();
    machine(tmp.path(), "work", "Work", "windows", 8192, false);
    machine(tmp.path(), "other", "Other", "linux", 8192, false);
    let mut rig = Rig::new(tmp.path(), roomy());
    // Still shutting down counts as holding its memory, stalled or not.
    for state in ["running", "stopping", "stopping_stalled", "starting"] {
        rig.agent_says("other", state);
        rig.act(UiAction::StartMachine("work".into()));
        rig.checked();
        let (title, body, cancel, confirm) = rig.dialog().unwrap_or_else(|| panic!("{state}: no dialog"));
        assert_eq!(title, "Not enough memory to start Work");
        assert_eq!(
            body,
            "Work is set to 8 GB and this Mac has 4 GB to spare, because Other is running with 8 GB. Shut Other down, or give Work less."
        );
        assert_eq!((cancel.as_str(), confirm.as_str()), ("Cancel", "Change Memory"), "no Start Anyway");
        assert!(rig.starts().is_empty(), "{state}: nothing sent");
        rig.act(UiAction::CancelDialog);
        assert!(rig.dialog().is_none());
    }
    // Change Memory goes to where the memory is set, and still starts nothing.
    rig.act(UiAction::StartMachine("work".into()));
    rig.checked();
    rig.app.tab = TabId::Storage;
    rig.act(UiAction::ShowAllMachines(true));
    rig.act(UiAction::ConfirmDialog);
    assert_eq!((rig.app.selected.as_deref(), rig.app.tab), (Some("work"), TabId::Hardware));
    assert!(!rig.app.all_machines, "on that machine's page");
    assert!(rig.starts().is_empty() && rig.dialog().is_none());
    // The other one off: room enough, and the start goes at once.
    rig.agent_says("other", "off");
    rig.act(UiAction::StartMachine("work".into()));
    rig.checked();
    assert_eq!(rig.dialog(), None);
    assert_eq!(rig.starts(), ["work"]);
}

#[test]
fn low_free_memory_warns_and_start_anyway_starts_while_cancel_sends_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    machine(tmp.path(), "work", "Work", "windows", 4096, false);
    let mut rig = Rig::new(tmp.path(), HostFacts { available_mb: Some(3000), ..roomy() });

    rig.act(UiAction::StartMachine("work".into()));
    rig.checked();
    let (title, body, cancel, confirm) = rig.dialog().expect("a warning");
    assert_eq!(title, "Not enough memory to start Work");
    assert_eq!(body, "Work is set to 4 GB and this Mac has 1.9 GB to spare. Give Work less.");
    assert_eq!((cancel.as_str(), confirm.as_str()), ("Cancel", "Start Anyway"));
    rig.act(UiAction::CancelDialog);
    assert!(rig.dialog().is_none() && rig.starts().is_empty(), "Cancel sends nothing");

    // Escape closes it the same way.
    rig.act(UiAction::StartMachine("work".into()));
    rig.checked();
    rig.act(UiAction::CloseModal);
    rig.act(UiAction::ConfirmDialog);
    assert!(rig.starts().is_empty(), "a closed dialog answers nothing");

    rig.act(UiAction::StartMachine("work".into()));
    rig.checked();
    rig.act(UiAction::ConfirmDialog);
    rig.checked();
    assert_eq!(rig.dialog(), None);
    assert_eq!(rig.starts(), ["work"]);
}

#[test]
fn a_machine_that_gives_memory_back_budgets_less() {
    let tmp = tempfile::tempdir().unwrap();
    machine(tmp.path(), "lean", "Lean", "linux", 12288, true);
    machine(tmp.path(), "full", "Full", "linux", 12288, false);
    machine(tmp.path(), "other", "Other", "windows", 4096, false);
    // 16 GB less 4 GB held less the Mac's 4 GB leaves 8 GB; little free now.
    let mut rig = Rig::new(tmp.path(), HostFacts { available_mb: Some(2000), ..roomy() });
    rig.agent_says("other", "running");

    rig.act(UiAction::StartMachine("full".into()));
    rig.checked();
    assert_eq!(rig.dialog().unwrap().0, "Not enough memory to start Full");
    rig.act(UiAction::CancelDialog);

    // Half of 12 GB is 6 GB, which fits, and what is free now is not held against it.
    rig.act(UiAction::StartMachine("lean".into()));
    rig.checked();
    assert_eq!(rig.dialog(), None);
    assert_eq!(rig.starts(), ["lean"]);

    // With more held, its base need is said beside its size.
    rig.agent_says("lean", "off");
    machine(tmp.path(), "big", "Big", "windows", 4096, false);
    rig.app.reload_machines();
    rig.agent_says("big", "running");
    rig.act(UiAction::StartMachine("lean".into()));
    rig.checked();
    let (_, body, _, confirm) = rig.dialog().unwrap();
    assert_eq!(
        body,
        "Lean is set to 12 GB and gives back what it does not use, but needs at least 6 GB, and this Mac has 4 GB to spare. Shut a machine down, or give Lean less."
    );
    assert_eq!(confirm, "Change Memory");
}

#[test]
fn a_disk_under_the_floor_is_refused_and_one_that_could_fill_the_volume_warns() {
    let tmp = tempfile::tempdir().unwrap();
    machine(tmp.path(), "work", "Work", "windows", 4096, false);
    let disk = |free| Some(DiskFacts { size_bytes: 64 * GB, on_disk_bytes: 10 * GB, free_bytes: free });

    let mut rig = Rig::new(tmp.path(), HostFacts { disk: disk(4 * GB), ..roomy() });
    rig.act(UiAction::StartMachine("work".into()));
    rig.checked();
    let (title, body, cancel, confirm) = rig.dialog().expect("refused");
    assert_eq!(title, "This Mac is almost out of disk space");
    assert_eq!(
        body,
        "It has 4 GB free, and Work needs room to write to its disk: if the Mac fills up, Work stops in the middle of a write. Free some space on this Mac, or move machines you do not need to the Trash, and then start Work."
    );
    assert_eq!((cancel.as_str(), confirm.as_str()), ("Cancel", "Show in Finder"));
    rig.act(UiAction::ConfirmDialog);
    let shown = rig.shell.revealed.lock().unwrap().clone();
    assert_eq!(
        shown,
        [tmp.path().join("Machines/work/disk.img").display().to_string()],
        "the disk, where it lies"
    );
    assert!(rig.starts().is_empty());

    // 54 GB to grow plus 2 GB margin against 30 GB free: a warning.
    rig.app.areas.start.facts = Some(HostFacts { disk: disk(30 * GB), ..roomy() });
    rig.act(UiAction::StartMachine("work".into()));
    rig.checked();
    let (title, body, _, confirm) = rig.dialog().expect("a warning");
    assert_eq!(title, "Work's disk could fill this Mac");
    assert_eq!(
        body,
        "Work's disk can grow by up to 56 GB and this Mac has 30 GB free. It only takes the room the guest writes, so it may never get that big. If this Mac fills up, Work stops. You can start it anyway, or free some space first."
    );
    assert_eq!(confirm, "Start Anyway");
    rig.act(UiAction::ConfirmDialog);
    rig.checked();
    assert_eq!(rig.starts(), ["work"]);
}

#[test]
fn start_anyway_passes_one_check_and_the_next_still_asks() {
    let tmp = tempfile::tempdir().unwrap();
    machine(tmp.path(), "work", "Work", "windows", 4096, false);
    let disk = Some(DiskFacts { size_bytes: 64 * GB, on_disk_bytes: 10 * GB, free_bytes: 30 * GB });
    let mut rig = Rig::new(tmp.path(), HostFacts { available_mb: Some(3000), disk, ..roomy() });
    rig.act(UiAction::StartMachine("work".into()));
    rig.checked();
    assert_eq!(rig.dialog().unwrap().0, "Not enough memory to start Work");
    rig.act(UiAction::ConfirmDialog);
    rig.checked();
    assert_eq!(rig.dialog().unwrap().0, "Work's disk could fill this Mac", "memory not asked again");
    assert!(rig.starts().is_empty());
    rig.act(UiAction::ConfirmDialog);
    rig.checked();
    assert_eq!(rig.dialog(), None);
    assert_eq!(rig.starts(), ["work"]);
}

#[test]
fn all_clear_starts_at_once_and_a_second_press_meanwhile_is_one_start() {
    let tmp = tempfile::tempdir().unwrap();
    machine(tmp.path(), "work", "Work", "windows", 4096, false);
    let mut rig = Rig::new(tmp.path(), roomy());
    rig.act(UiAction::StartMachine("work".into()));
    rig.act(UiAction::StartMachine("work".into()));
    assert!(rig.app.toast.as_ref().is_some_and(|(t, _, _)| t.contains("Checking memory and disk")));
    rig.checked();
    assert_eq!(rig.dialog(), None);
    assert_eq!(rig.starts(), ["work"]);
}

#[test]
fn start_from_the_command_line_and_from_a_second_launch_is_checked_the_same() {
    let tmp = tempfile::tempdir().unwrap();
    machine(tmp.path(), "work", "Work", "windows", 8192, false);
    machine(tmp.path(), "other", "Other", "linux", 8192, false);
    let opts = LaunchOptions { start_machine: Some("Work".into()), ..Default::default() };
    let mut rig = Rig::with(tmp.path(), roomy(), opts);
    rig.act(UiAction::ShowAllMachines(true));
    // `--start Work` runs once the agent has answered its list, which says Other runs.
    let mut list = Response::ok(1);
    list.machines =
        Some(vec![MachineState { machine: "other".into(), state: "running".into(), ..Default::default() }]);
    rig.app.handle_message(AppMsg::Agent(AgentEvent::Packet(Box::new(AgentPacket::Reply(Arc::new(list))))));
    assert!(!rig.app.all_machines, "the machine asked for is shown");
    rig.checked();
    assert_eq!(rig.dialog().unwrap().0, "Not enough memory to start Work");
    assert!(rig.starts().is_empty());
    rig.act(UiAction::CancelDialog);

    // Also when it is the selected one already.
    rig.act(UiAction::ShowAllMachines(true));
    rig.app.handle_message(AppMsg::SecondLaunch(SecondLaunchAsk::Start("Work".into())));
    assert!(!rig.app.all_machines, "the machine asked for is shown");
    rig.checked();
    assert_eq!(rig.dialog().unwrap().0, "Not enough memory to start Work");
    assert!(rig.starts().is_empty());
    rig.act(UiAction::CancelDialog);

    rig.agent_says("other", "off");
    rig.app.handle_message(AppMsg::SecondLaunch(SecondLaunchAsk::Start("Work".into())));
    rig.checked();
    assert_eq!(rig.starts(), ["work"]);
}

#[test]
fn the_macs_own_facts_are_read_from_the_disk_where_it_lies() {
    let tmp = tempfile::tempdir().unwrap();
    let disk = tmp.path().join("sparse.img");
    std::fs::File::create(&disk).unwrap().set_len(1_000_000_000).unwrap();
    let facts = crate::actions::start::read_facts(&disk);
    assert!(facts.host_mb >= 4096, "{facts:?}");
    assert!(facts.available_mb.is_some_and(|mb| mb > 0), "{facts:?}");
    let found = facts.disk.expect("the disk is there");
    assert_eq!(found.size_bytes, 1_000_000_000);
    assert!(found.on_disk_bytes < found.size_bytes, "a sparse file takes less than its size");
    assert!(found.free_bytes > 0);
    assert_eq!(crate::actions::start::read_facts(Path::new("/no/such/disk.img")).disk, None);
}

#[test]
fn start_is_offered_only_with_the_agent_there_and_a_launch_configuration() {
    let tmp = tempfile::tempdir().unwrap();
    machine(tmp.path(), "work", "Work", "windows", 4096, false);
    // One run by hand: no firmware named, so the agent cannot start it; it names its screen.
    let by_hand = tmp.path().join("Machines/hand");
    std::fs::create_dir_all(&by_hand).unwrap();
    std::fs::write(by_hand.join("disk.img"), vec![0u8; 4096]).unwrap();
    let settings = serde_json::json!({"name": "Hand", "kind": "windows", "cores": 2, "memory_mb": 2048,
        "disk": "disk.img", "frames": "hand.frames"});
    std::fs::write(by_hand.join("machine.json"), settings.to_string()).unwrap();
    let mut rig = Rig::new(tmp.path(), roomy());
    rig.app.reload_machines();
    let vm = |rig: &Rig, id: &str| rig.app.build_model().machines.into_iter().find(|m| m.id == id).unwrap();

    assert!(vm(&rig, "work").can_start);
    assert!(!vm(&rig, "hand").can_start, "no launch configuration");
    rig.app.agent_connected = false;
    assert!(!vm(&rig, "work").can_start, "agent not there");
    rig.app.agent_connected = true;

    // Show Screen: while a process may be up, shutting down included; one run by hand always.
    for (state, screen) in [
        ("off", false),
        ("starting", true),
        ("running", true),
        ("stopping", true),
        ("stopping_stalled", true),
        ("failed", false),
    ] {
        rig.agent_says("work", state);
        assert_eq!(vm(&rig, "work").can_screen, screen, "{state}");
        assert_eq!(vm(&rig, "work").can_start, matches!(state, "off" | "failed"), "{state}");
    }
    assert!(vm(&rig, "hand").can_screen);
}

#[test]
fn an_old_or_missing_driver_is_said_after_memory_and_disk_and_points_to_the_update() {
    use crate::app::drivers::CachedDriverInfo;
    use guesthouse_core::driver_version::DriverState;

    let tmp = tempfile::tempdir().unwrap();
    machine(tmp.path(), "work", "Work", "windows", 4096, false);
    let old = DriverState::Old { reported: "0.3.1".into(), released: "0.3.2".into() };
    let mut rig = Rig::new(tmp.path(), HostFacts { driver: Some(old.clone()), ..roomy() });
    let offer = |advice: Option<&str>| {
        let mut info = CachedDriverInfo::from_status(&serde_json::json!({
            "installed": "0.3.1", "published": "0.3.2", "offers": [{"action": "update", "enabled": true}]}));
        info.host_advice = advice.map(str::to_owned);
        info
    };

    rig.settle();
    // No offer read yet: nothing to point to, so nothing is said.
    rig.act(UiAction::StartMachine("work".into()));
    rig.checked();
    assert_eq!(rig.starts(), ["work"]);

    rig.app.driver_cache.insert("work".into(), offer(None));
    // Memory first: the driver waits until memory and disk are clear.
    rig.app.areas.start.facts =
        Some(HostFacts { available_mb: Some(3000), driver: Some(old.clone()), ..roomy() });
    rig.act(UiAction::StartMachine("work".into()));
    rig.checked();
    assert_eq!(rig.dialog().unwrap().0, "Not enough memory to start Work");
    rig.act(UiAction::ConfirmDialog);
    rig.checked();
    let (title, body, cancel, confirm) = rig.dialog().expect("the driver's line");
    assert_eq!(title, "The graphics driver in Work is older than this Guesthouse");
    assert_eq!(
        body,
        "It still works. Updating takes about a minute and restarts the machine's screen, not the machine. To do it, choose Update Driver on the Display tab, then start Work."
    );
    assert_eq!((cancel.as_str(), confirm.as_str()), ("Cancel", "Start Anyway"));
    rig.act(UiAction::ConfirmDialog);
    rig.checked();
    assert_eq!(rig.starts(), ["work", "work"]);

    let missing = DriverState::Missing { released: "0.3.2".into() };
    rig.app.areas.start.facts = Some(HostFacts { driver: Some(missing), ..roomy() });
    rig.act(UiAction::StartMachine("work".into()));
    rig.checked();
    assert_eq!(rig.dialog().unwrap().0, "The graphics driver in Work is missing");
    rig.act(UiAction::CancelDialog);
    assert_eq!(rig.starts().len(), 2, "Cancel sends nothing");

    // The update needs a newer Guesthouse on this Mac: the card says so, Start does not repeat it.
    rig.app.driver_cache.insert("work".into(), offer(Some("Update Guesthouse first.")));
    rig.app.areas.start.facts = Some(HostFacts { driver: Some(old), ..roomy() });
    rig.act(UiAction::StartMachine("work".into()));
    rig.checked();
    assert_eq!(rig.dialog(), None);
    // An update already waiting for this start: the core says nothing (`Unknown`).
    rig.app.driver_cache.insert("work".into(), offer(None));
    rig.app.areas.start.facts = Some(HostFacts { driver: Some(DriverState::Unknown), ..roomy() });
    rig.act(UiAction::StartMachine("work".into()));
    rig.checked();
    assert_eq!(rig.dialog(), None);
    assert_eq!(rig.starts().len(), 4);
}

// New Machine → Use an Existing Disk: QEMU's firmware for ARM, where the agent's install finds it.

#[test]
fn firmware_is_looked_for_beside_the_apps_qemu_then_the_bundle_the_environment_and_homebrew_last() {
    use crate::actions::new_machine::{HOMEBREW_FIRMWARE, find_firmware_files, firmware_dirs};

    let tmp = tempfile::tempdir().unwrap();
    let app = tmp.path().join("Guesthouse.app/Contents");
    let vmm = app.join("Helpers/guesthouse-vmm");
    let exe = app.join("MacOS/Guesthouse");
    let env = tmp.path().join("env-firmware");
    let dirs = firmware_dirs(Some(&vmm), Some(&exe), Some(env.clone()), None);
    assert_eq!(
        dirs,
        [
            app.join("Resources/firmware"),
            app.join("share/qemu"),
            app.join("Helpers/pc-bios"),
            env.clone(),
            PathBuf::from(HOMEBREW_FIRMWARE),
        ],
        "standalone Resources/firmware first, Homebrew last"
    );
    // Without a VMM path, the app bundle still checks Resources/firmware.
    let native_only = firmware_dirs(None, Some(&exe), Some(env.clone()), None);
    assert_eq!(native_only, [app.join("Resources/firmware"), env.clone(), PathBuf::from(HOMEBREW_FIRMWARE),]);
    // A binary from a prefix has its own share/qemu first.
    let brew = firmware_dirs(Some(Path::new("/opt/homebrew/bin/guesthouse-vmm")), None, None, None);
    assert_eq!(
        brew,
        ["/opt/homebrew/share/qemu", "/opt/homebrew/bin/pc-bios", "/opt/homebrew/Resources/firmware"]
            .map(PathBuf::from),
        "Homebrew's folder once"
    );

    let file = |dir: &Path, name: &str| {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join(name), b"fd").unwrap();
    };
    let looked = [app.join("Resources/firmware"), env.clone()];
    let missing = find_firmware_files(&looked).unwrap_err();
    assert!(
        missing.contains("edk2-aarch64-code.fd") && missing.contains(&env.display().to_string()),
        "{missing}"
    );
    // A folder with only the code is passed over; edk2-arm-vars.fd counts.
    file(&app.join("Resources/firmware"), "edk2-aarch64-code.fd");
    file(&env, "edk2-aarch64-code.fd");
    file(&env, "edk2-arm-vars.fd");
    assert_eq!(
        find_firmware_files(&looked).unwrap(),
        (env.join("edk2-aarch64-code.fd"), env.join("edk2-arm-vars.fd"))
    );
    // Once Resources/firmware has both files, it wins over env.
    file(&app.join("Resources/firmware"), "edk2-arm-vars.fd");
    let standalone = app.join("Resources/firmware");
    assert_eq!(
        find_firmware_files(&looked).unwrap(),
        (standalone.join("edk2-aarch64-code.fd"), standalone.join("edk2-arm-vars.fd"))
    );
}

#[test]
fn use_an_existing_disk_takes_the_firmware_from_the_environment_folder() {
    use crate::actions::new_machine::{find_firmware_files, firmware_dirs};

    let tmp = tempfile::tempdir().unwrap();
    let env = tmp.path().join("fw");
    std::fs::create_dir_all(&env).unwrap();
    std::fs::write(env.join("edk2-aarch64-code.fd"), vec![1u8; 64]).unwrap();
    std::fs::write(env.join("edk2-aarch64-vars.fd"), vec![2u8; 64]).unwrap();
    let disk = tmp.path().join("old.img");
    std::fs::write(&disk, vec![0u8; 4096]).unwrap();
    let (code, vars) = find_firmware_files(&firmware_dirs(None, None, Some(env), None)).unwrap();
    let machines = tmp.path().join("Machines");
    let request = guesthouse_core::create::NewMachine {
        name: "Old".into(),
        cores: 2,
        memory_mb: 2048,
        disk,
        firmware_code: code,
        firmware_vars: vars,
        disk_folder: None,
        host_memory_mb: 16384,
        host_cores: 8,
    };
    let id = guesthouse_core::create::create(&machines, &request).unwrap();
    let made = guesthouse_core::store::find(&machines, &id).unwrap();
    assert!(made.startable, "a machine the agent can start");
}

#[test]
fn app_windows_shortcut_opt_in_boot_handoff_and_revocation() {
    use guesthouse_core::app_windows::{CONTROL, shortcut_id};
    use guesthouse_ui::areas::devices::{DevicesAction as A, DevicesSwitch};
    use std::os::unix::net::UnixDatagram;
    let tmp = tempfile::tempdir().unwrap();
    let support = tmp.path();
    machine(support, "work", "Office", "windows", 4096, false);
    machine(support, "another", "work", "windows", 4096, false);
    let mut rig = Rig::new(support, roomy());
    let toggle = || UiAction::Devices(A::Toggle(DevicesSwitch::AppWindows));
    let shortcut = |yes| UiAction::Devices(A::MacShortcut("work".into(), "notepad.exe".into(), yes));
    let token = format!("{}:{}", shortcut_id("work"), shortcut_id("notepad.exe"));
    let opts = LaunchOptions::parse_from(["--osmose", &token]).unwrap();
    let ask = opts.second_launch_ask();
    let apps = support.join("Applications/Guesthouse");
    rig.act(UiAction::SelectMachine("work".into()));
    rig.act(toggle());
    rig.act(UiAction::SelectTab(TabId::Apps));
    assert!(!apps.exists());
    rig.app.handle_message(AppMsg::SecondLaunch(ask.clone()));
    assert!(rig.starts().is_empty());
    assert!(rig.app.toast.as_ref().unwrap().0.contains("no longer"));
    rig.act(shortcut(true));
    rig.checked();
    let path = std::fs::read_dir(&apps).unwrap().next().unwrap().unwrap().path().join("Notepad.app");
    assert!(path.is_dir(), "{:?}", rig.app.toast);
    // Exercise the real signed Mach-O inside the temporary bundle. It ignores
    // extra arguments and forwards exactly the ids in Info.plist.
    let (tx, rx) = mpsc::channel();
    let _guard = crate::instance::claim(support, tx).unwrap();
    let launcher = path.join("Contents/MacOS/Osmose");
    let mut child = std::process::Command::new(launcher)
        .env("GUESTHOUSE_SUPPORT_DIR", support)
        .args(["--start", "another"])
        .spawn()
        .unwrap();
    let forwarded = rx.recv_timeout(Duration::from_secs(5));
    if forwarded.is_err() {
        let _ = child.kill();
    }
    assert!(child.wait().unwrap().success());
    assert_eq!(forwarded.unwrap(), ask);
    let mut rig = Rig::with(support, roomy(), opts);
    let mut list = Response::ok(1);
    list.machines = Some(vec![]);
    rig.app.handle_message(AppMsg::Agent(AgentEvent::Packet(Box::new(AgentPacket::Reply(Arc::new(list))))));
    rig.checked();
    assert_eq!(rig.starts(), ["work"]);
    assert_eq!(rig.app.tab, TabId::Apps);
    let run = support.join("Run/work");
    std::fs::create_dir_all(&run).unwrap();
    let socket = UnixDatagram::bind(run.join(CONTROL)).unwrap();
    socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    rig.agent_says("work", "running");
    let mut buf = [0; 128];
    let n = socket.recv(&mut buf).unwrap();
    assert_eq!(&buf[..n], b"notepad.exe");
    rig.app.handle_message(AppMsg::SecondLaunch(ask.clone()));
    let n = socket.recv(&mut buf).unwrap();
    assert_eq!(&buf[..n], b"notepad.exe");
    rig.act(shortcut(false));
    rig.checked();
    assert!(!path.exists());
    rig.act(shortcut(true));
    rig.checked();
    rig.act(toggle());
    assert!(!path.exists());
    rig.app.handle_message(AppMsg::SecondLaunch(ask.clone()));
    assert!(rig.app.toast.as_ref().unwrap().0.contains("turned off"));
    rig.agent_says("work", "off");
    rig.act(toggle());
    rig.act(shortcut(true));
    rig.checked();
    assert!(path.exists());
    rig.act(UiAction::Devices(A::Remove));
    rig.act(UiAction::Devices(A::Answer(true)));
    assert!(!path.exists());
    // MockShell records the Trash operation. Reflect it in the test library.
    std::fs::remove_dir_all(support.join("Machines/work")).unwrap();
    rig.app.reload_machines();
    rig.app.handle_message(AppMsg::SecondLaunch(ask));
    assert!(rig.app.toast.as_ref().unwrap().0.contains("machine is no longer"));
}

#[test]
fn app_windows_shortcut_socket_only_accepts_two_opaque_ids() {
    use crate::instance;
    let tmp = tempfile::tempdir().unwrap();
    let (tx, rx) = mpsc::channel();
    let _guard = instance::claim(tmp.path(), tx).unwrap();
    let ids = format!("{}:{}", "a".repeat(32), "b".repeat(32));
    let ask = LaunchOptions::parse_from(["--osmose", &ids]).unwrap().second_launch_ask();
    assert!(instance::try_forward(tmp.path(), &ask).unwrap());
    assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), ask);
    for bad in
        ["win:calc.exe", "menu:Tools/Editor", &format!("{ids}:other"), &format!("{}:!", "f".repeat(32))]
    {
        assert!(LaunchOptions::parse_from(["--osmose", bad]).is_err());
        assert_eq!(SecondLaunchAsk::decode(&format!("osmose:{bad}")), None);
    }
}

#[test]
fn app_windows_only_the_selected_machine_can_export_a_catalog_entry() {
    use crate::actions::apps;
    use guesthouse_core::app_windows::{CONTROL, shortcut_id};
    use guesthouse_ui::areas::devices::{DevicesAction as A, DevicesSwitch};
    use guesthouse_window_cells_core::App as Program;
    use std::os::unix::net::UnixDatagram;
    let tmp = tempfile::tempdir().unwrap();
    let support = tmp.path();
    let mut rig = {
        machine(support, "a", "One", "windows", 4096, false);
        machine(support, "b", "Two", "windows", 4096, false);
        Rig::new(support, roomy())
    };
    let key = "menu:Tools/Editor";
    let add = || UiAction::Devices(A::MacShortcut("a".into(), key.into(), true));
    let ask = |id| AppMsg::SecondLaunch(SecondLaunchAsk::Osmose(shortcut_id(id), shortcut_id(key)));
    for id in ["a", "b"] {
        rig.act(UiAction::SelectMachine(id.into()));
        rig.act(UiAction::Devices(A::Toggle(DevicesSwitch::AppWindows)));
    }
    rig.act(add()); // an old button after switching machines
    rig.act(UiAction::SelectMachine("a".into()));
    rig.act(add()); // no such id in the picker
    assert!(!support.join("Applications").exists());
    rig.act(UiAction::Devices(A::ShowAllApps));
    apps::found(
        &mut rig.app,
        "a".into(),
        Ok(vec![Program {
            id: "Tools/Editor".into(),
            name: "../Editor".into(),
            target: "ignored.exe".into(),
            icon: String::new(),
            minor: false,
        }]),
    );
    rig.act(add());
    rig.checked();
    apps::found(&mut rig.app, "a".into(), Ok(vec![]));
    // The local shortcut remains removable when Windows no longer lists it.
    let page = apps::page(&rig.app, rig.app.current().unwrap()).unwrap();
    assert!(page.programs.iter().any(|p| p.id == key && p.mac_shortcut == Some(("a".into(), true))));
    rig.app.handle_message(ask("b"));
    assert!(rig.starts().is_empty());
    assert!(rig.app.toast.as_ref().unwrap().0.contains("no longer"));
    let run = support.join("Run/a");
    std::fs::create_dir_all(&run).unwrap();
    let socket = UnixDatagram::bind(run.join(CONTROL)).unwrap();
    socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    rig.agent_says("a", "running");
    rig.act(UiAction::ShowAllMachines(true));
    rig.app.handle_message(ask("a"));
    assert!(!rig.app.all_machines && rig.app.tab == TabId::Apps);
    let mut buf = [0; 128];
    let n = socket.recv(&mut buf).unwrap();
    assert_eq!(&buf[..n], key.as_bytes());
    rig.act(UiAction::Devices(A::MacShortcut("a".into(), key.into(), false)));
    rig.checked();
    assert!(!apps::page(&rig.app, rig.app.current().unwrap()).unwrap().programs.iter().any(|p| p.id == key));
}

#[test]
fn app_windows_packaged_store_app_can_be_listed_pinned_shortcutted_and_opened() {
    use crate::actions::apps;
    use guesthouse_core::app_windows::{CONTROL, pins, remember_icon, shortcut_id};
    use guesthouse_ui::areas::devices::{DevicesAction as A, DevicesSwitch};
    use guesthouse_window_cells_core::App as Program;
    use std::os::unix::net::UnixDatagram;
    const RED: &str = "iVBORw0KGgoAAAANSUhEUgAAAEAAAABACAYAAACqaXHeAAAAlElEQVR4nO3QMREAMBDDsPAn/YWhoR60+7zb7mfTAVoDdIDWAB2gNUAHaA3QAVoDdIDWAB2gNUAHaA3QAVoDdIDWAB2gNUAHaA3QAVoDdIDWAB2gNUAHaA3QAVoDdIDWAB2gNUAHaA3QAVoDdIDWAB2gNUAHaA3QAVoDdIDWAB2gNUAHaA3QAVoDdIDWAB2gNUAHaA9DiOHSbdjxEgAAAABJRU5ErkJggg==";

    let tmp = tempfile::tempdir().unwrap();
    let support = tmp.path();
    machine(support, "work", "Office", "windows", 4096, false);
    let mut rig = Rig::new(support, roomy());
    rig.act(UiAction::SelectMachine("work".into()));
    rig.act(UiAction::Devices(A::Toggle(DevicesSwitch::AppWindows)));
    rig.act(UiAction::SelectTab(TabId::Apps));

    let aumid = "aumid:Contoso.Editor_8wekyb3d8bbwe!App";
    let key = format!("menu:{aumid}");
    let run = support.join("Run/work");
    std::fs::create_dir_all(&run).unwrap();
    remember_icon(&run, 0, aumid, "ApplicationFrameHost.exe", "Contoso Editor", RED).unwrap();

    rig.act(UiAction::Devices(A::ShowAllApps));
    apps::found(
        &mut rig.app,
        "work".into(),
        Ok(vec![Program {
            id: aumid.into(),
            name: "Contoso: Editor!".into(),
            target: aumid.into(),
            icon: String::new(),
            minor: false,
        }]),
    );

    // Appears in the Mac list and can be pinned to the Dock menu.
    let page = apps::page(&rig.app, rig.app.current().unwrap()).unwrap();
    assert!(page.programs.iter().any(|p| p.id == key && p.mac_shortcut == Some(("work".into(), false))));
    rig.act(UiAction::Devices(A::Launcher(key.clone(), true)));
    assert_eq!(pins(&support.join("Machines/work")).get(&key).map(String::as_str), Some("Contoso: Editor!"));

    // Adding a Mac shortcut creates an opaque signed bundle with the cached AUMID icon and no raw AUMID in file or plist.
    rig.act(UiAction::Devices(A::MacShortcut("work".into(), key.clone(), true)));
    rig.checked();
    assert_eq!(rig.app.toast.as_ref().unwrap().0, "Added to Mac Applications.");
    let apps_dir = support.join("Applications/Guesthouse");
    let machine_dir = std::fs::read_dir(&apps_dir).unwrap().next().unwrap().unwrap().path();
    let bundle = machine_dir.join("Contoso Editor.app");
    assert!(bundle.is_dir(), "expected sanitized bundle name without colon/bang");
    let plist = std::fs::read_to_string(bundle.join("Contents/Info.plist")).unwrap();
    assert!(plist.contains(&shortcut_id("work")) && plist.contains(&shortcut_id(&key)));
    assert!(!plist.contains("aumid") && !plist.contains("8wekyb3d8bbwe") && !plist.contains('!'));

    // Both shortcut second-launch and direct Open forward the exact opaque menu key to the viewer socket.
    let socket = UnixDatagram::bind(run.join(CONTROL)).unwrap();
    socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    rig.agent_says("work", "running");
    let ask = AppMsg::SecondLaunch(SecondLaunchAsk::Osmose(shortcut_id("work"), shortcut_id(&key)));
    rig.app.handle_message(ask);
    let mut buf = [0; 256];
    let n = socket.recv(&mut buf).unwrap();
    assert_eq!(&buf[..n], key.as_bytes());
    rig.act(UiAction::Devices(A::OpenApp(key.clone())));
    let n = socket.recv(&mut buf).unwrap();
    assert_eq!(&buf[..n], key.as_bytes());

    // Cleanup removes the shortcut cleanly.
    rig.act(UiAction::Devices(A::MacShortcut("work".into(), key, false)));
    rig.checked();
    assert!(!bundle.exists());
}

#[test]
fn app_windows_rest_start_continue_show_screen_and_older_agent_compat() {
    use crate::actions::apps;
    use guesthouse_core::app_windows::{CONTROL, shortcut_id};
    use guesthouse_ui::areas::devices::{DevicesAction as A, DevicesSwitch};
    use std::os::unix::net::UnixDatagram;

    let tmp = tempfile::tempdir().unwrap();
    let support = tmp.path();
    machine(support, "work", "Office", "windows", 4096, false);
    let mut rig = Rig::new(support, roomy());
    rig.act(UiAction::SelectMachine("work".into()));
    rig.act(UiAction::Devices(A::Toggle(DevicesSwitch::AppWindows)));
    rig.act(UiAction::SelectTab(TabId::Apps));

    let sent_ops = |rig: &Rig| -> Vec<serde_json::Value> {
        rig.app
            .agent
            .sent
            .lock()
            .unwrap()
            .iter()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .collect()
    };

    // 1. Opening a program when off sends Op::Start with for_apps=true (preserved past Start Anyway).
    rig.app.areas.start.facts = Some(HostFacts { available_mb: Some(3000), ..roomy() });
    rig.act(UiAction::Devices(A::OpenApp("notepad.exe".into())));
    rig.checked();
    assert_eq!(rig.dialog().unwrap().3, "Start Anyway");
    rig.act(UiAction::ConfirmDialog);
    rig.checked();
    let ops = sent_ops(&rig);
    let app_start = ops.iter().find(|v| v["op"] == "start").expect("start sent");
    assert_eq!(app_start["for_apps"], true);

    // Normal user Start sends Op::Start without for_apps=true.
    rig.app.agent.sent.lock().unwrap().clear();
    rig.app.areas.start.facts = Some(roomy());
    rig.act(UiAction::StartMachine("work".into()));
    rig.checked();
    let ops = sent_ops(&rig);
    let user_start = ops.iter().find(|v| v["op"] == "start").expect("user start sent");
    assert!(user_start.get("for_apps").is_none() || user_start["for_apps"] == false);

    // 2. When paused with apps.sock, Osmose page allows Open and clicking Open sends Op::Continue(open_app).
    let run = support.join("Run/work");
    std::fs::create_dir_all(&run).unwrap();
    std::fs::write(run.join("apps.sock"), b"").unwrap();
    let socket = UnixDatagram::bind(run.join(CONTROL)).unwrap();
    socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();

    rig.agent_says("work", "paused");
    let vm = apps::page(&rig.app, rig.app.current().unwrap()).unwrap();
    assert!(vm.programs.iter().all(|p| p.can_open), "paused with apps.sock allows Open");
    assert!(vm.message.as_deref().is_some_and(|m| m.contains("paused")));

    rig.app.agent.sent.lock().unwrap().clear();
    rig.act(UiAction::Devices(A::OpenApp("calc.exe".into())));
    let ops = sent_ops(&rig);
    assert!(
        ops.iter().any(|v| v["op"] == "continue" && v["machine"] == "work" && v["for_apps"] == "open_app"),
        "expected continue for open_app, got {ops:?}"
    );
    // Once agent reports running, the pending program key goes to the viewer.
    rig.agent_says("work", "running");
    let mut buf = [0; 128];
    let n = socket.recv(&mut buf).unwrap();
    assert_eq!(&buf[..n], b"calc.exe");

    // 3. Mac shortcut also continues a paused machine.
    rig.act(UiAction::Devices(A::MacShortcut("work".into(), "notepad.exe".into(), true)));
    rig.checked();
    rig.agent_says("work", "paused");
    rig.app.agent.sent.lock().unwrap().clear();
    let ask = AppMsg::SecondLaunch(SecondLaunchAsk::Osmose(shortcut_id("work"), shortcut_id("notepad.exe")));
    rig.app.handle_message(ask);
    let ops = sent_ops(&rig);
    assert!(
        ops.iter().any(|v| v["op"] == "continue" && v["machine"] == "work" && v["for_apps"] == "open_app"),
        "shortcut should continue paused machine: {ops:?}"
    );
    rig.agent_says("work", "running");
    let n = socket.recv(&mut buf).unwrap();
    assert_eq!(&buf[..n], b"notepad.exe");

    // 4. Opening while running tells the agent Opening (cancelling any rest countdown) and forwards to viewer.
    rig.app.agent.sent.lock().unwrap().clear();
    rig.act(UiAction::Devices(A::OpenApp("explorer.exe".into())));
    let ops = sent_ops(&rig);
    let opening =
        ops.iter().find(|v| v["op"] == "app_windows" && v["state"] == "opening").expect("opening op");
    let opening_id = opening["id"].as_u64().unwrap();
    let n = socket.recv(&mut buf).unwrap();
    assert_eq!(&buf[..n], b"explorer.exe");

    // Older agent returning unknown variant for app_windows produces no error toast.
    rig.app.toast = None;
    let unknown = Response::error(opening_id, "not a request: unknown variant `app_windows`");
    rig.app
        .handle_message(AppMsg::Agent(AgentEvent::Packet(Box::new(AgentPacket::Reply(Arc::new(unknown))))));
    assert!(rig.app.toast.is_none(), "unknown variant must not show a toast: {:?}", rig.app.toast);

    // 5. Show Screen tells the agent Screen so the machine stays on.
    rig.app.agent.sent.lock().unwrap().clear();
    rig.app.open_screen("work");
    let ops = sent_ops(&rig);
    assert!(
        ops.iter().any(|v| v["op"] == "app_windows" && v["machine"] == "work" && v["state"] == "screen"),
        "open_screen should report screen state: {ops:?}"
    );
}
