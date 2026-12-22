// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The install sheet offers what the core installs: Install Linux's systems and desktops, and what
//! Create sends the agent for each, caught on a socket standing in for the agent's.

use std::io::BufReader;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use guesthouse_basics::capped_line::read_capped_line;
use guesthouse_core::install::plan::Guest;
use guesthouse_core::install::ubuntu::Desktop;
use guesthouse_core::protocol::{Op, Request};
use guesthouse_ui::areas::new_machine::{DetailsVm, NewMachineAction, NewMachineField};
use guesthouse_ui::{TextFieldId, UiAction};

use super::make_test_app;
use crate::actions::new_machine::MacNewKind;
use crate::app::App;
use crate::app::message::AppMsg;
use crate::shell::native::MockShell;

/// The agent's side of the app's socket: every request the app writes, read as the agent reads it.
struct StandInAgent {
    listener: UnixListener,
    reader: Option<BufReader<UnixStream>>,
}

impl StandInAgent {
    /// Listens where the app looks for the agent (`agent.sock` in its support folder), so the app
    /// connects here and starts no agent.
    fn listen(support: &Path) -> Self {
        let listener = UnixListener::bind(support.join("agent.sock")).unwrap();
        listener.set_nonblocking(true).unwrap();
        Self { listener, reader: None }
    }

    /// The next `Install` the app sent; other requests (the first `List`) are passed over.
    fn next_install(&mut self) -> Op {
        let deadline = Instant::now() + Duration::from_secs(10);
        let reader = match &mut self.reader {
            Some(reader) => reader,
            None => {
                let stream = loop {
                    match self.listener.accept() {
                        Ok((stream, _)) => break stream,
                        Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
                        Err(e) => panic!("the app never connected: {e}"),
                    }
                };
                stream.set_nonblocking(false).unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
                self.reader.insert(BufReader::new(stream))
            }
        };
        loop {
            let line = read_capped_line(reader, 1 << 20).unwrap().expect("the app closed the socket");
            let request: Request = serde_json::from_str(&line).unwrap();
            if matches!(request.op, Op::Install { .. }) {
                return request.op;
            }
        }
    }
}

fn ui(app: &mut App, action: NewMachineAction) {
    app.handle_message(AppMsg::Ui(UiAction::NewMachine(action)));
}

fn type_name(app: &mut App, name: &str) {
    app.handle_message(AppMsg::Ui(UiAction::TextChanged {
        field: TextFieldId::NewMachine(NewMachineField::Name),
        value: name.into(),
    }));
}

fn open_kind(app: &mut App, kind: MacNewKind) {
    app.handle_message(AppMsg::Ui(UiAction::OpenNewMachine));
    let n = MacNewKind::ALL.iter().position(|&k| k == kind).unwrap();
    ui(app, NewMachineAction::Pick(n));
}

fn details(app: &App) -> DetailsVm {
    app.build_model().areas.new_machine.dialog.unwrap().details.unwrap()
}

/// `guest`, `desktop`, `name` and `file` of an `Install`.
fn install_of(op: Op) -> (String, Option<String>, String, Option<String>) {
    match op {
        Op::Install { guest, desktop, name, file, .. } => (guest, desktop, name, file),
        other => panic!("not an install: {other:?}"),
    }
}

fn new_app(support: &Path) -> (App, StandInAgent) {
    let agent = StandInAgent::listen(support);
    let app = make_test_app(support, Arc::new(MockShell::new()));
    (app, agent)
}

#[test]
fn the_untouched_linux_sheet_installs_ubuntu_with_gnome() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, mut agent) = new_app(tmp.path());
    open_kind(&mut app, MacNewKind::Linux);

    let vm = details(&app);
    let system = vm.system.expect("Install Linux has a System row");
    assert_eq!(system.labels[system.chosen], "Ubuntu 26.04");
    let desktop = vm.desktop.expect("and a Desktop row");
    assert_eq!(desktop.labels[desktop.chosen], "GNOME");
    assert_eq!(vm.name, "Ubuntu");
    assert!(vm.disc.unwrap().subtitle.contains("cdimage.ubuntu.com"));

    ui(&mut app, NewMachineAction::Create);
    let (guest, desktop, name, file) = install_of(agent.next_install());
    assert_eq!(
        (guest.as_str(), desktop.as_deref(), name.as_str(), file),
        ("ubuntu", Some("gnome"), "Ubuntu", None)
    );
}

#[test]
fn every_system_and_desktop_the_sheet_offers_is_sent_as_chosen_and_taken_by_the_core() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, mut agent) = new_app(tmp.path());
    open_kind(&mut app, MacNewKind::Linux);
    let systems = details(&app).system.unwrap().labels;
    assert_eq!(systems.len(), Guest::LINUX.len(), "exactly the core's Linux guests");

    let mut sent = Vec::new();
    for (n, label) in systems.iter().enumerate() {
        open_kind(&mut app, MacNewKind::Linux);
        ui(&mut app, NewMachineAction::ChooseSystem(n));
        let desktops = details(&app).desktop.unwrap().labels;
        for (m, desktop_label) in desktops.iter().enumerate() {
            open_kind(&mut app, MacNewKind::Linux);
            ui(&mut app, NewMachineAction::ChooseSystem(n));
            ui(&mut app, NewMachineAction::ChooseDesktop(m));
            let vm = details(&app);
            assert_eq!(vm.system.as_ref().unwrap().chosen, n);
            assert_eq!(vm.desktop.as_ref().unwrap().chosen, m);
            type_name(&mut app, &format!("Machine {n} {m}"));
            ui(&mut app, NewMachineAction::Create);
            let (guest, desktop, name, _) = install_of(agent.next_install());
            assert_eq!(name, format!("Machine {n} {m}"));

            // The core's own parsing takes what was sent, as the agent's install start does.
            let core_guest = Guest::from_name(&guest).expect("a guest the core installs");
            assert!(core_guest.is_linux());
            assert_eq!(&core_guest.release(), label, "the label names what is sent");
            let word = desktop.expect("Linux sends its desktop");
            let core_desktop = Desktop::parse(&word).expect("a desktop the core installs");
            assert!(core_guest.desktops().contains(&core_desktop), "{guest} takes {word}");
            assert_eq!(crate::view_model::new_machine::desktop_title(core_desktop), desktop_label);
            sent.push((guest, word));
        }
    }
    let every: Vec<(String, String)> = Guest::LINUX
        .iter()
        .flat_map(|g| g.desktops().iter().map(|d| (g.name().to_string(), d.word().to_string())))
        .collect();
    assert_eq!(sent, every, "every pair the core takes is offered, and no other");
}

#[test]
fn a_desktop_the_chosen_system_does_not_take_is_not_offered_and_windows_has_none() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, mut agent) = new_app(tmp.path());
    for &guest in &Guest::LINUX {
        open_kind(&mut app, MacNewKind::Linux);
        ui(&mut app, NewMachineAction::ChooseSystem(Guest::LINUX.iter().position(|&g| g == guest).unwrap()));
        let offered = details(&app).desktop.unwrap().labels;
        assert_eq!(offered.len(), guest.desktops().len());
        // A choice past the offered ones is no choice: the desktop stays.
        let before = details(&app).desktop.unwrap().chosen;
        ui(&mut app, NewMachineAction::ChooseDesktop(offered.len()));
        assert_eq!(details(&app).desktop.unwrap().chosen, before);
    }
    ui(&mut app, NewMachineAction::ChooseSystem(Guest::LINUX.len()));
    assert_eq!(details(&app).system.unwrap().chosen, Guest::LINUX.len() - 1, "no system past the core's");

    // Windows leaves the account to OOBE. Even a direct Create action needs verified media.
    open_kind(&mut app, MacNewKind::Windows);
    let vm = details(&app);
    assert!(vm.system.is_none() && vm.desktop.is_none());
    assert!(Guest::Windows.desktops().is_empty());
    ui(&mut app, NewMachineAction::ChooseDesktop(0));
    ui(&mut app, NewMachineAction::ChooseSystem(1));
    assert!(vm.account.is_none());
    ui(&mut app, NewMachineAction::Create);
    assert!(!app.build_model().areas.new_machine.dialog.unwrap().can_create);
    ready_iso(&mut app);
    ui(&mut app, NewMachineAction::Create);
    let (guest, desktop, name, _) = install_of(agent.next_install());
    assert_eq!((guest.as_str(), desktop, name.as_str()), ("windows", None, "Windows 11"));
}

#[test]
fn the_name_the_download_and_the_disk_hint_follow_the_system() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, mut agent) = new_app(tmp.path());
    open_kind(&mut app, MacNewKind::Linux);
    let fedora = Guest::LINUX.iter().position(|&g| g == Guest::Fedora).unwrap();
    let debian = Guest::LINUX.iter().position(|&g| g == Guest::Debian).unwrap();
    let ubuntu_disk = details(&app).disk.subtitle;

    ui(&mut app, NewMachineAction::ChooseSystem(debian));
    let vm = details(&app);
    assert_eq!(vm.name, "Debian");
    assert!(vm.disc.as_ref().unwrap().subtitle.contains("cloud.debian.org"));
    assert!(vm.system.unwrap().subtitle.contains("driver for Debian"));
    assert_eq!(vm.desktop.unwrap().subtitle, "Debian's own desktop.");
    assert_ne!(vm.disk.subtitle, ubuntu_disk, "Debian's install needs less room than Ubuntu's");

    // A file chosen for one system is not given to another; Download goes back to the download.
    crate::actions::new_machine::chosen_path(
        &mut app,
        crate::actions::new_machine::PathFor::Disc,
        vec![PathBuf::from("/tmp/debian.tar.xz")],
    );
    assert_eq!(details(&app).disc.unwrap().subtitle, "/tmp/debian.tar.xz");
    ui(&mut app, NewMachineAction::DownloadDisc);
    assert!(details(&app).disc.unwrap().subtitle.contains("cloud.debian.org"));
    crate::actions::new_machine::chosen_path(
        &mut app,
        crate::actions::new_machine::PathFor::Disc,
        vec![PathBuf::from("/tmp/debian.tar.xz")],
    );
    ui(&mut app, NewMachineAction::ChooseSystem(fedora));
    let vm = details(&app);
    assert_eq!(vm.name, "Fedora");
    assert!(vm.disc.unwrap().subtitle.contains("dl.fedoraproject.org"));

    // A name of the person's own stays.
    type_name(&mut app, "Work");
    ui(&mut app, NewMachineAction::ChooseSystem(debian));
    assert_eq!(details(&app).name, "Work");
    ui(&mut app, NewMachineAction::ChooseDesktop(1));
    ui(&mut app, NewMachineAction::Create);
    let (guest, desktop, name, file) = install_of(agent.next_install());
    assert_eq!(
        (guest.as_str(), desktop.as_deref(), name.as_str(), file),
        ("debian", Some("plasma"), "Work", None)
    );
}

#[test]
fn the_first_step_names_the_cores_linux_guests() {
    let note = MacNewKind::Linux.note();
    for guest in Guest::LINUX {
        assert!(note.contains(guest.title()), "{note} names {}", guest.title());
    }
}

fn ready_iso(app: &mut App) {
    use crate::actions::new_machine::WindowsDisc;
    app.areas.new_machine.source_path = "/tmp/windows.iso".into();
    app.areas.new_machine.windows_disc = WindowsDisc::Ready(
        guesthouse_core::install::windows::Installer { build: 26100, language: Some("de-DE".into()) },
        "10cb224a54aee8022ed250da75b00cc8e614b0336d975100a0f80dbbc38ecdc2".into(),
    );
}

#[test]
fn windows_express_opens_microsoft_and_sends_only_verified_media_without_credentials() {
    let tmp = tempfile::tempdir().unwrap();
    let mut agent = StandInAgent::listen(tmp.path());
    let shell = Arc::new(MockShell::new());
    let mut app = make_test_app(tmp.path(), shell.clone());
    open_kind(&mut app, MacNewKind::Windows);
    ui(&mut app, NewMachineAction::DownloadDisc);
    assert_eq!(*shell.urls.lock().unwrap(), [guesthouse_core::install::windows::INSTALLER_PAGE]);
    ui(&mut app, NewMachineAction::ChooseDisc);
    assert_eq!(app.path.as_ref().unwrap().0.filters[0].suffixes, ["iso"]);
    let vm = details(&app);
    assert!(!vm.access.unwrap().remote_desktop);
    assert!(vm.account.is_none() && vm.disc.unwrap().subtitle.contains("Microsoft"));
    ui(&mut app, NewMachineAction::Cores(-100));
    ui(&mut app, NewMachineAction::Ram(-100));
    ui(&mut app, NewMachineAction::Disk(-100));
    ready_iso(&mut app);
    let vm = details(&app);
    assert_eq!((vm.cores.value, vm.ram.value, vm.disk.value), (2, 4, 64));
    assert!(!vm.cores.can_less && !vm.ram.can_less && !vm.disk.can_less);
    let source = vm.disc.unwrap().subtitle;
    assert!(source.contains("26100") && source.contains("de-DE"));
    assert!(vm.verdict_text.contains("clipboard helper") && vm.verdict_text.contains("Sign in again"));
    assert!(vm.verdict_text.contains("local account") && !vm.verdict_text.contains("Pro"));
    assert!(!MacNewKind::Windows.note().contains("Pro"));
    assert!(vm.access.unwrap().note.contains("Firewall"));
    assert!(app.build_model().areas.new_machine.dialog.unwrap().note.unwrap().contains("SHA-256"));
    assert!(app.build_model().areas.new_machine.dialog.unwrap().can_create);
    ui(&mut app, NewMachineAction::Create);
    let Op::Install {
        windows_express,
        windows_sha256,
        account,
        password,
        file,
        cores,
        memory_mb,
        disk_gb,
        ..
    } = agent.next_install()
    else {
        unreachable!()
    };
    assert!(windows_express && account.is_none() && password.is_none());
    assert_eq!(
        windows_sha256.as_deref(),
        Some("10cb224a54aee8022ed250da75b00cc8e614b0336d975100a0f80dbbc38ecdc2")
    );
    assert_eq!((cores, memory_mb, disk_gb), (Some(2), Some(4096), Some(64)));
    assert_eq!(file.as_deref(), Some("/tmp/windows.iso"));
    assert!(shell.keychain.lock().unwrap().is_empty());
}

#[test]
fn windows_express_progress_distinguishes_interactive_setup_failure_and_skipped_drivers() {
    use guesthouse_core::install::{
        plan::{Plan, Step},
        state::{InstallInfo, Source},
    };
    use guesthouse_ui::model::InstallProgressPhase;
    let tmp = tempfile::tempdir().unwrap();
    super::write_test_machine(tmp.path(), "win", "Windows", "windows");
    let (mut app, _agent) = new_app(tmp.path());
    let mut info = InstallInfo::new("win", &Plan::for_guest(Guest::Windows), Source::Download);
    info.windows_express = true;
    app.seen_installs.insert("win".into());
    info.start_step(Step::Fetch, 0);
    app.install_states.insert("win".into(), info.clone());
    app.reload_machines();
    assert!(!app.seen_installs.contains("win"));
    let mut view = |info: &InstallInfo| {
        app.machines[0].install = Some(info.clone());
        app.build_model().machines.remove(0).install_view.unwrap()
    };
    assert!(view(&info).can_cancel && !view(&info).can_watch_screen);
    info.finish_step(Step::Fetch);
    info.finish_step(Step::MakeDisk);
    info.start_step(Step::InstallSystem, 10);
    assert!(!view(&info).can_cancel);
    assert!(view(&info).subtitle.contains("license") && view(&info).can_watch_screen);
    assert!(view(&info).subtitle.contains("local account"));
    assert!(view(&info).steps.iter().all(|s| !s.label.contains("Pro")));
    info.quiet_minutes = Some(6);
    assert!(view(&info).subtitle.contains("6 min"));
    info.finish_step(Step::InstallSystem);
    let mut verified = info.clone();
    verified.finish_step(Step::InstallDriver);
    verified.finish_step(Step::FirstStart);
    let summary = view(&verified).subtitle;
    assert!(summary.contains("No component report"));
    use guesthouse_core::guest_channel::health::{State, Tools};
    verified.windows_tools = Some(Tools {
        graphics: State::Ready,
        version: [0, 3, 242, 0],
        clipboard: State::Ready,
        osmose: State::Installed,
        decoder: State::Ready,
        share: State::Installed,
        ssh: State::Missing,
        rdp: State::Ready,
        lean: State::Ready,
    });
    let summary = view(&verified).subtitle;
    assert!(summary.contains("running 0.3.242.0") && summary.contains("Clipboard helper: running"));
    assert!(summary.contains("Osmose: not active. Update Tools"));
    assert!(summary.contains("Video decoder: registered") && summary.contains("Shared drive"));
    assert!(!summary.contains("SSH"));
    assert!(!summary.contains("requested"));
    verified.ssh = true;
    verified.lean = true;
    let summary = view(&verified).subtitle;
    assert!(summary.contains("Lean Windows: completed") && !summary.contains("Remote Desktop"));
    assert!(summary.contains("SSH: missing. Check OpenSSH Server"));
    verified.remote_desktop = true;
    assert!(view(&verified).subtitle.contains("Remote Desktop"));
    info.fail(Step::InstallDriver, Some("driver".into()), "driver failed");
    let failed = view(&info);
    assert_eq!(failed.subtitle, "driver failed");
    let InstallProgressPhase::Failed { choices, .. } = failed.phase else { panic!() };
    assert!(choices.iter().any(|(key, _)| key == "open_screen"));
    assert!(info.open_without_driver());
    info.finish_step(Step::FirstStart);
    assert!(view(&info).subtitle.contains("without verified drivers"));
}

#[test]
fn switching_from_windows_does_not_enable_hidden_options_for_linux() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, mut agent) = new_app(tmp.path());
    open_kind(&mut app, MacNewKind::Windows);
    ui(&mut app, NewMachineAction::ToggleRemoteDesktop);
    ui(&mut app, NewMachineAction::ToggleSsh);
    ui(&mut app, NewMachineAction::ToggleLean);
    ui(&mut app, NewMachineAction::Back);
    ui(
        &mut app,
        NewMachineAction::Pick(MacNewKind::ALL.iter().position(|&k| k == MacNewKind::Linux).unwrap()),
    );
    ui(&mut app, NewMachineAction::Create);
    let Op::Install { remote_desktop, ssh, lean, .. } = agent.next_install() else { panic!() };
    assert_eq!((remote_desktop, ssh, lean), (Some(false), Some(false), Some(false)));
}

#[test]
fn each_linux_sheet_has_a_fresh_password_and_drops_it_when_closed() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, mut agent) = new_app(tmp.path());
    open_kind(&mut app, MacNewKind::Linux);
    let first = app.areas.new_machine.password.clone();
    ui(&mut app, NewMachineAction::Cancel);
    open_kind(&mut app, MacNewKind::Linux);
    let second = &app.areas.new_machine.password;
    assert!(&first != second);
    assert!(guesthouse_core::install::password::check(second).is_ok());
    ui(&mut app, NewMachineAction::Create);
    agent.next_install();
    assert!(app.areas.new_machine.password.is_empty());
    open_kind(&mut app, MacNewKind::Linux);
    ui(&mut app, NewMachineAction::Cancel);
    assert!(app.areas.new_machine.password.is_empty());
}

#[test]
fn linux_account_errors_stay_in_the_sheet_and_password_spaces_are_preserved() {
    let tmp = tempfile::tempdir().unwrap();
    let mut agent = StandInAgent::listen(tmp.path());
    let shell = Arc::new(MockShell::new());
    let mut app = make_test_app(tmp.path(), shell.clone());
    open_kind(&mut app, MacNewKind::Linux);
    app.areas.new_machine.user = "Upper Case".into();
    app.areas.new_machine.password = "no:colon".into();
    let vm = details(&app).account.unwrap();
    assert!(vm.user_problem.is_some() && vm.password_problem.is_some());
    ui(&mut app, NewMachineAction::Create);
    assert!(app.areas.new_machine.open && shell.keychain.lock().unwrap().is_empty());
    app.areas.new_machine.user = "desk".into();
    app.areas.new_machine.password.clear();
    assert!(!app.build_model().areas.new_machine.dialog.unwrap().can_create);
    let typed = " a & 'word' ";
    app.areas.new_machine.password = typed.into();
    ui(&mut app, NewMachineAction::Create);
    let Op::Install { password: Some(sent), .. } = agent.next_install() else { panic!() };
    assert!(sent.0 == typed && shell.keychain.lock().unwrap().values().any(|pw| pw == typed));
}

#[test]
fn two_linux_installs_with_the_same_account_keep_both_keychain_entries() {
    use crate::actions::library::saved_password;
    use crate::shell::prefs::keychain_service;
    use guesthouse_core::install::{
        plan::Plan,
        state::{InstallInfo, Source},
    };
    let tmp = tempfile::tempdir().unwrap();
    let mut agent = StandInAgent::listen(tmp.path());
    let shell = Arc::new(MockShell::new());
    let mut app = make_test_app(tmp.path(), shell.clone());
    let mut entries = Vec::new();
    for name in ["Personal", "Work"] {
        open_kind(&mut app, MacNewKind::Linux);
        type_name(&mut app, name);
        app.areas.new_machine.user = "desk".into();
        ui(&mut app, NewMachineAction::Create);
        let Op::Install { keychain_id: Some(id), account: Some(account), password: Some(pw), .. } =
            agent.next_install()
        else {
            panic!()
        };
        let mut info = InstallInfo::new(name, &Plan::for_guest(Guest::Ubuntu), Source::Download);
        info.account = account;
        info.keychain_id = Some(id);
        entries.push((info, pw));
    }
    assert_eq!(shell.keychain.lock().unwrap().len(), 2);
    for (info, pw) in &entries {
        assert!(saved_password(&app, info).as_ref() == Some(&pw.0));
    }
    // Older machines keep their existing lookup. A missing new item never reads that one.
    let mut legacy = entries[0].0.clone();
    legacy.keychain_id = None;
    let service = keychain_service(app.custom_support_dir, None);
    shell.keychain.lock().unwrap().clear();
    shell.keychain.lock().unwrap().insert((service, legacy.account.clone()), "older".into());
    assert!(saved_password(&app, &legacy).as_deref() == Some("older"));
    assert!(saved_password(&app, &entries[0].0).is_none());
}

#[test]
fn a_failed_keychain_write_keeps_the_install_sheet_open() {
    let tmp = tempfile::tempdir().unwrap();
    let _agent = StandInAgent::listen(tmp.path());
    let shell = Arc::new(MockShell { keychain_locked: true, ..MockShell::new() });
    let mut app = make_test_app(tmp.path(), shell.clone());
    open_kind(&mut app, MacNewKind::Linux);
    ui(&mut app, NewMachineAction::Create);
    assert!(app.areas.new_machine.open);
    assert!(!app.areas.new_machine.password.is_empty());
    assert!(shell.keychain.lock().unwrap().is_empty());
}

#[test]
fn linux_sizes_follow_the_host_and_keep_manual_choices_across_distributions() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, mut agent) = new_app(tmp.path());
    app.telemetry = Some(guesthouse_core::telemetry::TelemetrySnapshot {
        host_total_memory_bytes: 8 << 30,
        host_available_memory_bytes: 6 << 30,
        host_cpu_count: 8,
        total_guest_allocated_mb: 0,
        total_guest_resident_bytes: 0,
        machines: vec![],
    });
    for kind in [MacNewKind::LinuxIso, MacNewKind::Linux] {
        open_kind(&mut app, kind);
        let vm = details(&app);
        assert_eq!((vm.cores.value, vm.ram.value, vm.disk.value), (4, 4, 32));
    }
    ui(&mut app, NewMachineAction::Ram(1));
    ui(&mut app, NewMachineAction::ChooseSystem(1));
    assert_eq!(details(&app).ram.value, 5);
    app.telemetry.as_mut().unwrap().host_total_memory_bytes = 6 << 30;
    assert!(!app.build_model().areas.new_machine.dialog.unwrap().can_create);
    ui(&mut app, NewMachineAction::Create);
    assert!(app.areas.new_machine.open);
    ui(&mut app, NewMachineAction::Ram(-1));
    ui(&mut app, NewMachineAction::Create);
    let Op::Install { cores, memory_mb, disk_gb, .. } = agent.next_install() else { panic!() };
    assert_eq!((cores, memory_mb, disk_gb), (Some(4), Some(4096), Some(32)));
}

#[test]
fn windows_requires_a_deliberate_browser_handoff_and_suggests_the_macs_language() {
    use crate::shell::Shell;
    use guesthouse_ui::areas::new_machine::Secret;
    let tmp = tempfile::tempdir().unwrap();
    let shell = Arc::new(MockShell::new());
    shell.defaults_set_string_array(None, "AppleLanguages", &["de-CH".into()]);
    let mut app = make_test_app(tmp.path(), shell.clone());
    open_kind(&mut app, MacNewKind::Windows);
    let paste = NewMachineAction::PasteWindowsLink(Secret("not a link".into()));
    ui(&mut app, paste);
    assert!(shell.urls.lock().unwrap().is_empty());
    assert!(app.areas.new_machine.microsoft.is_none());
    assert!(!app.areas.new_machine.windows_disc.busy());
    assert!(!details(&app).windows_iso.unwrap().paste);
    ui(&mut app, NewMachineAction::DownloadDisc);
    let model = details(&app);
    assert!(model.windows_iso.unwrap().paste);
    assert!(model.disc.unwrap().subtitle.contains("German"));
    assert_eq!(shell.urls.lock().unwrap().len(), 1);
    assert!(!tmp.path().join("Downloads/Windows").exists());
    ui(&mut app, NewMachineAction::Back);
    assert!(app.areas.new_machine.microsoft.is_none());
}

#[test]
fn unknown_windows_sha256_needs_a_separate_choice_and_never_looks_verified() {
    use crate::actions::new_machine::WindowsDisc;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = make_test_app(tmp.path(), Arc::new(MockShell::new()));
    open_kind(&mut app, MacNewKind::Windows);
    ready_iso(&mut app);
    let sum = "a".repeat(64);
    app.areas.new_machine.windows_disc = WindowsDisc::Unknown(sum.clone());
    let dialog = app.build_model().areas.new_machine.dialog.unwrap();
    let vm = dialog.details.unwrap();
    assert!(vm.windows_iso.unwrap().confirm && !dialog.can_create);
    let line = vm.disc.unwrap().subtitle;
    assert!(line.contains("matches no known Microsoft") && line.contains(&sum));
    assert!(app.areas.new_machine.windows_disc.approved().is_none());
    ui(&mut app, NewMachineAction::Create);
    assert!(app.areas.new_machine.open);
    app.areas.new_machine.windows_disc = WindowsDisc::Ready(
        guesthouse_core::install::windows::Installer { build: 26100, language: None },
        sum.clone(),
    );
    assert_eq!(app.areas.new_machine.windows_disc.approved(), Some(sum));
    assert!(details(&app).disc.unwrap().subtitle.contains("not recognized"));
    assert!(app.build_model().areas.new_machine.dialog.unwrap().can_create);
}
