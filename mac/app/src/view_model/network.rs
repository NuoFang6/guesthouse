// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Network & Sharing view-model mapping (`NetworkMode`, port forwards, MAC, Sharing, Remote View, MCP).

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use guesthouse_core::guest_manage;
use guesthouse_core::network::{NetworkMode, Protocol};
use guesthouse_remote_view_core::announce::host_name;
use guesthouse_remote_view_core::share::{PERMISSIONS, ShareInfo, ShareState};
use guesthouse_remote_view_core::wording::{self, headline, pairing_seconds_left, permission_label};
use guesthouse_ui::areas::network::remote::{ConnectVm, DeviceVm, PairingVm, PermissionVm, RemoteViewVm};
use guesthouse_ui::areas::network::{
    AddForwardVm, BridgeVm, ChoiceVm, EntryVm, ForwardsVm, McpVm, NetworkAdvancedVm, NetworkArea,
    NetworkField, NetworkVm, RemoteAccessVm, ServiceVm, SharingVm, VirtioFsVm,
};

use crate::actions::network::{NetworkState, project_files, virtiofs_toggle_enabled};
use crate::app::{App, MachineEntry};

pub fn fill(app: &App, entry: &MachineEntry, area: &mut NetworkArea) {
    let m = &entry.machine;
    let off = !entry.is_busy();
    let running = entry.is_running();
    let st: &NetworkState = &app.areas.network;

    let modes = vec!["Shared (NAT)".into(), "None".into(), "Bridged (vmnet)".into()];
    let mode_idx = match m.network.mode {
        NetworkMode::Nat => 0,
        NetworkMode::None => 1,
        NetworkMode::Bridged => 2,
    };
    let (mode_short, mode_long) = match m.network.mode {
        NetworkMode::Nat => (
            "Guest shares this Mac's internet connection via QEMU user-mode NAT.".into(),
            "Inbound access from the Mac uses Port Forwards below.".into(),
        ),
        NetworkMode::None => ("No network interface attached to this machine.".into(), String::new()),
        NetworkMode::Bridged => (
            "Bridged directly to a host network interface via Apple vmnet.".into(),
            "Appears as a separate device on your LAN.".into(),
        ),
    };

    let bridge = (m.network.mode == NetworkMode::Bridged).then(|| {
        let iface = m
            .network
            .bridge_interface
            .clone()
            .unwrap_or_else(|| st.host_interfaces.first().cloned().unwrap_or_else(|| "en0".into()));
        let typed =
            st.typed.get(&(m.id.clone(), NetworkField::Bridge)).cloned().unwrap_or_else(|| iface.clone());
        BridgeVm {
            name: EntryVm { value: typed, saved: iface },
            status: if st.host_interfaces.is_empty() {
                "Host interface name (e.g. en0)".into()
            } else {
                format!("Available: {}", st.host_interfaces.join(", "))
            },
            help: None,
        }
    });

    area.network = Some(NetworkVm {
        large_mtu: crate::actions::network::large_mtu(app, entry),
        modes,
        mode: mode_idx,
        mode_short,
        mode_long,
        note: (!off).then(|| "Shut down the machine to change network mode.".into()),
        can_edit: off,
        through: (m.network.mode == NetworkMode::Nat && !st.host_interfaces.is_empty()).then(|| {
            let mut names = vec!["Any".into()];
            names.extend(st.host_interfaces.iter().cloned());
            ChoiceVm { names, chosen: 0 }
        }),
        dns: None,
        bridge,
    });

    let fw_rows = m
        .network
        .forwards
        .iter()
        .map(|fw| {
            let proto = match fw.protocol {
                Protocol::Tcp => "TCP",
                Protocol::Udp => "UDP",
            };
            (
                format!("{proto} {} → {}", fw.host, fw.guest),
                format!("127.0.0.1:{} reaches guest port {}", fw.host, fw.guest),
            )
        })
        .collect();
    let adding = st.adding_forward.as_ref().filter(|(owner, _)| owner == &m.id).map(|(_, draft)| {
        let h_ok = draft.host.trim().parse::<u16>().is_ok_and(|p| p > 0);
        let g_ok = draft.guest.trim().parse::<u16>().is_ok_and(|p| p > 0);
        AddForwardVm {
            protocols: vec!["TCP".into(), "UDP".into()],
            protocol: draft.protocol,
            host: draft.host.clone(),
            guest: draft.guest.clone(),
            message: if h_ok && g_ok {
                format!("Forwards host {} to guest {}", draft.host.trim(), draft.guest.trim())
            } else {
                "Enter host and guest port numbers (1–65535).".into()
            },
            can_add: h_ok && g_ok,
        }
    });
    area.forwards = Some(ForwardsVm { rows: fw_rows, can_edit: off, adding });

    let saved_mac = m.network.mac.clone().unwrap_or_default();
    let typed_mac =
        st.typed.get(&(m.id.clone(), NetworkField::Mac)).cloned().unwrap_or_else(|| saved_mac.clone());
    area.advanced = Some(NetworkAdvancedVm {
        note: (!off).then(|| "Shut down the machine to change MAC address.".into()),
        passt: None,
        mac: EntryVm { value: typed_mac, saved: saved_mac },
        can_edit: off,
    });

    let folder_label = m.shared_folder.clone().unwrap_or_else(|| "None".to_string());
    let folder_place = if running
        && m.kind == "windows"
        && (m.shared_folder.is_some() || m.mac_folders.enabled)
    {
        use guesthouse_core::share::{DriveReport, drive_report};
        match drive_report(&app.machines_dir(), &m.id) {
            Some(DriveReport::Connected(drive)) => format!("on {drive}:"),
            Some(DriveReport::NoLetter) => "no free drive letter".into(),
            Some(DriveReport::WindowsError(code)) => format!("drive mapping failed (Windows error {code})"),
            Some(DriveReport::MappingFailed) => "Windows could not map the drive".into(),
            Some(DriveReport::Unreachable) => "drive unavailable".into(),
            None => "connecting…".into(),
        }
    } else if let Some(addr) = &m.share_address {
        format!("at {addr}")
    } else if m.shared_folder.is_some() {
        "mounted in the guest".into()
    } else {
        "in its shared folder once chosen".into()
    };
    area.sharing = Some(SharingVm {
        clipboard: Some(m.clipboard_shared),
        clipboard_policy: guesthouse_core::clipboard::policy(
            &Path::new(&m.folder).join(guesthouse_core::store::MACHINE_FILE),
        ),
        drag_files: None,
        folder: folder_label,
        folder_place,
        quarantine: m.share_quarantine,
        mac_folders: (m.kind == "windows").then(|| {
            use guesthouse_core::share::folders::{Mode, NAMES};
            let folders = NAMES
                .into_iter()
                .zip(m.mac_folders.modes)
                .map(|(name, mode)| {
                    let chosen = match mode {
                        Mode::Hidden => 0,
                        Mode::ReadOnly => 1,
                        Mode::Writable => 2,
                    };
                    (
                        name.into(),
                        ChoiceVm {
                            names: vec!["Off".into(), "Read Only".into(), "Read & Write".into()],
                            chosen,
                        },
                    )
                })
                .collect();
            guesthouse_ui::areas::network::MacFoldersVm { enabled: m.mac_folders.enabled, folders }
        }),
        drive: (m.kind == "windows" && (m.shared_folder.is_some() || m.mac_folders.enabled)).then(|| {
            let saved = m.share_drive.map(|drive| drive.to_string()).unwrap_or_default();
            let value =
                st.typed.get(&(m.id.clone(), NetworkField::Drive)).cloned().unwrap_or_else(|| saved.clone());
            EntryVm { value, saved }
        }),
        has_folder: m.shared_folder.is_some(),
        read_only: m.shared_folder_read_only,
        can_edit: off && !entry.is_installing(),
        virtiofs: virtiofs_toggle_enabled(app, entry).map(|can_toggle| VirtioFsVm {
            on: m.shared_folder_virtiofs,
            can_toggle,
            project_files: project_files(entry),
        }),
    });

    if m.kind == "windows" || m.kind == "linux" {
        let ra = guest_manage::read_remote_access(Path::new(&m.folder));
        let rdp = m.remote_desktop.or(ra.remote_desktop).unwrap_or(false);
        let ssh = m.ssh.or(ra.ssh).unwrap_or(false);
        let mut rows = Vec::new();
        if m.kind == "windows" {
            rows.push(ServiceVm {
                name: "Remote Desktop".into(),
                note: "Windows RDP on guest port 3389".into(),
                on: rdp,
                can_toggle: running,
            });
        }
        rows.push(ServiceVm {
            name: "SSH Server".into(),
            note: "OpenSSH on guest port 22".into(),
            on: ssh,
            can_toggle: running,
        });
        area.remote_access = Some(RemoteAccessVm { rows });
    }

    let info = entry.share.clone().unwrap_or_else(|| ShareInfo::off(&m.id));
    area.remote_view = Some(build_remote_view(st, &m.id, m.remote_view, running, &info));
    area.mcp = Some(McpVm { allowed: m.allow_mcp });
}

fn build_remote_view(
    st: &NetworkState,
    machine_id: &str,
    allowed: bool,
    running: bool,
    info: &ShareInfo,
) -> RemoteViewVm {
    let mut vm = RemoteViewVm {
        description: wording::NETWORK_WARNING.to_string(),
        allowed,
        headline: headline(allowed, running, info),
        ..RemoteViewVm::default()
    };
    if !allowed {
        return vm;
    }
    if running && info.state == ShareState::Listening {
        let host = host_name(&info.machine);
        vm.connect = Some(ConnectVm {
            address: info.port.map(|port| {
                let h = format!("{}:{port}", host.trim_end_matches('.'));
                (h.clone(), h)
            }),
            port: info.port.map(|p| p.to_string()),
            fingerprint: info.fingerprint.as_deref().map(wording::short_fingerprint),
        });
    }
    if info.state != ShareState::Failed {
        vm.pairing = Some(if let Some(pending) = &info.pending {
            PairingVm::Waiting {
                title: wording::wants_to_pair(&pending.name),
                detail: format!(
                    "{}\n{}",
                    wording::code_time_left(&pending.code, pending.seconds),
                    wording::COMPARE_CODE_LINE
                ),
            }
        } else if info.pairing {
            let left = pairing_seconds_left(info, now_ms()).map_or_else(
                || wording::CLOSING.to_string(),
                |s| format!("Closes in {}:{:02}", s / 60, s % 60),
            );
            let steps = wording::pairing_steps()
                .iter()
                .enumerate()
                .map(|(i, s)| format!("{}. {s}", i + 1))
                .collect::<Vec<_>>()
                .join("\n");
            PairingVm::Open { left, steps }
        } else {
            PairingVm::Closed {
                text: wording::closed_text(info.closed_reason, info.paired.as_deref()),
                can_open: info.state == ShareState::Listening,
            }
        });
    }
    vm.devices = Some(
        info.devices
            .iter()
            .map(|dev| {
                let fp = dev.fingerprint.clone();
                let name =
                    if dev.name.is_empty() { wording::short_fingerprint(&fp) } else { dev.name.clone() };
                let expanded = st
                    .remote_expanded
                    .get(&(machine_id.to_string(), fp.clone()))
                    .copied()
                    .unwrap_or(info.devices.len() <= 3);
                let confirming = st
                    .remote_confirm
                    .as_ref()
                    .filter(|(mid, target)| mid == machine_id && target == &fp)
                    .map(|_| format!("{} {}", wording::remove_question(&name), wording::REMOVE_MESSAGE));
                let permissions = PERMISSIONS
                    .iter()
                    .filter_map(|what| {
                        let (label, on) = (permission_label(what)?, dev.permissions.get(what)?);
                        Some(PermissionVm { what: (*what).to_string(), label: label.to_string(), on })
                    })
                    .collect();
                DeviceVm {
                    fingerprint: fp,
                    name,
                    line: wording::device_line(dev),
                    connected: dev.connected,
                    expanded,
                    confirming,
                    permissions,
                }
            })
            .collect(),
    );
    vm
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(0))
}
