//! What a machine has beside its disk: extra disks, which are files, and drives of this PC or some
//! of their partitions.

use super::snapshots::nothing;
use super::{Heading, act, ask, button, buttons, explained_section, with_why};
use crate::areas::PageCx;
use crate::areas::rows::Explain;
use crate::areas::storage::{
    DiskControllerVm, DriveRowVm, DrivesVm, ExtraDiskVm, ExtraDisksVm, StorageAction, StorageAsk,
};
use crate::components::{BtnKind, Section, setting_row};
use gpui::{Div, IntoElement, ParentElement, Styled, px};

/// How far a partition's row is set in under its drive's.
pub(super) const PARTITION_INDENT: f32 = 20.0;

const DISKS_HELP: &str =
    "An extra disk gives the guest more storage. Check which disks a snapshot includes before going back.";
const DRIVES_HELP: &str = "Disks of this PC, whole or some of their partitions. The guest can read and write what it \
                           has, and this PC can't use that while the machine runs. Partitions of one drive go to the \
                           guest as one disk with only those on it, in their places. Changes apply the next time the \
                           VM starts.";

/// The Virtual Disks section. A question about one of them is under its row.
pub(super) fn virtual_disks(
    disks: &ExtraDisksVm,
    asking: Option<&StorageAsk>,
    explain: &Explain,
    cx: &PageCx,
) -> Section {
    let add =
        button(cx, "st-add-disk", "Add Disk", BtnKind::Secondary, disks.can_add, StorageAction::AddDisk);
    let note = with_why(&disks.note, disks.why_not.as_deref());
    let heading = Heading { id: "st-disks", title: "Virtual Disks", note: &note, info: DISKS_HELP };
    let mut section = explained_section(heading, explain, add, cx);
    if let Some(StorageAsk::AddDisk { size, folder }) = asking {
        section = section.child(ask::add_disk(size, folder, cx));
    }
    if disks.disks.is_empty() {
        section = section.child(nothing("No extra disks yet", cx));
    }
    for (n, disk) in disks.disks.iter().enumerate() {
        section = section
            .child(disk_row(n, disk, cx))
            .children(disk.controller.map(|now| controller(n, &disk.path, now, cx)))
            .children(question(asking, |path| path == disk.path, cx));
    }
    // A question about one that is no longer in the list is still asked.
    section.children(question(asking, |path| !disks.disks.iter().any(|disk| disk.path == path), cx))
}

fn disk_row(n: usize, disk: &ExtraDiskVm, cx: &PageCx) -> Div {
    let grow = button(
        cx,
        format!("st-extra-grow-{n}"),
        "Grow",
        BtnKind::Secondary,
        disk.can_grow,
        StorageAction::AskGrowExtra(disk.path.clone()),
    );
    let remove = button(
        cx,
        format!("st-extra-remove-{n}"),
        "Remove",
        BtnKind::Secondary,
        disk.can_remove,
        StorageAction::AskRemoveDisk(disk.path.clone()),
    );
    setting_row(&disk.title, &disk.path, buttons([grow, remove]), cx.p)
}

/// How the disk above it is attached.
fn controller(n: usize, path: &str, now: DiskControllerVm, cx: &PageCx) -> Div {
    let labels = ["NVMe (default)", "VirtIO block with an I/O thread"].map(String::from);
    let chosen = match now {
        DiskControllerVm::Nvme => 0,
        DiskControllerVm::VirtioThread => 1,
        DiskControllerVm::Other => usize::MAX,
    };
    let choices = cx.choices(&format!("st-controller-{n}"), &labels, chosen, true, |choice| {
        act(StorageAction::SetDiskController { path: path.to_owned(), io_thread: choice == 1 })
    });
    setting_row("Controller", "", choices.into_any_element(), cx.p).pl(px(PARTITION_INDENT))
}

/// The open question about an extra disk whose path is `about` one.
fn question(asking: Option<&StorageAsk>, about: impl Fn(&str) -> bool, cx: &PageCx) -> Option<Div> {
    match asking {
        Some(StorageAsk::Grow { path: Some(path), smallest, size }) if about(path) => {
            Some(ask::grow(Some(path), *smallest, size, cx))
        }
        Some(StorageAsk::RemoveDisk { path }) if about(path) => Some(ask::remove_disk(path, cx)),
        _ => None,
    }
}

/// The Drives of This PC section.
pub(super) fn host_drives(
    all: &DrivesVm,
    asking: Option<&StorageAsk>,
    explain: &Explain,
    cx: &PageCx,
) -> Section {
    let add =
        button(cx, "st-add-drive", "Add Drive", BtnKind::Secondary, all.can_add, StorageAction::AddDrive);
    let note = with_why(&all.note, all.why_not.as_deref());
    let heading = Heading { id: "st-drives", title: "Drives of This PC", note: &note, info: DRIVES_HELP };
    let mut section = explained_section(heading, explain, add, cx);
    match asking {
        Some(StorageAsk::AddDrive { offered }) => {
            section = section.child(ask::add_drive(offered.as_deref(), cx));
        }
        Some(StorageAsk::DriveAccess { body, command }) => {
            section = section.child(ask::drive_access(body, command, cx));
        }
        _ => {}
    }
    if all.drives.is_empty() {
        section = section.child(nothing("No drives added", cx));
    }
    for (n, drive) in all.drives.iter().enumerate() {
        section = section.children(drive_rows(n, drive, cx));
    }
    section
}

/// A drive's row, and one for each partition of it the guest has.
fn drive_rows(n: usize, drive: &DriveRowVm, cx: &PageCx) -> Vec<Div> {
    let access = drive.needs_access.then(|| {
        button(
            cx,
            format!("st-drive-access-{n}"),
            "Give Access",
            BtnKind::Secondary,
            true,
            StorageAction::GiveAccess(drive.id.clone()),
        )
    });
    // On a drive the guest has some partitions of, its own Remove takes them all.
    let label = if drive.partitions.is_empty() { "Remove" } else { "Remove All" };
    let remove = button(
        cx,
        format!("st-drive-remove-{n}"),
        label,
        BtnKind::Secondary,
        true,
        StorageAction::RemoveDrive(drive.id.clone()),
    );
    let end = buttons(access.into_iter().chain([remove]));
    let mut rows = vec![setting_row(&drive.title, &drive.subtitle, end, cx.p)];
    rows.extend(drive.partitions.iter().enumerate().map(|(m, part)| {
        let remove = button(
            cx,
            format!("st-part-remove-{n}-{m}"),
            "Remove",
            BtnKind::Secondary,
            true,
            StorageAction::RemovePartition { drive: drive.id.clone(), partition: part.uuid.clone() },
        );
        setting_row(&part.title, &part.uuid, remove, cx.p).pl(px(PARTITION_INDENT))
    }));
    rows
}
