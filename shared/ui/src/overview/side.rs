//! Beside the machine's screen: what it is made of, how much of this computer's memory it takes,
//! and the ways into it.

use crate::areas::PageCx;
use crate::components::{BtnKind, DivWhenExt, clickable_btn, surface, tip};
use crate::icons::{self, Icon};
use crate::local::{Act, Local};
use crate::menu::take_snapshot;
use crate::model::{MachineVm, MemoryShareVm, TabId, UiAction};
use gpui::{
    CursorStyle, Div, FontWeight, InteractiveElement, IntoElement, ParentElement, Rgba, Role, SharedString,
    Stateful, StatefulInteractiveElement, Styled, div, img, px, relative,
};

/// The card of facts: its rows neither crowd nor drift apart, whatever the window's height.
const SPECS_LEAST: f32 = 138.0;
const SPECS_MOST: f32 = 268.0;
/// The memory card's height, and a row of the ways in's.
const MEMORY: (f32, f32) = (112.0, 104.0);
const WAY: (f32, f32) = (56.0, 39.0);
const WAYS_PAD: f32 = 10.0;
/// How strong the machine's part of the memory bar is while it is off, and holds none of it yet.
const WOULD_TAKE: f32 = 0.45;
/// The host needs this much for itself when a machine starts.
const SPARE_LEAST: u64 = 2 * 1024;

/// A way into the machine, or something else that is one press away.
pub(super) struct Way {
    pub id: String,
    pub title: String,
    pub about: String,
    pub button: &'static str,
    pub enabled: bool,
    pub acts: Vec<Act>,
}

impl Way {
    fn new(id: impl Into<String>, title: &str, about: &str, button: &'static str, action: UiAction) -> Self {
        Self {
            id: id.into(),
            title: title.to_owned(),
            about: about.to_owned(),
            button,
            enabled: true,
            acts: vec![Act::Send(action)],
        }
    }
}

/// Every way into `m`, the most used first.
fn ways(m: &MachineVm) -> Vec<Way> {
    let copy = |id: String, title: &str, text: &str| {
        Way::new(id, title, text, "Copy", UiAction::CopyText(text.to_owned()))
    };
    let mut ways = Vec::new();
    if m.is_windows && (m.can_rdp || !m.rdp_note.is_empty()) {
        let mut way = Way::new("rdp", "Remote Desktop", &m.rdp_note, "Open", UiAction::OpenRemoteDesktop);
        way.enabled = m.can_rdp;
        ways.push(way);
    }
    if !m.is_windows {
        for (n, (title, command)) in m.ssh_lines.iter().enumerate() {
            ways.push(copy(format!("ssh-{n}"), title, command));
        }
    }
    if let Some(account) = &m.credentials {
        ways.push(copy("user".into(), "User", &account.user));
        ways.push(copy("password".into(), "Password", &account.password));
    } else if !m.no_account {
        ways.push(Way::new("sign-in", "Sign-in", "Its user and password", "Show", UiAction::ShowSignIn));
    }
    if let Some((acts, can)) = take_snapshot(m) {
        ways.push(Way {
            id: "snapshot".into(),
            title: "Snapshots".into(),
            about: latest_snapshot(m),
            button: "Take",
            enabled: can,
            acts,
        });
    }
    ways
}

/// The newest snapshot's name; nothing while the disk is still being read for them.
fn latest_snapshot(m: &MachineVm) -> String {
    let latest = match &m.areas.storage.snapshots {
        Some(area) => match &area.snapshots {
            Some(rows) => rows.first().map(|row| &row.name),
            None => return String::new(),
        },
        None => m.storage.snapshots.first().map(|snapshot| &snapshot.name),
    };
    latest.map_or_else(|| "None yet".to_owned(), |name| format!("Latest: {name}"))
}

/// How many of `count` ways in fit under the other cards in a column `height` tall.
fn ways_that_fit(count: usize, height: f32, memory: bool, short: bool, gap: f32) -> usize {
    let pick = |(tall, low): (f32, f32)| if short { low } else { tall };
    let over = SPECS_LEAST + gap + if memory { pick(MEMORY) + gap } else { 0.0 } + WAYS_PAD;
    let room = ((height - over) / pick(WAY)).floor().max(1.0) as usize;
    count.min(room)
}

/// The column, `height` tall, and the ways in it has no room for.
pub(super) fn render_side(m: &MachineVm, height: f32, cx: &PageCx) -> (Div, Vec<Way>) {
    let gap = cx.room.gap();
    let mut ways = ways(m);
    let fit = ways_that_fit(ways.len(), height, m.memory.is_some(), cx.room.short(), gap);
    let left_over = ways.split_off(fit);
    let column = div()
        .w(px(cx.room.side()))
        .h_full()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .gap(px(gap))
        .child(specs(m, cx))
        .children(m.memory.map(|memory| memory_card(m, memory, cx)))
        .children((!ways.is_empty()).then(|| ways_card(ways, cx)));
    (column, left_over)
}

fn specs(m: &MachineVm, cx: &PageCx) -> Div {
    let s = &m.specs;
    let rows = [
        (Icon::Graphics, "Graphics", &s.graphics, TabId::Display),
        (Icon::Processor, "Processor", &s.processor, TabId::Hardware),
        (Icon::Memory, "Memory", &s.memory, TabId::Hardware),
        (Icon::Disk, "Disk", &s.disk, TabId::Storage),
        (Icon::Network, "Network", &s.network, TabId::Network),
    ];
    let mut card = surface(cx.p)
        .flex_1()
        .min_h(px(SPECS_LEAST))
        .max_h(px(SPECS_MOST))
        .px(px(6.0))
        .py(px(4.0))
        .flex()
        .flex_col();
    for (icon, label, value, tab) in rows {
        if !value.is_empty() {
            card = card.child(spec(icon, label, value, tab, cx));
        }
    }
    card
}

/// One fact; a click goes to the page that changes it.
fn spec(icon: Icon, label: &'static str, value: &str, tab: TabId, cx: &PageCx) -> impl IntoElement {
    let p = cx.p;
    let hover = p.surface0;
    // A host without a Display page has the card on Hardware.
    let tab = if cx.model.tabs().contains(&tab) { tab } else { TabId::Hardware };
    div()
        .id(label)
        .role(Role::Button)
        .aria_label(format!("{label}: {value}"))
        .flex_1()
        .min_h(px(25.0))
        .pl(px(11.0))
        .pr(px(9.0))
        .rounded(px(13.0))
        .flex()
        .items_center()
        .gap(px(11.0))
        .cursor(CursorStyle::PointingHand)
        .hover(move |s| s.bg(hover))
        .on_click(cx.on(UiAction::SelectTab(tab)))
        .child(img(icons::line(icon, 17.0, p.muted)).size(px(17.0)).flex_shrink_0())
        .child(div().flex_shrink_0().text_color(p.subtext).child(label))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_right()
                .font_weight(FontWeight::MEDIUM)
                .truncate()
                .child(value.to_owned()),
        )
        .child(img(icons::line(Icon::ChevronRight, 10.0, p.muted)).size(px(10.0)).flex_shrink_0())
}

/// MiB as people say it: `16 GB`, `6.2 GB`.
pub(crate) fn gigabytes(mib: u64) -> String {
    let tenths = (mib * 10 + 512) / 1024;
    if tenths.is_multiple_of(10) {
        format!("{} GB", tenths / 10)
    } else {
        format!("{:.1} GB", tenths as f64 / 10.0)
    }
}

/// What the memory card says of the machine, and whether that is a warning.
fn memory_words(memory: MemoryShareVm, off: bool) -> (String, bool) {
    let taken = memory.host + memory.others + memory.machine;
    let left = memory.total.saturating_sub(taken);
    if !off {
        let uses = gigabytes(memory.machine);
        return (format!("Uses {uses}. {} is free.", gigabytes(left)), false);
    }
    if memory.total >= taken + SPARE_LEAST {
        return (format!("Fits. {} stays free while it runs.", gigabytes(left)), false);
    }
    let spare = memory.total.saturating_sub(memory.host + memory.others + SPARE_LEAST);
    (format!("Only {} to spare for its {}.", gigabytes(spare), gigabytes(memory.machine)), true)
}

fn memory_card(m: &MachineVm, memory: MemoryShareVm, cx: &PageCx) -> Div {
    let p = cx.p;
    let title = if cfg!(target_os = "macos") { "This Mac's memory" } else { "This PC's memory" };
    let off = !m.is_up();
    let (words, tight) = memory_words(memory, off);
    let share = |mib: u64| relative((mib as f32 / memory.total.max(1) as f32).clamp(0.0, 1.0));
    let own = match (tight, off) {
        (true, _) => p.amber,
        (false, true) => Rgba { a: WOULD_TAKE, ..p.accent },
        (false, false) => p.accent,
    };
    let shares = [(memory.host, p.share_host), (memory.others, p.share_other), (memory.machine, own)];
    let mut bar = div().h(px(8.0)).w_full().flex().gap(px(2.0)).rounded_full().bg(p.surface0);
    let held: Vec<_> = shares.into_iter().filter(|(mib, _)| *mib > 0).collect();
    for (n, (mib, color)) in held.iter().enumerate() {
        bar = bar.child(
            div()
                .h_full()
                .w(share(*mib))
                .min_w(px(3.0))
                .bg(*color)
                .when(n == 0, |d| d.rounded_l_full())
                .when(n + 1 == held.len(), |d| d.rounded_r_full()),
        );
    }
    let (top, side, foot) = if cx.room.short() { (10.0, 15.0, 11.0) } else { (14.0, 17.0, 15.0) };
    surface(p)
        .flex_shrink_0()
        .pt(px(top))
        .px(px(side))
        .pb(px(foot))
        .child(
            div()
                .flex()
                .items_baseline()
                .justify_between()
                .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
                .child(div().text_size(px(12.5)).text_color(p.muted).child(gigabytes(memory.total))),
        )
        .child(div().mt(px(10.0)).child(bar))
        .child(
            div()
                .mt(px(9.0))
                .text_size(px(13.0))
                .text_color(if tight { p.amber } else { p.subtext })
                .child(words),
        )
}

fn ways_card(ways: Vec<Way>, cx: &PageCx) -> Div {
    let short = cx.room.short();
    let mut card = surface(cx.p)
        .flex_shrink_0()
        .pl(px(if short { 15.0 } else { 17.0 }))
        .pr(px(9.0))
        .py(px(if short { 3.0 } else { 4.0 }));
    for (n, way) in ways.into_iter().enumerate() {
        card = card.child(way_row(way, !short, cx).when(n > 0, |d| d.border_t_1().border_color(cx.p.rule)));
    }
    card
}

/// A way in: its name, what it is, and its button. What it is stands under the name where there is
/// `room`, else after it, so that the row stays low. Cut short, it is whole under the pointer.
pub(super) fn way_row(way: Way, room: bool, cx: &PageCx) -> Stateful<Div> {
    let p = cx.p;
    let title = div().font_weight(FontWeight::MEDIUM).truncate().child(way.title);
    let about = (!way.about.is_empty())
        .then(|| div().text_size(px(12.5)).text_color(p.muted).truncate().child(way.about.clone()));
    let words = if room {
        div().child(title).children(about)
    } else {
        let title = title.flex_shrink_0().max_w_full();
        div().flex().items_center().gap(px(8.0)).child(title).children(about.map(|about| about.min_w_0()))
    };
    div()
        .id(SharedString::from(format!("way-row-{}", way.id)))
        .when(!way.about.is_empty(), |d| d.tooltip(tip(way.about, p)))
        .w_full()
        .py(px(if room { 9.0 } else { 5.0 }))
        .flex()
        .items_center()
        .gap(px(12.0))
        .child(words.flex_1().min_w_0())
        .child(clickable_btn(
            format!("way-{}", way.id),
            way.button,
            BtnKind::Secondary,
            way.enabled,
            p,
            cx.act(way.acts),
        ))
}

/// The activity log's own way in, for the cards under the screen.
pub(super) fn log_way(m: &MachineVm) -> Way {
    Way {
        id: "log".into(),
        title: "Activity Log".into(),
        about: m.activity_lines.last().cloned().unwrap_or_else(|| "Nothing yet".to_owned()),
        button: "Open",
        enabled: true,
        acts: vec![Act::Window(Local::Log(true))],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::CredentialsVm;

    const GB: u64 = 1024;

    #[test]
    fn memory_in_words() {
        assert_eq!(gigabytes(16 * GB), "16 GB");
        assert_eq!(gigabytes(6 * GB + 205), "6.2 GB");
        let memory = MemoryShareVm { total: 48 * GB, host: 12 * GB, others: 8 * GB, machine: 16 * GB };
        assert_eq!(memory_words(memory, false), ("Uses 16 GB. 12 GB is free.".into(), false));
        assert_eq!(memory_words(memory, true), ("Fits. 12 GB stays free while it runs.".into(), false));
        let tight = MemoryShareVm { others: 24 * GB, ..memory };
        assert_eq!(memory_words(tight, true), ("Only 10 GB to spare for its 16 GB.".into(), true));
    }

    #[test]
    fn the_first_way_in_always_has_room() {
        assert_eq!(ways_that_fit(3, 340.0, true, true, 10.0), 1);
        assert_eq!(ways_that_fit(3, 500.0, true, false, 14.0), 3);
        assert_eq!(ways_that_fit(3, 100.0, true, true, 10.0), 1);
        assert_eq!(ways_that_fit(0, 500.0, true, false, 14.0), 0);
    }

    #[test]
    fn a_windows_machine_has_remote_desktop_and_a_linux_one_ssh() {
        let titles = |m: &MachineVm| ways(m).into_iter().map(|way| way.title).collect::<Vec<_>>();
        let mut m = MachineVm { is_windows: true, can_rdp: true, ..MachineVm::default() };
        assert_eq!(titles(&m), ["Remote Desktop", "Sign-in"]);
        m.credentials = Some(CredentialsVm { user: "me".into(), password: "secret".into() });
        assert_eq!(titles(&m), ["Remote Desktop", "User", "Password"]);
        let m = MachineVm {
            ssh_lines: vec![("SSH".into(), "ssh me@localhost".into())],
            no_account: true,
            ..MachineVm::default()
        };
        assert_eq!(titles(&m), ["SSH"]);
    }
}
