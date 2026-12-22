// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Unit tests covering CLI flags, single-instance handoff, `ScreenPrefs`, and the Mac UI tabs and dialogs.

mod issues;

use std::path::PathBuf;
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, mpsc};

use guesthouse_ui::areas::devices::{DevicesAction, DevicesStepper, DevicesSwitch};
use guesthouse_ui::areas::display::{DisplayAction, DisplaySwitch};
use guesthouse_ui::areas::network::{NetworkAction, NetworkField, RemoteViewAction};
use guesthouse_ui::areas::new_machine::{NewMachineAction, NewMachineField};
use guesthouse_ui::areas::storage::StorageAction;
use guesthouse_ui::{TabId, TextFieldId, ThemeFlavor, UiAction};

use crate::app::App;
use crate::app::message::AppMsg;
use crate::args::{AgentMode, LaunchOptions, SecondLaunchAsk};
use crate::instance;
use crate::shell::native::MockShell;
use crate::shell::prefs::{AppThemeMode, MachineScreenPrefs, Prefs};

fn write_test_machine(support: &std::path::Path, id: &str, name: &str, kind: &str) {
    let dir = support.join("Machines").join(id);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("disk.img"), vec![0u8; 4096]).unwrap();
    std::fs::write(dir.join("code.fd"), vec![0u8; 64]).unwrap();
    std::fs::write(dir.join("vars.fd"), vec![0u8; 64]).unwrap();
    std::fs::write(
        dir.join("machine.json"),
        serde_json::json!({
            "name": name,
            "kind": kind,
            "cores": 4,
            "memory_mb": 4096,
            "disk": "disk.img",
            "firmware_code": "code.fd",
            "firmware_vars": "vars.fd"
        })
        .to_string(),
    )
    .unwrap();
}

fn make_test_app(support: &std::path::Path, shell: Arc<MockShell>) -> App {
    let (tx, _rx) = mpsc::channel();
    let opts = LaunchOptions {
        agent_mode: Some(AgentMode::Socket),
        fake_agent: Some(PathBuf::from("/nonexistent/fake-agent")),
        ..Default::default()
    };
    App::new(&opts, support.to_path_buf(), true, shell, tx, Arc::new(AtomicUsize::new(0)))
}

#[test]
fn linux_install_choices_keep_the_manual_iso_out_of_express_setup() {
    use crate::actions::new_machine::{MacNewKind, PathFor, act, chosen_path, open};
    use NewMachineAction as A;

    let tmp = tempfile::tempdir().unwrap();
    let mut app = make_test_app(tmp.path(), Arc::new(MockShell::new()));
    let pick = |kind| A::Pick(MacNewKind::ALL.iter().position(|k| *k == kind).unwrap());
    let dialog = |app: &App| app.build_model().areas.new_machine.dialog.unwrap();
    open(&mut app);
    act(&mut app, pick(MacNewKind::LinuxIso));
    act(&mut app, A::Create);
    let manual = dialog(&app);
    assert!(!manual.can_create);
    let details = manual.details.unwrap();
    assert!(details.account.is_none() && details.system.is_none() && details.desktop.is_none());
    assert!(!details.disc.unwrap().can_download);
    chosen_path(&mut app, PathFor::Disc, vec![tmp.path().join("alpine.iso")]);
    assert!(dialog(&app).can_create);

    act(&mut app, A::Back);
    act(&mut app, pick(MacNewKind::Linux));
    let ubuntu = dialog(&app).details.unwrap();
    assert_eq!(ubuntu.name, "Ubuntu");
    assert!(ubuntu.account.is_some());
    assert!(ubuntu.system.is_some() && ubuntu.desktop.is_some());
    assert!(ubuntu.disc.unwrap().can_download);
    assert!(app.areas.new_machine.source_path.is_empty());
}

#[test]
fn parses_all_cli_flags_and_psn() {
    let opts = LaunchOptions::parse_from([
        "-psn_0_12345",
        "--support-dir",
        "/tmp/gh-test",
        "--start",
        "win11",
        "--shut-down",
        "win11",
        "--force-off",
        "win11",
        "--screen",
        "win11",
        "--share",
        "win11",
        "--pair",
        "win11",
        "--accept",
        "win11",
        "--decline",
        "win11",
        "--tab",
        "Storage",
        "--theme",
        "light",
        "--backdrop",
        "solid",
        "--agent",
        "socket",
        "--fake-agent",
        "/tmp/fake-agent",
        "--unregister-agent",
        "--print-states",
        "--quit-after",
        "2.5",
        "--at-login",
    ])
    .unwrap();
    assert_eq!(opts.support_dir, Some(PathBuf::from("/tmp/gh-test")));
    assert_eq!(opts.start_machine.as_deref(), Some("win11"));
    assert_eq!(opts.shut_down_machine.as_deref(), Some("win11"));
    assert_eq!(opts.force_off_machine.as_deref(), Some("win11"));
    assert_eq!(opts.screen_machine.as_deref(), Some("win11"));
    assert_eq!(opts.initial_tab.as_deref(), Some("Storage"));
    assert_eq!(opts.initial_theme, Some(AppThemeMode::Light));
    assert_eq!(opts.agent_mode, Some(AgentMode::Socket));
    assert!(opts.unregister_agent);
    assert!(opts.print_states);
    assert_eq!(opts.quit_after_secs, Some(2.5));
    assert!(opts.at_login);
}

#[test]
fn forwards_second_launch_asks_over_instance_socket() {
    let tmp = tempfile::tempdir().unwrap();
    let (tx, rx) = mpsc::channel();
    let _guard = instance::claim(tmp.path(), tx).unwrap();

    assert!(instance::try_forward(tmp.path(), &SecondLaunchAsk::Screen("lab".into())).unwrap());
    assert!(instance::try_forward(tmp.path(), &SecondLaunchAsk::Start("ubuntu".into())).unwrap());
    assert!(instance::try_forward(tmp.path(), &SecondLaunchAsk::ShutDown("win".into())).unwrap());
    assert!(
        instance::try_forward(tmp.path(), &SecondLaunchAsk::Import(PathBuf::from("/tmp/box.guesthouse")),)
            .unwrap()
    );

    assert_eq!(rx.recv().unwrap(), SecondLaunchAsk::Screen("lab".into()));
    assert_eq!(rx.recv().unwrap(), SecondLaunchAsk::Start("ubuntu".into()));
    assert_eq!(rx.recv().unwrap(), SecondLaunchAsk::ShutDown("win".into()));
    assert_eq!(rx.recv().unwrap(), SecondLaunchAsk::Import(PathBuf::from("/tmp/box.guesthouse")));
}

#[test]
fn prefs_sync_writes_exact_screen_prefs_keys() {
    let tmp = tempfile::tempdir().unwrap();
    let shell = MockShell::new();
    let prefs = Prefs {
        show_screen_statistics: true,
        fullscreen_monitor: "Studio Display".into(),
        shortcuts_on_focus: false,
        ..Prefs::default()
    };
    prefs.save(tmp.path(), &shell, true);

    assert!(*shell.defaults_bool.lock().unwrap().get("showScreenStatistics").unwrap());
    assert_eq!(shell.defaults_str.lock().unwrap().get("fullscreenMonitor").unwrap(), "Studio Display");
    assert!(!*shell.defaults_bool.lock().unwrap().get("shortcutsOnFocus").unwrap());

    let sp = MachineScreenPrefs {
        follows_window: false,
        sharp: false,
        opens_fullscreen: true,
        fixed_resolution: "2560x1440".into(),
        fixed_refresh_hz: 120,
    };
    Prefs::set_machine_screen(&shell, true, "win11", &sp);
    let back = Prefs::machine_screen(&shell, true, "win11");
    assert_eq!(back, sp);
}

#[test]
fn clipboard_choices_persist_for_the_selected_machine() {
    use guesthouse_core::clipboard::{Policy, Switch, ToGuest};
    let tmp = tempfile::tempdir().unwrap();
    write_test_machine(tmp.path(), "win11", "Windows 11", "windows");
    let mut app = make_test_app(tmp.path(), Arc::new(MockShell::new()));
    let policy =
        |app: &App| app.build_model().machines[0].areas.network.sharing.as_ref().unwrap().clipboard_policy;
    assert_eq!(policy(&app), Policy::default());
    assert_eq!(policy(&app).clipboard_to_guest, ToGuest::Automatic);
    for switch in Switch::ALL {
        let on = !switch.on(policy(&app));
        app.handle_message(AppMsg::Ui(UiAction::Network(NetworkAction::ClipboardSwitch(switch, on))));
        assert_eq!(switch.on(policy(&app)), on);
    }
    for mode in [ToGuest::Automatic, ToGuest::Off, ToGuest::Command] {
        app.handle_message(AppMsg::Ui(UiAction::Network(NetworkAction::ClipboardMode(mode))));
        assert_eq!(policy(&app).clipboard_to_guest, mode);
    }
}

#[test]
fn display_network_sharing_devices_and_storage_actions_update_model() {
    let tmp = tempfile::tempdir().unwrap();
    write_test_machine(tmp.path(), "win11", "Windows 11", "windows");
    let shell = Arc::new(MockShell::new());
    let mut app = make_test_app(tmp.path(), shell.clone());

    let model = app.build_model();
    let tabs = model.tabs.as_ref().expect("mac tabs");
    assert_eq!(tabs.len(), 8);
    assert!(tabs.contains(&TabId::Apps));

    // Display: toggle MatchWindow + SharpRetina + Fixed Resolution
    app.handle_message(AppMsg::Ui(UiAction::SelectTab(TabId::Display)));
    app.handle_message(AppMsg::Ui(UiAction::Display(DisplayAction::Toggle(DisplaySwitch::MatchWindow))));
    app.handle_message(AppMsg::Ui(UiAction::Display(DisplayAction::ChooseScreenSize(1))));
    app.handle_message(AppMsg::Ui(UiAction::Display(DisplayAction::ChooseRate(2))));
    let sp = Prefs::machine_screen(shell.as_ref(), true, "win11");
    assert!(!sp.follows_window);
    assert_eq!(sp.fixed_resolution, "2560x1440");
    assert_eq!(sp.fixed_refresh_hz, 120);

    // Devices & Hardware & Security & Startup
    app.handle_message(AppMsg::Ui(UiAction::Devices(DevicesAction::Step(DevicesStepper::Cores, 2))));
    assert_eq!(app.current().unwrap().machine.cores, 6);
    app.handle_message(AppMsg::Ui(UiAction::Devices(DevicesAction::Toggle(DevicesSwitch::Sound))));
    assert!(!app.current().unwrap().machine.sound);
    app.handle_message(AppMsg::Ui(UiAction::Devices(DevicesAction::Toggle(DevicesSwitch::StartWithPc))));
    assert!(app.current().unwrap().machine.start_with_pc);
    app.handle_message(AppMsg::Ui(UiAction::Devices(DevicesAction::Toggle(DevicesSwitch::Tpm))));
    assert!(app.current().unwrap().machine.tpm);

    // Network & Port Forward & Sharing & MCP
    app.handle_message(AppMsg::Ui(UiAction::Network(NetworkAction::StartAddingForward)));
    app.handle_message(AppMsg::Ui(UiAction::TextChanged {
        field: TextFieldId::Network(NetworkField::ForwardHost),
        value: "2222".into(),
    }));
    app.handle_message(AppMsg::Ui(UiAction::TextChanged {
        field: TextFieldId::Network(NetworkField::ForwardGuest),
        value: "22".into(),
    }));
    app.handle_message(AppMsg::Ui(UiAction::Network(NetworkAction::AddForward)));
    assert_eq!(app.current().unwrap().machine.network.forwards.len(), 1);
    app.handle_message(AppMsg::Ui(UiAction::Network(NetworkAction::ToggleMcp)));
    assert!(app.current().unwrap().machine.allow_mcp);
    let before_clip = app.current().unwrap().machine.clipboard_shared;
    app.handle_message(AppMsg::Ui(UiAction::Network(NetworkAction::ToggleClipboard)));
    assert_eq!(app.current().unwrap().machine.clipboard_shared, !before_clip);
    app.handle_message(AppMsg::Ui(UiAction::Network(NetworkAction::RemoteView(RemoteViewAction::Allow(
        true,
    )))));
    assert!(app.current().unwrap().machine.remote_view);

    // Storage: Throwaway & AskGrowDisk & New Machine modal
    app.handle_message(AppMsg::Ui(UiAction::Storage(StorageAction::ToggleThrowaway)));
    assert!(app.current().unwrap().machine.throwaway);
    app.handle_message(AppMsg::Ui(UiAction::Storage(StorageAction::AskGrowDisk)));
    assert!(app.build_model().machines[0].areas.storage.asking.is_some());

    // New Machine modal flow
    app.handle_message(AppMsg::Ui(UiAction::OpenNewMachine));
    assert!(app.build_model().areas.new_machine.dialog.is_some());
    app.handle_message(AppMsg::Ui(UiAction::NewMachine(NewMachineAction::Pick(0))));
    app.handle_message(AppMsg::Ui(UiAction::TextChanged {
        field: TextFieldId::NewMachine(NewMachineField::Name),
        value: "Lab Win".into(),
    }));
    app.handle_message(AppMsg::Ui(UiAction::NewMachine(NewMachineAction::Create)));
    assert!(!app.build_model().areas.new_machine.dialog.unwrap().can_create, "a Windows ISO is required");
    app.handle_message(AppMsg::Ui(UiAction::NewMachine(NewMachineAction::Cancel)));
    assert!(app.build_model().areas.new_machine.dialog.is_none());

    app.handle_message(AppMsg::Ui(UiAction::SetTheme(ThemeFlavor::Light)));
    assert_eq!(app.prefs.theme, AppThemeMode::Light);
}

#[test]
fn manual_linux_iso_stays_attached_until_ejected_while_off() {
    use guesthouse_core::install::{
        plan::{Guest, Plan},
        state::{InstallInfo, Source},
    };
    use guesthouse_ui::areas::dialogs::{DialogsAction, MacUiAction};

    let tmp = tempfile::tempdir().unwrap();
    write_test_machine(tmp.path(), "alpine", "Alpine", "linux");
    let file = tmp.path().join("Machines/alpine/machine.json");
    let mut config: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    config["installer"] = serde_json::json!(tmp.path().join("alpine-aarch64.iso"));
    config["manual_linux"] = serde_json::json!(true);
    std::fs::write(&file, config.to_string()).unwrap();
    let mut app = make_test_app(tmp.path(), Arc::new(MockShell::new()));
    // An automatic installation may attach the ISO before its answer disc is ready.
    app.machines[0].install =
        Some(InstallInfo::new("alpine", &Plan::for_guest(Guest::Ubuntu), Source::Download));
    assert!(!app.build_model().machines[0].areas.storage.disc.as_ref().unwrap().can_eject);
    app.handle_message(AppMsg::Ui(UiAction::Storage(StorageAction::Eject)));
    assert!(app.current().unwrap().machine.launch.as_ref().unwrap().installer.is_some());
    app.machines[0].install = None;
    let model = app.build_model();
    let banner = model.machines[0].overview_banners.iter().find(|b| b.id == "linux_iso").unwrap();
    let open = MacUiAction::OverviewBanner(banner.action_id.clone());
    app.handle_message(AppMsg::Ui(UiAction::Dialogs(DialogsAction::Mac(open))));
    assert_eq!(app.tab, TabId::Storage);

    for state in ["starting", "running", "stopping", "paused"] {
        app.machines[0].state = state.into();
        let model = app.build_model();
        let disc = model.machines[0].areas.storage.disc.as_ref().unwrap();
        assert_eq!(disc.subtitle, "alpine-aarch64.iso");
        assert!(!disc.can_eject);
        let banners = &model.machines[0].overview_banners;
        assert_eq!(
            banners.iter().any(|b| b.id == "linux_serial" && b.detail.contains("eject the ISO")),
            state == "running"
        );
        assert_eq!(banners.iter().any(|b| b.id == "linux_iso"), state != "running");
        app.handle_message(AppMsg::Ui(UiAction::Storage(StorageAction::Eject)));
        assert!(app.current().unwrap().linux_iso().is_some());
    }

    app.machines[0].state = "off".into();
    assert!(app.build_model().machines[0].areas.storage.disc.as_ref().unwrap().can_eject);
    app.handle_message(AppMsg::Ui(UiAction::Storage(StorageAction::Eject)));
    let model = app.build_model();
    let disc = model.machines[0].areas.storage.disc.as_ref().unwrap();
    assert!(disc.can_choose && !disc.can_eject);
    assert!(model.machines[0].overview_banners.iter().all(|b| b.id != "linux_iso"));
    assert!(app.current().unwrap().machine.launch.as_ref().unwrap().installer.is_none());
}

#[test]
fn manual_linux_serial_console_uses_a_private_launcher_after_iso_eject() {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;

    use guesthouse_ui::areas::dialogs::{DialogsAction, MacUiAction};

    let tmp = tempfile::tempdir().unwrap();
    write_test_machine(tmp.path(), "alpine", "Alpine", "linux");
    let shell = Arc::new(MockShell::new());
    let mut app = make_test_app(tmp.path(), shell.clone());
    let open = |app: &mut App| {
        let action = MacUiAction::OverviewBanner("open_serial".into());
        app.handle_message(AppMsg::Ui(UiAction::Dialogs(DialogsAction::Mac(action))));
    };
    app.machines[0].state = "running".into();
    open(&mut app);
    assert!(shell.terminal_commands.lock().unwrap().is_empty());

    let dir = app.machines_dir();
    let file = dir.join("alpine/machine.json");
    let mut config: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    config["manual_linux"] = serde_json::json!(true);
    std::fs::write(&file, config.to_string()).unwrap();
    app.reload_machines();
    let run = guesthouse_core::store::run_folder(&dir, "alpine");
    std::fs::create_dir_all(&run).unwrap();
    let _socket = UnixListener::bind(run.join("serial.sock")).unwrap();
    open(&mut app);
    assert!(shell.terminal_commands.lock().unwrap().is_empty(), "the guest is off");

    app.machines[0].state = "running".into();
    let model = app.build_model();
    let banners = &model.machines[0].overview_banners;
    assert!(banners.iter().any(|b| b.action_id == "open_serial"));
    open(&mut app);
    let commands = shell.terminal_commands.lock().unwrap();
    assert_eq!(commands.len(), 1);
    let path = &commands[0];
    assert_eq!(path.parent(), Some(run.as_path()));
    assert_eq!(path.extension().unwrap(), "command");
    assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o700);
    let script = std::fs::read_to_string(path).unwrap();
    assert!(!script.contains("alpine"));
    assert!(script.contains("/usr/bin/nc -U ./serial.sock"));
    assert!(script.contains("Press Return"));
}

#[test]
fn apfs_snapshots_duplicate_carry_report_and_modals() {
    use guesthouse_core::report::{bundle, collect};
    use guesthouse_core::{auto_snapshot, carry, duplicate, snapshots};
    use guesthouse_ui::areas::dialogs::DialogsAction;

    let tmp = tempfile::tempdir().unwrap();
    write_test_machine(tmp.path(), "srcvm", "Source VM", "windows");
    let machines_dir = tmp.path().join("Machines");

    // APFS snapshot lifecycle
    let snap_id = snapshots::take(&machines_dir, "srcvm", "Before tweak", auto_snapshot::unix_now()).unwrap();
    let list = snapshots::list(&machines_dir, "srcvm").unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].name, "Before tweak");
    snapshots::go_back(&machines_dir, "srcvm", snap_id).unwrap();
    snapshots::delete(&machines_dir, "srcvm", snap_id).unwrap();
    assert!(snapshots::list(&machines_dir, "srcvm").unwrap().is_empty());

    // Duplicate + Export/Import bundle
    let dup_id = duplicate::duplicate(&machines_dir, "srcvm", "Cloned VM", true).unwrap();
    assert!(machines_dir.join(&dup_id).join("machine.json").is_file());
    let exported = tmp.path().join("export.guesthouse");
    carry::export(&machines_dir, "srcvm", &exported).unwrap();
    assert!(exported.exists());
    let imported = carry::import(&machines_dir, &exported, Some("Imported VM"), None).unwrap();
    assert!(machines_dir.join(&imported).join("machine.json").is_file());

    // Bug report bundle
    let req = guesthouse_core::report::Request {
        machine: Some("srcvm".into()),
        kind: "other".into(),
        description: "Test report".into(),
        app_version: "1.0".into(),
        ..Default::default()
    };
    let places = collect::Places { support: tmp.path().to_path_buf(), home: tmp.path().to_path_buf() };
    let col = collect::collect(&req, &places);
    let prep = bundle::prepare(&req, &col, &places).unwrap();
    assert!(prep.archive.is_file());

    // Modals (About, Shortcuts, Log, Report, Palette)
    let shell = Arc::new(MockShell::new());
    let mut app = make_test_app(tmp.path(), shell);
    for sheet in [DialogsAction::OpenAbout, DialogsAction::OpenShortcuts, DialogsAction::OpenLog] {
        app.handle_message(AppMsg::Ui(UiAction::Dialogs(sheet)));
        assert!(app.build_model().areas.dialogs.open.is_some());
        app.handle_message(AppMsg::Ui(UiAction::CloseModal));
    }
    app.handle_message(AppMsg::Ui(UiAction::OpenReport));
    assert!(app.build_model().areas.dialogs.open.is_some());
    app.handle_message(AppMsg::Ui(UiAction::OpenPalette));
    assert!(app.build_model().palette.open);
    app.handle_message(AppMsg::Ui(UiAction::CloseModal));
    assert!(!app.build_model().palette.open);
    assert!(app.build_model().areas.dialogs.open.is_some());
    app.handle_message(AppMsg::Ui(UiAction::CloseModal));
    assert!(app.build_model().areas.dialogs.open.is_none());
}

#[test]
fn the_loop_waits_for_a_message_or_the_next_deadline() {
    use crate::app::wait_for_message;
    use std::time::{Duration, Instant};

    let tmp = tempfile::tempdir().unwrap();
    let mut app = make_test_app(tmp.path(), Arc::new(MockShell::new()));
    let idle = app.next_tick(Instant::now());
    assert!(idle.is_none());
    app.set_toast("Saved", false);
    let deadline = app.next_tick(Instant::now()).unwrap();

    let (tx, rx) = mpsc::channel();
    let (reply, result) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        for end in [Some(deadline), Some(deadline), idle] {
            reply.send(wait_for_message(&rx, end)).unwrap();
        }
        assert!(wait_for_message(&rx, None).is_none());
        assert!(wait_for_message(&rx, Some(deadline)).is_none());
    });
    let receive = || result.recv_timeout(Duration::from_secs(2)).unwrap();
    tx.send(AppMsg::WindowVisible(false)).unwrap();
    assert!(matches!(receive(), Some(AppMsg::WindowVisible(false))));
    assert!(matches!(receive(), Some(AppMsg::Tick)));
    assert!(Instant::now() >= deadline);
    // Stay idle longer than the ordinary one-second tick, then wake on a message.
    assert!(matches!(result.recv_timeout(Duration::from_millis(1100)), Err(mpsc::RecvTimeoutError::Timeout)));
    tx.send(AppMsg::QuitAfterFired).unwrap();
    assert!(matches!(receive(), Some(AppMsg::QuitAfterFired)));
    drop(tx);
    worker.join().unwrap();
}

#[test]
fn a_hidden_tick_leaves_telemetry_due_when_the_window_returns() {
    let tmp = tempfile::tempdir().unwrap();
    let mut shell = MockShell::new();
    shell.metal = Some(Default::default());
    let mut app = make_test_app(tmp.path(), Arc::new(shell));
    app.gpu_info = None;
    let now = std::time::Instant::now();
    assert!(app.next_tick(now).is_none());
    app.handle_message(AppMsg::Tick);
    assert!(app.gpu_info.is_none());

    app.handle_message(AppMsg::WindowVisible(true));
    assert!(app.gpu_info.is_some());
    app.gpu_info = None;
    app.handle_message(AppMsg::WindowVisible(true));
    assert!(app.gpu_info.is_none());
    assert!(app.next_tick(now).is_some());
    app.handle_message(AppMsg::WindowVisible(false));
    assert!(app.next_tick(now).is_none());
    app.handle_message(AppMsg::WindowVisible(true));
    assert!(app.gpu_info.is_some());
}

#[test]
fn decodes_rmfs_snapshot_into_png() {
    let mut raw = Vec::new();
    raw.extend_from_slice(&0x5346_4D52u32.to_le_bytes()); // RMFS
    raw.extend_from_slice(&4u32.to_le_bytes()); // width
    raw.extend_from_slice(&4u32.to_le_bytes()); // height
    raw.extend_from_slice(&(4u32 * 4u32).to_le_bytes()); // stride
    raw.extend_from_slice(&0u32.to_le_bytes()); // BGRA8
    raw.extend(std::iter::repeat_n([0x20u8, 0x80u8, 0xE0u8, 0xFFu8], 16).flatten());
    let png = crate::app::thumbnails::decode_rmfs_to_png(&raw).expect("png encode");
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
}

#[test]
fn persists_installs_seen_and_avoids_keychain_on_overview_build() {
    use guesthouse_ui::areas::dialogs::{DialogsAction, MacUiAction};

    let tmp = tempfile::tempdir().unwrap();
    write_test_machine(tmp.path(), "win11", "Windows 11", "windows");
    let install_json = serde_json::json!({
        "machine": "win11",
        "guest": "windows",
        "state": "done",
        "steps": [],
        "current": null,
        "failure": null,
        "seconds_left": null,
        "source": { "kind": "file", "path": "/tmp/win.iso" },
        "account": "nickjaiani",
        "disk_gb": 64
    });
    std::fs::write(tmp.path().join("Machines/win11/install.json"), install_json.to_string()).unwrap();

    let shell = Arc::new(MockShell::new());
    // A tab chosen on the ready page leaves it too; a new App has not seen it yet.
    let mut tabbed = make_test_app(tmp.path(), Arc::new(MockShell::new()));
    assert!(tabbed.build_model().machines[0].install_view.is_some());
    tabbed.handle_message(AppMsg::Ui(UiAction::SelectTab(TabId::Hardware)));
    assert!(tabbed.build_model().machines[0].install_view.is_none());

    let mut app = make_test_app(tmp.path(), shell.clone());
    assert!(app.build_model().machines[0].install_view.is_some());

    app.handle_message(AppMsg::Ui(UiAction::Dialogs(DialogsAction::Mac(MacUiAction::MarkInstallSeen))));
    assert!(app.build_model().machines[0].install_view.is_none());
    assert!(Prefs::seen_installs(shell.as_ref(), true).contains("win11"));

    // Reloading in a new App instance picks up persisted installsSeen automatically.
    let app2 = make_test_app(tmp.path(), shell.clone());
    assert!(app2.seen_installs.contains("win11"));
    assert!(app2.build_model().machines[0].install_view.is_none());
}

#[test]
fn updates_accent_custom_colors_and_backdrop_in_model_and_prefs() {
    use guesthouse_ui::{AccentColor, BackdropMode};

    let tmp = tempfile::tempdir().unwrap();
    write_test_machine(tmp.path(), "win11", "Windows 11", "windows");
    let shell = Arc::new(MockShell::new());
    let mut app = make_test_app(tmp.path(), shell.clone());

    app.handle_message(AppMsg::Ui(UiAction::SetAccent(AccentColor::Mauve)));
    app.handle_message(AppMsg::Ui(UiAction::SetBackdrop(BackdropMode::Subtle)));
    app.handle_message(AppMsg::Ui(UiAction::TextChanged {
        field: TextFieldId::CustomAccentColor,
        value: "#ff8800".into(),
    }));

    let model = app.build_model();
    assert_eq!(model.accent, AccentColor::Mauve);
    assert_eq!(model.backdrop, BackdropMode::Subtle);
    assert_eq!(model.custom_theme.accent, "#ff8800");

    let reloaded = Prefs::load(tmp.path(), shell.as_ref(), true);
    assert_eq!(reloaded.accent, AccentColor::Mauve);
    assert_eq!(reloaded.custom_colors.accent, "#ff8800");
}

#[test]
fn windows_tools_offer_is_independent_of_the_graphics_package_and_requires_a_stopped_vm() {
    use crate::app::drivers::CachedDriverInfo;
    use guesthouse_ui::areas::display::{DisplayAction, DisplayRow};
    let tmp = tempfile::tempdir().unwrap();
    write_test_machine(tmp.path(), "win", "Windows", "windows");
    let mut app = make_test_app(tmp.path(), Arc::new(MockShell::new()));
    app.agent_connected = true;
    for (state, pending, command) in
        [("stopped", false, None), ("running", false, None), ("running", true, Some("once"))]
    {
        app.machines[0].state = state.into();
        app.driver_cache.insert("win".into(), CachedDriverInfo::from_status(&serde_json::json!({
            "offers": [], "clipboard": {"offer": {"enabled": true}, "pending": pending, "command": command}
        })));
        let model = app.build_model();
        let tools = model.machines[0]
            .areas
            .display
            .display_rows
            .iter()
            .find_map(|r| match r {
                DisplayRow::Note(note) if note.id == "mac_windows_tools" => Some(note),
                _ => None,
            })
            .unwrap();
        assert_eq!(tools.block.as_deref(), command);
        if pending {
            assert!(tools.buttons.is_empty());
        } else {
            assert_eq!(tools.buttons[0].action, DisplayAction::UpdateWindowsTools);
            assert_eq!(tools.buttons[0].enabled, state == "stopped");
        }
    }
}

#[test]
fn driver_update_button_uses_the_package_offer_and_requires_a_stopped_vm() {
    use crate::app::drivers::CachedDriverInfo;
    use guesthouse_core::install::{
        plan::{Guest, Plan},
        state::{self, InstallInfo, Source},
    };
    use guesthouse_ui::areas::display::DisplayRow;
    let tmp = tempfile::tempdir().unwrap();
    for (id, kind, guest) in [("win", "windows", Guest::Windows), ("work", "linux", Guest::Fedora)] {
        write_test_machine(tmp.path(), id, id, kind);
        let info = InstallInfo::new(id, &Plan::for_guest(guest), Source::Download);
        state::save(&tmp.path().join("Machines").join(id), &info).unwrap();
    }
    let mut app = make_test_app(tmp.path(), Arc::new(MockShell::new()));
    app.agent_connected = true;
    for id in ["win", "work"] {
        app.driver_cache.insert(
            id.into(),
            CachedDriverInfo::from_status(&serde_json::json!({
            "installed":"1.0.0","published":"1.1.0","offers":[{"action":"update","enabled":true},
            {"action":"reinstall","enabled":true}]})),
        );
    }
    for (state, enabled) in [("stopped", true), ("running", false)] {
        for entry in &mut app.machines {
            entry.state = state.into();
        }
        let model = app.build_model();
        assert_eq!(model.machines.len(), 2);
        for vm in model.machines {
            let row = vm
                .areas
                .display
                .display_rows
                .iter()
                .find_map(|r| match r {
                    DisplayRow::Note(note) if note.id == "mac_driver" => Some(note),
                    _ => None,
                })
                .unwrap();
            assert_eq!(row.buttons[0].label, "Update Driver");
            assert_eq!(row.buttons[0].enabled, enabled);
            assert!(row.subtitle.contains("Installed 1.0.0 · Published 1.1.0"));
        }
    }
}

#[test]
fn a_running_guest_shows_host_advice_on_automatic_and_manual_checks() {
    use crate::app::drivers::CachedDriverInfo;
    use guesthouse_ui::areas::display::DisplayRow;
    let tmp = tempfile::tempdir().unwrap();
    write_test_machine(tmp.path(), "win", "Windows 11", "windows");
    let shell = Arc::new(MockShell::new());
    let mut app = make_test_app(tmp.path(), shell.clone());
    app.machines[0].state = "running".into();
    let mut info = CachedDriverInfo::from_status(&serde_json::json!({
        "installed":"1.0.0","published":"1.0.1","offers":[{"action":"update","enabled":false,"reason":"Shut down first"}]}));
    let notice = "Update Guesthouse on your Mac to 0.19.3 or later first";
    info.host_advice = Some(notice.into());
    let entries = std::collections::HashMap::from([("win".into(), info)]);
    app.handle_message(AppMsg::DriverInfo(entries.clone()));
    assert!(app.toast.as_ref().unwrap().0.contains(notice));
    app.toast = None;
    app.handle_message(AppMsg::DriverInfo(entries.clone()));
    assert!(app.toast.is_none());
    app.driver_checks.repeat_host_notice = true;
    app.handle_message(AppMsg::DriverInfo(entries));
    assert!(app.toast.as_ref().unwrap().0.contains(notice));
    let model = app.build_model();
    let row = model.machines[0]
        .areas
        .display
        .display_rows
        .iter()
        .find_map(|r| match r {
            DisplayRow::Note(note) if note.id == "mac_driver" => Some(note),
            _ => None,
        })
        .unwrap();
    assert!(row.subtitle.contains(notice));
    assert_eq!(shell.notifications.lock().unwrap().len(), 1);
    assert_eq!(row.buttons[0].label, "Update Driver Anyway");
    assert!(!row.buttons[0].enabled);
}

#[test]
fn virtiofs_project_files_and_writes_toggle_independently_while_stopped_and_reset_together() {
    use crate::actions::network::virtiofs_toggle_enabled;
    let project = |app: &App| {
        let mut area = guesthouse_ui::areas::network::NetworkArea::default();
        crate::view_model::network::fill(app, app.current().unwrap(), &mut area);
        let sharing = area.sharing.unwrap();
        sharing.virtiofs?.project_files.map(|on| (on, sharing.can_edit))
    };
    let toggle_project = |app: &mut App| {
        app.handle_message(AppMsg::Ui(UiAction::Network(NetworkAction::ToggleProjectFiles)));
    };
    let support = tempfile::tempdir().unwrap();
    let share = tempfile::tempdir().unwrap();
    write_test_machine(support.path(), "fedora", "Fedora", "linux");
    guesthouse_core::store::set_shared_folder(
        &support.path().join("Machines"),
        "fedora",
        share.path().to_str(),
        false,
    )
    .unwrap();
    let mut app = make_test_app(support.path(), Arc::new(MockShell::default()));
    let enabled = |app: &App| virtiofs_toggle_enabled(app, app.current().unwrap());
    assert!(!app.current().unwrap().machine.share_quarantine);
    app.handle_message(AppMsg::Ui(UiAction::Network(NetworkAction::ToggleShareQuarantine)));
    assert!(app.current().unwrap().machine.share_quarantine);
    use std::os::unix::fs::PermissionsExt;
    let vmm = support.path().join("guesthouse-vmm");
    let helper = support.path().join("guesthouse-fsd");
    std::fs::write(&vmm, "").unwrap();
    app.native_vmm_override = Some(Some(vmm.display().to_string()));
    assert_eq!(enabled(&app), None);
    std::fs::write(&helper, "").unwrap();
    assert_eq!(enabled(&app), None);
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(enabled(&app), Some(false));
    app.handle_message(AppMsg::Ui(UiAction::Network(NetworkAction::ToggleReadOnly)));
    assert_eq!(enabled(&app), Some(true));
    toggle_project(&mut app);
    assert_eq!(project(&app), None);
    app.handle_message(AppMsg::Ui(UiAction::Network(NetworkAction::ToggleVirtioFs)));
    assert!(app.current().unwrap().machine.shared_folder_virtiofs);
    assert_eq!(project(&app), Some((false, true)));
    toggle_project(&mut app);
    assert_eq!(project(&app), Some((true, true)));
    assert!(app.current().unwrap().machine.shared_folder_read_only);
    app.machines[0].state = "running".into();
    assert_eq!(enabled(&app), Some(false));
    toggle_project(&mut app);
    assert_eq!(project(&app), Some((true, false)));
    app.handle_message(AppMsg::Ui(UiAction::Network(NetworkAction::ToggleReadOnly)));
    assert!(app.current().unwrap().machine.shared_folder_read_only);
    app.machines[0].state = "off".into();
    app.handle_message(AppMsg::Ui(UiAction::Network(NetworkAction::ToggleReadOnly)));
    assert_eq!(project(&app), Some((true, true)));
    toggle_project(&mut app);
    assert_eq!(project(&app), Some((false, true)));
    assert!(!app.current().unwrap().machine.shared_folder_read_only);
    toggle_project(&mut app);
    let other = tempfile::tempdir().unwrap();
    crate::actions::network::chosen_path(
        &mut app,
        crate::actions::network::PathFor::SharedFolder("fedora".into()),
        vec![other.path().to_owned()],
    );
    assert_eq!(app.current().unwrap().machine.shared_folder.as_deref(), other.path().to_str());
    assert!(!app.current().unwrap().machine.share_quarantine);
    assert_eq!(project(&app), Some((false, true)));
    assert!(app.current().unwrap().machine.shared_folder_read_only);
    assert!(app.current().unwrap().machine.shared_folder_virtiofs);
    app.handle_message(AppMsg::Ui(UiAction::Network(NetworkAction::ToggleReadOnly)));
    assert!(!app.current().unwrap().machine.shared_folder_read_only);
    toggle_project(&mut app);
    assert_eq!(project(&app), Some((true, true)));
    std::fs::remove_file(helper).unwrap();
    assert_eq!(enabled(&app), Some(true));
    app.handle_message(AppMsg::Ui(UiAction::Network(NetworkAction::ToggleVirtioFs)));
    assert_eq!(enabled(&app), None);
    assert!(!app.current().unwrap().machine.shared_folder_virtiofs);
    assert!(!app.current().unwrap().machine.shared_folder_project_files);
    assert_eq!(project(&app), None);
    assert!(app.current().unwrap().machine.shared_folder_read_only);
}

mod blocking;
mod dialogs;
mod install;
mod overview;
mod pages;
mod questions;
mod rename;
mod startchecks;
mod window;
mod windows;

#[test]
fn app_windows_offer_display_settings_only_for_older_reported_drivers() {
    use crate::app::drivers::CachedDriverInfo;
    let tmp = tempfile::tempdir().unwrap();
    write_test_machine(tmp.path(), "win", "win", "windows");
    let mut app = make_test_app(tmp.path(), Arc::new(MockShell::new()));
    app.handle_message(AppMsg::Ui(UiAction::SelectMachine("win".into())));
    let page = |app: &App| crate::actions::apps::page(app, app.current().unwrap()).unwrap();
    let driver = |v| CachedDriverInfo::from_status(&serde_json::json!({"installed": v}));
    app.driver_cache.insert("win".into(), driver("0.3.229.2"));
    assert!(page(&app).graphics_advice.is_none());
    app.handle_message(AppMsg::Ui(UiAction::Devices(DevicesAction::Toggle(DevicesSwitch::AppWindows))));
    assert!(page(&app).graphics_advice.unwrap().contains("0.3.242"));
    assert!(page(&app).programs.iter().any(|p| p.id == "notepad.exe" && p.can_open));
    for v in ["0.3.241", "0.3.242", "0.3.242.0", "0.4.0", "unknown"] {
        app.driver_cache.insert("win".into(), driver(v));
        assert_eq!(page(&app).graphics_advice.is_some(), v == "0.3.241", "{v}");
    }
    app.driver_cache.clear();
    assert!(page(&app).graphics_advice.is_none());
}

#[test]
fn app_windows_only_promise_automatic_start_for_a_confirmed_managed_install() {
    use guesthouse_core::driver_update::clipboard_parts::{keep_heard, parse};
    let tmp = tempfile::tempdir().unwrap();
    write_test_machine(tmp.path(), "win", "win", "windows");
    let mut app = make_test_app(tmp.path(), Arc::new(MockShell::new()));
    app.handle_message(AppMsg::Ui(UiAction::SelectMachine("win".into())));
    app.handle_message(AppMsg::Ui(UiAction::Devices(DevicesAction::Toggle(DevicesSwitch::AppWindows))));
    let folder = tmp.path().join("Machines/win");
    for (report, automatic) in
        [("ok ready-v2", false), ("ok ready-v3", false), ("ok ready-v4", true), ("failed 0xosmose", false)]
    {
        keep_heard(&folder, &parse(&format!("guesthouse: clipboard-helper {report}")));
        let page = crate::actions::apps::page(&app, app.current().unwrap()).unwrap();
        let note = page.note.unwrap();
        assert_eq!(note.contains("starts Osmose automatically"), automatic, "{note}");
        if automatic {
            assert!(page.setup.is_none());
        }
    }
}

#[test]
fn app_windows_are_per_windows_machine_and_keep_dock_choices() {
    let tmp = tempfile::tempdir().unwrap();
    for (id, kind) in [("win", "windows"), ("other", "windows"), ("linux", "linux")] {
        write_test_machine(tmp.path(), id, id, kind);
    }
    let mut app = make_test_app(tmp.path(), Arc::new(MockShell::new()));
    app.handle_message(AppMsg::Ui(UiAction::SelectMachine("win".into())));
    app.handle_message(AppMsg::Ui(UiAction::SelectTab(TabId::Apps)));
    let toggle = || AppMsg::Ui(UiAction::Devices(DevicesAction::Toggle(DevicesSwitch::AppWindows)));
    assert!(app.current().unwrap().machine.launch.as_ref().unwrap().app_windows_socket.is_none());
    app.handle_message(toggle());
    assert!(app.current().unwrap().machine.launch.as_ref().unwrap().app_windows_socket.is_some());
    app.handle_message(AppMsg::Ui(UiAction::Devices(DevicesAction::Launcher("notepad.exe".into(), true))));
    let page = crate::actions::apps::page(&app, app.current().unwrap()).unwrap();
    #[cfg(target_os = "macos")]
    assert_eq!(TabId::Apps.label(), "Osmose");
    assert_eq!(page.switch.title, "Enable Osmose");
    assert!(page.programs.iter().any(|p| p.id == "notepad.exe" && p.can_open && p.in_launcher));
    app.handle_message(AppMsg::Ui(UiAction::SelectMachine("other".into())));
    assert!(!crate::actions::apps::page(&app, app.current().unwrap()).unwrap().switch.on);
    app.handle_message(AppMsg::Ui(UiAction::SelectMachine("linux".into())));
    assert_ne!(app.tab, TabId::Apps);
    assert!(!app.build_model().tabs.unwrap().contains(&TabId::Apps));
    app.handle_message(toggle());
    assert!(!tmp.path().join("Machines/linux/app-windows").exists());
    app.handle_message(AppMsg::Ui(UiAction::SelectMachine("win".into())));
    app.handle_message(toggle());
    assert!(app.current().unwrap().machine.launch.as_ref().unwrap().app_windows_socket.is_none());
}

#[test]
fn app_windows_drop_a_launch_when_the_machine_cannot_start() {
    let tmp = tempfile::tempdir().unwrap();
    write_test_machine(tmp.path(), "win", "win", "windows");
    let mut app = make_test_app(tmp.path(), Arc::new(MockShell::new()));
    app.handle_message(AppMsg::Ui(UiAction::SelectMachine("win".into())));
    app.handle_message(AppMsg::Ui(UiAction::Devices(DevicesAction::Toggle(DevicesSwitch::AppWindows))));
    app.driver_checks.preparing = Some("win".into());
    app.handle_message(AppMsg::Ui(UiAction::Devices(DevicesAction::OpenApp("notepad.exe".into()))));
    let page = crate::actions::apps::page(&app, app.current().unwrap()).unwrap();
    assert!(page.programs.iter().any(|p| p.id == "notepad.exe" && !p.opening));
}

#[test]
fn windows_share_keeps_the_preference_separate_from_the_report() {
    let support = tempfile::tempdir().unwrap();
    let share = tempfile::tempdir().unwrap();
    write_test_machine(support.path(), "win", "Windows", "windows");
    let machines = support.path().join("Machines");
    guesthouse_core::store::set_shared_folder(&machines, "win", share.path().to_str(), true).unwrap();
    let mut app = make_test_app(support.path(), Arc::new(MockShell::default()));
    let sharing = |app: &App| {
        let mut area = guesthouse_ui::areas::network::NetworkArea::default();
        crate::view_model::network::fill(app, app.current().unwrap(), &mut area);
        area.sharing.unwrap()
    };
    for (typed, expected) in [("s", "S"), ("A:", "S"), ("", ""), ("D", "D")] {
        crate::actions::network::set_field(&mut app, NetworkField::Drive, typed.into());
        app.handle_message(AppMsg::Ui(UiAction::Network(NetworkAction::Apply(NetworkField::Drive))));
        assert_eq!(sharing(&app).drive.unwrap().saved, expected);
    }
    app.machines[0].state = "running".into();
    assert_eq!(sharing(&app).folder_place, "connecting…");
    let run = guesthouse_core::store::run_folder(&machines, "win");
    std::fs::create_dir_all(&run).unwrap();
    std::fs::write(run.join("share.drive"), "E:M").unwrap();
    assert_eq!(sharing(&app).folder_place, "Windows could not map the drive");
    std::fs::write(run.join("share.drive"), b"!\x00\x35").unwrap();
    assert_eq!(sharing(&app).folder_place, "drive mapping failed (Windows error 53)");
    std::fs::write(run.join("share.drive"), "1:Q").unwrap();
    assert_eq!(sharing(&app).folder_place, "on Q:");
    assert_eq!(sharing(&app).drive.unwrap().saved, "D");
}

#[test]
fn windows_share_previews_each_mac_folder_and_changes_access_only_while_stopped() {
    use NetworkAction::{MacFolderMode, ToggleMacFolders};
    let support = tempfile::tempdir().unwrap();
    write_test_machine(support.path(), "win", "Windows", "windows");
    let mut app = make_test_app(support.path(), Arc::new(MockShell::default()));
    let show = |app: &App| {
        let mut area = guesthouse_ui::areas::network::NetworkArea::default();
        crate::view_model::network::fill(app, app.current().unwrap(), &mut area);
        area.sharing.unwrap()
    };
    let act = |app: &mut App, action| {
        app.handle_message(AppMsg::Ui(UiAction::Network(action)));
    };
    let preview = show(&app).mac_folders.unwrap();
    assert!(!preview.enabled);
    assert_eq!(preview.folders.len(), 3);
    assert!(preview.folders.iter().all(|(_, c)| c.chosen == 1));
    act(&mut app, MacFolderMode(0, 0));
    act(&mut app, MacFolderMode(2, 2));
    act(&mut app, ToggleMacFolders);
    let enabled = show(&app);
    let mac = enabled.mac_folders.unwrap();
    assert!(mac.enabled && enabled.drive.is_some());
    assert!(!enabled.quarantine);
    act(&mut app, NetworkAction::ToggleShareQuarantine);
    assert!(show(&app).quarantine);
    assert_eq!(mac.folders.iter().map(|(_, c)| c.chosen).collect::<Vec<_>>(), [0, 1, 2]);
    app.machines[0].state = "running".into();
    act(&mut app, ToggleMacFolders);
    assert!(!show(&app).can_edit);
    act(&mut app, NetworkAction::ToggleShareQuarantine);
    assert!(show(&app).quarantine);
    assert!(show(&app).mac_folders.unwrap().enabled);
    app.machines[0].state = "stopped".into();
    act(&mut app, ToggleMacFolders);
    assert!(show(&app).drive.is_none());
    assert!(app.current().unwrap().machine.share_address.is_none());
}

#[test]
fn kosmodrom_monitor_reveals_the_bundled_launcher() {
    let tmp = tempfile::tempdir().unwrap();
    let shell = Arc::new(MockShell::new());
    let mut app = make_test_app(tmp.path(), shell.clone());
    app.handle_message(AppMsg::Ui(UiAction::OpenPalette));
    app.palette_query = "Kosmodrom Monitor".into();
    let items = app.build_model().palette.entries;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].key, "cmd:kosm-monitor");
    app.handle_message(AppMsg::Ui(UiAction::PaletteRunSelected));
    let shown = shell.revealed.lock().unwrap();
    assert_eq!(shown.len(), 1);
    assert!(shown[0].ends_with("/Resources/Kosmodrom/Kosmodrom Monitor.command"));
}
