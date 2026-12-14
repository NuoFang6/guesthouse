//! The Storage area, drawn: the cards it puts on a machine's tabs. The disk's size and the copies go on
//! Overview, where the GTK app has them; the rest on Storage. The questions are `storage_view/ask.rs`.

mod ask;

use super::display_view::rows::{Explain, RowText, row};
use super::placement::CardId;
use super::storage::{DiskControllerVm, StorageAction, StorageArea, StorageAsk};
use super::{Cards, PageCx};
use crate::components::{BtnKind, card, card_header, clickable_btn, setting_row, toggle_switch};
use crate::model::{TabId, UiAction};
use gpui::{
    AnyElement, CursorStyle, Div, FontWeight, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, px,
};

/// Adds the area's cards for `tab` to `out`, below the tab's own.
pub(crate) fn sections(tab: TabId, area: &StorageArea, cx: &PageCx, out: &mut Cards) {
    let asking = area.asking.as_ref();
    let open = area.explained.as_deref();
    out.put(tab, CardId::Disk, || area.disk.as_ref().map(|disk| disk_card(disk, asking, cx)));
    out.put(tab, CardId::Snapshots, || {
        area.snapshots.as_ref().map(|snapshots| snapshots_card(snapshots, asking, open, cx))
    });
    out.put(tab, CardId::VirtualDisks, || {
        area.extra_disks.as_ref().map(|disks| extra_disks_card(disks, asking, open, cx))
    });
    out.put(tab, CardId::HostDrives, || {
        area.drives.as_ref().map(|drives| drives_card(drives, asking, open, cx))
    });
    out.put(tab, CardId::Disc, || area.disc.as_ref().map(|disc| disc_card(disc, cx)));
    out.put(tab, CardId::Copies, || area.copies.as_ref().map(|copies| copies_card(copies, asking, open, cx)));
}

fn act(action: StorageAction) -> UiAction {
    UiAction::Storage(action)
}

/// A button that sends `action`, greyed unless `enabled`.
fn button(
    cx: &PageCx,
    id: impl Into<SharedString>,
    label: &str,
    kind: BtnKind,
    enabled: bool,
    action: StorageAction,
) -> Div {
    div().child(clickable_btn(id, label, kind, enabled, cx.p, cx.on(act(action))))
}

/// Buttons side by side, for a row's end.
fn buttons(items: impl IntoIterator<Item = Div>) -> AnyElement {
    div().flex().items_center().gap(px(6.0)).children(items).into_any_element()
}

/// A card's title with, as GTK's group headers have, an info button before its buttons, and the
/// explanation under it while it is open.
fn header_with_info(
    title: &str,
    (id, text): (&'static str, &str),
    open: Option<&str>,
    cx: &PageCx,
    items: impl IntoIterator<Item = Div>,
) -> Div {
    let p = cx.p;
    let shown = open == Some(id);
    let dot = div()
        .id(id)
        .w(px(17.0))
        .h(px(17.0))
        .rounded_full()
        .border_1()
        .border_color(if shown { p.accent } else { p.border_strong })
        .bg(if shown { p.accent_bg } else { p.surface0 })
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(10.5))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(if shown { p.text } else { p.subtext })
        .cursor(CursorStyle::PointingHand)
        .on_click(cx.on(act(StorageAction::Explain(id.to_owned()))))
        .child("i");
    let end = div().flex().items_center().gap(px(8.0)).child(dot).child(buttons(items));
    let header =
        div().w_full().flex().items_center().justify_between().child(card_header(title, None, p)).child(end);
    let mut out = div().w_full().flex().flex_col().gap(px(8.0)).child(header);
    if shown {
        out = out.child(
            div()
                .w_full()
                .rounded(px(8.0))
                .bg(p.surface0)
                .px(px(10.0))
                .py(px(8.0))
                .text_size(px(12.0))
                .text_color(p.subtext)
                .child(text.to_owned()),
        );
    }
    out
}

/// A row with an info button after its title, as GTK's rows with `explain` have.
fn row_with_info(
    (id, title, subtitle, info): (&str, &str, &str, &str),
    end: AnyElement,
    open: Option<&str>,
    cx: &PageCx,
) -> Div {
    let explain = Explain { open, action: &|id| act(StorageAction::Explain(id)) };
    row(cx, RowText { id, title, subtitle, info }, &explain, Some(end), None)
}

/// The line under a card's title: what the group is, or why it can't change now.
fn note(text: &str, cx: &PageCx) -> Div {
    div().text_size(px(12.0)).text_color(cx.p.subtext).child(text.to_owned())
}

/// Why something is greyed, in the card, as the GTK app says it in a tooltip.
fn why(text: &Option<String>, cx: &PageCx) -> Option<Div> {
    text.as_ref().map(|text| div().text_size(px(11.5)).text_color(cx.p.muted).child(text.clone()))
}

fn disk_card(disk: &super::storage::DiskVm, asking: Option<&StorageAsk>, cx: &PageCx) -> Div {
    let grow = disk.grow_shown.then(|| {
        button(cx, "st-grow-disk", "Grow", BtnKind::Secondary, disk.can_grow, StorageAction::AskGrowDisk)
    });
    // GTK has the row among the machine's figures, under its name: one row, with no title of its own.
    let mut card = card(cx.p)
        .child(setting_row(&disk.title, &disk.subtitle, buttons(grow), cx.p).border_t_0().pt_0())
        .children(why(&disk.why_not, cx));
    if let Some(StorageAsk::Grow { path: None, smallest, size }) = asking {
        card = card.child(ask::grow(None, *smallest, size, cx));
    }
    card
}

fn disc_card(disc: &super::storage::DiscVm, cx: &PageCx) -> Div {
    let choose = disc.choose_shown.then(|| {
        button(cx, "st-choose-iso", "Choose", BtnKind::Secondary, disc.can_choose, StorageAction::ChooseIso)
    });
    let eject =
        button(cx, "st-eject", &disc.eject_label, BtnKind::Secondary, disc.can_eject, StorageAction::Eject);
    card(cx.p)
        .child(card_header("Disc", None, cx.p))
        .child(setting_row(&disc.title, &disc.subtitle, buttons(choose.into_iter().chain([eject])), cx.p))
        .children(why(&disc.why_not, cx))
}

fn drives_card(
    drives: &super::storage::DrivesVm,
    asking: Option<&StorageAsk>,
    open: Option<&str>,
    cx: &PageCx,
) -> Div {
    let add =
        button(cx, "st-add-drive", "Add Drive", BtnKind::Secondary, drives.can_add, StorageAction::AddDrive);
    let mut card = card(cx.p)
        .child(header_with_info("Drives of This PC", ("st-drives-info", DRIVES_HELP), open, cx, [add]))
        .child(note(&drives.note, cx))
        .children(why(&drives.why_not, cx));
    for (n, drive) in drives.drives.iter().enumerate() {
        let access = drive.needs_access.then(|| {
            let id = drive.id.clone();
            button(
                cx,
                format!("st-drive-access-{n}"),
                "Give Access",
                BtnKind::Secondary,
                true,
                StorageAction::GiveAccess(id),
            )
        });
        // On a drive the guest has some partitions of, its own Remove takes them all.
        let remove_label = if drive.partitions.is_empty() { "Remove" } else { "Remove All" };
        let remove = button(
            cx,
            format!("st-drive-remove-{n}"),
            remove_label,
            BtnKind::Ghost,
            true,
            StorageAction::RemoveDrive(drive.id.clone()),
        );
        card = card.child(setting_row(
            &drive.title,
            &drive.subtitle,
            buttons(access.into_iter().chain([remove])),
            cx.p,
        ));
        for (m, part) in drive.partitions.iter().enumerate() {
            let remove = button(
                cx,
                format!("st-part-remove-{n}-{m}"),
                "Remove",
                BtnKind::Ghost,
                true,
                StorageAction::RemovePartition { drive: drive.id.clone(), partition: part.uuid.clone() },
            );
            card = card.child(setting_row(&part.title, &part.uuid, buttons([remove]), cx.p).pl(px(20.0)));
        }
    }
    match asking {
        Some(StorageAsk::AddDrive { offered }) => card.child(ask::add_drive(offered.as_deref(), cx)),
        Some(StorageAsk::DriveAccess { body, command }) => card.child(ask::drive_access(body, command, cx)),
        _ => card,
    }
}

fn extra_disks_card(
    disks: &super::storage::ExtraDisksVm,
    asking: Option<&StorageAsk>,
    open: Option<&str>,
    cx: &PageCx,
) -> Div {
    let add =
        button(cx, "st-add-disk", "Add Disk", BtnKind::Secondary, disks.can_add, StorageAction::AddDisk);
    let mut card = card(cx.p)
        .child(header_with_info("Virtual Disks", ("st-disks-info", DISKS_HELP), open, cx, [add]))
        .child(note(&disks.note, cx))
        .children(why(&disks.why_not, cx));
    for (n, disk) in disks.disks.iter().enumerate() {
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
            BtnKind::Ghost,
            disk.can_remove,
            StorageAction::AskRemoveDisk(disk.path.clone()),
        );
        card = card.child(setting_row(&disk.title, &disk.path, buttons([grow, remove]), cx.p));
        if let Some(controller) = disk.controller {
            let selected = match controller {
                DiskControllerVm::Nvme => 0,
                DiskControllerVm::VirtioThread => 1,
                DiskControllerVm::Other => usize::MAX,
            };
            card = card.child(cx.choices(
                &format!("st-controller-{n}"),
                &["NVMe (default)".into(), "VirtIO block with an I/O thread".into()],
                selected,
                true,
                |choice| {
                    act(StorageAction::SetDiskController { path: disk.path.clone(), io_thread: choice == 1 })
                },
            ));
        }
    }
    match asking {
        Some(StorageAsk::Grow { path: Some(path), smallest, size }) => {
            card.child(ask::grow(Some(path), *smallest, size, cx))
        }
        Some(StorageAsk::AddDisk { size, folder }) => card.child(ask::add_disk(size, folder, cx)),
        Some(StorageAsk::RemoveDisk { path }) => card.child(ask::remove_disk(path, cx)),
        _ => card,
    }
}

fn snapshots_card(
    snaps: &super::storage::SnapshotsVm,
    asking: Option<&StorageAsk>,
    open: Option<&str>,
    cx: &PageCx,
) -> Div {
    let take = button(
        cx,
        "st-take-snapshot",
        "Take Snapshot",
        BtnKind::Secondary,
        snaps.can_take,
        StorageAction::TakeSnapshot,
    );
    let mut card = card(cx.p)
        .child(header_with_info("Snapshots", ("st-snapshots-info", SNAPSHOTS_HELP), open, cx, [take]))
        .child(note(&snaps.note, cx))
        .children(why(&snaps.why_not, cx));
    if let Some(auto) = &snaps.auto {
        let switch = toggle_switch(
            "st-auto-snapshot",
            auto.on,
            auto.can_change,
            cx.p,
            cx.on(act(StorageAction::ToggleAutoSnapshot)),
        );
        let words = ("st-auto", "Snapshot Before Risky Changes", auto.subtitle.as_str(), AUTO_NOTE);
        card = card.child(row_with_info(words, switch.into_any_element(), open, cx));
    }
    if let Some(each) = &snaps.each_start {
        let counts = super::storage::EACH_START_CHOICES;
        let labels: Vec<String> =
            counts.iter().map(|kept| if *kept == 0 { "Off".to_owned() } else { kept.to_string() }).collect();
        let chosen = counts.iter().position(|kept| *kept == each.kept).unwrap_or(usize::MAX);
        let chips = cx.choices("st-each-start", &labels, chosen, each.can_change, |n| {
            act(StorageAction::KeepStartSnapshots(counts[n]))
        });
        let words = ("st-each", "Snapshot Before Every Start", each.subtitle.as_str(), EACH_NOTE);
        card = card.child(row_with_info(words, chips.into_any_element(), open, cx));
    }
    match &snaps.snapshots {
        // One line each, not a row: a row keeps room for a subtitle and a control these don't have.
        None => card = card.children(why(&Some("Reading the disk".to_owned()), cx)),
        Some(list) if list.is_empty() => card = card.children(why(&Some("None yet".to_owned()), cx)),
        Some(list) => {
            for (n, snap) in list.iter().enumerate() {
                let back = button(
                    cx,
                    format!("st-snap-back-{n}"),
                    "Go Back",
                    BtnKind::Secondary,
                    snaps.can_manage,
                    StorageAction::AskGoBack(snap.tag.clone()),
                );
                let delete = button(
                    cx,
                    format!("st-snap-delete-{n}"),
                    "Delete",
                    BtnKind::Ghost,
                    snaps.can_manage,
                    StorageAction::AskDeleteSnapshot(snap.tag.clone()),
                );
                // GTK marks Guesthouse's own with an icon; its subtitle says who took it.
                card = card.child(setting_row(&snap.name, &snap.subtitle, buttons([back, delete]), cx.p));
            }
        }
    }
    match asking {
        Some(StorageAsk::TakeSnapshot { name }) => card.child(ask::take_snapshot(name, snaps, cx)),
        Some(StorageAsk::GoBack { title, body, .. }) => card.child(ask::yes_no(title, body, "Go Back", cx)),
        Some(StorageAsk::DeleteSnapshot { title, body, .. }) => {
            card.child(ask::yes_no(title, body, "Delete", cx))
        }
        _ => card,
    }
}

fn copies_card(
    copies: &super::storage::CopiesVm,
    asking: Option<&StorageAsk>,
    open: Option<&str>,
    cx: &PageCx,
) -> Div {
    let duplicate =
        button(cx, "st-duplicate", "Duplicate…", BtnKind::Secondary, copies.can, StorageAction::Duplicate);
    let throwaway = toggle_switch(
        "st-throwaway",
        copies.throwaway,
        copies.can,
        cx.p,
        cx.on(act(StorageAction::ToggleThrowaway)),
    );
    let export = button(cx, "st-export", "Export…", BtnKind::Secondary, copies.can, StorageAction::Export);
    // A card of its own on the Storage tab, so it has a title.
    let mut card = card(cx.p)
        .child(card_header("Copies", None, cx.p))
        .children(why(&copies.why_not, cx))
        .child(setting_row("Duplicate", "A copy with a disk of its own", buttons([duplicate]), cx.p));
    if let Some(StorageAsk::Duplicate { name, cost, throwaway, throwaway_locked, delete }) = asking {
        card = card.child(ask::duplicate(name, cost.as_deref(), *throwaway, *throwaway_locked, *delete, cx));
    }
    let words = ("st-throwaway-row", "Throwaway", "Starts clean every time", THROWAWAY_TEXT);
    card = card.child(row_with_info(words, throwaway.into_any_element(), open, cx));
    if let Some(behind) = &copies.clean_state_behind {
        let refresh = button(
            cx,
            "st-refresh-clean",
            "Refresh Clean State",
            BtnKind::Secondary,
            copies.can,
            StorageAction::RefreshCleanState,
        );
        // GTK says what Refresh does in the button's tooltip.
        card = card.child(row_with_info(
            ("st-clean", "Clean State", behind, REFRESH_NOTE),
            buttons([refresh]),
            open,
            cx,
        ));
    }
    let words = ("st-export-row", "Export", "One file, with its password inside", EXPORT_NOTE);
    card.child(row_with_info(words, buttons([export]), open, cx))
}

/// The GTK app's longer words for Throwaway and Export, which it shows behind an info button.
pub(crate) const THROWAWAY_TEXT: &str = "Starts clean every time, and what it writes to its disk is gone when it \
                                         shuts down. Its shared folder and host drives keep what is written to them.";
const EXPORT_NOTE: &str = "One file with its disk and settings, for Guesthouse on another PC. It holds the guest's \
                           password and agent token, so keep it as safe as the machine.";
const REFRESH_NOTE: &str = "Starts it once with its changes kept, so NVIDIA's driver in it is brought up to this \
                            PC's, shuts it down, and makes that its clean state. If that fails, the old one stays.";

/// A small bold line, for a question's title.
pub(crate) fn strong(text: &str, cx: &PageCx) -> Div {
    div().text_size(px(13.0)).font_weight(FontWeight::SEMIBOLD).text_color(cx.p.text).child(text.to_owned())
}

/// GTK's info texts for the Storage page's groups and the risky-change snapshot.
const SNAPSHOTS_HELP: &str = "A snapshot keeps the disk and firmware settings at a point in time. Changes made afterwards can take up more space until you delete the snapshot.";
const DRIVES_HELP: &str = "Disks of this PC, whole or some of their partitions. The guest can read and write what it \
                           has, and this PC can't use that while the machine runs. Partitions of one drive go to the \
                           guest as one disk with only those on it, in their places. Changes apply the next time the \
                           VM starts.";
const DISKS_HELP: &str =
    "An extra disk gives the guest more storage. Check which disks a snapshot includes before going back.";
const EACH_NOTE: &str = "As each start begins, Guesthouse takes a snapshot of its own and keeps the last few, \
                         the number you choose. The oldest goes as a new one comes, and yours stay. If a start \
                         fails, you can go back to the one before it. Each holds what the guest has changed \
                         since, so the disk file is larger for them.";
const AUTO_NOTE: &str = "Before a start that changes Windows in a way it might not come back from, Guesthouse takes \
                         a snapshot of its own. It replaces the last one, and yours stay. If that start fails, you \
                         can go back to it.";
