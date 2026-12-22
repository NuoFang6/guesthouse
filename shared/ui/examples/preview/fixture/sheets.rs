//! The sheets and Settings with something in them.

use guesthouse_ui::{NewMachineVm, NewSystemOption, PaletteEntryVm, PaletteVm, ReportVm, SettingsVm};

pub fn settings() -> SettingsVm {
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

pub fn report() -> ReportVm {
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

pub fn palette() -> PaletteVm {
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

pub fn new_machine(linux: bool) -> NewMachineVm {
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
