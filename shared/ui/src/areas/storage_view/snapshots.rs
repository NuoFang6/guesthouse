//! The Snapshots section: when Guesthouse takes one by itself, then the ones there are.

use super::{Heading, act, ask, button, buttons, explained_row, explained_section, with_why};
use crate::areas::PageCx;
use crate::areas::rows::Explain;
use crate::areas::storage::{EACH_START_CHOICES, SnapshotRowVm, SnapshotsVm, StorageAction, StorageAsk};
use crate::components::{BtnKind, Section, setting_row, toggle_switch};
use gpui::{Div, IntoElement, ParentElement, div};

const HELP: &str = "A snapshot keeps the disk and firmware settings at a point in time. Changes made afterwards \
                    can take up more space until you delete the snapshot.";
const AUTO_TEXT: &str = "Before a start that changes Windows in a way it might not come back from, Guesthouse takes \
                         a snapshot of its own. It replaces the last one, and yours stay. If that start fails, you \
                         can go back to it.";
const EACH_TEXT: &str = "As each start begins, Guesthouse takes a snapshot of its own and keeps the last few, \
                         the number you choose. The oldest goes as a new one comes, and yours stay. If a start \
                         fails, you can go back to the one before it. Each holds what the guest has changed \
                         since, so the disk file is larger for them.";

pub(super) fn section(
    snaps: &SnapshotsVm,
    asking: Option<&StorageAsk>,
    explain: &Explain,
    cx: &PageCx,
) -> Section {
    let take = button(
        cx,
        "st-take-snapshot",
        "Take Snapshot",
        BtnKind::Secondary,
        snaps.can_take,
        StorageAction::TakeSnapshot,
    );
    let note = with_why(&snaps.note, snaps.why_not.as_deref());
    let heading = Heading { id: "st-snapshots", title: "Snapshots", note: &note, info: HELP };
    let mut section = explained_section(heading, explain, take, cx);
    if let Some(StorageAsk::TakeSnapshot { name }) = asking {
        section = section.child(ask::take_snapshot(name, snaps, cx));
    }
    section = section.children(by_itself(snaps, explain, cx));
    let list = snaps.snapshots.as_deref();
    match list {
        None => section = section.child(nothing("Reading the disk", cx)),
        Some([]) => section = section.child(nothing("No snapshots yet", cx)),
        Some(list) => {
            for (n, snap) in list.iter().enumerate() {
                section = section.child(snapshot_row(n, snap, snaps.can_manage, cx));
                section = section.children(question(asking, |tag| tag == snap.tag, cx));
            }
        }
    }
    // A question about one that is not in the list, as while the disk is read again, is still asked.
    section.children(question(asking, |tag| !list.unwrap_or_default().iter().any(|snap| snap.tag == tag), cx))
}

/// The snapshots Guesthouse takes: before a risky change, and before every start.
fn by_itself(snaps: &SnapshotsVm, explain: &Explain, cx: &PageCx) -> Vec<Div> {
    let mut rows = Vec::new();
    if let Some(auto) = &snaps.auto {
        let switch = toggle_switch(
            "st-auto-snapshot",
            auto.on,
            auto.can_change,
            cx.p,
            cx.on(act(StorageAction::ToggleAutoSnapshot)),
        );
        rows.push(explained_row(
            ["st-auto", "Snapshot Before Risky Changes", &auto.subtitle, AUTO_TEXT],
            switch.into_any_element(),
            explain,
            cx,
        ));
    }
    if let Some(each) = &snaps.each_start {
        let counts = EACH_START_CHOICES;
        let labels = counts.map(|kept| if kept == 0 { "Off".to_owned() } else { kept.to_string() });
        let chosen = counts.iter().position(|kept| *kept == each.kept).unwrap_or(usize::MAX);
        let choices = cx.choices("st-each-start", &labels, chosen, each.can_change, |n| {
            act(StorageAction::KeepStartSnapshots(counts[n]))
        });
        rows.push(explained_row(
            ["st-each", "Snapshot Before Every Start", &each.subtitle, EACH_TEXT],
            choices.into_any_element(),
            explain,
            cx,
        ));
    }
    rows
}

/// A snapshot. Its subtitle says when it was taken, and by whom if Guesthouse took it.
fn snapshot_row(n: usize, snap: &SnapshotRowVm, can_manage: bool, cx: &PageCx) -> Div {
    let one = |what: &str, label, action| {
        button(cx, format!("st-snap-{what}-{n}"), label, BtnKind::Secondary, can_manage, action)
    };
    let back = one("back", "Go Back", StorageAction::AskGoBack(snap.tag.clone()));
    let delete = one("delete", "Delete", StorageAction::AskDeleteSnapshot(snap.tag.clone()));
    setting_row(&snap.name, &snap.subtitle, buttons([back, delete]), cx.p)
}

/// The open question about a snapshot whose tag is `about` one, under which it is drawn.
fn question(asking: Option<&StorageAsk>, about: impl Fn(&str) -> bool, cx: &PageCx) -> Option<Div> {
    match asking {
        Some(StorageAsk::GoBack { tag, title, body }) if about(tag) => {
            Some(ask::yes_no(title, body, "Go Back", cx))
        }
        Some(StorageAsk::DeleteSnapshot { tag, title, body }) if about(tag) => {
            Some(ask::yes_no(title, body, "Delete", cx))
        }
        _ => None,
    }
}

/// A row that says there is nothing to list.
pub(super) fn nothing(words: &str, cx: &PageCx) -> Div {
    setting_row(words, "", div().into_any_element(), cx.p)
}
