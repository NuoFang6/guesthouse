//! The made-up model the preview shows. States, by `GUESTHOUSE_APP_PREVIEW`:
//!
//! - `running` (also the default): a running Windows machine's page, with a Linux one and a stopped one.
//! - `home`: the same machines with the stopped one selected. `linux`: the Linux machine's page.
//! - `installing`: a machine being set up. `empty`: no machines yet.
//! - `away`: the service not answering. `owner`: a machine that needs an owner.
//! - `new`: New Machine. `new-linux`: New Machine on a Linux system.
//! - `settings`: the app's settings. `report`: the problem report.
//! - `palette`: the command palette. `delete`: the question before a machine is deleted.
//! - `more`: the machine's menu. `toast`: a message at the bottom. `news`: a newer release's banner.
//! - `choose-folder`: the host asks for a folder; the desktop's chooser opens over the window.
//! - `linux-host`: the running machine as the Linux app would show it: its words, its tabs, no
//!   console, and what the areas have so far (the Display tab's Screen Size); opens on Display.

use guesthouse_ui::{
    AppModel, BackdropMode, ConsoleVm, CredentialsVm, DialogKind, DialogVm, GuestKind, HardwareDraftVm,
    HostText, MachineGlyph, MachineIcon, MachineStatus, MachineTint, MachineVm, NetworkDraftVm, NewMachineVm,
    NewSystemOption, PaletteEntryVm, PaletteVm, PathKind, PathRequest, PortForwardVm, RemoteDeviceVm,
    ReportVm, ServiceView, SettingsVm, SharedFolderVm, SharingVm, SnapshotVm, StorageVm, TabId, ThemeFlavor,
    ToastVm, areas::devices::IconPickerVm, areas::dialogs::PowerAsk, areas::display::ScreenSizeVm,
    model::PowerEntryVm,
};

const STATE: &str = "GUESTHOUSE_APP_PREVIEW";
const THEME: &str = "GUESTHOUSE_APP_THEME";
const SECTION: &str = "GUESTHOUSE_APP_SECTION";
const BACKDROP: &str = "GUESTHOUSE_APP_BACKDROP";

/// The model the variables name.
pub fn model_from_env() -> AppModel {
    let state = std::env::var(STATE).unwrap_or_else(|_| "running".to_owned());
    let mut model = AppModel {
        title_version: "0.17.0".to_owned(),
        sidebar_open: true,
        service: ServiceView::Ready,
        machines: vec![
            picked(windows("win11", MachineStatus::Running)),
            linux("ubuntu"),
            stopped("build-box"),
        ],
        selected_machine: Some("win11".to_owned()),
        settings: settings(),
        ..AppModel::default()
    };
    model.theme = match std::env::var(THEME).as_deref() {
        Ok("light") | Ok("latte") => ThemeFlavor::Light,
        Ok("dark") | Ok("espresso") | Ok("mocha") | Ok("macchiato") => ThemeFlavor::Dark,
        Ok("custom") => ThemeFlavor::Custom,
        _ => ThemeFlavor::System,
    };
    model.backdrop = match std::env::var(BACKDROP).as_deref() {
        Ok("frosted") => BackdropMode::FrostedGlass,
        Ok("subtle") => BackdropMode::Subtle,
        _ => BackdropMode::FrostedGlass,
    };
    model.active_tab = match std::env::var(SECTION).as_deref() {
        Ok("Overview") => TabId::Overview,
        Ok("Sharing") | Ok("Remote View") => TabId::Sharing,
        Ok("Hardware") => TabId::Hardware,
        Ok("Network") => TabId::Network,
        Ok("Storage") => TabId::Storage,
        Ok("Display") => TabId::Display,
        Ok("Devices") => TabId::Devices,
        Ok("Apps") => TabId::Apps,
        Ok("Advanced") => TabId::Advanced,
        _ if state == "linux-host" => TabId::Display,
        _ => TabId::Overview,
    };
    stage(&mut model, &state);
    model
}

fn stage(model: &mut AppModel, state: &str) {
    match state {
        "home" => model.selected_machine = Some("build-box".to_owned()),
        "linux" => model.selected_machine = Some("ubuntu".to_owned()),
        "installing" => {
            let mut m =
                windows("studio", MachineStatus::Installing { percent: Some(41), label: String::new() });
            m.install_step = Some("Windows setup: copying files (41%)".to_owned());
            m.install_detail = Some("Its first boot sets it up without the card.".to_owned());
            m.can_cancel_install = true;
            m.can_start = false;
            m.can_screen = true;
            model.machines.insert(0, m);
            model.selected_machine = Some("studio".to_owned());
        }
        "empty" => {
            model.machines.clear();
            model.selected_machine = None;
        }
        "away" => {
            model.service = ServiceView::ServiceAway {
                reason: "The Guesthouse service isn't answering.".to_owned(),
                retry_label: "Try again".to_owned(),
            };
        }
        "owner" => {
            model.service = ServiceView::NeedsOwner {
                note: "Machines need an owner on this computer before they can start.".to_owned(),
                action_label: "Set up".to_owned(),
                busy: false,
            };
        }
        "new" | "new-linux" => model.new_machine = new_machine(state == "new-linux"),
        "settings" => model.settings.open = true,
        "report" => model.report = report(),
        "palette" => model.palette = palette(),
        "delete" => {
            model.dialog = Some(DialogVm {
                title: "Delete build-box?".to_owned(),
                body: "Its disk and snapshots are removed. This can't be undone.".to_owned(),
                confirm_label: "Delete".to_owned(),
                cancel_label: "Cancel".to_owned(),
                destructive: true,
                confirm_enabled: true,
                kind: DialogKind::DeleteMachine("build-box".to_owned()),
            });
        }
        "more" => model.more_menu_open = true,
        "toast" => {
            model.toast =
                Some(ToastVm { message: "Snapshot \"before-update\" taken.".to_owned(), is_error: false })
        }
        "news" => model.news = Some("Guesthouse 0.17.1 is out.".to_owned()),
        "linux-host" => linux_host(model),
        "linux-settings" => {
            linux_host(model);
            model.settings.open = true;
        }
        "choose-folder" => {
            model.path_request = Some(PathRequest::new(
                1,
                PathKind::Open { folders: true, multiple: false, accept: Some("Share".to_owned()) },
            ))
        }
        _ => {}
    }
}

fn base(name: &str, system: &str, tag: &str, status: MachineStatus) -> MachineVm {
    let on = status.is_active();
    MachineVm {
        name: name.to_owned(),
        system_label: system.to_owned(),
        short_tag: tag.to_owned(),
        status,
        can_start: !on,
        can_stop: on,
        stop_label: "Stop".to_owned(),
        can_screen: on,
        can_delete: !on,
        // The Windows app's machines all have a console.
        console: Some(ConsoleVm::default()),
        graphics_summary: "RTX 5090".to_owned(),
        graphics_detail: "Shared · 8 GB".to_owned(),
        compute_summary: "16 GB".to_owned(),
        compute_detail: "8 processors".to_owned(),
        network_summary: "Shared".to_owned(),
        network_detail: "10.0.2.15".to_owned(),
        access_summary: if on { "Ready".to_owned() } else { "Off".to_owned() },
        access_detail: "Screen and Remote Desktop".to_owned(),
        activity_lines: vec![
            "[qemu] qmp: RESUME guest_state=running acpi_pm=ready".to_owned(),
            "[daemon] gpu-pv attached RTX 5090 (0 faults, zero-copy)".to_owned(),
            "[daemon] swapchain 2560x1440 @ 144 Hz active".to_owned(),
        ],
        power_menu: if on {
            vec![
                PowerEntryVm { label: "Shut Down".into(), ask: PowerAsk::ShutDown, enabled: true },
                PowerEntryVm { label: "Restart".into(), ask: PowerAsk::Restart, enabled: true },
                PowerEntryVm { label: "Force Restart".into(), ask: PowerAsk::ForceRestart, enabled: true },
                PowerEntryVm { label: "Force Off".into(), ask: PowerAsk::ForceOff, enabled: true },
            ]
        } else {
            Vec::new()
        },
        hardware: hardware(),
        network: network(),
        storage: storage(),
        sharing: sharing(),
        ..MachineVm::default()
    }
}

fn windows(name: &str, status: MachineStatus) -> MachineVm {
    let mut m = base(name, "Windows 11 Pro", "W11", status);
    m.is_windows = true;
    m.can_rdp = m.status.is_active();
    m.rdp_note = "Remote Desktop to the machine's own session.".to_owned();
    m.credentials = Some(CredentialsVm { user: "guest".to_owned(), password: "correct-horse".to_owned() });
    m
}

fn linux(name: &str) -> MachineVm {
    let mut m = base(name, "Ubuntu 26.04", "UB", MachineStatus::Running);
    m.icon = MachineIcon::default_for(GuestKind::Linux);
    m.ssh_lines = vec![("SSH".to_owned(), "ssh -p 2222 guest@localhost".to_owned())];
    m
}

/// A machine whose icon was picked in its Icon card, rather than its kind's own.
fn picked(mut m: MachineVm) -> MachineVm {
    m.icon = MachineIcon { glyph: MachineGlyph::Gamepad, tint: MachineTint::Mauve };
    m.areas.devices.icon = Some(IconPickerVm {
        current: m.icon,
        default: MachineIcon::default_for(GuestKind::Windows),
        reset_label: "Reset to the Windows Icon".to_owned(),
    });
    m
}

fn stopped(name: &str) -> MachineVm {
    windows(name, MachineStatus::Off)
}

fn hardware() -> HardwareDraftVm {
    HardwareDraftVm {
        memory_gb: 16,
        memory_min_gb: 4,
        memory_max_gb: 48,
        cpus: 8,
        cpus_min: 2,
        cpus_max: 24,
        gpu_mode: "Shared".to_owned(),
        gpu_modes: vec!["Shared".to_owned(), "None".to_owned()],
        gpu_name: "NVIDIA GeForce RTX 5090".to_owned(),
        show_dlss: true,
        dlss: true,
        show_tpm: true,
        tpm: true,
        can_edit: true,
        apply_hint: Some("Changes apply at the next start.".to_owned()),
        ..HardwareDraftVm::default()
    }
}

fn network() -> NetworkDraftVm {
    NetworkDraftVm {
        enabled: true,
        selected_mode: "shared".to_owned(),
        modes: vec![("shared".to_owned(), "Shared".to_owned()), ("bridged".to_owned(), "Bridged".to_owned())],
        forwards: vec![PortForwardVm {
            id: "tcp-8080".to_owned(),
            protocol: "TCP".to_owned(),
            host_port: "8080".to_owned(),
            guest_port: "80".to_owned(),
        }],
        new_protocol: "TCP".to_owned(),
        can_edit: true,
        ..NetworkDraftVm::default()
    }
}

fn storage() -> StorageVm {
    StorageVm {
        can_edit: true,
        shares: vec![SharedFolderVm {
            index: 0,
            name: "Projects".to_owned(),
            host_path: "/home/me/Projects".to_owned(),
            read_only: false,
        }],
        snapshots: vec![SnapshotVm {
            name: "before-update".to_owned(),
            created_label: "Today 12:40".to_owned(),
            size_label: "2.1 GB".to_owned(),
        }],
        can_snapshot: true,
        can_rollback: true,
        disk_gb: 128,
        disk_current_gb: Some(128),
        disk_current_label: "128 GB, 41 GB used".to_owned(),
        can_grow: true,
        disk_folder: "/var/lib/guesthouse-vms/win11".to_owned(),
        can_move: true,
        ..StorageVm::default()
    }
}

fn sharing() -> SharingVm {
    SharingVm {
        rv_enabled: true,
        rv_toggle_enabled: true,
        rv_status: "On, one device paired".to_owned(),
        rv_can_unpair: true,
        rv_address: Some("192.168.1.20:7443".to_owned()),
        rv_can_open_pairing: true,
        rv_devices: vec![RemoteDeviceVm {
            fingerprint: "ab:cd:ef".to_owned(),
            name: "iPad".to_owned(),
            line: "Last seen today".to_owned(),
            permissions: vec![
                ("keys".to_owned(), "Keyboard and mouse".to_owned(), true),
                ("audio".to_owned(), "Sound".to_owned(), false),
            ],
        }],
        mcp_can_toggle: true,
        mcp_status: "Off".to_owned(),
        mcp_clients: vec![("Claude Desktop".to_owned(), false)],
        ..SharingVm::default()
    }
}

fn settings() -> SettingsVm {
    SettingsVm {
        installed: true,
        autostart: true,
        look_by_itself: true,
        when_out: "ask".to_owned(),
        when_out_options: vec![
            ("ask".to_owned(), "Ask".to_owned()),
            ("install".to_owned(), "Install it".to_owned()),
        ],
        update_status: "Guesthouse is up to date.".to_owned(),
        update_action: Some("Look now".to_owned()),
        mcp_config_json: "{ \"mcpServers\": { \"guesthouse\": { \"command\": \"guesthouse-mcp\" } } }"
            .to_owned(),
        app_version: "0.17.0".to_owned(),
        ..SettingsVm::default()
    }
}

fn report() -> ReportVm {
    ReportVm {
        open: true,
        machines: vec!["win11".to_owned(), "ubuntu".to_owned()],
        kinds: vec!["Graphics".to_owned(), "Start".to_owned(), "Other".to_owned()],
        stage_label: "being written".to_owned(),
        note: "The screen went black after a resize.".to_owned(),
        logs_preview: "daemon.out: 412 lines\nguest: 88 lines".to_owned(),
        ..ReportVm::default()
    }
}

fn palette() -> PaletteVm {
    let entry = |key: &str, group: &str, title: &str, shortcut: &str| PaletteEntryVm {
        key: key.to_owned(),
        group: group.to_owned(),
        title: title.to_owned(),
        subtitle: String::new(),
        shortcut: shortcut.to_owned(),
        enabled: true,
    };
    PaletteVm {
        open: true,
        query: String::new(),
        selected: 0,
        entries: vec![
            entry("screen:win11", "win11", "Open Screen", "Ctrl+O"),
            entry("stop:win11", "win11", "Stop", ""),
            entry("new", "Guesthouse", "New Machine", "Ctrl+N"),
            entry("settings", "Guesthouse", "Settings", "Ctrl+,"),
        ],
    }
}

fn new_machine(linux: bool) -> NewMachineVm {
    let option = |id: &str, label: &str, hint: &str| NewSystemOption {
        id: id.to_owned(),
        label: label.to_owned(),
        needs_installer: false,
        hint: hint.to_owned(),
    };
    NewMachineVm {
        open: true,
        name: if linux { "dev-box" } else { "studio" }.to_owned(),
        system_index: usize::from(linux),
        systems: vec![
            option("windows", "Windows 11", "Downloaded from Microsoft"),
            option("ubuntu", "Ubuntu 26.04", "Downloaded and set up by Guesthouse"),
            option("iso", "From an ISO", "Any installer you have"),
        ],
        is_windows: !linux,
        is_linux: linux,
        editions: vec!["Pro".to_owned(), "Home".to_owned()],
        desktops: vec!["GNOME".to_owned(), "KDE Plasma".to_owned()],
        user: "me".to_owned(),
        location: "/var/lib/guesthouse-vms".to_owned(),
        memory_gb: 16,
        cpus: 8,
        disk_gb: 128,
        cards: vec!["NVIDIA GeForce RTX 5090".to_owned(), "None".to_owned()],
        tpm: !linux,
        network: true,
        plan_lines: vec!["Downloads the installer (6.1 GB).".to_owned(), "Sets up the driver.".to_owned()],
        ..NewMachineVm::default()
    }
}

/// The Linux app's words and tabs, no console, and the areas' rows filled in.
fn linux_host(model: &mut AppModel) {
    model.host = HostText::linux();
    model.tabs = Some(vec![
        TabId::Overview,
        TabId::Display,
        TabId::Storage,
        TabId::Network,
        TabId::Devices,
        TabId::Apps,
        TabId::Advanced,
    ]);
    for m in &mut model.machines {
        m.console = None;
        m.areas.display.screen = Some(ScreenSizeVm {
            sizes: ["1920x1080", "2560x1440", "3840x2160"].map(String::from).to_vec(),
            chosen: 1,
            can_edit: !m.status.is_active(),
        });
    }
}
