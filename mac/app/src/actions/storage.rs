// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Storage actions: disk grow, extra disks, APFS snapshots, Duplicate, Throwaway, Export/Import.

use std::collections::HashMap;
use std::path::PathBuf;
use std::thread;

use super::work::{self, Key, Kind};

use guesthouse_core::protocol::{Op, Response};
use guesthouse_core::snapshots::Shown as SnapshotShown;
use guesthouse_core::{auto_snapshot, carry, create, duplicate, extra_disks, snapshots, throwaway};
use guesthouse_core::{control, store};
use guesthouse_ui::areas::storage::{StorageAction, StorageAsk, StorageField};
use guesthouse_ui::{FileFilter, PathKind, PathRequest};

use crate::app::App;
use crate::app::message::AppMsg;

#[derive(Default)]
pub struct StorageState {
    snapshot_requests: HashMap<u64, (String, String)>,
    disc_requests: HashMap<u64, String>,
    locked: HashMap<String, PathBuf>,
    pub explained: Option<String>,
    pub snapshots: HashMap<String, Vec<SnapshotShown>>,
    pub asking: Option<(String, StorageAsk)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathFor {
    Iso(String),
    AttachDisk(String),
    NewDiskFolder(String),
    ExportBundle(String),
    ImportBundle,
}

/// Refreshes APFS snapshot listings synchronously or for the selected machine.
pub fn refresh_snapshots(app: &mut App, machine_id: &str) {
    let dir = app.machines_dir();
    if let Ok(list) = snapshots::list(&dir, machine_id) {
        app.areas.storage.snapshots.insert(machine_id.to_string(), list);
    }
}

pub fn act(app: &mut App, action: StorageAction) {
    if matches!(action, StorageAction::Import) {
        app.choose_paths(
            PathRequest {
                title: Some("Import Machine (.guesthouse)".into()),
                filters: vec![FileFilter {
                    name: "Guesthouse Machine".into(),
                    suffixes: vec!["guesthouse".into()],
                }],
                ..PathRequest::new(
                    0,
                    PathKind::Open { folders: false, multiple: false, accept: Some("Import".into()) },
                )
            },
            super::PathFor::Storage(PathFor::ImportBundle),
        );
        return;
    }

    let Some(entry) = app.current().cloned() else {
        return;
    };
    let id = entry.machine.id.clone();
    // Only what changes nothing on disk goes on while work on this machine runs.
    let looks = matches!(
        action,
        StorageAction::Explain(_)
            | StorageAction::Cancel
            | StorageAction::ToggleCopyThrowaway
            | StorageAction::ToggleCopyDelete
    );
    if !looks && work::refuse(app, &id) {
        return;
    }

    match action {
        StorageAction::Explain(key) => {
            app.areas.storage.explained =
                if app.areas.storage.explained.as_deref() == Some(&key) { None } else { Some(key) };
        }
        StorageAction::ChooseIso => {
            app.choose_paths(
                PathRequest {
                    title: Some("Choose an ISO".into()),
                    filters: vec![FileFilter::new("Disc images", "iso")],
                    ..PathRequest::new(
                        0,
                        PathKind::Open { folders: false, multiple: false, accept: Some("Insert".into()) },
                    )
                },
                super::PathFor::Storage(PathFor::Iso(id)),
            );
        }
        StorageAction::Eject if entry.can_eject_linux_iso() => {
            match create::eject_linux_iso(&app.machines_dir(), &id) {
                Ok(()) => {
                    app.reload_machines();
                    app.set_toast("ISO ejected. Start the machine to boot from disk.", false);
                }
                Err(e) => app.set_toast(e, true),
            }
        }
        StorageAction::Eject => change_disc(app, id, None),
        StorageAction::AskGrowDisk => {
            let cur_gb =
                (std::fs::metadata(std::path::Path::new(&entry.machine.folder).join(&entry.machine.disk))
                    .map(|m| m.len() / (1024 * 1024 * 1024))
                    .unwrap_or(64)
                    + 16)
                    .clamp(16, 4096) as u32;
            app.areas.storage.asking =
                Some((id, StorageAsk::Grow { path: None, smallest: 16, size: cur_gb.to_string() }));
        }
        StorageAction::AddDisk => {
            let folder = entry.machine.disk_folder.clone().unwrap_or_else(|| entry.machine.folder.clone());
            app.areas.storage.asking = Some((id, StorageAsk::AddDisk { size: "40".into(), folder }));
        }
        StorageAction::ChooseDiskFolder => {
            app.choose_paths(
                PathRequest::new(
                    0,
                    PathKind::Open { folders: true, multiple: false, accept: Some("Select Folder".into()) },
                ),
                super::PathFor::Storage(PathFor::NewDiskFolder(id)),
            );
        }
        StorageAction::CreateDisk => confirm_ask(app, &id),
        StorageAction::AttachDisk => {
            app.areas.storage.asking = None;
            app.choose_paths(
                PathRequest::new(
                    0,
                    PathKind::Open { folders: false, multiple: false, accept: Some("Attach".into()) },
                ),
                super::PathFor::Storage(PathFor::AttachDisk(id)),
            );
        }
        StorageAction::SetDiskController { path, io_thread } => {
            if entry.machine.kind != guesthouse_core::launch::LINUX
                || entry.is_busy()
                || entry.state == "paused"
                || entry.is_installing()
            {
                return;
            }
            let Some(index) = entry.machine.extra_disks.iter().position(|disk| disk.path == path) else {
                return;
            };
            let controller = if io_thread {
                extra_disks::DiskController::VirtioBlkIoThread
            } else {
                extra_disks::DiskController::Nvme
            };
            let dir = app.machines_dir();
            work::run(
                app,
                Key::Machine(id),
                Kind::DiskController,
                move || extra_disks::set_controller(&dir, &entry.machine, index, controller),
                |app, result| finish_sync(app, "Disk controller", result),
            );
        }
        StorageAction::AskRemoveDisk(path) => {
            app.areas.storage.asking = Some((id, StorageAsk::RemoveDisk { path }));
        }
        StorageAction::RemoveDisk { delete } => {
            if let Some((_, StorageAsk::RemoveDisk { path })) = app.areas.storage.asking.take()
                && let Some(idx) = entry.machine.extra_disks.iter().position(|d| d.path == path)
            {
                // Deleting a used disk frees its blocks: about a second for 40000 of them.
                let dir = app.machines_dir();
                work::run(
                    app,
                    Key::Machine(id.clone()),
                    Kind::RemoveDisk,
                    move || extra_disks::detach_disk(&dir, &id, idx, delete),
                    |app, res| finish_sync(app, "Remove Extra Disk", res),
                );
            }
        }
        StorageAction::TakeSnapshot => {
            if let Some(reason) = snapshot_blocked(app, &entry) {
                app.set_toast(reason, true);
                return;
            }
            app.areas.storage.asking = Some((id, StorageAsk::TakeSnapshot { name: "Checkpoint".into() }));
        }
        StorageAction::AskGoBack(_) | StorageAction::AskDeleteSnapshot(_) if entry.is_busy() => {
            app.set_toast("Shut down the machine before reverting or deleting a snapshot.", true);
        }
        StorageAction::AskGoBack(tag) => {
            let mut body = "Replaces the current disk and firmware settings. Changes made since this snapshot will be lost.".to_string();
            if let Some(snapshot) = app
                .areas
                .storage
                .snapshots
                .get(&id)
                .and_then(|list| list.iter().find(|s| s.id.to_string() == tag))
            {
                if !snapshot.extra_disks.is_empty() {
                    body.push_str(
                        " This also restores the saved extra disks that are still attached and writable.",
                    );
                }
                if snapshot.tpm {
                    body.push_str(" This also restores the virtual TPM.");
                }
                if snapshot.running.is_some() {
                    body.push_str(&format!(
                        " On the next start, {} boots as after a power cut.",
                        entry.machine.name
                    ));
                }
                body.push_str(&excluded_disks(snapshot));
            }
            app.areas.storage.asking =
                Some((id, StorageAsk::GoBack { tag, title: "Revert to Snapshot?".into(), body }));
        }
        StorageAction::AskDeleteSnapshot(tag) => {
            app.areas.storage.asking = Some((
                id,
                StorageAsk::DeleteSnapshot {
                    tag,
                    title: "Delete Snapshot?".into(),
                    body: "Removes this snapshot permanently.".into(),
                },
            ));
        }
        StorageAction::ToggleAutoSnapshot => {
            let res = auto_snapshot::set_enabled(&app.machines_dir(), &id, !entry.machine.auto_snapshot);
            finish_sync(app, "Auto Snapshot", res);
        }
        StorageAction::Duplicate => {
            app.areas.storage.asking = Some((
                id,
                StorageAsk::Duplicate {
                    name: format!("{} Copy", entry.machine.name),
                    cost: Some("Uses APFS clone (minimal extra disk space initially).".into()),
                    throwaway: false,
                    throwaway_locked: false,
                    delete: false,
                },
            ));
            // The question is in Copies, the page's last card.
            app.page_to_end += 1;
        }
        StorageAction::ToggleCopyThrowaway => {
            if let Some((_, StorageAsk::Duplicate { throwaway, .. })) = &mut app.areas.storage.asking {
                *throwaway = !*throwaway;
            }
        }
        StorageAction::ToggleCopyDelete => {
            if let Some((_, StorageAsk::Duplicate { delete, .. })) = &mut app.areas.storage.asking {
                *delete = !*delete;
            }
        }
        StorageAction::ToggleThrowaway => {
            let res = throwaway::set_enabled(&app.machines_dir(), &id, !entry.machine.throwaway);
            finish_sync(app, "Throwaway Mode", res);
        }
        StorageAction::Export => {
            app.choose_paths(
                PathRequest {
                    title: Some("Export Machine Bundle".into()),
                    filters: vec![FileFilter {
                        name: "Guesthouse Machine".into(),
                        suffixes: vec!["guesthouse".into()],
                    }],
                    ..PathRequest::new(
                        0,
                        PathKind::Save {
                            folder: std::env::var_os("HOME")
                                .map(PathBuf::from)
                                .unwrap_or_else(|| PathBuf::from("/tmp")),
                            name: Some(format!("{}.guesthouse", entry.machine.name)),
                        },
                    )
                },
                super::PathFor::Storage(PathFor::ExportBundle(id)),
            );
        }
        StorageAction::Confirm => confirm_ask(app, &id),
        StorageAction::Cancel => app.areas.storage.asking = None,
        _ => {}
    }
}

fn confirm_ask(app: &mut App, id: &str) {
    let Some((owner, ask)) = app.areas.storage.asking.take() else {
        return;
    };
    if owner != id {
        return;
    }
    let machines_dir = app.machines_dir();
    let machine_id = id.to_string();
    match ask {
        // The core grows the disk of a machine that runs too, and drops its older automatic snapshot
        // for one it can't take then.
        StorageAsk::Grow { .. } if !app.is_off(id) => {
            app.set_toast("Shut down the machine first to grow the disk.", true);
        }
        StorageAsk::Grow { size, .. } => {
            if let Ok(gb) = size.trim().parse::<u64>() {
                // With automatic snapshots on, the older one is deleted first: seconds on a used disk.
                work::run(
                    app,
                    Key::Machine(machine_id.clone()),
                    Kind::GrowDisk,
                    move || create::grow_disk(&machines_dir, &machine_id, gb).map(|_| ()),
                    |app, res| finish_sync(app, "Grow Disk", res),
                );
            } else {
                app.set_toast("Enter a valid disk size in GiB", true);
            }
        }
        StorageAsk::AddDisk { size, folder } => {
            let Ok(gb) = size.trim().parse::<u64>() else {
                app.set_toast("Enter a valid disk size in GiB", true);
                return;
            };
            let folder_path = (!folder.trim().is_empty()).then(|| PathBuf::from(folder));
            let res = extra_disks::create_disk(&machines_dir, &machine_id, gb, folder_path.as_deref(), None)
                .map(|_| ());
            finish_sync(app, "Add Extra Disk", res);
        }
        StorageAsk::TakeSnapshot { name } => {
            let Some(entry) = app.entry(id) else { return };
            if let Some(reason) = snapshot_blocked(app, entry) {
                app.set_toast(reason, true);
                return;
            }
            if entry.is_busy() {
                app.areas.work.mark(Key::Machine(machine_id.clone()), Kind::TakeSnapshot);
                let request =
                    app.agent.send(Op::Snapshot { machine: machine_id.clone(), name: name.clone() });
                app.areas.storage.snapshot_requests.insert(request, (machine_id, name));
                return;
            }
            let now = auto_snapshot::unix_now();
            work::run(
                app,
                Key::Machine(machine_id.clone()),
                Kind::TakeSnapshot,
                move || {
                    snapshots::take(&machines_dir, &machine_id, &name, now)
                        .map(|_| Some(format!("Snapshot '{name}' taken")))
                },
                |app, res| work::report(app, "Snapshot", res),
            );
        }
        // Going back renames the clones over the disk, which frees the disk's own blocks, and a
        // deleted snapshot frees its own: about a second each on a used disk.
        StorageAsk::GoBack { .. } | StorageAsk::DeleteSnapshot { .. }
            if app.entry(id).is_none_or(crate::app::MachineEntry::is_busy) =>
        {
            app.set_toast("Shut down the machine before reverting or deleting a snapshot.", true);
        }
        StorageAsk::GoBack { tag, .. } => {
            if let Ok(snap_id) = tag.parse::<u64>() {
                let shown = machine_id.clone();
                work::run(
                    app,
                    Key::Machine(machine_id.clone()),
                    Kind::GoBack,
                    move || snapshots::go_back(&machines_dir, &machine_id, snap_id),
                    move |app, res| {
                        finish_sync(app, "Revert Snapshot", res);
                        refresh_snapshots(app, &shown);
                    },
                );
            }
        }
        StorageAsk::DeleteSnapshot { tag, .. } => {
            if let Ok(snap_id) = tag.parse::<u64>() {
                let shown = machine_id.clone();
                work::run(
                    app,
                    Key::Machine(machine_id.clone()),
                    Kind::DeleteSnapshot,
                    move || snapshots::delete(&machines_dir, &machine_id, snap_id),
                    move |app, res| {
                        finish_sync(app, "Delete Snapshot", res);
                        refresh_snapshots(app, &shown);
                    },
                );
            }
        }
        StorageAsk::Duplicate { name, throwaway, .. } => {
            work::run(
                app,
                Key::Machine(machine_id.clone()),
                Kind::Duplicate,
                move || {
                    duplicate::duplicate(&machines_dir, &machine_id, &name, throwaway)
                        .map(|new_id| Some(format!("Duplicated as '{new_id}'")))
                },
                |app, res| work::report(app, "Duplicate", res),
            );
        }
        _ => {}
    }
}

fn finish_sync(app: &mut App, label: &str, res: Result<(), String>) {
    match res {
        Ok(()) => {
            app.set_toast(format!("{label} updated"), false);
            app.reload_machines();
        }
        Err(e) => app.set_toast(e, true),
    }
}

pub fn set_field(app: &mut App, field: StorageField, value: String) {
    let Some((_, ask)) = &mut app.areas.storage.asking else {
        return;
    };
    match (field, ask) {
        (StorageField::GrowSize, StorageAsk::Grow { size, .. }) => *size = value,
        (StorageField::DiskSize, StorageAsk::AddDisk { size, .. }) => *size = value,
        (StorageField::SnapshotName, StorageAsk::TakeSnapshot { name }) => *name = value,
        (StorageField::CopyName, StorageAsk::Duplicate { name, .. }) => *name = value,
        _ => {}
    }
}

pub fn chosen_path(app: &mut App, target: PathFor, paths: Vec<PathBuf>) {
    let Some(first) = paths.into_iter().next() else {
        return;
    };
    let machines_dir = app.machines_dir();
    let tx = app.tx.clone();
    match target {
        PathFor::Iso(id) => match first.into_os_string().into_string() {
            Ok(path) => change_disc(app, id, Some(path)),
            Err(_) => app.set_toast("The ISO path is not valid UTF-8.", true),
        },
        PathFor::NewDiskFolder(id) => {
            if let Some((m, StorageAsk::AddDisk { folder, .. })) = &mut app.areas.storage.asking
                && m == &id
            {
                *folder = first.to_string_lossy().into_owned();
            }
        }
        PathFor::AttachDisk(id) => {
            if work::refuse(app, &id) {
                return;
            }
            let res = extra_disks::attach_disk(&machines_dir, &id, &first, false, None).map(|_| ());
            finish_sync(app, "Attach Extra Disk", res);
        }
        PathFor::ExportBundle(id) => {
            work::run(
                app,
                Key::Machine(id.clone()),
                Kind::Export,
                move || {
                    carry::export(&machines_dir, &id, &first)
                        .map(|()| Some(format!("Exported to {}", first.display())))
                },
                |app, res| work::report(app, "Export", res),
            );
        }
        PathFor::ImportBundle => {
            thread::Builder::new()
                .name("import-bundle".into())
                .spawn(move || {
                    let res = carry::import(&machines_dir, &first, None, None)
                        .map(|new_id| Some(format!("Imported '{new_id}'")));
                    let _ = tx.send(AppMsg::JobFinished {
                        label: "Import".into(),
                        machine: None,
                        install_info: None,
                        result: res,
                    });
                })
                .ok();
        }
    }
}

pub fn reply(app: &mut App, reply: &Response) {
    if let Some((id, name)) = app.areas.storage.snapshot_requests.remove(&reply.id) {
        app.areas.work.clear(&Key::Machine(id));
        if reply.ok {
            let message = format!("Snapshot '{name}' taken");
            app.push_log(message.clone());
            app.set_toast(message, false);
        }
    }
}

pub fn disconnected(app: &mut App) {
    let snapshots = std::mem::take(&mut app.areas.storage.snapshot_requests);
    if !snapshots.is_empty() {
        for (id, _) in snapshots.into_values() {
            app.areas.work.clear(&Key::Machine(id));
        }
        app.set_toast("Agent disconnected. Check the snapshots after reconnecting.", true);
    }
}

pub fn snapshot_blocked(app: &App, entry: &crate::app::MachineEntry) -> Option<&'static str> {
    if entry.is_installing()
        || entry.install.as_ref().is_some_and(|i| i.state == guesthouse_core::install::state::Phase::Failed)
        || entry.machine.launch.as_ref().is_some_and(|l| l.installer.is_some())
    {
        Some("Wait for installation to finish before taking a snapshot.")
    } else if entry.is_running() || entry.state == "paused" {
        (!app.agent_connected).then_some("Waiting for the agent to reconnect.")
    } else {
        entry.is_busy().then_some("Wait until the machine has started or stopped.")
    }
}

pub fn excluded_disks(snapshot: &SnapshotShown) -> String {
    use snapshots::LeftOutWhy;
    let mut text = String::new();
    for disk in &snapshot.left_out {
        let why = match disk.why {
            LeftOutWhy::OtherVolume => "on another volume",
            LeftOutWhy::Shared => "shared with another machine",
        };
        text.push_str(&format!(" The snapshot leaves {} ({why}) unchanged.", disk.path));
    }
    text
}

impl StorageState {
    pub fn can_force(&self, entry: &crate::app::MachineEntry) -> bool {
        entry.is_running()
            && entry
                .machine
                .launch
                .as_ref()
                .and_then(|l| l.disc.as_ref())
                .is_some_and(|path| self.locked.get(&entry.machine.id) == Some(path))
    }
}

pub fn disc_blocked(app: &App, entry: &crate::app::MachineEntry) -> Option<&'static str> {
    if entry.is_installing()
        || entry.install.as_ref().is_some_and(|i| i.state == guesthouse_core::install::state::Phase::Failed)
        || entry.machine.launch.as_ref().is_some_and(|l| l.installer.is_some() || l.answer_disc.is_some())
    {
        Some("Wait for installation to finish before changing the disc.")
    } else if entry.is_running() && !app.agent_connected {
        Some("Waiting for the agent to reconnect.")
    } else if entry.state == "paused" {
        Some("Continue the machine before changing a live disc.")
    } else if entry.is_busy() && !entry.is_running() {
        Some("Wait until the machine has started or stopped.")
    } else {
        None
    }
}

fn change_disc(app: &mut App, id: String, path: Option<String>) {
    if work::refuse(app, &id) {
        return;
    }
    let Some(entry) = app.entry(&id) else { return };
    if let Some(reason) = disc_blocked(app, entry) {
        app.set_toast(reason, true);
        return;
    }
    let kind = if path.is_some() { Kind::InsertDisc } else { Kind::EjectDisc };
    let live = entry.is_running();
    let force = path.is_none() && app.areas.storage.can_force(entry);
    app.areas.storage.locked.remove(&id);
    if live {
        // The socket/XPC worker already owns the connection. Match its reply by request id
        // even if the person switches to a different machine meanwhile.
        app.areas.work.mark(Key::Machine(id.clone()), kind);
        let request = app.agent.send(Op::Disc { machine: id.clone(), path, force });
        app.areas.storage.disc_requests.insert(request, id);
    } else {
        let dir = app.machines_dir();
        work::run(
            app,
            Key::Machine(id.clone()),
            kind,
            move || store::set_disc(&dir, &id, path.as_deref()),
            |app, result| finish_sync(app, "Disc", result),
        );
    }
}

pub fn disc_reply(app: &mut App, reply: &Response) {
    let Some(id) = app.areas.storage.disc_requests.remove(&reply.id) else { return };
    app.areas.work.clear(&Key::Machine(id.clone()));
    if reply.error.as_deref() == Some(control::DISC_LOCKED)
        && let Some(path) =
            app.entry(&id).and_then(|e| e.machine.launch.as_ref()).and_then(|l| l.disc.clone())
    {
        app.areas.storage.locked.insert(id, path);
    }
    // The usual reply handler shows any agent error and reloads the machine.
}

pub fn disc_disconnected(app: &mut App) {
    app.areas.storage.locked.clear();
    let requests = std::mem::take(&mut app.areas.storage.disc_requests);
    if !requests.is_empty() {
        for id in requests.into_values() {
            app.areas.work.clear(&Key::Machine(id));
        }
        app.set_toast("Agent disconnected. Check the disc after reconnecting.", true);
    }
}
