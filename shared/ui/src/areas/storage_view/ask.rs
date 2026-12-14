//! The questions the Storage area asks, drawn inside the card they are about: the GTK app's dialogs for
//! growing a disk, adding and removing one, adding a drive, the step that needs root, a snapshot's
//! name, going back and deleting, and a duplicate.

use super::{THROWAWAY_TEXT, act, button, strong};
use crate::areas::PageCx;
use crate::areas::storage::{OfferedDriveVm, StorageAction, StorageField};
use crate::components::{BtnKind, setting_row, toggle_switch};
use crate::model::UiAction;
use crate::text_input::TextFieldId;
use gpui::{Div, IntoElement, ParentElement, Styled, div, px};

/// The frame of a question: a box set into the card, its title, what it means, then what goes in it.
fn frame(title: &str, body: &str, cx: &PageCx) -> Div {
    let mut frame = div()
        .w_full()
        .rounded(px(9.0))
        .bg(cx.p.surface0)
        .border_1()
        .border_color(cx.p.border_strong)
        .p(px(12.0))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(strong(title, cx));
    if !body.is_empty() {
        frame = frame.child(div().text_size(px(12.0)).text_color(cx.p.subtext).child(body.to_owned()));
    }
    frame
}

/// The question's buttons, at its right: Cancel, then the others.
fn answers(cx: &PageCx, others: impl IntoIterator<Item = Div>) -> Div {
    let cancel = button(cx, "st-ask-cancel", "Cancel", BtnKind::Secondary, true, StorageAction::Cancel);
    div().w_full().flex().justify_end().gap(px(8.0)).child(cancel).children(others)
}

/// A labelled one-line field.
fn field(label: &str, input: impl IntoElement, cx: &PageCx) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(div().text_size(px(12.0)).text_color(cx.p.subtext).child(label.to_owned()))
        .child(input)
}

fn text(cx: &PageCx, id: &'static str, of: StorageField, value: &str, placeholder: &str) -> Div {
    div().w(px(260.0)).child(cx.text_field(id, TextFieldId::Storage(of), value, placeholder))
}

/// Grow the disk (`path` none) or an extra disk to a size typed in GiB.
pub(super) fn grow(path: Option<&str>, smallest: u32, size: &str, cx: &PageCx) -> Div {
    let (title, body) = match path {
        None => (
            "Grow the Disk?",
            "The guest will not use the new space until you extend its volume, which on Windows is in Disk \
             Management. The disk cannot shrink again.",
        ),
        Some(_) => (
            "Grow Virtual Disk?",
            "The guest will not use the new space until you extend its volume. The disk cannot shrink again.",
        ),
    };
    let ok = size.trim().parse::<u32>().is_ok_and(|gib| gib >= smallest);
    frame(title, body, cx)
        .child(field(
            &format!("New Size, in GiB (at least {smallest})"),
            text(cx, "st-grow-size", StorageField::GrowSize, size, &smallest.to_string()),
            cx,
        ))
        .child(answers(cx, [button(cx, "st-ask-grow", "Grow", BtnKind::Danger, ok, StorageAction::Confirm)]))
}

pub(super) fn add_disk(size: &str, folder: &str, cx: &PageCx) -> Div {
    let ok = size.trim().parse::<u32>().is_ok_and(|gib| gib >= 1);
    let choose =
        button(cx, "st-disk-folder", "Choose", BtnKind::Secondary, true, StorageAction::ChooseDiskFolder);
    frame("Add Virtual Disk", "", cx)
        .child(field("Size, in GiB", text(cx, "st-disk-size", StorageField::DiskSize, size, "50"), cx))
        .child(setting_row("Folder", folder, choose.into_any_element(), cx.p))
        .child(answers(
            cx,
            [
                button(
                    cx,
                    "st-ask-attach",
                    "Attach Existing…",
                    BtnKind::Secondary,
                    true,
                    StorageAction::AttachDisk,
                ),
                button(cx, "st-ask-create", "Create Disk", BtnKind::Primary, ok, StorageAction::CreateDisk),
            ],
        ))
}

pub(super) fn remove_disk(path: &str, cx: &PageCx) -> Div {
    let body = format!("Detach {path} from this machine, or delete the qcow2 file too?");
    frame("Remove Virtual Disk?", &body, cx).child(answers(
        cx,
        [
            button(
                cx,
                "st-ask-detach",
                "Detach Only",
                BtnKind::Secondary,
                true,
                StorageAction::RemoveDisk { delete: false },
            ),
            button(
                cx,
                "st-ask-delete-file",
                "Delete File",
                BtnKind::Danger,
                true,
                StorageAction::RemoveDisk { delete: true },
            ),
        ],
    ))
}

/// The drives of this PC, each with Add where it can be given.
pub(super) fn add_drive(offered: Option<&[OfferedDriveVm]>, cx: &PageCx) -> Div {
    let mut frame = frame(
        "Add a Drive",
        "A whole drive, or one partition of it at a time. What this PC is using, and what another machine has, can't be given.",
        cx,
    );
    match offered {
        None => {
            frame =
                frame.child(setting_row("Looking at this PC's drives", "", div().into_any_element(), cx.p))
        }
        Some([]) => frame = frame.child(setting_row("No drive found", "", div().into_any_element(), cx.p)),
        Some(list) => {
            for (n, drive) in list.iter().enumerate() {
                let pick = button(
                    cx,
                    format!("st-pick-drive-{n}"),
                    "Add",
                    BtnKind::Primary,
                    drive.can_pick,
                    StorageAction::PickDrive(drive.id.clone()),
                );
                frame =
                    frame.child(setting_row(&drive.title, &drive.subtitle, pick.into_any_element(), cx.p));
                for (m, part) in drive.partitions.iter().enumerate() {
                    let pick = button(
                        cx,
                        format!("st-pick-part-{n}-{m}"),
                        "Add",
                        BtnKind::Secondary,
                        part.can_pick,
                        StorageAction::PickPartition {
                            drive: drive.id.clone(),
                            partition: part.uuid.clone(),
                        },
                    );
                    let row = setting_row(&part.title, &part.subtitle, pick.into_any_element(), cx.p);
                    frame = frame.child(row.pl(px(20.0)));
                }
            }
        }
    }
    frame.child(answers(cx, []))
}

/// The one step that needs root, with its command to copy.
pub(super) fn drive_access(body: &str, command: &str, cx: &PageCx) -> Div {
    let command_box = div()
        .w_full()
        .rounded(px(7.0))
        .bg(cx.p.card_bg)
        .border_1()
        .border_color(cx.p.border)
        .p(px(10.0))
        .font_family(crate::theme::monospace_family())
        .text_size(px(12.0))
        .text_color(cx.p.text)
        .child(command.to_owned());
    let copy = div().child(crate::components::clickable_btn(
        "st-copy-command",
        "Copy",
        BtnKind::Secondary,
        true,
        cx.p,
        cx.on(UiAction::CopyText(command.to_owned())),
    ));
    let close = button(cx, "st-ask-close", "Close", BtnKind::Primary, true, StorageAction::Cancel);
    frame("One Step Needs Root", body, cx)
        .child(command_box)
        .child(div().w_full().flex().justify_end().gap(px(8.0)).child(copy).child(close))
}

pub(super) fn take_snapshot(name: &str, snaps: &crate::areas::storage::SnapshotsVm, cx: &PageCx) -> Div {
    let ok = snaps.can_take && !name.trim().is_empty();
    frame("Take a Snapshot", &snaps.take_body, cx)
        .child(field("Name", text(cx, "st-snapshot-name", StorageField::SnapshotName, name, ""), cx))
        .child(answers(
            cx,
            [button(cx, "st-ask-take", "Take Snapshot", BtnKind::Primary, ok, StorageAction::Confirm)],
        ))
}

/// A question that only needs a yes, which can't be undone.
pub(super) fn yes_no(title: &str, body: &str, yes: &str, cx: &PageCx) -> Div {
    frame(title, body, cx)
        .child(answers(cx, [button(cx, "st-ask-yes", yes, BtnKind::Danger, true, StorageAction::Confirm)]))
}

pub(super) fn duplicate(
    name: &str,
    cost: Option<&str>,
    throwaway: bool,
    locked: bool,
    delete: bool,
    cx: &PageCx,
) -> Div {
    let body = cost.map_or_else(
        || "Working out what the copy costs".to_owned(),
        |cost| {
            format!(
                "{cost} The copy has its own network address. Its guest and this one each get a new agent token \
                 at their next start."
            )
        },
    );
    let throwaway_switch = toggle_switch(
        "st-copy-throwaway",
        throwaway,
        !locked,
        cx.p,
        cx.on(act(StorageAction::ToggleCopyThrowaway)),
    );
    let delete_switch =
        toggle_switch("st-copy-delete", delete, throwaway, cx.p, cx.on(act(StorageAction::ToggleCopyDelete)));
    let ok = cost.is_some() && !name.trim().is_empty();
    frame("Duplicate", &body, cx)
        .child(field("Name", text(cx, "st-copy-name", StorageField::CopyName, name, ""), cx))
        .child(setting_row("Throwaway", THROWAWAY_TEXT, throwaway_switch.into_any_element(), cx.p))
        .child(setting_row(
            "Delete It Once It Has Stopped",
            "After its first run, the whole copy goes, when the app or guesthouse-vm next looks.",
            delete_switch.into_any_element(),
            cx.p,
        ))
        .child(answers(
            cx,
            [button(cx, "st-ask-duplicate", "Duplicate", BtnKind::Primary, ok, StorageAction::Confirm)],
        ))
}
