// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Network, Sharing, Remote View, Remote Access, and MCP action handlers.

use std::collections::HashMap;
use std::path::PathBuf;
use std::thread;

use super::work::{self, Key, Kind};
use guesthouse_core::launch::LINUX;
use guesthouse_core::network::{NetworkMode, NetworkSettings, PortForward, Protocol};
use guesthouse_core::protocol::{Op, Response};
use guesthouse_core::{clipboard, guest_manage, network, remote, store};
use guesthouse_ui::areas::network::remote::RemoteViewAction;
use guesthouse_ui::areas::network::{NetworkAction, NetworkField};
use guesthouse_ui::{PathKind, PathRequest};

use crate::app::message::AppMsg;
use crate::app::{App, MachineEntry};

#[derive(Default, Clone)]
pub struct ForwardDraft {
    pub protocol: usize,
    pub host: String,
    pub guest: String,
}

#[derive(Default)]
pub struct NetworkState {
    pub(crate) mtu: Option<MtuProbe>,
    pub typed: HashMap<(String, NetworkField), String>,
    pub adding_forward: Option<(String, ForwardDraft)>,
    pub host_interfaces: Vec<String>,
    pub remote_expanded: HashMap<(String, String), bool>,
    pub remote_confirm: Option<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathFor {
    SharedFolder(String),
}

pub(crate) enum MtuProbe {
    Waiting(u64),
    Native,
    Available,
    Unsupported,
    Unknown,
}

fn linux_nat(entry: &MachineEntry) -> bool {
    entry.machine.kind == guesthouse_core::launch::LINUX
        && entry.machine.network.mode == NetworkMode::Nat
        && entry.machine.launch.is_some()
}

fn routes_natively(app: &App, entry: &MachineEntry) -> bool {
    use guesthouse_core::vmm::{VmmKind, VmmPreference, VmmRoutingContext, resolve_vmm};
    if entry.machine.vmm == VmmPreference::Qemu || app.resolved_vmm().is_none() {
        return false;
    }
    let Some(launch) = entry.machine.launch.as_ref() else {
        return false;
    };
    let ctx = VmmRoutingContext::from_machine_launch(&entry.machine, launch, true, false);
    resolve_vmm(entry.machine.vmm, &ctx) == VmmKind::GuesthouseVmm
}

/// Ask once when the Network tab becomes relevant. Leaving it, opening settings or
/// losing the connection invalidates the answer. When the machine routes natively to
/// `guesthouse-vmm`, large MTU is natively supported without spawning a QEMU probe.
pub fn refresh_mtu(app: &mut App) {
    let Some(entry) = app.current().filter(|entry| linux_nat(entry)) else {
        app.areas.network.mtu = None;
        return;
    };
    if app.tab != guesthouse_ui::TabId::Network || app.settings_open || !app.agent_connected {
        app.areas.network.mtu = None;
    } else if routes_natively(app, entry) {
        app.areas.network.mtu = Some(MtuProbe::Native);
    } else if matches!(app.areas.network.mtu, None | Some(MtuProbe::Native)) {
        let id = app.agent.send(Op::CheckUserMtu { qemu: app.launch_qemu() });
        app.areas.network.mtu = Some(MtuProbe::Waiting(id));
    }
}

pub fn mtu_reply(app: &mut App, reply: &Response) -> bool {
    if matches!(app.areas.network.mtu, Some(MtuProbe::Waiting(id)) if id == reply.id) {
        app.areas.network.mtu = Some(match reply.user_mtu.filter(|_| reply.ok) {
            Some(true) => MtuProbe::Available,
            Some(false) => MtuProbe::Unsupported,
            None => MtuProbe::Unknown,
        });
        return true;
    }
    // A reply from a previous visit carries no new machine state.
    reply.user_mtu.is_some()
}

pub fn large_mtu(app: &App, entry: &MachineEntry) -> Option<guesthouse_ui::areas::network::LargeMtuVm> {
    if !linux_nat(entry) {
        return None;
    }
    let unavailable = match app.areas.network.mtu {
        _ if !app.agent_connected => Some("Waiting for the agent to reconnect."),
        Some(MtuProbe::Unsupported) => {
            Some("The selected QEMU does not advertise an MTU for user networking. Patch 0020 is required.")
        }
        Some(MtuProbe::Unknown) => Some("This agent cannot check QEMU for Large MTU support."),
        Some(MtuProbe::Available | MtuProbe::Native) if entry.is_installing() => {
            Some("Wait for installation to finish.")
        }
        Some(MtuProbe::Available | MtuProbe::Native) => work::of(app, &entry.machine.id).map(Kind::doing),
        _ => Some("Checking QEMU for Large MTU support…"),
    };
    Some(guesthouse_ui::areas::network::LargeMtuVm {
        on: entry.machine.launch.as_ref()?.large_mtu,
        unavailable: unavailable.map(String::from),
    })
}

pub fn refresh_interfaces(app: &mut App) {
    if app.areas.network.host_interfaces.is_empty() {
        app.areas.network.host_interfaces = network::list_host_interfaces();
    }
}

/// Whether the VirtIO-FS switch can be used, or `None` when it is hidden.
pub fn virtiofs_toggle_enabled(app: &App, entry: &MachineEntry) -> Option<bool> {
    let machine = &entry.machine;
    let stopped = !entry.is_busy() && !entry.is_installing();
    if machine.shared_folder_virtiofs {
        return Some(stopped);
    }
    (machine.kind == LINUX && machine.shared_folder.is_some() && app.has_virtiofs_helper())
        .then_some(stopped && machine.shared_folder_read_only)
}

pub fn project_files(entry: &MachineEntry) -> Option<bool> {
    let m = &entry.machine;
    (m.kind == LINUX && m.shared_folder.is_some() && m.shared_folder_virtiofs)
        .then_some(m.shared_folder_project_files)
}

pub fn act(app: &mut App, action: NetworkAction) {
    refresh_interfaces(app);
    let Some(entry) = app.current().cloned() else {
        return;
    };
    let id = entry.machine.id.clone();
    let dir = app.machines_dir();

    match action {
        NetworkAction::ToggleLargeMtu => {
            let Some(mtu) = large_mtu(app, &entry).filter(|m| m.unavailable.is_none()) else { return };
            work::run(
                app,
                Key::Machine(id.clone()),
                Kind::LargeMtu,
                move || store::set_large_mtu(&dir, &id, !mtu.on),
                |app, result| match result {
                    Ok(()) => {
                        app.reload_machines();
                        app.set_toast("Network saved. Takes effect at the next start.", false);
                    }
                    Err(error) => app.set_toast(error, true),
                },
            );
        }
        NetworkAction::ChooseMode(idx) if !entry.is_busy() => {
            let mut net = entry.machine.network.clone();
            net.mode = match idx {
                1 => NetworkMode::None,
                2 => NetworkMode::Bridged,
                _ => NetworkMode::Nat,
            };
            save_network(app, &id, net);
        }
        NetworkAction::Apply(field) if !entry.is_busy() => {
            let val = app.areas.network.typed.get(&(id.clone(), field)).cloned().unwrap_or_default();
            let mut net = entry.machine.network.clone();
            match field {
                NetworkField::Drive if !entry.is_installing() && entry.machine.kind == "windows" => {
                    let drive = match val.as_bytes() {
                        [] => None,
                        [letter] if letter.is_ascii_alphabetic() => {
                            Some(char::from(letter.to_ascii_uppercase()))
                        }
                        _ => return app.set_toast("Enter A–Z or leave the drive letter blank.", true),
                    };
                    match guesthouse_core::share::set_drive(&dir, &id, drive) {
                        Ok(()) => {
                            app.areas.network.typed.remove(&(id, field));
                            app.reload_machines();
                        }
                        Err(error) => app.set_toast(error, true),
                    }
                    return;
                }
                NetworkField::Bridge => {
                    net.bridge_interface = (!val.trim().is_empty()).then(|| val.trim().to_string());
                }
                NetworkField::Mac => {
                    net.mac = (!val.trim().is_empty()).then(|| val.trim().to_string());
                }
                _ => return,
            }
            save_network(app, &id, net);
        }
        NetworkAction::NewMac if !entry.is_busy() => {
            let taken: Vec<&str> =
                app.machines.iter().filter_map(|m| m.machine.network.mac.as_deref()).collect();
            let mac = network::new_mac(taken);
            app.areas.network.typed.insert((id.clone(), NetworkField::Mac), mac.clone());
            let mut net = entry.machine.network.clone();
            net.mac = Some(mac);
            save_network(app, &id, net);
        }
        NetworkAction::StartAddingForward if !entry.is_busy() => {
            app.areas.network.adding_forward = Some((id, ForwardDraft::default()));
        }
        NetworkAction::CancelAddingForward => {
            app.areas.network.adding_forward = None;
        }
        NetworkAction::ChooseProtocol(p) => {
            if let Some((_, d)) = &mut app.areas.network.adding_forward {
                d.protocol = p % 2;
            }
        }
        NetworkAction::AddForward if !entry.is_busy() => {
            if let Some((_, d)) = app.areas.network.adding_forward.take()
                && let (Ok(h), Ok(g)) = (d.host.trim().parse::<u16>(), d.guest.trim().parse::<u16>())
            {
                let mut net = entry.machine.network.clone();
                net.forwards.push(PortForward {
                    protocol: if d.protocol == 1 { Protocol::Udp } else { Protocol::Tcp },
                    host: h,
                    guest: g,
                });
                save_network(app, &id, net);
            }
        }
        NetworkAction::RemoveForward(idx) if !entry.is_busy() => {
            let mut net = entry.machine.network.clone();
            if idx < net.forwards.len() {
                net.forwards.remove(idx);
                save_network(app, &id, net);
            }
        }
        NetworkAction::ClipboardMode(mode) => match clipboard::set_to_guest(&dir, &id, mode) {
            Ok(()) => app.reload_machines(),
            Err(e) => app.set_toast(e, true),
        },
        NetworkAction::ClipboardSwitch(switch, on) => match clipboard::set_switch(&dir, &id, switch, on) {
            Ok(()) => app.reload_machines(),
            Err(e) => app.set_toast(e, true),
        },
        NetworkAction::ToggleClipboard => {
            match clipboard::set_enabled(&dir, &id, !entry.machine.clipboard_shared) {
                Ok(()) => app.reload_machines(),
                Err(e) => app.set_toast(e, true),
            }
        }
        NetworkAction::ToggleShareQuarantine
            if matches!(entry.machine.kind.as_str(), "windows" | "linux")
                && !entry.is_busy()
                && !entry.is_installing() =>
        {
            match guesthouse_core::share::set_quarantine(&dir, &id, !entry.machine.share_quarantine) {
                Ok(()) => app.reload_machines(),
                Err(e) => app.set_toast(e, true),
            }
        }
        NetworkAction::ToggleMacFolders | NetworkAction::MacFolderMode(_, _)
            if entry.machine.kind == "windows"
                && !entry.is_busy()
                && !entry.is_installing()
                && entry.machine.shared_folder.is_none() =>
        {
            use guesthouse_core::share::folders::{Mode, save};
            let mut choice = entry.machine.mac_folders;
            if let NetworkAction::MacFolderMode(index, mode) = action {
                let Some(slot) = choice.modes.get_mut(index) else { return };
                *slot = match mode {
                    0 => Mode::Hidden,
                    1 => Mode::ReadOnly,
                    2 => Mode::Writable,
                    _ => return,
                };
            } else {
                choice.enabled = !choice.enabled;
            }
            match save(&dir, &id, choice) {
                Ok(()) => app.reload_machines(),
                Err(e) => app.set_toast(e, true),
            }
        }
        NetworkAction::ChooseFolder if !entry.is_busy() && !entry.machine.mac_folders.enabled => {
            app.choose_paths(
                PathRequest::new(
                    0,
                    PathKind::Open { folders: true, multiple: false, accept: Some("Share Folder".into()) },
                ),
                super::PathFor::Network(PathFor::SharedFolder(id)),
            );
        }
        NetworkAction::ClearFolder if !entry.is_busy() => {
            match store::set_shared_folder(&dir, &id, None, entry.machine.shared_folder_read_only) {
                Ok(()) => app.reload_machines(),
                Err(e) => app.set_toast(e, true),
            }
        }
        NetworkAction::ToggleReadOnly if !entry.is_busy() && !entry.is_installing() => {
            match store::set_share_read_only(&dir, &entry.machine, !entry.machine.shared_folder_read_only) {
                Ok(()) => app.reload_machines(),
                Err(e) => app.set_toast(e, true),
            }
        }
        NetworkAction::ToggleVirtioFs if virtiofs_toggle_enabled(app, &entry) == Some(true) => {
            match store::set_share_virtiofs(&dir, &id, !entry.machine.shared_folder_virtiofs) {
                Ok(()) => app.reload_machines(),
                Err(e) => app.set_toast(e, true),
            }
        }
        NetworkAction::ToggleProjectFiles if !entry.is_busy() && !entry.is_installing() => {
            let Some(on) = project_files(&entry) else { return };
            match store::set_share_project_files(&dir, &entry.machine, !on) {
                Ok(()) => app.reload_machines(),
                Err(e) => app.set_toast(e, true),
            }
        }
        NetworkAction::ToggleService(idx) if entry.is_running() => {
            let is_windows = entry.machine.kind == "windows";
            let is_rdp = is_windows && idx == 0;
            let ra = guest_manage::read_remote_access(std::path::Path::new(&entry.machine.folder));
            let rdp = entry.machine.remote_desktop.or(ra.remote_desktop).unwrap_or(false);
            let ssh = entry.machine.ssh.or(ra.ssh).unwrap_or(false);
            let (next_rdp, next_ssh) = if is_rdp { (!rdp, ssh) } else { (rdp, !ssh) };
            let tx = app.tx.clone();
            thread::Builder::new()
                .name("remote-access".into())
                .spawn(move || {
                    let res = guest_manage::set_remote_access(
                        &dir,
                        &id,
                        is_windows.then_some(next_rdp),
                        Some(next_ssh),
                    )
                    .map(Some);
                    let _ = tx.send(AppMsg::JobFinished {
                        label: "Remote Access".into(),
                        machine: None,
                        install_info: None,
                        result: res,
                    });
                })
                .ok();
        }
        NetworkAction::ToggleMcp => match store::set_allow_mcp(&dir, &id, !entry.machine.allow_mcp) {
            Ok(()) => app.reload_machines(),
            Err(e) => app.set_toast(e, true),
        },
        NetworkAction::RemoteView(rv) => handle_remote_view(app, &id, rv),
        _ => {}
    }
}

fn handle_remote_view(app: &mut App, id: &str, action: RemoteViewAction) {
    match action {
        RemoteViewAction::Allow(on) => {
            if let Err(e) = remote::set_enabled(&app.machines_dir(), id, on) {
                app.set_toast(e, true);
                return;
            }
            let rmhost = app.resolved_tool(guesthouse_core::tools::Tool::Rmhost);
            app.agent.send(Op::Share {
                machine: id.to_string(),
                on,
                pairing: false,
                pairing_seconds: None,
                rmhost,
            });
            app.reload_machines();
        }
        RemoteViewAction::OpenPairing => {
            let rmhost = app.resolved_tool(guesthouse_core::tools::Tool::Rmhost);
            app.agent.send(Op::Share {
                machine: id.to_string(),
                on: true,
                pairing: true,
                pairing_seconds: None,
                rmhost,
            });
        }
        RemoteViewAction::ClosePairing => {
            app.agent.send(Op::PairClose { machine: id.to_string() });
        }
        RemoteViewAction::Accept => {
            app.agent.send(Op::PairAccept { machine: id.to_string() });
        }
        RemoteViewAction::Decline => {
            app.agent.send(Op::PairDecline { machine: id.to_string() });
        }
        RemoteViewAction::Expand(fp) => {
            let key = (id.to_string(), fp);
            let cur = app.areas.network.remote_expanded.get(&key).copied().unwrap_or(false);
            app.areas.network.remote_expanded.insert(key, !cur);
        }
        RemoteViewAction::Permission { fingerprint, what, on } => {
            app.agent.send(Op::DeviceAllow { machine: id.to_string(), fingerprint, what, on });
        }
        RemoteViewAction::AskRemove(fp) => {
            app.areas.network.remote_confirm = Some((id.to_string(), fp));
        }
        RemoteViewAction::CancelRemove => {
            app.areas.network.remote_confirm = None;
        }
        RemoteViewAction::Remove(fp) => {
            app.areas.network.remote_confirm = None;
            app.agent.send(Op::DeviceRevoke { machine: id.to_string(), fingerprint: fp });
        }
        RemoteViewAction::Disconnect(_) => {
            app.agent.send(Op::DeviceDrop { machine: id.to_string() });
        }
    }
}

fn save_network(app: &mut App, id: &str, net: NetworkSettings) {
    let dir = app.machines_dir();
    match network::set_network(&dir, id, net) {
        Ok(()) => {
            app.set_toast("Network saved", false);
            app.reload_machines();
        }
        Err(errs) => app.set_toast(errs.join("; "), true),
    }
}

pub fn set_field(app: &mut App, field: NetworkField, value: String) {
    let Some(id) = app.current_id() else {
        return;
    };
    match field {
        NetworkField::ForwardHost => {
            if let Some((_, d)) = &mut app.areas.network.adding_forward {
                d.host = value;
            }
        }
        NetworkField::ForwardGuest => {
            if let Some((_, d)) = &mut app.areas.network.adding_forward {
                d.guest = value;
            }
        }
        _ => {
            app.areas.network.typed.insert((id, field), value);
        }
    }
}

pub fn chosen_path(app: &mut App, target: PathFor, paths: Vec<PathBuf>) {
    let Some(first) = paths.into_iter().next() else {
        return;
    };
    match target {
        PathFor::SharedFolder(id) => {
            let ro = app.entry(&id).is_some_and(|e| e.machine.shared_folder_read_only);
            match store::set_shared_folder(&app.machines_dir(), &id, Some(&first.to_string_lossy()), ro) {
                Ok(()) => app.reload_machines(),
                Err(e) => app.set_toast(e, true),
            }
        }
    }
}
