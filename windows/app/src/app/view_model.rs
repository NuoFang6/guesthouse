//! Maps live backend [`Main`] state into pure [`guesthouse_ui::AppModel`] snapshots.

use guesthouse_control::{
    Card, DESKTOP_PORT, HyperV, Machine, NetworkMode, SnapshotInfo, State, Support, System, VmmBackend,
    desktop_forward,
};
use guesthouse_ui::{
    AppModel, ConsoleVm, CredentialsVm, GuestKind, HardwareDraftVm, MachineIcon, MachineStatus, MachineVm,
    NetworkDraftVm, OverviewBannerVm, PortForwardVm, RemoteDeviceVm, ServiceView, SharedFolderVm, SharingVm,
    SnapshotVm, StorageVm, ToastVm,
};

use super::app_modals_vm::{dialog_vm, palette_vm, report_vm, settings_vm, update_news};
use super::ui_actions::tab_for_section;
use super::{ConsoleState, Kind, Main, now_ms};
use crate::hyper_v::{Feature, restart_waits_words, waits_words};
use crate::palette;
use crate::remote_view::{PairingShown, pairing_left, proposed, waiting_left};

/// Sorts VM states so running machines appear first, transitioning next, and stopped/failed last.
pub(super) fn state_sort_rank(state: State) -> u8 {
    match state {
        State::Running => 0,
        State::Starting | State::Installing | State::Stopping | State::StoppingStalled | State::Paused => 1,
        State::Off | State::Failed => 2,
    }
}

/// Returns the highest-priority machine name using [`state_sort_rank`], breaking ties by list order.
pub(super) fn preferred_machine_name(machines: &[Machine]) -> Option<String> {
    machines
        .iter()
        .enumerate()
        .min_by_key(|(i, m)| (state_sort_rank(m.state), *i))
        .map(|(_, m)| m.name.clone())
}

/// Builds a complete immutable UI snapshot from `main`.
pub fn build(main: &Main) -> AppModel {
    let service = service_view(main);
    let mut sorted: Vec<&Machine> = main.machines().iter().collect();
    sorted.sort_by_key(|m| state_sort_rank(m.state));
    let machines: Vec<MachineVm> = sorted.iter().map(|m| machine_vm(main, m)).collect();

    let title_version = main
        .status()
        .map(|s| format!("v{}", s.version))
        .unwrap_or_else(|| format!("v{}", guesthouse_control::WINDOWS_VERSION));
    let (news, news_button, news_busy) = match update_news(main) {
        Some(news) => (Some(news.words), news.button.map(str::to_owned), news.busy),
        None => (None, None, false),
    };

    AppModel {
        title_version,
        machine_bar: main.preferences.machine_bar,
        active_tab: tab_for_section(main.section),
        selected_machine: main.selected.clone().or_else(|| machines.first().map(|m| m.name.clone())),
        service,
        machines,
        all_machines: main.all_machines,
        news,
        news_button,
        news_busy,
        more_menu_open: main.more_menu_open,
        theme: main.theme,
        accent: main.accent,
        backdrop: main.backdrop,
        custom_theme: main.custom_theme.clone(),
        toast: main.news.as_ref().map(|n| ToastVm { message: n.text.clone(), is_error: n.bad }),
        new_machine: super::new_machine_vm::build(main),
        palette: palette_vm(main),
        settings: settings_vm(main),
        report: report_vm(main),
        dialog: dialog_vm(main),
        should_close: main.closing,
        // The host's words (`HostText`'s default is this app's) and what other hosts add.
        ..AppModel::default()
    }
}

/// What stands in for a machine's page. All Machines has every machine, whether the selected one has
/// an owner or not, so nothing stands in for it.
fn service_view(main: &Main) -> ServiceView {
    match &main.seen {
        Ok(_) => {
            if let Some(m) = main.machine()
                && m.needs_owner
                && !main.all_machines
            {
                ServiceView::NeedsOwner {
                    note: format!(
                        "{} has no owner yet. Assign it to your Windows account to inspect or start it.",
                        m.name
                    ),
                    action_label: if main.assigning.as_deref() == Some(&m.name) {
                        "Assigning...".into()
                    } else {
                        "Make Mine".into()
                    },
                    busy: main.assigning.is_some(),
                }
            } else {
                ServiceView::Ready
            }
        }
        Err(reason) if reason.is_empty() => ServiceView::Connecting,
        Err(reason) => {
            ServiceView::ServiceAway { reason: reason.clone(), retry_label: "Retry Connection".into() }
        }
    }
}

fn machine_vm(main: &Main, m: &Machine) -> MachineVm {
    let is_selected = main.selected.as_deref() == Some(&m.name);
    let dl = if is_selected { super::downloading(&main.log) } else { None };
    let status = match m.state {
        State::Off => MachineStatus::Off,
        State::Starting => MachineStatus::Starting,
        State::Running => MachineStatus::Running,
        State::Paused => MachineStatus::Paused,
        State::Stopping | State::StoppingStalled => MachineStatus::Stopping,
        State::Installing => MachineStatus::Installing {
            percent: dl.as_ref().map(|d| (d.done * 100.0).round() as u8),
            label: dl.map(|d| d.what).unwrap_or_else(|| "Installing".into()),
        },
        State::Failed => MachineStatus::NeedsSetup { label: "Needs attention".into() },
    };

    let system_label = match m.system {
        System::Windows => "Windows".to_owned(),
        System::Linux => m
            .desktop
            .map(|d| format!("Linux · {}", super::desktop_name(d)))
            .unwrap_or_else(|| "Linux Server".to_owned()),
    };
    let short_tag = if m.system == System::Windows { "Win" } else { "Lnx" }.to_owned();

    let (gfx_sum, gfx_det) = match (&m.chosen_card, &m.card) {
        (Card::None, _) => ("Disabled".into(), "Display only".into()),
        (_, Some(card)) => (card.clone(), "GPU-PV · Shared".into()),
        (Card::Default, None) => ("Default GPU".into(), "Assigned at start".into()),
        (Card::Named(n), None) => (n.clone(), "Assigned at start".into()),
    };
    let forwards = match m.forwards.len() {
        1 => "1 port forward".to_owned(),
        many => format!("{many} port forwards"),
    };

    let activity_lines: Vec<String> = if is_selected {
        let all: Vec<String> = main.log.iter().map(|l| l.text.clone()).collect();
        all[all.len().saturating_sub(200)..].to_vec()
    } else {
        Vec::new()
    };
    let log_problem_count =
        if is_selected { main.log.iter().filter(|l| l.kind == Kind::Problem).count() } else { 0 };

    let addr = super::address(m);
    // Guesthouse's own VMM has a network of its own for each guest, so there only a forward leads to it.
    let forward = desktop_forward(&m.forwards).filter(|_| m.network);
    let no_way = m.vmm_backend == VmmBackend::Native && forward.is_none();
    let can_rdp = m.system == System::Windows && addr.is_some() && m.state == State::Running && !no_way;
    // Short, to leave it room beside the button. The service keeps the last run's address, so
    // one that's off can have an address too, and not be reached.
    let rdp_note = match addr.filter(|_| can_rdp) {
        Some(_) if m.vmm_backend == VmmBackend::Native => {
            format!("127.0.0.1:{}, needs Pro", forward.unwrap_or_default())
        }
        Some(ip) => format!("{ip}, needs Pro"),
        None if no_way && m.network => format!("Needs a forward to {DESKTOP_PORT}"),
        None => "Once it's on the network".to_owned(),
    };
    let account = main.account.as_ref().filter(|a| a.machine == m.name);
    let credentials = account.map(|a| CredentialsVm { user: a.user.clone(), password: a.password.clone() });
    let ssh_lines = if m.system == System::Linux {
        account
            .map(|a| super::ssh_lines(m, &a.user).into_iter().map(|(h, cmd)| (h.to_owned(), cmd)).collect())
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    let console_about = match m.system {
        System::Windows => "Built-in firmware/setup display for when Screen cannot connect.".to_owned(),
        System::Linux => "Built-in text console for firmware and boot troubleshooting.".to_owned(),
    };
    let console = match main.console.as_ref().filter(|c| c.machine == m.name) {
        Some(open) => {
            let (status_s, ended) = match &open.state {
                ConsoleState::Waiting => ("Waiting for display...".into(), false),
                ConsoleState::Connecting => ("Connecting...".into(), false),
                ConsoleState::Connected => ("Open in its own window.".into(), false),
                ConsoleState::Ended(why) => (why.clone(), true),
            };
            ConsoleVm { open: true, can_open: true, status: status_s, ended, about: console_about }
        }
        None => ConsoleVm {
            open: false,
            can_open: m.console_pipe.is_some()
                && matches!(
                    m.state,
                    State::Starting | State::Running | State::Stopping | State::StoppingStalled
                ),
            status: String::new(),
            ended: false,
            about: console_about,
        },
    };

    // A paused machine still shows the last there was. No new one is asked for.
    let has_preview = matches!(m.state, State::Running | State::Paused);
    let (preview_image, preview_age) = if has_preview { main.previews.cached(&m.name) } else { (None, None) };

    MachineVm {
        name: m.name.clone(),
        system_label,
        short_tag,
        icon: MachineIcon::default_for(if m.system == System::Windows {
            GuestKind::Windows
        } else {
            GuestKind::Linux
        }),
        is_windows: m.system == System::Windows,
        status,
        is_drive: m.drive.is_some(),
        can_start: palette::can_start(m),
        can_stop: palette::can_ask_to_stop(m) || palette::can_force_stop(m),
        stop_label: if palette::can_force_stop(m) { "Force Stop" } else { "Shut Down" }.into(),
        power_menu: super::pausing::power_menu(m),
        can_screen: palette::can_open_screen(m, addr.is_some()),
        no_screen: m.system == System::Linux && !palette::linux_has_screen(m),
        can_rdp,
        rdp_note,
        ssh_lines,
        credentials,
        // It's Hyper-V's. On Guesthouse's own VMM the screen shows the firmware and the setup too.
        console: (!palette::is_on_own_vmm(m)).then_some(console),
        graphics_summary: gfx_sum,
        graphics_detail: gfx_det,
        specs: crate::specs::of(m),
        // The service doesn't say how much memory this PC has or how much a machine holds, and the
        // app reads neither, so there is no card for it.
        memory: None,
        preview_image,
        preview_age,
        network_detail: format!("{} · {forwards}", m.address.as_deref().unwrap_or("No IP yet")),
        overview_banners: shut_down_note(m).into_iter().collect(),
        needs_restart_banner: m.problem.clone().or_else(|| {
            let line = match (main.hyper_v(), main.platform()) {
                (HyperV::RestartPending, _) => crate::hyper_v::RESTART_LINE,
                (_, HyperV::RestartPending) => crate::hyper_v::PLATFORM_RESTART_LINE,
                _ => return None,
            };
            Some(line.to_owned())
        }),
        install_step: if m.state == State::Installing { m.working.clone() } else { None },
        install_detail: None,
        // The service can't stop a making: it takes a Stop only once a machine boots, and until then
        // says it isn't running.
        can_cancel_install: false,
        can_delete: m.state == State::Off && !m.needs_owner,
        activity_lines,
        log_problem_count,
        can_watch_again: is_selected && main.rewatch,
        sharing: sharing_vm(main, m),
        hardware: hardware_vm(main, m),
        network: network_vm(main, m),
        storage: storage_vm(main, m),
        // What other hosts add (the areas): this app shows none of it.
        ..MachineVm::default()
    }
}

/// What Shut Down left to the person, over the Overview of a machine the service can't ask.
fn shut_down_note(m: &Machine) -> Option<OverviewBannerVm> {
    (palette::can_force_stop(m) && palette::shuts_down_from_inside(m)).then(|| OverviewBannerVm {
        id: "shut-down".into(),
        title: "Shut this system down from inside it".into(),
        detail: "Guesthouse can't ask it to. Use its own menu, or poweroff.".into(),
        ..OverviewBannerVm::default()
    })
}

fn sharing_vm(main: &Main, m: &Machine) -> SharingVm {
    let facts = crate::remote_view::Facts {
        running: m.state == State::Running,
        bridged: matches!(m.network_mode, NetworkMode::Bridged { .. }),
        switch: m.remote_view,
        port: m.remote_port,
    };
    let is_windows = m.system == System::Windows;
    let viewing = if is_windows { main.viewing.as_ref().filter(|v| v.machine == m.name) } else { None };
    let shown = viewing.map(|v| v.shown(&facts));
    let now = now_ms();

    let (rv_pairing_open, rv_can_open_pairing, rv_pairing_status, rv_pending_device) =
        match shown.as_ref().and_then(|s| s.pairing.as_ref()) {
            Some(PairingShown::Open { until_ms }) => (true, false, Some(pairing_left(*until_ms, now)), None),
            Some(PairingShown::Waiting { name, code, until_ms }) => {
                (true, false, Some(waiting_left(*until_ms, now)), Some((name.clone(), code.clone())))
            }
            Some(PairingShown::Closed { text, can_open }) => {
                (false, *can_open, (!text.is_empty()).then(|| text.clone()), None)
            }
            None => (false, is_windows && m.state == State::Running && m.remote_view, None, None),
        };

    let rv_devices: Vec<RemoteDeviceVm> = shown
        .as_ref()
        .map(|s| {
            s.devices
                .iter()
                .map(|d| RemoteDeviceVm {
                    fingerprint: d.fingerprint.clone(),
                    name: d.name.clone(),
                    line: d.line.clone(),
                    permissions: d
                        .permissions
                        .iter()
                        .map(|perm| (perm.what.to_owned(), perm.label.to_owned(), perm.on))
                        .collect(),
                })
                .collect()
        })
        .unwrap_or_default();

    let mcp_cfg = if m.allow_mcp {
        let exe = guesthouse_mcp_core::config::find_bundled_mcp(None).unwrap_or_else(|| {
            std::path::PathBuf::from(guesthouse_mcp_core::config::bundled_mcp_binary_name())
        });
        guesthouse_mcp_core::config::mcp_config_json(&exe)
    } else {
        String::new()
    };

    SharingVm {
        rv_enabled: is_windows && shown.as_ref().map_or(m.remote_view, |s| s.on),
        rv_toggle_enabled: is_windows && shown.as_ref().map_or(!m.needs_owner, |s| s.switch_enabled),
        rv_status: if !is_windows {
            "Windows machines only".into()
        } else if let Some(s) = &shown {
            s.headline.clone()
        } else if m.remote_view {
            "On".into()
        } else {
            "Off".into()
        },
        rv_pin_code: None,
        rv_pin_busy: false,
        rv_device_name: shown.as_ref().and_then(|s| s.devices.first()).map(|d| d.name.clone()),
        rv_can_unpair: shown.as_ref().is_some_and(|s| !s.devices.is_empty()),
        rv_address: shown.as_ref().and_then(|s| s.address.clone()),
        rv_fingerprint: shown.as_ref().and_then(|s| s.fingerprint.clone()),
        rv_viewer_note: shown.as_ref().and_then(|s| s.viewer.as_deref()).map(proposed::takes_screen),
        rv_held_note: shown.as_ref().filter(|s| s.held).map(|_| proposed::HELD.to_owned()),
        rv_pairing_open,
        rv_can_open_pairing,
        rv_pairing_status,
        rv_pending_device,
        rv_devices,
        rv_note: shown.as_ref().and_then(|s| {
            s.refused
                .clone()
                .or_else(|| s.note.clone())
                .or_else(|| s.bridged.then(|| proposed::BRIDGED.to_owned()))
        }),
        mcp_enabled: m.allow_mcp,
        mcp_can_toggle: !m.needs_owner,
        mcp_status: if m.allow_mcp { "Enabled".into() } else { "Off".into() },
        mcp_config_snippet: mcp_cfg,
        mcp_clients: Vec::new(),
    }
}

/// Beside the cards of a machine that Native Backend was just turned on for, if its card went to None by itself.
const NO_CARD_YET: &str = "Changed to None, as Guesthouse's own VMM can't give a machine a card yet. If you turn \
                           Native Backend off again later, choose Auto here too.";

fn hardware_vm(main: &Main, m: &Machine) -> HardwareDraftVm {
    let draft = main.draft.as_ref().filter(|d| d.machine == m.name);
    let can_edit = m.state == State::Off && !m.needs_owner;
    let mem_gb = draft
        .and_then(|d| d.memory_mb)
        .map(|mb| (mb / 1024.0).round() as u32)
        .unwrap_or((m.memory_mb / 1024) as u32);
    let cpus = draft.and_then(|d| d.processors).map(|c| c.round() as u32).unwrap_or(m.processors);
    let card = draft.map(|d| &d.card).unwrap_or(&m.chosen_card);
    let gpu_mode = match card {
        Card::Default => "Auto".to_owned(),
        Card::None => "None".to_owned(),
        Card::Named(n) => n.clone(),
    };
    let mut gpu_modes = vec!["Auto".to_owned()];
    for c in main.cards() {
        gpu_modes.push(c.name.clone());
    }
    gpu_modes.push("None".to_owned());
    let native = draft.map_or(m.vmm_backend, |d| d.vmm_backend) == VmmBackend::Native;
    let own_vmm = main.status().map(|status| &status.native_vmm);
    let can_be_native = own_vmm.is_some_and(|own| own.available);
    let native_refused = own_vmm.filter(|own| !own.available).and_then(|own| own.reason.clone());
    let is_on_it = m.vmm_backend == VmmBackend::Native;

    HardwareDraftVm {
        memory_gb: mem_gb,
        memory_min_gb: 2,
        memory_max_gb: 128,
        cpus,
        cpus_min: 1,
        cpus_max: 32,
        gpu_mode,
        gpu_modes,
        card_note: draft
            .is_some_and(|d| d.card_goes_with_vmm && d.card != m.chosen_card)
            .then(|| NO_CARD_YET.to_owned()),
        gpu_name: m.card.clone().unwrap_or_else(|| "Automatic host GPU".into()),
        show_dlss: super::offers_dlss(m.system, card, main.cards()),
        dlss: draft.map_or(m.nvapi_wrapper, |d| d.nvapi_wrapper),
        show_tpm: m.system == System::Windows,
        tpm: draft.map_or(m.tpm, |d| d.tpm),
        nested_virtualization: draft.map_or(m.nested_virtualization, |d| d.nested_virtualization),
        camera: draft.map_or(m.camera, |d| d.camera),
        // One that is on it can always be taken off it.
        show_native: can_be_native || native_refused.is_some() || native || is_on_it,
        native,
        // One whose switch was only just turned off is on it until that's saved, so it can be turned on again.
        can_change_native: can_edit && (native || is_on_it || native_refused.is_none()),
        native_refused,
        on_own_partitions: m.drive.is_some(),
        platform: crate::hyper_v::platform_shown(&main.platform(), main.turning_on()),
        dirty: draft.is_some_and(|d| d.changed(m)),
        saving: draft.is_some_and(|d| d.saving),
        can_edit,
        apply_hint: draft
            .and_then(|d| d.refused.clone())
            .or_else(|| (!can_edit).then(|| "Turn off the machine to edit hardware.".into())),
    }
}

fn network_vm(main: &Main, m: &Machine) -> NetworkDraftVm {
    let draft = main.draft.as_ref().filter(|d| d.machine == m.name);
    let mode = draft.map(|d| &d.network_mode).unwrap_or(&m.network_mode);
    let selected_mode = match mode {
        NetworkMode::Shared => "shared".to_owned(),
        NetworkMode::Bridged { adapter } => format!("bridged:{adapter}"),
    };
    let mut modes = vec![("shared".to_owned(), "Shared NAT".to_owned())];
    if let Some(bridging) = main.bridging() {
        for adapter in &bridging.adapters {
            modes.push((format!("bridged:{}", adapter.name), adapter.name.clone()));
        }
    }
    let forwards = if let Some(d) = draft {
        d.forwards
            .iter()
            .enumerate()
            .map(|(i, f)| PortForwardVm {
                id: i.to_string(),
                protocol: "tcp".into(),
                host_port: f.host.map(|v| (v.round() as u16).to_string()).unwrap_or_default(),
                guest_port: f.guest.map(|v| (v.round() as u16).to_string()).unwrap_or_default(),
            })
            .collect()
    } else {
        m.forwards
            .iter()
            .enumerate()
            .map(|(i, f)| PortForwardVm {
                id: i.to_string(),
                protocol: "tcp".into(),
                host_port: f.host_port.to_string(),
                guest_port: f.guest_port.to_string(),
            })
            .collect()
    };

    let waits = main.turning_on() == Some(Feature::HypervisorPlatform);
    let waits_words = match main.hyper_v() {
        HyperV::Off => Some(waits_words(Feature::HyperV, Feature::HypervisorPlatform)),
        HyperV::RestartPending => Some(restart_waits_words(Feature::HyperV, Feature::HypervisorPlatform)),
        _ => None,
    };
    let waits_note = waits_words.filter(|_| waits);

    NetworkDraftVm {
        enabled: draft.map_or(m.network, |d| d.network),
        selected_mode,
        modes,
        forwards,
        new_host_port: main.pending_fwd_host.clone(),
        new_guest_port: main.pending_fwd_guest.clone(),
        hyper_v_needed: matches!(main.hyper_v(), HyperV::Off),
        restart_pending: matches!(main.hyper_v(), HyperV::RestartPending),
        hyper_v_note: waits_note.or_else(|| main.bridging().and_then(|b| b.reason.clone())),
        hyper_v_busy: main.turning_on() == Some(Feature::HyperV),
        hyper_v_waits: waits,
        forwards_problem: draft
            .and_then(|d| (!d.forwards.is_empty()).then(|| d.forwards_problem()).flatten()),
        dirty: draft.is_some_and(|d| d.changed(m)),
        saving: draft.is_some_and(|d| d.saving),
        can_edit: m.state == State::Off && !m.needs_owner,
    }
}

/// What a snapshot is called in the window, which asks for it by this name: its label, and its ID too
/// where `all` has another of that label, as the service lets a label be used again.
pub(super) fn snapshot_name(all: &[SnapshotInfo], snapshot: &SnapshotInfo) -> String {
    if all.iter().filter(|other| other.label == snapshot.label).count() > 1 {
        format!("{} (ID {})", snapshot.label, snapshot.id)
    } else {
        snapshot.label.clone()
    }
}

fn storage_vm(main: &Main, m: &Machine) -> StorageVm {
    let draft = main.draft.as_ref().filter(|d| d.machine == m.name);
    let can_edit = m.state == State::Off && !m.needs_owner;
    let shares = if let Some(d) = draft {
        d.shares
            .iter()
            .enumerate()
            .map(|(i, s)| SharedFolderVm {
                index: i,
                name: format!("Share {}", i + 1),
                host_path: s.folder.clone(),
                read_only: s.read_only,
            })
            .collect()
    } else {
        m.shares
            .iter()
            .enumerate()
            .map(|(i, s)| SharedFolderVm {
                index: i,
                name: format!("Share {}", i + 1),
                host_path: s.folder.display().to_string(),
                read_only: s.read_only,
            })
            .collect()
    };
    // The service numbers them as they're taken, so the newest has the highest number.
    let mut newest_first: Vec<&SnapshotInfo> = m.snapshots.iter().collect();
    newest_first.sort_by_key(|s| std::cmp::Reverse(s.id));
    let snapshots = newest_first
        .into_iter()
        .map(|s| SnapshotVm {
            name: snapshot_name(&m.snapshots, s),
            created_label: if s.current { "Current state".into() } else { format!("ID {}", s.id) },
            size_label: "Snapshot".into(),
        })
        .collect();

    let disk_current_gb = m.size_gb.map(|g| g as u32);
    let disk_gb = draft.and_then(|d| d.size_gb).map(|g| g.round() as u32).or(disk_current_gb).unwrap_or(128);
    let disk_current_label = match m.size_gb {
        Some(gb) => format!("Now {gb} GB at most (disks only grow; guest expands at next start)."),
        None => "Virtual disk size unavailable.".to_owned(),
    };
    let disk_folder = if m.folder.as_os_str().is_empty() {
        "Where the service keeps its machines.".to_owned()
    } else {
        m.folder.display().to_string()
    };

    let (
        drive_summary,
        drive_check_badge,
        drive_check_line,
        drive_check_tone,
        drive_can_setup,
        drive_can_remove,
        drive_can_recheck,
    ) = if let Some(source) = &m.drive {
        let summary = if source.identity.is_some() {
            format!("Starts from {}, read and written in place.", source.words())
        } else {
            format!("Starts from {}. Confirm the drive before the next start.", source.words())
        };
        let off = can_edit && m.working.is_none();
        let found = main.form.drive_checks.of(source);
        let (badge, line, tone, supported, known) = match found {
            Some(None) => (
                Some("Checking...".to_owned()),
                Some("Looking at what's installed on it...".to_owned()),
                0,
                false,
                false,
            ),
            Some(Some(Ok(check))) => {
                let t = match check.support {
                    Support::Supported => 1,
                    Support::Unknown => 2,
                    Support::NotSupported => 3,
                };
                (
                    Some(check.badge().to_owned()),
                    Some(check.line()),
                    t,
                    check.support == Support::Supported,
                    true,
                )
            }
            Some(Some(Err(why))) => (
                Some("Error".to_owned()),
                Some(format!("What's installed on it couldn't be checked: {why}")),
                3,
                false,
                false,
            ),
            None => (None, Some("Not checked yet.".to_owned()), 0, false, false),
        };
        (Some(summary), badge, line, tone, off && supported, off && known, off && source.identity.is_some())
    } else {
        (None, None, None, 0, false, false, false)
    };

    StorageVm {
        can_edit,
        dirty: draft.is_some_and(|d| d.changed(m)),
        saving: draft.is_some_and(|d| d.saving),
        shares,
        shares_problem: draft.and_then(|d| (!d.shares.is_empty()).then(|| d.shares_problem()).flatten()),
        snapshots,
        snapshot_name_input: if main.selected.as_deref() == Some(&m.name) {
            main.snapshot_label.clone()
        } else {
            String::new()
        },
        snapshot_busy: m.working.is_some(),
        can_snapshot: can_edit && !main.snapshot_label.trim().is_empty(),
        can_rollback: can_edit,
        disk_gb,
        disk_current_gb,
        disk_current_label,
        can_grow: can_edit && m.working.is_none() && draft.is_some_and(|d| d.growth(m).is_some()),
        disk_folder,
        disk_problem: m.problem.clone(),
        can_move: can_edit && m.working.is_none() && m.problem.is_none(),
        can_duplicate: can_edit
            && m.working.is_none()
            && m.problem.is_none()
            && m.set_up
            && m.drive.is_none(),
        drive_summary,
        drive_check_badge,
        drive_check_line,
        drive_check_tone,
        drive_can_setup,
        drive_can_remove,
        drive_can_recheck,
        drive_can_confirm: m.drive.is_some() && can_edit && m.working.is_none(),
        drive_unconfirmed: m.drive.as_ref().is_some_and(|source| source.identity.is_none()),
    }
}
