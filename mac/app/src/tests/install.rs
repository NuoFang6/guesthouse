// SPDX-License-Identifier: GPL-2.0-or-later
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
    app.areas.new_machine.windows_disc = WindowsDisc::Ready(guesthouse_core::install::windows::Installer {
        build: 26100,
        language: Some("de-DE".into()),
    });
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
    assert!(vm.disc.unwrap().subtitle.contains("26100"));
    assert!(app.build_model().areas.new_machine.dialog.unwrap().can_create);
    ui(&mut app, NewMachineAction::Create);
    let Op::Install { windows_express, account, password, file, cores, memory_mb, disk_gb, .. } =
        agent.next_install()
    else {
        unreachable!()
    };
    assert!(windows_express && account.is_none() && password.is_none());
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
    assert!(view(&info).subtitle.contains("licence") && view(&info).can_watch_screen);
    info.quiet_minutes = Some(6);
    assert!(view(&info).subtitle.contains("6 min"));
    info.finish_step(Step::InstallSystem);
    info.fail(Step::InstallDriver, Some("driver".into()), "driver failed");
    let failed = view(&info);
    assert_eq!(failed.subtitle, "driver failed");
    let InstallProgressPhase::Failed { choices, .. } = failed.phase else { panic!() };
    assert!(choices.iter().any(|(key, _)| key == "open_screen"));
    assert!(info.open_without_driver());
    info.finish_step(Step::FirstStart);
    assert!(view(&info).subtitle.contains("without verified drivers"));
}
