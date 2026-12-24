//! The Windows app's Storage page: the disk, the folders shared with the machine and its snapshots, or
//! for a machine on a physical drive what the service found on it. The folders wait in the window's
//! note of unsaved changes, which saves them; the rest is done when it is pressed.

use crate::areas::PageCx;
use crate::components::{
    BtnKind, Section, chip, clickable_btn, notice_banner, row_words, section, section_block, setting_row,
    stepper, toggle_switch,
};
use crate::model::{MachineVm, SharedFolderVm, SnapshotVm, StorageVm, UiAction};
use crate::tabs::page_column;
use crate::text_input::TextFieldId;
use crate::theme::Palette;
use gpui::{AnyElement, Div, IntoElement, ParentElement, SharedString, Styled, div, px};

/// A disk grows by this much at a time, and to no more than the most, both in GB.
const DISK_STEP: i32 = 16;
const DISK_MOST: u32 = 2048;
/// The least size offered for a disk whose own isn't known, and for any disk.
const DISK_UNKNOWN: u32 = 24;
const DISK_LEAST: u32 = 16;

const LABEL_WIDTH: f32 = 220.0;

/// Draws the Storage page.
pub(crate) fn render_storage(m: &MachineVm, cx: &PageCx) -> Div {
    let st = &m.storage;
    if m.is_drive {
        return page_column().child(partitions(st, cx)).child(on_its_system(st, cx));
    }
    page_column().child(disk(st, cx)).child(shared_folders(st, cx)).child(snapshots(st, cx))
}

/// A row's controls side by side.
fn controls() -> Div {
    div().flex().flex_wrap().items_center().justify_end().gap(px(6.0))
}

fn button(
    id: impl Into<SharedString>,
    label: &str,
    enabled: bool,
    action: UiAction,
    cx: &PageCx,
) -> AnyElement {
    let p = cx.p;
    clickable_btn(id, label, BtnKind::Secondary, enabled, p, cx.on(action)).into_any_element()
}

fn problem(why: Option<&String>, p: &Palette) -> Option<Div> {
    why.map(|why| section_block(p).child(notice_banner(why, true, p)))
}

/// Why nothing in a section can be changed now: what the machine must be off for.
fn locked(st: &StorageVm, to: &str) -> String {
    if st.can_edit { String::new() } else { format!("The machine must be off to {to}.") }
}

fn disk(st: &StorageVm, cx: &PageCx) -> Section {
    let p = cx.p;
    // A disk never shrinks.
    let least = st.disk_current_gb.unwrap_or(DISK_UNKNOWN).max(DISK_LEAST);
    let size = controls()
        .child(stepper(
            "st-disk-step",
            &format!("{} GB", st.disk_gb),
            st.can_edit && st.disk_gb > least,
            st.can_edit && st.disk_gb < DISK_MOST,
            p,
            cx.on(UiAction::StorageDeltaDisk(-DISK_STEP)),
            cx.on(UiAction::StorageDeltaDisk(DISK_STEP)),
        ))
        .child(clickable_btn(
            "st-grow",
            "Grow Disk",
            BtnKind::Primary,
            st.can_grow,
            p,
            cx.on(UiAction::GrowDisk),
        ));
    let folder = controls()
        .child(button("st-move", "Move…", st.can_move, UiAction::MoveDisks, cx))
        .child(button("st-move-default", "Default Place", st.can_move, UiAction::MoveDisksDefault, cx));
    let copy =
        controls().child(button("st-copy", "Duplicate", st.can_duplicate, UiAction::DuplicateMachine, cx));
    section("Disk", p)
        .note(&locked(st, "change its disk"))
        .child(setting_row("Virtual Disk", &st.disk_current_label, size.into_any_element(), p))
        .child(setting_row("Disk Folder", &st.disk_folder, folder.into_any_element(), p))
        .child(setting_row(
            "Duplicate",
            "A second machine like this one, with its disks and snapshots",
            copy.into_any_element(),
            p,
        ))
        .children(problem(st.disk_problem.as_ref(), p))
}

fn shared_folders(st: &StorageVm, cx: &PageCx) -> Section {
    let p = cx.p;
    let mut out = section("Shared Folders", p)
        .note(&format!(
            "Folders of this PC that the machine sees over VirtioFS. {}",
            locked(st, "change them")
        ))
        .right(button("st-add-share", "Add Folder…", st.can_edit, UiAction::AddSharedFolder, cx));
    if st.shares.is_empty() {
        out = out.child(section_block(p).child(row_words("No shared folders yet", "", p)));
    }
    out.children(st.shares.iter().map(|share| folder_row(share, st.can_edit, cx)))
        .children(problem(st.shares_problem.as_ref(), p))
}

fn folder_row(share: &SharedFolderVm, can_edit: bool, cx: &PageCx) -> Div {
    let p = cx.p;
    let n = share.index;
    let read_only = toggle_switch(
        SharedString::from(format!("st-ro-share-{n}")),
        share.read_only,
        can_edit,
        p,
        cx.on(UiAction::ToggleShareReadOnly(n)),
    );
    let path = if share.host_path.is_empty() { "No folder chosen yet" } else { &share.host_path };
    let end = controls()
        .child(button(format!("st-br-share-{n}"), "Browse…", can_edit, UiAction::BrowseShareRow(n), cx))
        .child(button(
            format!("st-rm-share-{n}"),
            "Remove",
            can_edit,
            UiAction::RemoveSharedFolder(n.to_string()),
            cx,
        ))
        .child(div().ml(px(8.0)).text_size(px(12.5)).text_color(p.subtext).child("Read Only"))
        .child(read_only);
    setting_row(&share.name, path, end.into_any_element(), p)
}

fn snapshots(st: &StorageVm, cx: &PageCx) -> Section {
    let p = cx.p;
    let label = cx.text_field(
        "st-snap-name",
        TextFieldId::SnapshotName,
        &st.snapshot_name_input,
        "Such as Clean state",
    );
    let take = controls().child(div().w(px(LABEL_WIDTH)).child(label)).child(clickable_btn(
        "st-take-snap",
        if st.snapshot_busy { "Saving…" } else { "Save Snapshot" },
        BtnKind::Primary,
        st.can_snapshot && !st.snapshot_busy,
        p,
        cx.on(UiAction::TakeSnapshot),
    ));
    section("Snapshots", p)
        .note(&format!(
            "Saved states of the disk, to go back to. {}",
            locked(st, "save one or go back to one")
        ))
        .child(setting_row("New Snapshot", "Give it a name to save it.", take.into_any_element(), p))
        .children(st.snapshots.iter().map(|snapshot| snapshot_row(snapshot, st, cx)))
}

fn snapshot_row(snapshot: &SnapshotVm, st: &StorageVm, cx: &PageCx) -> Div {
    let p = cx.p;
    let name = &snapshot.name;
    let end = controls()
        .child(button(
            format!("st-restore-{name}"),
            "Restore",
            st.can_rollback && !st.snapshot_busy,
            UiAction::RestoreSnapshot(name.clone()),
            cx,
        ))
        .child(clickable_btn(
            SharedString::from(format!("st-del-snap-{name}")),
            "Delete",
            BtnKind::Danger,
            !st.snapshot_busy,
            p,
            cx.on(UiAction::DeleteSnapshot(name.clone())),
        ));
    let about = format!("{} · {}", snapshot.created_label, snapshot.size_label);
    setting_row(name, &about, end.into_any_element(), p)
}

/// What a machine on a physical drive runs from.
fn partitions(st: &StorageVm, cx: &PageCx) -> Section {
    let p = cx.p;
    let summary = st.drive_summary.as_deref().unwrap_or_default();
    let confirm = clickable_btn(
        "st-drv-confirm",
        if st.drive_unconfirmed { "Confirm Drive…" } else { "Confirm Again…" },
        if st.drive_unconfirmed { BtnKind::Primary } else { BtnKind::Secondary },
        st.drive_can_confirm,
        p,
        cx.on(UiAction::ConfirmDrive),
    );
    section("Physical Drive", p)
        .note("A machine on a drive has no virtual disk, snapshots or shared folders.")
        .child(setting_row("Partitions", summary, confirm.into_any_element(), p))
}

/// What Guesthouse has put in the system on the drive, and what puts it there or takes it out.
fn on_its_system(st: &StorageVm, cx: &PageCx) -> Section {
    let p = cx.p;
    // How the check came out, as the host counts it: supported, not known, not supported.
    let (words, fill) = match st.drive_check_tone {
        1 => (p.green, p.green_bg),
        2 => (p.amber, p.amber_bg),
        3 => (p.red, p.red_bg),
        _ => (p.subtext, p.surface0),
    };
    let badge =
        st.drive_check_badge.as_ref().map(|badge| chip(p).bg(fill).text_color(words).child(badge.clone()));
    let ask = |remove| UiAction::AskDriveSetup { remove };
    let end = controls().children(badge).child(button(
        "st-drv-recheck",
        "Look Again",
        st.drive_can_recheck,
        UiAction::RecheckDrive,
        cx,
    ));
    let set_up = clickable_btn(
        "st-drv-setup",
        "Set Up for Guesthouse…",
        BtnKind::Primary,
        st.drive_can_setup,
        p,
        cx.on(ask(false)),
    );
    let remove = button("st-drv-remove", "Remove Guesthouse…", st.drive_can_remove, ask(true), cx);
    section("Guesthouse in Its System", p)
        .child(setting_row(
            "What Is Installed",
            st.drive_check_line.as_deref().unwrap_or_default(),
            end.into_any_element(),
            p,
        ))
        .child(section_block(p).child(controls().child(remove).child(set_up)))
}
