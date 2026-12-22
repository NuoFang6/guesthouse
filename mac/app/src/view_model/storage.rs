// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Storage view model: main disk, APFS snapshots, extra disks, Duplicate/Throwaway/Export.

use std::path::Path;

use guesthouse_core::extra_disks::DiskController;
use guesthouse_core::snapshots::Shown as SnapshotShown;
use guesthouse_core::store::Machine;
use guesthouse_ui::areas::storage::{
    AutoSnapshotVm, CopiesVm, DiscVm, DiskControllerVm, DiskVm, ExtraDiskVm, ExtraDisksVm, SnapshotRowVm,
    SnapshotsVm, StorageArea,
};

use crate::actions::{storage, work};
use crate::app::{App, MachineEntry};

/// The main disk's size, which is its file's: the images here are raw. `None` if the file can't be
/// reached, as on a volume that isn't there.
pub fn main_disk_bytes(m: &Machine) -> Option<u64> {
    std::fs::metadata(Path::new(&m.folder).join(&m.disk)).ok().map(|file| file.len())
}

/// `disk_bytes` is `main_disk_bytes`, which the Overview card shows too.
pub fn fill(app: &App, entry: &MachineEntry, disk_bytes: Option<u64>, area: &mut StorageArea) {
    let m = &entry.machine;
    let stopped = !entry.is_busy();
    // While a copy, a snapshot or a disk change runs, the card says so and its buttons wait.
    let working = work::of(app, &m.id).map(work::Kind::doing);
    let off = stopped && working.is_none();
    let why = |stopped_first: &str| -> Option<String> {
        working.map(String::from).or_else(|| (!stopped).then(|| stopped_first.into()))
    };
    let st = &app.areas.storage;
    area.explained = st.explained.clone();

    let disk_path = Path::new(&m.folder).join(&m.disk);
    let file_gb = disk_bytes.map_or(1, |bytes| (bytes / (1024 * 1024 * 1024)).max(1));
    let place = m.disk_folder.as_deref().unwrap_or("");
    let subtitle = if place.is_empty() {
        format!("{file_gb} GiB ({})", disk_path.display())
    } else {
        format!("{file_gb} GiB in {place}")
    };
    area.disk = Some(DiskVm {
        title: "Main Disk".into(),
        subtitle,
        grow_shown: true,
        can_grow: off,
        why_not: why("Shut down the machine first to grow the disk."),
    });

    let choose_controller =
        off && entry.state != "paused" && !entry.is_installing() && m.kind == guesthouse_core::launch::LINUX;
    if let Some(iso) = entry.linux_iso() {
        let can_eject = entry.can_eject_linux_iso() && working.is_none();
        area.disc = Some(DiscVm {
            title: "Linux installer ISO".into(),
            subtitle: iso.file_name().unwrap_or_default().to_string_lossy().into_owned(),
            eject_label: "Eject".into(),
            can_eject,
            why_not: working
                .or((!can_eject).then_some("Shut down the machine before ejecting the ISO."))
                .map(String::from),
            ..Default::default()
        });
    } else if let Some(launch) = &m.launch {
        let path = launch.disc.as_deref().or(launch.installer.as_deref());
        let blocked = working.or_else(|| crate::actions::storage::disc_blocked(app, entry));
        let locked = st.can_force(entry);
        area.disc = Some(DiscVm {
            title: "ISO".into(),
            subtitle: path
                .and_then(Path::file_name)
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| "No disc inserted".into()),
            choose_shown: true,
            can_choose: blocked.is_none(),
            can_eject: blocked.is_none() && launch.disc.is_some(),
            eject_label: if locked { "Force Eject" } else { "Eject" }.into(),
            why_not: blocked.or(locked.then_some(guesthouse_core::control::DISC_LOCKED)).map(String::from),
        });
    }

    let extras = m
        .extra_disks
        .iter()
        .map(|d| {
            let p = Path::new(&d.path);
            let title =
                p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| d.path.clone());
            // Keep the CLI-only plain VirtIO choice visible, even with no matching chip.
            let title = match d.controller {
                DiskController::Nvme => title,
                other => format!("{title} ({})", other.name()),
            };
            let controller = choose_controller.then_some(match d.controller {
                DiskController::Nvme => DiskControllerVm::Nvme,
                DiskController::VirtioBlkIoThread => DiskControllerVm::VirtioThread,
                DiskController::VirtioBlk => DiskControllerVm::Other,
            });
            ExtraDiskVm { title, path: d.path.clone(), can_grow: false, can_remove: off, controller }
        })
        .collect();
    area.extra_disks = Some(ExtraDisksVm {
        note: if choose_controller && !m.extra_disks.is_empty() {
            "In Linux tests, VirtIO with an I/O thread made small random reads and writes 36% faster. Large sequential transfers varied between runs. Changing controllers changes Linux device names.".into()
        } else {
            "New virtual disks use NVMe by default.".into()
        },
        disks: extras,
        can_add: off,
        why_not: why("Shut down the machine first to change extra disks."),
    });

    let snaps = st.snapshots.get(&m.id).map(|list| map_snapshots(list));
    let blocked = working.or_else(|| storage::snapshot_blocked(app, entry));
    let take_body = match entry.state.as_str() {
        "running" | "paused" => {
            let during =
                if entry.is_running() { "pauses briefly, then keeps running" } else { "stays paused" };
            format!(
                "This saves the disks as they are now. {} {during}. After you go back, the machine boots as after a power cut. The snapshot does not keep running programs or unsaved changes.",
                m.name
            )
        }
        _ => "This saves the disks and firmware settings as they are now.".into(),
    };
    area.snapshots = Some(SnapshotsVm {
        note: "APFS clone snapshots stored inside the machine folder.".into(),
        auto: Some(AutoSnapshotVm {
            on: m.auto_snapshot,
            can_change: off,
            subtitle: "Takes a fallback snapshot automatically before startup if configuration changes."
                .into(),
        }),
        each_start: None,
        snapshots: snaps,
        can_take: blocked.is_none(),
        can_manage: off,
        take_body,
        why_not: blocked
            .or_else(|| {
                (!stopped).then_some("Shut down the machine before reverting or deleting a snapshot.")
            })
            .map(String::from),
    });

    area.copies = Some(CopiesVm {
        can: off,
        why_not: why("Shut down the machine to duplicate or export."),
        throwaway: m.throwaway,
        clean_state_behind: None,
    });

    area.asking = st.asking.as_ref().filter(|(owner, _)| owner == &m.id).map(|(_, ask)| ask.clone());
}

/// The newest first, as Overview names the first row as the latest. The core lists the oldest first.
fn map_snapshots(list: &[SnapshotShown]) -> Vec<SnapshotRowVm> {
    list.iter()
        .rev()
        .map(|s| {
            let size = s
                .own_bytes
                .map(|b| format!(" · {:.1} MB own", b as f64 / (1024.0 * 1024.0)))
                .unwrap_or_default();
            let mut subtitle = format!("ID {}{size}", s.id);
            if let Some(running) = s.running {
                subtitle.push_str(" · While running");
                if !running.flushed {
                    subtitle.push_str(" · Guest disks not flushed");
                }
            }
            subtitle.push_str(&storage::excluded_disks(s));
            SnapshotRowVm {
                tag: s.id.to_string(),
                name: s.name.clone(),
                subtitle,
                automatic: s.name.starts_with("Auto"),
            }
        })
        .collect()
}
