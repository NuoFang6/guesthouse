//! The menus that drop from a button: what is in each, and how they are drawn. The entries are made
//! from the model alone, so that the arrow keys in `view/keys.rs` walk the same list the eye sees.

use crate::areas::PageCx;
use crate::areas::devices::DevicesAction;
use crate::areas::dialogs::{DialogsAction, MacUiAction, PowerAsk};
use crate::areas::storage::StorageAction;
use crate::components::{DivWhenExt, lifted};
use crate::icon_tiles;
use crate::local::{Act, Local, MenuKind};
use crate::model::{AppModel, MachineIcon, MachineVm, TabId, UiAction};
use crate::theme::{Palette, ThemeFlavor};
use crate::view::layers::has_sheet;
use gpui::{
    Anchor, AnyElement, CursorStyle, Div, FontWeight, InteractiveElement, IntoElement, MouseButton,
    ParentElement, Rgba, Role, SharedString, StatefulInteractiveElement, Styled, anchored, deferred, div,
    img, px,
};

/// Over the page and its parts: first what catches a click beside the menu, then the menu.
const SCRIM_LAYER: usize = 1;
const MENU_LAYER: usize = 2;
/// The space between a button and its menu, and between a menu and the window's edge.
const DROP: f32 = 6.0;
const EDGE: f32 = 10.0;

/// How an entry's words are coloured.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Tone {
    #[default]
    Plain,
    /// It can lose work.
    Caution,
    Danger,
}

/// One entry of a menu.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Entry {
    pub label: String,
    /// What it does, in small words under the label.
    pub detail: &'static str,
    /// Small words at the entry's end.
    pub end: String,
    pub icon: Option<MachineIcon>,
    pub tone: Tone,
    pub enabled: bool,
    /// It is what shows now.
    pub current: bool,
    /// A line sets it apart from the entry above.
    pub line: bool,
    pub acts: Vec<Act>,
}

impl Entry {
    fn new(label: impl Into<String>, act: Act) -> Self {
        Self { label: label.into(), enabled: true, acts: vec![act], ..Self::default() }
    }

    fn send(label: impl Into<String>, action: UiAction) -> Self {
        Self::new(label, Act::Send(action))
    }

    fn after_line(mut self) -> Self {
        self.line = true;
        self
    }

    fn unless(mut self, off: bool) -> Self {
        self.enabled = !off;
        self
    }
}

/// What is in `kind`'s menu now.
pub(crate) fn entries(kind: MenuKind, model: &AppModel, is_dark: bool) -> Vec<Entry> {
    match kind {
        MenuKind::App => app_entries(model, is_dark),
        MenuKind::Machine => model.current_machine().map(machine_entries).unwrap_or_default(),
        MenuKind::Power => model.current_machine().map(power_entries).unwrap_or_default(),
        MenuKind::Switch => switch_entries(model),
        // It has no entries: it is drawn by `color_picker.rs`.
        MenuKind::Color => Vec::new(),
    }
}

fn app_entries(model: &AppModel, is_dark: bool) -> Vec<Entry> {
    let dialogs = |action| UiAction::Dialogs(action);
    let mut out = Vec::new();
    if !model.machines.is_empty() {
        let label = if model.machine_bar { "Hide Machine Bar" } else { "Show Machine Bar" };
        out.push(Entry::send(label, UiAction::ToggleMachineBar));
    }
    let (label, other) =
        if is_dark { ("Light Theme", ThemeFlavor::Light) } else { ("Dark Theme", ThemeFlavor::Dark) };
    out.push(Entry::send(label, UiAction::SetTheme(other)));

    // What opens a sheet or a page would open it under the sheet that is there, unseen.
    let covered = has_sheet(model);
    // The rest of the menu where the host has one (Mac and Linux), and its two entries where not.
    let settings = Entry::send("Settings…", UiAction::OpenSettings).unless(covered);
    let report = Entry::send("Send Report…", UiAction::OpenReport).unless(covered);
    if !model.areas.dialogs.menu {
        out.extend([settings.after_line(), report]);
        return out;
    }
    let opens = |label, action| Entry::send(label, dialogs(action)).unless(covered);
    out.push(opens("Import Machine…", DialogsAction::Import).after_line());
    out.push(settings);
    out.push(opens("Show Log", DialogsAction::OpenLog).after_line());
    out.push(report);
    out.push(Entry::send("Check for Updates", UiAction::LookForUpdate));
    if !model.areas.dialogs.hide_run_setup {
        out.push(opens("Run Setup Again", DialogsAction::RunSetup));
    }
    out.push(opens("Keyboard Shortcuts", DialogsAction::OpenShortcuts).after_line());
    out.push(opens("About Guesthouse", DialogsAction::OpenAbout));
    out
}

/// What taking a snapshot of `m` asks for, and whether it can be now; `None` where it has none.
pub(crate) fn take_snapshot(m: &MachineVm) -> Option<(Vec<Act>, bool)> {
    // The question for its name is on the Storage tab.
    let tab = Act::Send(UiAction::SelectTab(TabId::Storage));
    if let Some(snapshots) = &m.areas.storage.snapshots {
        let ask = Act::Send(UiAction::Storage(StorageAction::TakeSnapshot));
        return Some((vec![tab, ask], snapshots.can_take));
    }
    // A host without the Storage area has the name's field there, so only the tab opens: whether a
    // name is typed yet (`can_snapshot`) says nothing here. A machine on a drive has no snapshots.
    let st = &m.storage;
    let can = st.can_rollback && !st.snapshot_busy;
    (!m.is_drive && (can || !st.snapshots.is_empty())).then(|| (vec![tab], can))
}

fn machine_entries(m: &MachineVm) -> Vec<Entry> {
    let mut out = Vec::new();
    if let Some((acts, can)) = take_snapshot(m) {
        out.push(Entry { acts, ..Entry::new("Take Snapshot…", Act::Window(Local::CloseMenu)) }.unless(!can));
    }
    if let Some(copies) = &m.areas.storage.copies {
        let mut entry =
            Entry::send("Duplicate…", UiAction::Storage(StorageAction::Duplicate)).unless(!copies.can);
        entry.acts.insert(0, Act::Send(UiAction::SelectTab(TabId::Storage)));
        out.push(entry);
    }
    if cfg!(target_os = "macos") && m.areas.devices.machine.is_some() {
        out.push(Entry::send("Show in Finder", UiAction::Devices(DevicesAction::ShowInFinder)));
    }
    out.push(Entry::new("Activity Log", Act::Window(Local::Log(true))));
    if m.can_delete {
        let mut entry =
            Entry::send("Delete Machine…", UiAction::AskDeleteMachine(m.key().to_owned())).after_line();
        entry.tone = Tone::Danger;
        out.push(entry);
    }
    out
}

/// What each way to stop a machine does, in words for who doesn't know the terms.
fn power_detail(ask: PowerAsk) -> &'static str {
    match ask {
        PowerAsk::Pause => "Keeps it in memory, frozen",
        PowerAsk::Continue => "Goes on where it was",
        PowerAsk::ShutDown => "Closes programs and powers off",
        PowerAsk::Restart => "Shuts down, then starts again",
        PowerAsk::ForceRestart => "For when it no longer answers",
        PowerAsk::ForceOff => "Cuts the power at once",
    }
}

fn power_entries(m: &MachineVm) -> Vec<Entry> {
    let mut forced = false;
    m.power_menu
        .iter()
        .map(|power| {
            let tone = match power.ask {
                PowerAsk::ForceOff => Tone::Danger,
                PowerAsk::ForceRestart => Tone::Caution,
                _ => Tone::Plain,
            };
            let first_forced = tone != Tone::Plain && !forced;
            forced |= first_forced;
            let action =
                UiAction::Dialogs(DialogsAction::Mac(MacUiAction::Power(m.key().to_owned(), power.ask)));
            Entry {
                detail: power_detail(power.ask),
                tone,
                line: first_forced,
                ..Entry::send(power.label.clone(), action).unless(!power.enabled)
            }
        })
        .collect()
}

fn switch_entries(model: &AppModel) -> Vec<Entry> {
    // Settings is no machine's page, so none is marked there.
    let shown = model.current_machine().filter(|_| !model.settings.open).map(MachineVm::key);
    let mut out: Vec<Entry> = model
        .machines
        .iter()
        .map(|m| Entry {
            end: m.status.label(),
            icon: Some(m.icon),
            current: shown == Some(m.key()),
            ..Entry::send(m.name.clone(), UiAction::SelectMachine(m.key().to_owned()))
        })
        .collect();
    let mut all = Entry::send("All Machines", UiAction::ShowAllMachines(true)).after_line();
    all.end = format!("{} running", model.running_count());
    out.push(all);
    // New Machine open already would start anew, and what was filled in would be gone.
    out.push(Entry::send("New Machine…", UiAction::OpenNewMachine).unless(has_sheet(model)));
    out
}

/// The entry the arrow keys go to from `at`: the next one that can be chosen, round the end.
pub(crate) fn step(entries: &[Entry], at: Option<usize>, by: isize) -> Option<usize> {
    let count = entries.len() as isize;
    let mut next = at.map_or(if by > 0 { -1 } else { count }, |at| at as isize);
    for _ in 0..count {
        next = (next + by).rem_euclid(count);
        if entries[next as usize].enabled {
            return Some(next as usize);
        }
    }
    None
}

/// Where entry `at` stands among the list's children, which the lines between entries are too.
pub(crate) fn place(entries: &[Entry], at: usize) -> usize {
    at + entries.iter().take(at + 1).skip(1).filter(|entry| entry.line).count()
}

fn width(kind: MenuKind) -> f32 {
    match kind {
        MenuKind::Power => 262.0,
        MenuKind::Switch => 256.0,
        MenuKind::App | MenuKind::Machine | MenuKind::Color => 212.0,
    }
}

/// `button`, `height` tall, with `kind`'s menu under it while it is open: at the button's right edge,
/// or its left one for the title bar's list of machines.
pub(crate) fn with_menu(button: impl IntoElement, height: f32, kind: MenuKind, cx: &PageCx) -> Div {
    let corner = if kind == MenuKind::Switch { Anchor::TopLeft } else { Anchor::TopRight };
    under(button, height, corner, (cx.menu == Some(kind)).then(|| menu(kind, cx)))
}

/// `button`, `height` tall, with `drop` under it, `corner` of the two together, where there is one.
pub(crate) fn under(button: impl IntoElement, height: f32, corner: Anchor, drop: Option<AnyElement>) -> Div {
    let holder = div().relative().min_w_0().child(button);
    let Some(drop) = drop else { return holder };
    let place = if corner == Anchor::TopLeft { div().left_0() } else { div().right_0() };
    let drop = anchored().anchor(corner).snap_to_window_with_margin(px(EDGE)).child(drop);
    holder.child(place.absolute().top(px(height + DROP)).child(deferred(drop).with_priority(MENU_LAYER)))
}

/// What lies over the window while a menu is open: a click on it closes the menu and does no more.
pub(crate) fn scrim(cx: &PageCx) -> AnyElement {
    let close = cx.go(Local::CloseMenu);
    let cover = div().id("menu-scrim").absolute().inset_0().occlude().on_click(close);
    deferred(cover).with_priority(SCRIM_LAYER).into_any_element()
}

fn menu(kind: MenuKind, cx: &PageCx) -> AnyElement {
    let p = cx.p;
    cx.menu_drawn.set(true);
    let mut list = div()
        .id("menu")
        .role(Role::Menu)
        .occlude()
        .w(px(width(kind)))
        .max_h(px(cx.room.height - EDGE))
        .overflow_y_scroll()
        .track_scroll(cx.menu_scroll)
        .p(px(6.0))
        .rounded(px(18.0))
        .bg(p.modal_bg)
        .border_1()
        .border_color(p.border)
        .shadow(lifted(p))
        .flex()
        .flex_col()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
    for (n, entry) in entries(kind, cx.model, p.is_dark).into_iter().enumerate() {
        if entry.line && n > 0 {
            list = list.child(div().flex_shrink_0().h(px(1.0)).mx(px(12.0)).my(px(5.0)).bg(p.rule));
        }
        list = list.child(row(n, entry, cx));
    }
    list.into_any_element()
}

fn row(n: usize, entry: Entry, cx: &PageCx) -> impl IntoElement {
    let p = cx.p;
    let clear = gpui::rgba(0x00000000);
    let lit = cx.menu_at == Some(n) || entry.current;
    let hover = p.surface0;
    let pad = if entry.icon.is_some() { 5.0 } else { 8.0 };
    div()
        .id(SharedString::from(format!("menu-{n}")))
        .role(Role::MenuItem)
        .aria_label(entry.label.clone())
        .flex_shrink_0()
        .w_full()
        .px(px(12.0))
        .py(px(pad))
        .rounded(px(12.0))
        .bg(if lit { p.surface0 } else { clear })
        .flex()
        .items_center()
        .gap(px(10.0))
        .children(entry.icon.map(|icon| img(icon_tiles::round(icon, 26.0)).size(px(26.0)).flex_shrink_0()))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ink(&entry, p))
                        .truncate()
                        .child(entry.label.clone()),
                )
                .when(!entry.detail.is_empty(), |d| {
                    d.child(div().text_size(px(12.5)).text_color(p.muted).child(entry.detail))
                }),
        )
        .when(!entry.end.is_empty(), |d| {
            d.child(div().flex_shrink_0().text_size(px(12.5)).text_color(p.muted).child(entry.end.clone()))
        })
        .when(entry.enabled, |d| {
            let mut acts = vec![Act::Window(Local::CloseMenu)];
            acts.extend(entry.acts);
            d.cursor(CursorStyle::PointingHand).hover(move |s| s.bg(hover)).on_click(cx.act(acts))
        })
}

fn ink(entry: &Entry, p: &Palette) -> Rgba {
    match entry.tone {
        _ if !entry.enabled => p.muted,
        Tone::Plain => p.text,
        Tone::Caution => p.amber,
        Tone::Danger => p.red,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{MachineStatus, PowerEntryVm, SnapshotVm};

    fn model() -> AppModel {
        let machine = |name: &str| MachineVm { name: name.into(), ..MachineVm::default() };
        AppModel { machines: vec![machine("a"), machine("b")], machine_bar: true, ..AppModel::default() }
    }

    fn labels(kind: MenuKind, model: &AppModel) -> Vec<String> {
        entries(kind, model, false).into_iter().map(|e| e.label).collect()
    }

    #[test]
    fn the_bar_can_be_hidden_and_shown_from_the_app_menu() {
        let mut model = model();
        assert_eq!(labels(MenuKind::App, &model)[0], "Hide Machine Bar");
        model.machine_bar = false;
        assert_eq!(labels(MenuKind::App, &model)[0], "Show Machine Bar");
        model.machines.clear();
        assert_eq!(labels(MenuKind::App, &model), ["Dark Theme", "Settings…", "Send Report…"]);
    }

    #[test]
    fn a_host_with_its_own_menu_has_all_of_it() {
        let mut model = model();
        model.areas.dialogs.menu = true;
        let all = labels(MenuKind::App, &model);
        for label in ["Import Machine…", "Settings…", "Show Log", "Run Setup Again", "About Guesthouse"] {
            assert!(all.iter().any(|found| found == label), "{label} in {all:?}");
        }
        model.areas.dialogs.hide_run_setup = true;
        assert!(!labels(MenuKind::App, &model).contains(&"Run Setup Again".to_owned()));
    }

    #[test]
    fn under_a_sheet_the_app_menu_only_offers_what_can_be_seen_to_happen() {
        let mut model = model();
        let usable = |kind, model: &AppModel| -> Vec<String> {
            entries(kind, model, false).into_iter().filter(|e| e.enabled).map(|e| e.label).collect()
        };
        assert_eq!(usable(MenuKind::App, &model), labels(MenuKind::App, &model));
        model.palette.open = true;
        assert_eq!(usable(MenuKind::App, &model), ["Hide Machine Bar", "Dark Theme"]);
        model.areas.dialogs.menu = true;
        assert_eq!(usable(MenuKind::App, &model), ["Hide Machine Bar", "Dark Theme", "Check for Updates"]);
        assert_eq!(usable(MenuKind::Switch, &model), ["a", "b", "All Machines"]);
    }

    #[test]
    fn the_switcher_marks_the_machine_that_shows() {
        let mut model = model();
        model.selected_machine = Some("b".into());
        let current = |model: &AppModel| -> Vec<bool> {
            entries(MenuKind::Switch, model, false).iter().map(|e| e.current).collect()
        };
        assert_eq!(current(&model), [false, true, false, false]);
        model.settings.open = true;
        assert_eq!(current(&model), [false; 4]);
    }

    #[test]
    fn the_forced_ways_to_stop_stand_apart_once() {
        let mut model = model();
        let ways = [PowerAsk::ShutDown, PowerAsk::Restart, PowerAsk::ForceRestart, PowerAsk::ForceOff];
        model.machines[0].status = MachineStatus::Running;
        model.machines[0].power_menu =
            ways.map(|ask| PowerEntryVm { label: format!("{ask:?}"), ask, enabled: true }).to_vec();
        let lines: Vec<bool> = entries(MenuKind::Power, &model, false).iter().map(|e| e.line).collect();
        assert_eq!(lines, [false, false, true, false]);
    }

    #[test]
    fn the_lines_between_entries_count_where_one_stands() {
        let list = entries(MenuKind::Switch, &model(), false);
        let places: Vec<usize> = (0..list.len()).map(|at| place(&list, at)).collect();
        assert_eq!(places, [0, 1, 3, 4], "a line is over All Machines");
    }

    #[test]
    fn a_host_without_the_storage_area_can_go_to_take_a_snapshot_while_the_machine_is_off() {
        let mut m = MachineVm::default();
        m.storage.can_rollback = true;
        let can = |m: &MachineVm| take_snapshot(m).map(|(_, can)| can);
        assert_eq!(can(&m), Some(true), "no name is typed yet, and none is taken");
        m.storage.snapshot_busy = true;
        assert_eq!(can(&m), None);
        m.storage.snapshots.push(SnapshotVm::default());
        assert_eq!(can(&m), Some(false));
        m.is_drive = true;
        assert_eq!(can(&m), None);
    }

    #[test]
    fn the_arrows_skip_what_cannot_be_chosen_and_go_round() {
        let mut list = entries(MenuKind::Switch, &model(), false);
        list[1].enabled = false;
        assert_eq!(step(&list, None, 1), Some(0));
        assert_eq!(step(&list, Some(0), 1), Some(2));
        assert_eq!(step(&list, Some(0), -1), Some(3));
        assert_eq!(step(&list, None, -1), Some(3));
        assert_eq!(step(&[], None, 1), None);
    }
}
