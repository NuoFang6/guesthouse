use super::*;
use guesthouse_control::{Forward, MachineSettings, NativeVmm, Share, SnapshotInfo, VmmBackend};

mod drives;
mod native;
mod news;
mod pages;
mod pausing;
mod platform;
mod stopping;
mod window;

fn machine() -> Machine {
    Machine {
        name: "win".to_owned(),
        system: System::Windows,
        desktop: None,
        state: State::Off,
        set_up: true,
        memory_mb: 8192,
        processors: 4,
        card: Some("NVIDIA GeForce RTX 5090".to_owned()),
        chosen_card: Card::Default,
        nvapi_wrapper: true,
        tpm: true,
        network: true,
        shares: Vec::new(),
        network_mode: NetworkMode::Shared,
        forwards: Vec::new(),
        nested_virtualization: false,
        camera: false,
        vmm_backend: VmmBackend::HyperV,
        ssh_port: None,
        size_gb: Some(128),
        folder: PathBuf::new(),
        problem: None,
        snapshots: Vec::new(),
        working: None,
        address: None,
        remote_view: false,
        remote_port: None,
        checked_address: None,
        console_pipe: None,
        drive: None,
        needs_owner: false,
        allow_mcp: false,
    }
}

fn cards() -> Vec<CardInfo> {
    vec![
        CardInfo { name: "NVIDIA GeForce RTX 5090".to_owned(), memory_mb: Some(32607), default: true },
        CardInfo { name: "AMD Radeon RX 7900 XTX".to_owned(), memory_mb: Some(24560), default: false },
    ]
}

#[test]
fn a_fresh_draft_is_unchanged_and_asks_for_what_the_machine_has() {
    let machine = machine();
    let draft = Draft::of(&machine);
    assert!(!draft.changed(&machine));
    assert_eq!(draft.settings(), Some(settings_of(&machine)));
}

#[test]
fn a_draft_with_a_number_missing_asks_for_nothing_and_counts_as_changed() {
    let machine = machine();
    let mut draft = Draft::of(&machine);
    draft.processors = None;
    assert_eq!(draft.settings(), None);
    assert!(draft.changed(&machine));
    draft.processors = Some(0.0);
    assert_eq!(draft.settings(), None);
}

#[test]
fn shared_folders_are_edited_as_rows_and_asked_for_once_each_has_a_path() {
    let machine = machine();
    let mut draft = Draft::of(&machine);
    draft.shares.push(ShareRow::default());
    assert!(draft.changed(&machine));
    assert!(draft.shares_problem().unwrap().contains("a path"));
    assert_eq!(draft.problem(), draft.shares_problem());
    draft.shares[0].folder = r#""D:\files""#.to_owned();
    draft.shares.push(ShareRow { folder: r"E:\more".to_owned(), read_only: true });
    assert_eq!(draft.problem(), None);
    let shares = draft.settings().unwrap().shares;
    assert_eq!(
        shares,
        [
            Share { folder: PathBuf::from(r"D:\files"), read_only: false },
            Share { folder: PathBuf::from(r"E:\more"), read_only: true },
        ]
    );
    draft.shares[1].folder = r"d:\FILES\".to_owned();
    assert!(draft.shares_problem().unwrap().contains("twice"));
    draft.shares.clear();
    assert!(!draft.changed(&machine));
}

#[test]
fn forwards_are_edited_as_rows_and_asked_for_once_each_holds_two_ports() {
    let machine = machine();
    let mut draft = Draft::of(&machine);
    draft.forwards.push(ForwardRow::NEW);
    assert!(draft.changed(&machine));
    assert_eq!(draft.settings(), None, "a row with no ports isn't a forward yet");
    assert!(draft.forwards_problem().unwrap().contains("both ports"));
    draft.forwards[0].host = Some(8080.0);
    draft.forwards[0].guest = Some(80.0);
    assert_eq!(draft.forwards_problem(), None);
    assert_eq!(draft.settings().unwrap().forwards, [Forward { host_port: 8080, guest_port: 80 }]);
    // A port that isn't one is a row that isn't finished.
    draft.forwards[0].guest = Some(70000.0);
    assert_eq!(draft.settings(), None);
    draft.forwards[0].guest = Some(80.0);
    draft.forwards.push(ForwardRow { host: Some(8080.0), guest: Some(81.0) });
    assert!(draft.forwards_problem().unwrap().contains("twice"));
    draft.forwards.pop();
    // Back to what the machine has, it's unchanged again.
    draft.forwards.clear();
    assert!(!draft.changed(&machine));
}

#[test]
fn a_machine_bridged_is_a_change_from_shared_and_asks_for_the_adapter_by_name() {
    let machine = machine();
    let mut draft = Draft::of(&machine);
    draft.network_mode = NetworkMode::Bridged { adapter: "Ethernet".to_owned() };
    assert!(draft.changed(&machine));
    assert_eq!(
        draft.settings().unwrap().network_mode,
        NetworkMode::Bridged { adapter: "Ethernet".to_owned() }
    );
}

#[test]
fn an_ubuntu_guest_is_reached_by_its_port_and_by_its_address_when_it_has_one() {
    let mut machine = Machine { system: System::Linux, ..machine() };
    assert!(ssh_lines(&machine, "me").is_empty());
    machine.ssh_port = Some(2203);
    assert_eq!(ssh_lines(&machine, "me"), [("SSH", "ssh -p 2203 me@127.0.0.1".to_owned())]);
    // What the guest says of itself isn't shown until the service has looked.
    machine.address = Some("172.24.80.12".to_owned());
    assert_eq!(ssh_lines(&machine, "me").len(), 1);
    machine.checked_address = machine.address.clone();
    let lines = ssh_lines(&machine, "me");
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[1].1, "ssh me@172.24.80.12");
}

#[test]
fn nested_virtualization_starts_off_and_turning_it_on_is_a_change() {
    let machine = machine();
    let mut draft = Draft::of(&machine);
    assert!(!draft.settings().unwrap().nested_virtualization);
    draft.nested_virtualization = true;
    assert!(draft.changed(&machine));
    assert!(draft.settings().unwrap().nested_virtualization);
}

#[test]
fn a_machine_has_no_camera_until_its_switch_is_on() {
    let machine = machine();
    let mut main = test_main(vec![machine.clone()]);
    assert!(!Draft::of(&machine).settings().unwrap().camera);
    main.handle_ui_action(guesthouse_ui::UiAction::HardwareToggleCamera);
    let draft = main.draft.as_ref().unwrap();
    assert!(draft.changed(&machine) && draft.settings().unwrap().camera);
}

#[test]
fn a_machine_is_put_on_the_native_backend_and_back_by_its_switch() {
    use guesthouse_ui::UiAction;

    let mut main = test_main(vec![machine()]);
    let shown = |main: &Main| {
        let hardware = view_model::build(main).machines[0].hardware.clone();
        (hardware.show_native, hardware.native, hardware.dirty)
    };
    assert_eq!(shown(&main), (false, false, false), "a service that runs none on it has no switch");
    // Where only this PC hasn't what it takes, the switch is there and says what that is.
    let refused = |main: &Main| view_model::build(main).machines[0].hardware.native_refused.clone();
    let why = Some("there is no OVMF_CODE.fd".to_owned());
    main.seen.as_mut().unwrap().native_vmm = NativeVmm { reason: why.clone(), ..NativeVmm::default() };
    assert_eq!((shown(&main), refused(&main)), ((true, false, false), why));
    main.seen.as_mut().unwrap().native_vmm = NativeVmm { available: true, ..NativeVmm::default() };
    assert_eq!((shown(&main), refused(&main)), ((true, false, false), None));

    main.handle_ui_action(UiAction::HardwareToggleNative);
    assert_eq!(shown(&main), (true, true, true));
    let asked = main.draft.as_ref().unwrap().settings().unwrap();
    // Its card goes with it, as the VMM has none for a machine yet.
    let was = forms::settings_of(&machine());
    assert_eq!(asked, MachineSettings { vmm_backend: VmmBackend::Native, card: Card::None, ..was });
    main.handle_ui_action(UiAction::SaveHardware);
    assert_eq!(main.machine().unwrap().vmm_backend, VmmBackend::Native);

    // A PC that can't run it any more still lets it be taken off.
    main.seen.as_mut().unwrap().native_vmm.available = false;
    assert_eq!(shown(&main), (true, true, false));
    main.handle_ui_action(UiAction::HardwareToggleNative);
    assert_eq!(shown(&main), (true, false, true));
    main.handle_ui_action(UiAction::SaveHardware);
    assert_eq!(shown(&main), (false, false, false));
}

#[test]
fn turning_dlss_off_is_a_change() {
    let machine = machine();
    let mut draft = Draft::of(&machine);
    draft.nvapi_wrapper = false;
    assert!(draft.changed(&machine));
    assert!(!draft.settings().unwrap().nvapi_wrapper);
}

#[test]
fn dlss_is_offered_for_a_windows_guest_with_an_nvidia_card_only() {
    let cards = cards();
    let named = |name: &str| Card::Named(name.to_owned());
    assert!(offers_dlss(System::Windows, &Card::Default, &cards));
    assert!(offers_dlss(System::Windows, &named("NVIDIA GeForce RTX 5090"), &cards));
    assert!(!offers_dlss(System::Windows, &named("AMD Radeon RX 7900 XTX"), &cards));
    assert!(!offers_dlss(System::Windows, &Card::None, &cards));
    assert!(!offers_dlss(System::Linux, &Card::Default, &cards));
    // With no card the default, the default is no one's.
    assert!(!offers_dlss(System::Windows, &Card::Default, &cards[1..]));
}

#[test]
fn a_user_either_system_takes_is_sent_and_one_neither_takes_isnt() {
    let form = |user: &str| Form {
        choice: Some(Choice::Windows),
        name: "win".into(),
        image: "win.iso".into(),
        user: user.into(),
        ..Form::default()
    };
    assert_eq!(form("").machine().unwrap().user, "", "empty is the default");
    assert_eq!(form(" Ann B.Lee ").machine().unwrap().user, "Ann B.Lee");
    assert_eq!(form("_build").machine().unwrap().user, "_build");
    assert!(form("a@b").machine().is_none());
}

#[test]
fn a_location_is_asked_for_only_when_one_is_typed() {
    let mut form = Form {
        choice: Some(Choice::Windows),
        name: "win".into(),
        image: "win.iso".into(),
        ..Form::default()
    };
    assert_eq!(form.machine().unwrap().folder, None, "empty is the service's own folder");
    form.location = "  \"D:\\vms\"  ".into();
    assert_eq!(form.machine().unwrap().folder, Some(PathBuf::from("D:\\vms")));
    form.location = "   ".into();
    assert_eq!(form.machine().unwrap().folder, None);
}

#[test]
fn a_machine_from_a_drive_needs_a_name_and_partitions_of_one_drive() {
    let mut form = Form { choice: Some(Choice::Drive), name: "arch".into(), ..Form::default() };
    assert!(form.machine().is_none());
    form.choose_partition(1, 2, true);
    form.choose_partition(1, 1, true);
    let machine = form.machine().unwrap();
    assert_eq!(machine.drive, Some(guesthouse_control::DriveSource::numbered(1, &[1, 2])));
    assert_eq!(
        machine.card,
        Some(form.given_card()),
        "the card chosen, used if the system has the guest drivers"
    );
    // A partition of another drive starts the choice again.
    form.choose_partition(2, 3, true);
    assert_eq!((form.drive, form.partitions.clone()), (Some(2), vec![3]));
    form.choose_partition(2, 3, false);
    assert!(form.machine().is_none());
}

#[test]
fn a_distribution_is_asked_for_by_name_with_no_image_and_its_desktop() {
    use guesthouse_control::{Desktop, Distro};
    for distro in Distro::ALL {
        let mut form = Form::default();
        form.choose(Choice::Distro(distro), &[] as &[&str]);
        form.choose_desktop(3);
        form.image = r"D:\left\over.iso".into();
        form.edition = 2;
        let machine = form.machine().expect("a distribution needs nothing more");
        assert_eq!(machine.distro, Some(distro));
        assert_eq!(machine.image, PathBuf::new(), "the service downloads it, whatever the box held");
        assert_eq!(machine.desktop, Some(Desktop::Sway));
        assert_eq!(machine.edition, "", "only Windows has editions");
        assert!(!machine.tpm, "only a Windows guest is given one");
        assert_eq!(machine.drive, None);
    }
}

#[test]
fn another_linux_iso_and_windows_send_their_image_and_no_distribution() {
    use guesthouse_control::Desktop;
    let mut form = Form::default();
    form.choose(Choice::LinuxIso, &[] as &[&str]);
    form.choose_desktop(1);
    assert!(form.machine().is_none(), "an ISO is needed");
    form.image = r#""D:\iso\Fedora-Server-dvd-x86_64-45-1.4.iso""#.into();
    let machine = form.machine().unwrap();
    assert_eq!(machine.image, PathBuf::from(r"D:\iso\Fedora-Server-dvd-x86_64-45-1.4.iso"));
    assert_eq!((machine.distro, machine.desktop), (None, Some(Desktop::Gnome)));

    form.choose(Choice::Windows, &[] as &[&str]);
    form.edition = 1;
    let machine = form.machine().unwrap();
    assert_eq!(machine.distro, None);
    assert_eq!(machine.desktop, None, "Windows has its own, whatever desktop was chosen before");
    assert_eq!(machine.edition, "Windows 11 Pro");
    assert!(machine.tpm);
}

#[test]
fn nothing_is_asked_for_before_a_choice() {
    let form = Form { name: "x".into(), image: "win.iso".into(), ..Form::default() };
    assert!(form.machine().is_none());
    assert_eq!(form.missing(&[] as &[&str]), ["Choose what to make."]);
}

#[test]
fn a_choice_names_the_machine_one_no_other_has_until_a_name_is_typed() {
    use guesthouse_control::Distro;
    let taken = ["debian", "Debian-2", "win11"];
    let mut form = Form::default();
    form.choose(Choice::Distro(Distro::Debian), &taken);
    assert_eq!(form.name, "debian-3");
    form.choose(Choice::Distro(Distro::Arch), &taken);
    assert_eq!(form.name, "arch", "a name the person didn't type follows the choice");
    form.choose(Choice::Windows, &taken);
    assert_eq!(form.name, "win11-2");
    form.type_name("studio".into());
    form.choose(Choice::Distro(Distro::Fedora), &taken);
    assert_eq!(form.name, "studio", "a typed name stays");
    // The box saying back the name it was given is no typing.
    let mut quiet = Form::default();
    quiet.choose(Choice::Drive, &taken);
    quiet.type_name("drive".into());
    assert!(!quiet.named);
    form.type_name("  ".into());
    form.choose(Choice::Distro(Distro::Ubuntu), &taken);
    assert_eq!(form.name, "ubuntu", "an emptied name is the choice's again");
}

#[test]
fn a_server_starts_smaller_than_a_desktop_until_the_sizes_are_changed() {
    use guesthouse_control::Distro;
    let mut form = Form::default();
    form.choose(Choice::Distro(Distro::Debian), &[] as &[&str]);
    assert_eq!((form.memory_mb, form.processors, form.size_gb), (Some(4096.0), Some(4.0), Some(64.0)));
    form.choose_desktop(2);
    assert_eq!((form.memory_mb, form.size_gb), (Some(8192.0), Some(128.0)));
    form.choose(Choice::Windows, &[] as &[&str]);
    assert_eq!(form.memory_mb, Some(8192.0));
    // The box saying back its value is no change; a new value is.
    form.type_size(|form| &mut form.memory_mb, Some(8192.0));
    assert!(!form.sized);
    form.type_size(|form| &mut form.memory_mb, Some(16384.0));
    form.choose_desktop(0);
    form.choose(Choice::Distro(Distro::Arch), &[] as &[&str]);
    assert_eq!(form.memory_mb, Some(16384.0), "sizes the person changed stay");
    // A desktop past the list's end changes nothing.
    form.choose_desktop(DESKTOPS.len());
    assert_eq!(form.desktop, 0);
}

#[test]
fn what_is_missing_is_said_in_the_order_the_form_asks() {
    let taken = ["win11"];
    let mut form = Form::default();
    form.choose(Choice::Windows, &[] as &[&str]);
    assert_eq!(form.missing(&taken), ["A name no other machine has.", "A Windows image."]);
    form.type_name("bad name".into());
    form.user = "a@b".into();
    form.memory_mb = None;
    assert_eq!(
        form.missing(&taken),
        [
            "A name of letters, digits, - and _ only, up to 40.",
            "A Windows image.",
            "A user name the guest takes.",
            "Its memory and processors.",
        ]
    );
    form.type_name("studio".into());
    form.user.clear();
    form.memory_mb = Some(8192.0);
    form.image = "win.iso".into();
    assert!(form.missing(&taken).is_empty());
    assert!(form.machine().is_some());
    form.choose(Choice::Drive, &taken);
    assert_eq!(form.missing(&taken), ["Its partitions, all on one drive."]);
}

#[test]
fn the_summary_says_what_is_downloaded_checked_and_installed() {
    use guesthouse_control::Distro;
    assert_eq!(plan(&Form::default()), ["Choose what to make, and this says what happens."]);
    let mut form = Form::default();
    form.choose(Choice::Distro(Distro::Debian), &[] as &[&str]);
    form.choose_desktop(3);
    let steps = plan(&form);
    assert_eq!(steps[0], "Downloads Debian 13's installer, about 0.8 GB, from cdimage.debian.org.");
    assert!(steps[1].contains("Debian's signed list"), "{}", steps[1]);
    assert!(steps[2].contains("on a 128 GB disk") && steps[2].contains("with no questions"), "{}", steps[2]);
    assert!(steps[3].starts_with("Then Sway from Debian's packages"), "{}", steps[3]);
    assert!(steps.last().unwrap().starts_with("About"));
    form.choose(Choice::Distro(Distro::Arch), &[] as &[&str]);
    form.choose_desktop(0);
    let steps = plan(&form);
    assert!(steps[1].contains("Arch's signature"), "{}", steps[1]);
    assert!(steps.iter().any(|step| step.contains("a server, reached by SSH")));
    form.choose(Choice::Windows, &[] as &[&str]);
    assert!(plan(&form)[0].contains("Windows 11 Pro, or the image's first edition"));
    assert!(!plan(&form).iter().any(|step| step.contains("Mesa")));
}

#[test]
fn a_download_is_read_from_its_note_and_anything_else_is_none() {
    use super::plan::download_of;
    let download = download_of("Downloading Debian 13.8.0: 312 of 794 MB").unwrap();
    assert_eq!(download.what, "Debian 13.8.0");
    assert!((download.done - 312.0 / 794.0).abs() < 1e-9);
    assert!(download_of("Downloading Fedora 45: 1,024 of 2,712 MB (37%)").is_some());
    assert!((download_of("Downloading Arch Linux: 1.5 of 1.4 GB.").unwrap().done - 1.0).abs() < 1e-9);
    for not in [
        "Downloaded Debian 13.8.0: 794 of 794 MB",
        "Downloading Debian 13.8.0",
        "Downloading Debian: 312 of 0 MB",
        "Downloading Debian: x of 794 MB",
        "Downloading Debian: 312 from 794 MB",
        "Downloading Debian: 312 of 794 parsecs",
        "Downloading Debian: -3 of 794 MB",
        "Downloading Debian: NaN of 794 MB",
    ] {
        assert_eq!(download_of(not), None, "{not}");
    }
}

#[test]
fn a_download_shows_only_while_it_is_the_newest_note() {
    let mut lines = new_log();
    lines.push(Line { kind: Kind::Note, text: "Downloading Debian 13.8.0: 312 of 794 MB".into() });
    assert!(downloading(&lines).is_some());
    lines.push(Line { kind: Kind::Note, text: "Checking it against Debian's signed list.".into() });
    assert!(downloading(&lines).is_none());
    lines.push(Line { kind: Kind::Guest, text: "Downloading Debian: 1 of 2 MB".into() });
    assert!(downloading(&lines).is_none(), "the guest's words aren't the service's");
}

fn test_main(machines: Vec<Machine>) -> Main {
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc;

    let (tx, _rx) = mpsc::channel();
    let (job_tx, _job_rx) = mpsc::channel();
    let mut main = Main {
        seen: Err(String::new()),
        page: Page::Welcome,
        back_to: Page::Welcome,
        settings_back: Page::Welcome,
        all_machines: false,
        section: Section::Overview,
        layout: Layout::of(DEFAULT_WIDTH),
        more_menu_open: false,
        selected: None,
        log: new_log(),
        watch: None,
        watch_id: 0,
        rewatch: false,
        account: None,
        news: None,
        held_news: None,
        news_id: 0,
        deleting: None,
        force_ask: None,
        stops_sent: Vec::new(),
        drive_ask: None,
        drive_confirm: None,
        updates: Updates::new(false, guesthouse_control::WINDOWS_VERSION),
        updater: Arc::new(crate::system::Network::new(None)),
        look_stop: Arc::new(AtomicBool::new(false)),
        download_stop: None,
        install_ask: false,
        closing: false,
        preferences: Preferences::default(),
        opens_at_sign_in: false,
        installed: false,
        snapshot_ask: None,
        snapshot_label: String::new(),
        form: Form::default(),
        report: ReportPage::default(),
        draft: None,
        pending_fwd_host: String::new(),
        pending_fwd_guest: String::new(),
        bridge_ask: false,
        feature_ask: None,
        feature_asking: None,
        assigning: None,
        watch_waits_for_owner: false,
        restart_ask: false,
        palette: None,
        making: None,
        pending_open: None,
        console: None,
        console_id: 0,
        jobs: job_tx,
        window: Window(tx),
        hwnd: Arc::new(AtomicIsize::new(0)),
        theme: ThemeFlavor::default(),
        accent: AccentColor::default(),
        backdrop: BackdropMode::default(),
        custom_theme: CustomThemeColors::default(),
        live: false,
        viewing: None,
        looking: None,
        looking_id: 0,
        previews: preview_cache::PreviewCache::default(),
    };
    let status = crate::bridge::Status {
        version: guesthouse_control::WINDOWS_VERSION.to_owned(),
        machines,
        cards: Vec::new(),
        bridging: Bridging::default(),
        native_vmm: NativeVmm::default(),
    };
    main.take_status(Ok(status));
    main
}

#[test]
fn running_machines_sort_to_the_top_stably() {
    let list = vec![
        Machine { name: "off-a".into(), state: State::Off, ..machine() },
        Machine { name: "start-a".into(), state: State::Starting, ..machine() },
        Machine { name: "run-a".into(), state: State::Running, ..machine() },
        Machine { name: "fail-a".into(), state: State::Failed, ..machine() },
        Machine { name: "run-b".into(), state: State::Running, ..machine() },
        Machine { name: "stop-a".into(), state: State::Stopping, ..machine() },
    ];
    let main = test_main(list);
    let model = view_model::build(&main);
    let names: Vec<&str> = model.machines.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(names, ["run-a", "run-b", "start-a", "stop-a", "off-a", "fail-a"]);
    assert_eq!(main.selected.as_deref(), Some("run-a"));
    assert_eq!(model.selected_machine.as_deref(), Some("run-a"));
}

#[test]
fn sharing_tab_stays_selected_for_stopped_linux_and_windows_machines() {
    use guesthouse_ui::{TabId, UiAction};

    let list = vec![
        Machine { name: "ubuntu".into(), system: System::Linux, state: State::Off, ..machine() },
        Machine { name: "win11".into(), system: System::Windows, state: State::Off, ..machine() },
    ];
    let mut main = test_main(list);
    assert_eq!(main.selected.as_deref(), Some("ubuntu"));

    main.handle_ui_action(UiAction::SelectTab(TabId::Sharing));
    assert_eq!(main.section, Section::RemoteView);
    let vm_linux = view_model::build(&main);
    assert_eq!(vm_linux.active_tab, TabId::Sharing);
    assert!(!vm_linux.machines[0].sharing.rv_toggle_enabled);
    assert_eq!(vm_linux.machines[0].sharing.rv_status, "Windows machines only");
    assert!(vm_linux.machines[0].sharing.mcp_can_toggle);

    main.handle_ui_action(UiAction::SelectMachine("win11".into()));
    assert_eq!(main.section, Section::RemoteView);
    main.handle_ui_action(UiAction::SelectTab(TabId::Sharing));
    assert_eq!(main.section, Section::RemoteView);
    let vm_win = view_model::build(&main);
    assert_eq!(vm_win.active_tab, TabId::Sharing);
    assert!(vm_win.machines[1].sharing.rv_toggle_enabled);
}

#[test]
fn hardware_network_storage_parity_actions_edit_and_undo_draft() {
    use guesthouse_control::Share;
    use guesthouse_ui::UiAction;

    let list = vec![Machine {
        name: "win11".into(),
        system: System::Windows,
        state: State::Off,
        shares: vec![Share { folder: PathBuf::from(r"D:\shared"), read_only: false }],
        ..machine()
    }];
    let mut main = test_main(list);
    if let Ok(status) = &mut main.seen {
        status.cards = cards();
    }

    main.handle_ui_action(UiAction::HardwareToggleDlss);
    main.handle_ui_action(UiAction::HardwareToggleTpm);
    main.handle_ui_action(UiAction::HardwareToggleNested);
    main.handle_ui_action(UiAction::ToggleNetworkEnabled);
    main.handle_ui_action(UiAction::ToggleShareReadOnly(0));
    main.handle_ui_action(UiAction::StorageDeltaDisk(16));

    let vm = view_model::build(&main);
    let m = &vm.machines[0];
    assert!(m.hardware.show_dlss);
    assert!(!m.hardware.dlss);
    assert!(m.hardware.show_tpm);
    assert!(!m.hardware.tpm);
    assert!(m.hardware.nested_virtualization);
    assert!(m.hardware.dirty);
    assert!(!m.network.enabled);
    assert!(m.storage.shares[0].read_only);
    assert_eq!(m.storage.disk_gb, 144);
    assert!(m.storage.can_grow);

    main.handle_ui_action(UiAction::UndoMachineSettings);
    let undone = view_model::build(&main);
    assert!(!undone.machines[0].hardware.dirty);
    assert!(undone.machines[0].network.enabled);
    assert!(!undone.machines[0].storage.shares[0].read_only);
    assert_eq!(undone.machines[0].storage.disk_gb, 128);
    assert!(!undone.machines[0].storage.can_grow);
}

#[test]
fn report_and_settings_parity_view_models() {
    use guesthouse_ui::{TextFieldId, UiAction};

    let list =
        vec![Machine { name: "win11".into(), system: System::Windows, state: State::Off, ..machine() }];
    let mut main = test_main(list);

    main.handle_ui_action(UiAction::OpenReport);
    main.handle_ui_action(UiAction::SelectReportMachine(1));
    main.handle_ui_action(UiAction::SelectReportKind(2));
    main.handle_ui_action(UiAction::TextChanged {
        field: TextFieldId::ReportContact,
        value: "owner@example.com".into(),
    });
    let rep_vm = view_model::build(&main);
    assert!(rep_vm.report.open);
    assert_eq!(rep_vm.report.machine_index, 1);
    assert_eq!(rep_vm.report.kind_index, 2);
    assert_eq!(rep_vm.report.contact, "owner@example.com");

    main.handle_ui_action(UiAction::ToggleAutoUpdate);
    let set_vm = view_model::build(&main);
    assert!(!set_vm.settings.look_by_itself);
    assert!(!set_vm.settings.mcp_config_json.is_empty());
}

#[test]
fn creation_success_closes_new_machine_modal_and_opens_machine() {
    let list =
        vec![Machine { name: "win11".into(), system: System::Windows, state: State::Off, ..machine() }];
    let mut main = test_main(list);
    main.page = Page::New;
    main.making = Some(Making { name: "win11".into(), lines: new_log(), ended: None, told: false });

    main.update(Message::Created(None));
    assert_eq!(main.page, Page::Machine);
    assert_eq!(main.selected.as_deref(), Some("win11"));
    assert!(main.making.is_none());

    // Failure keeps the modal open with the error shown.
    main.page = Page::New;
    main.making = Some(Making { name: "bad".into(), lines: new_log(), ended: None, told: false });
    main.update(Message::Created(Some("disk full".into())));
    assert_eq!(main.page, Page::New);
    assert_eq!(view_model::build(&main).new_machine.error.as_deref(), Some("disk full"));
}
