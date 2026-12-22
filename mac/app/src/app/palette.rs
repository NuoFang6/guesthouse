// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Command Palette items (`Cmd+K`) mirroring `shared/ui` `PaletteVm` entries.

use guesthouse_ui::{MachineStatus, MachineVm, PaletteEntryVm, PaletteVm};

/// Context passed into `build_palette` so each item reflects current app/machine state.
pub struct PaletteInput<'a> {
    pub query: &'a str,
    pub open: bool,
    pub selected: usize,
    pub machines: &'a [MachineVm],
    pub active_machine: Option<&'a MachineVm>,
}

/// Builds filtered command palette entries for `AppModel::palette`.
pub fn build_palette(input: PaletteInput<'_>) -> PaletteVm {
    if !input.open {
        return PaletteVm::default();
    }
    let mut entries = Vec::new();
    if let Some(m) = input.active_machine {
        let id = m.key();
        let name = &m.name;
        let power = match m.status {
            MachineStatus::Paused => Some(("continue", "Continue", "")),
            MachineStatus::Running => Some(("toggle", "Shut Down", "Cmd+Shift+Q")),
            _ if m.can_start => Some(("toggle", "Start", "Cmd+Return")),
            _ => None,
        };
        if let Some((key, act, shortcut)) = power {
            entries.push(entry(
                &format!("{key}:{id}"),
                "Active Machine",
                &format!("{act} {name}"),
                "",
                shortcut,
            ));
        }
        if m.can_screen {
            entries.push(entry(
                &format!("screen:{id}"),
                "Active Machine",
                &format!("Open Screen — {name}"),
                "Standalone Metal viewer",
                "Cmd+Shift+O",
            ));
        }
    }
    for (tab_id, label) in [
        ("Overview", "Overview"),
        ("Hardware", "Hardware"),
        ("Display", "Display"),
        ("Storage", "Storage"),
        ("Network", "Network"),
        ("Sharing", "Sharing"),
        ("Advanced", "Advanced"),
    ] {
        entries.push(entry(&format!("tab:{tab_id}"), "Tabs", label, "Switch tab", ""));
    }
    for m in input.machines {
        entries.push(entry(&format!("machine:{}", m.key()), "Machines", &m.name, &m.status.label(), ""));
    }
    for (id, title, sub, sc) in [
        ("cmd:new", "New Machine…", "Install Windows, Linux, or open disk", "Cmd+N"),
        ("cmd:settings", "Settings…", "Appearance, QEMU path, Updates", "Cmd+,"),
        ("cmd:report", "Send Bug Report…", "Create diagnostic report bundle", ""),
        ("cmd:shortcuts", "Keyboard Shortcuts", "View all shortcuts", "Cmd+?"),
        ("cmd:kosm-monitor", "Kosmodrom Monitor", "Show profiling tools in Finder", ""),
        ("cmd:log", "App Log", "Show agent & app events", ""),
        ("cmd:about", "About Guesthouse", "Build and version info", ""),
    ] {
        entries.push(entry(id, "Commands", title, sub, sc));
    }

    let q = input.query.trim().to_lowercase();
    if !q.is_empty() {
        entries.retain(|e| {
            e.title.to_lowercase().contains(&q)
                || e.subtitle.to_lowercase().contains(&q)
                || e.group.to_lowercase().contains(&q)
        });
    }
    let selected = if entries.is_empty() { 0 } else { input.selected.min(entries.len() - 1) };

    PaletteVm { open: true, query: input.query.to_string(), selected, entries }
}

fn entry(key: &str, group: &str, title: &str, subtitle: &str, shortcut: &str) -> PaletteEntryVm {
    PaletteEntryVm {
        key: key.to_string(),
        group: group.to_string(),
        title: title.to_string(),
        subtitle: subtitle.to_string(),
        shortcut: shortcut.to_string(),
        enabled: true,
    }
}
