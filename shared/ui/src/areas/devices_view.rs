//! The Devices, apps and advanced area, drawn: its cards, on the tabs `placement.rs` gives them.

use super::devices::{
    AppsVm, CardVm, DevicesAction, DevicesArea, DevicesRow, FieldVm, IconPickerVm, ProgramVm, StepperVm,
};
use super::placement::CardId;
use super::rows::{
    Explain, RowText, buttons, choice_row, note_row, question, row, section_line, switch_row, titled,
};
use super::{Cards, PageCx, SharedEmit};
use crate::components::{
    BtnKind, DivWhenExt, Section, clickable_btn, icon_btn, row_words, section_block, stepper, toggle_switch,
};
use crate::icon_tiles;
use crate::icons::Icon;
use crate::model::{MachineGlyph, MachineIcon, MachineTint, TabId, UiAction};
use crate::text_input::TextFieldId;
use crate::theme::Palette;
use gpui::{
    AnyElement, Div, InteractiveElement, IntoElement, ListAlignment, ListState, ObjectFit, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, StyledImage, div, img, px, rgb,
};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

/// The Icon card's tile, its glyph buttons and the glyph in them, and its colour dots.
const ICON_PREVIEW: f32 = 48.0;
const ICON_BUTTON: f32 = 34.0;
const ICON_GLYPH: f32 = 18.0;
const TINT_HOLDER: f32 = 28.0;
const TINT_DOT: f32 = 20.0;

/// A row's text field, as wide as the Network area's.
const FIELD_WIDTH: f32 = 220.0;

/// App lists longer than this render inside a virtualized viewport so "Show All" stays smooth.
const VIRTUAL_APPS_THRESHOLD: usize = 12;

struct AppsListCache {
    programs: Arc<Vec<ProgramVm>>,
    list: ListState,
}

impl Default for AppsListCache {
    fn default() -> Self {
        Self { programs: Arc::new(Vec::new()), list: ListState::new(0, ListAlignment::Top, px(120.0)) }
    }
}

thread_local! {
    static APPS_LIST: RefCell<AppsListCache> = RefCell::new(AppsListCache::default());
}

fn cached_programs(programs: &[ProgramVm]) -> (Arc<Vec<ProgramVm>>, ListState) {
    APPS_LIST.with(|slot| {
        let mut cache = slot.borrow_mut();
        if cache.programs.as_slice() != programs {
            cache.programs = Arc::new(programs.to_vec());
            cache.list.reset(cache.programs.len());
        } else if cache.list.item_count() != cache.programs.len() {
            cache.list.reset(cache.programs.len());
        }
        (Arc::clone(&cache.programs), cache.list.clone())
    })
}

fn act(action: DevicesAction) -> UiAction {
    match action {
        DevicesAction::Copy(text) => UiAction::CopyText(text),
        other => UiAction::Devices(other),
    }
}

fn explain_action(id: String) -> UiAction {
    act(DevicesAction::Explain(id))
}

/// Adds the area's cards that `placement.rs` puts on `tab`.
pub(crate) fn sections(tab: TabId, area: &DevicesArea, cx: &PageCx, out: &mut Cards) {
    let explain = Explain { open: area.explained.as_deref(), action: &explain_action };
    out.put(tab, CardId::Icon, || area.icon.as_ref().map(|vm| icon_card(vm, cx)));
    let plain = [
        (CardId::Processor, &area.processor),
        (CardId::VideoMemory, &area.video_memory),
        (CardId::Printers, &area.printers),
        (CardId::Sound, &area.sound),
        (CardId::Guest, &area.guest),
        (CardId::Security, &area.security),
        (CardId::Startup, &area.startup),
        (CardId::Plugins, &area.plugins),
        (CardId::Machine, &area.machine),
    ];
    for (id, vm) in plain {
        out.put(tab, id, || vm.as_ref().map(|vm| card_of(vm, cx, &explain)));
    }
    out.put(tab, CardId::Usb, || area.usb.as_ref().map(|vm| usb_card(vm, cx, &explain)));
    out.put_all(tab, CardId::Apps, || {
        let mut page = Vec::new();
        if let Some(apps) = &area.apps {
            apps_page(apps, cx, &explain, &mut page);
        }
        page
    });
}

/// The Icon section: the tile as All Machines shows it, then the glyphs and the colours to pick from. A
/// pick shows at once, in the machine bar too.
fn icon_card(vm: &IconPickerVm, cx: &PageCx) -> Section {
    let p = cx.p;
    let current = vm.current;
    let glyphs = div().flex().flex_wrap().gap(px(6.0)).children(MachineGlyph::ALL.into_iter().map(|glyph| {
        let chosen = glyph == current.glyph;
        let picture = if chosen {
            img(icon_tiles::tile(MachineIcon { glyph, tint: current.tint }, ICON_BUTTON))
                .size(px(ICON_BUTTON))
        } else {
            img(icon_tiles::glyph(glyph, p.subtext)).size(px(ICON_GLYPH))
        };
        div()
            .id(SharedString::from(format!("icon-glyph-{}", glyph.id())))
            .size(px(ICON_BUTTON))
            .rounded(px(10.0))
            .when(!chosen, |d| d.bg(p.surface0).hover(|s| s.bg(p.surface1)))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .on_click(cx.on(act(DevicesAction::IconGlyph(glyph))))
            .child(picture)
    }));
    let tints = div().flex().flex_wrap().gap(px(6.0)).children(MachineTint::ALL.into_iter().map(|tint| {
        let chosen = tint == current.tint;
        div()
            .id(SharedString::from(format!("icon-tint-{}", tint.id())))
            .size(px(TINT_HOLDER))
            .rounded_full()
            .border_2()
            .border_color(if chosen { p.text } else { gpui::rgba(0x00000000) })
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .on_click(cx.on(act(DevicesAction::IconTint(tint))))
            .child(div().size(px(TINT_DOT)).rounded_full().bg(rgb(tint.rgb())))
    }));
    let head = div()
        .w_full()
        .py(px(10.0))
        .flex()
        .items_center()
        .gap(px(14.0))
        .child(img(icon_tiles::tile(current, ICON_PREVIEW)).size(px(ICON_PREVIEW)).flex_shrink_0())
        .child(row_words("Icon", "Shown in the machine bar and on All Machines.", p).flex_1().min_w_0())
        .child(clickable_btn(
            "icon-reset",
            &vm.reset_label,
            BtnKind::Secondary,
            current != vm.default,
            p,
            cx.on(act(DevicesAction::ResetIcon)),
        ));
    titled(cx, "Look", "")
        .child(head)
        .child(section_block(p).child(row_words("Picture", "", p)).child(glyphs))
        .child(section_block(p).child(row_words("Color", "", p)).child(tints))
}

fn card_of(vm: &CardVm<DevicesRow>, cx: &PageCx, explain: &Explain) -> Section {
    let mut out = titled(cx, &vm.title, &vm.note);
    for each in &vm.rows {
        out = out.child(devices_row(each, cx, explain));
    }
    out
}

/// The USB Devices section, with Look Again beside its title.
fn usb_card(vm: &CardVm<DevicesRow>, cx: &PageCx, explain: &Explain) -> Section {
    let again = clickable_btn(
        "usb-look-again",
        "Look Again",
        BtnKind::Secondary,
        true,
        cx.p,
        cx.on(act(DevicesAction::LookAtUsb)),
    );
    let mut out = titled(cx, &vm.title, &vm.note).right(again);
    for each in &vm.rows {
        out = out.child(devices_row(each, cx, explain));
    }
    out
}

/// The switch that keeps the yes to a plugin, also when it changes.
const TRUST: &str = "Always trust this extension";

fn devices_row(each: &DevicesRow, cx: &PageCx, explain: &Explain) -> Div {
    match each {
        DevicesRow::Switch(vm) => switch_row(cx, vm, explain, |key| act(DevicesAction::Toggle(key))),
        DevicesRow::PluginHeader { note, id, expanded } => {
            let (icon, label) = if *expanded {
                (Icon::ChevronDown, "Hide settings")
            } else {
                (Icon::ChevronRight, "Show settings")
            };
            let toggle = icon_btn(
                format!("plugin-settings-{id}"),
                icon,
                label,
                28.0,
                *expanded,
                cx.p,
                cx.on(act(DevicesAction::TogglePluginSettings(id.clone()))),
            );
            // The line over the row reaches over the arrow too.
            div()
                .w_full()
                .border_t_1()
                .border_color(cx.p.rule)
                .flex()
                .items_center()
                .gap(px(10.0))
                .child(toggle)
                .child(div().flex_1().min_w_0().child(note_row(cx, note, explain, act).border_t_0()))
        }
        DevicesRow::Note(vm) => {
            let row = note_row(cx, vm, explain, act);
            if vm.buttons.iter().any(|b| matches!(b.action, DevicesAction::PluginOn(_)) && !b.enabled) {
                row.opacity(0.72)
            } else {
                row
            }
        }
        DevicesRow::Stepper(vm) => stepper_row(vm, cx, explain),
        DevicesRow::Choice(vm) => choice_row(cx, vm, explain, |key, n| act(DevicesAction::Choose(key, n))),
        DevicesRow::PluginTrust { id, trusted, editable } => {
            let action = DevicesAction::SetPluginTrust { id: id.clone(), trust: !trusted };
            let id = format!("plugin-trust-{id}");
            let switch = toggle_switch(id.clone(), *trusted, *editable, cx.p, cx.on(act(action)));
            let text = RowText { id: &id, title: TRUST, subtitle: "", info: "" };
            row(cx, text, explain, Some(switch.into_any_element()), None)
        }
        DevicesRow::Question(vm) | DevicesRow::PluginReview { question: vm, .. } => {
            let extra = if let DevicesRow::PluginReview { license, permissions, trust, .. } = each {
                let license = match license {
                    Some(action) => clickable_btn(
                        "plugin-review-license",
                        "License",
                        BtnKind::Secondary,
                        true,
                        cx.p,
                        cx.on(act(action.clone())),
                    )
                    .into_any_element(),
                    None => section_line(cx, "No license included.", false).into_any_element(),
                };
                let mut links =
                    div().w_full().flex().items_center().flex_wrap().gap(px(6.0)).child(section_line(
                        cx,
                        "Permission details",
                        false,
                    ));
                for (index, title) in permissions.iter().enumerate() {
                    links = links.child(clickable_btn(
                        format!("plugin-permission-{index}"),
                        title,
                        BtnKind::Secondary,
                        true,
                        cx.p,
                        cx.on(act(DevicesAction::PluginPermission(index))),
                    ));
                }
                let switch = toggle_switch(
                    "plugin-review-trust",
                    *trust,
                    true,
                    cx.p,
                    cx.on(act(DevicesAction::ToggleReviewTrust)),
                );
                let trust =
                    div().flex().items_center().gap(px(10.0)).child(switch).child(row_words(TRUST, "", cx.p));
                let controls = div().flex().flex_col().gap(px(8.0)).child(trust);
                let controls = if permissions.is_empty() { controls } else { controls.child(links) };
                Some((license, Some(controls)))
            } else {
                None
            };
            question(cx, vm, act(DevicesAction::Answer(true)), act(DevicesAction::Answer(false)), extra)
        }
        DevicesRow::Field(vm) => field_row(vm, cx, explain),
    }
}

/// A text field and its button at the row's end, and the problem with what was typed under it.
fn field_row(vm: &FieldVm, cx: &PageCx, explain: &Explain) -> Div {
    let id = format!("{:?}", vm.field);
    let input =
        cx.text_field(format!("devices-{id}"), TextFieldId::Devices(vm.field), &vm.value, &vm.placeholder);
    let end = div()
        .flex()
        .items_center()
        .gap(px(6.0))
        .child(div().w(px(FIELD_WIDTH)).child(input))
        .child(buttons(cx, &id, std::slice::from_ref(&vm.button), act));
    let below = vm.error.as_deref().map(|error| section_line(cx, error, true).into_any_element());
    let text = RowText { id: &id, title: &vm.title, subtitle: &vm.subtitle, info: &vm.info };
    row(cx, text, explain, Some(end.into_any_element()), below)
}

fn stepper_row(vm: &StepperVm, cx: &PageCx, explain: &Explain) -> Div {
    let id = format!("{:?}", vm.key);
    let control = stepper(
        &id,
        &vm.value,
        vm.can_less,
        vm.can_more,
        cx.p,
        cx.on(act(DevicesAction::Step(vm.key, -1))),
        cx.on(act(DevicesAction::Step(vm.key, 1))),
    );
    let text = RowText { id: &id, title: &vm.title, subtitle: &vm.subtitle, info: &vm.info };
    row(cx, text, explain, Some(control.into_any_element()), None)
}

/// The Apps tab: the switch, then the programs, then the footnote.
fn apps_page(vm: &AppsVm, cx: &PageCx, explain: &Explain, out: &mut Vec<AnyElement>) {
    let p = cx.p;
    let switch = switch_row(cx, &vm.switch, explain, |key| act(DevicesAction::Toggle(key)));
    let mut top = titled(cx, "", "").child(switch);
    if let Some(note) = &vm.note {
        top = top.child(section_line(cx, note, false));
    }
    if let Some(advice) = &vm.graphics_advice {
        let open = clickable_btn(
            "apps-display",
            "Open Display Settings",
            BtnKind::Secondary,
            true,
            p,
            cx.on(UiAction::SelectTab(TabId::Display)),
        );
        top = top.child(said(advice, Some(open.into_any_element()), cx));
    }
    if let Some(setup) = &vm.setup {
        let button = buttons(cx, "apps-setup", std::slice::from_ref(setup), act);
        top = top.child(section_block(p).child(button));
    }
    out.push(top.into_any_element());
    let count = vm.count.clone().unwrap_or_default();
    let mut list = titled(cx, &vm.heading, "")
        .right(div().pr(px(6.0)).text_size(px(12.5)).text_color(p.muted).child(count));
    if let Some(message) = &vm.message {
        let again = vm.try_again.then(|| {
            let look = cx.on(act(DevicesAction::LookAtApps));
            clickable_btn("apps-try-again", "Try Again", BtnKind::Secondary, true, p, look).into_any_element()
        });
        list = list.child(said(message, again, cx));
    }
    if vm.programs.len() > VIRTUAL_APPS_THRESHOLD {
        let (programs, list_state) = cached_programs(&vm.programs);
        let emit = cx.emitter();
        let palette = *p;
        list = list.child(
            div().id("apps-list").w_full().h(px(480.0)).overflow_hidden().child(
                gpui::list(list_state, move |ix, _, _| {
                    program_row(&programs[ix], &palette, &emit).into_any_element()
                })
                .size_full(),
            ),
        );
    } else if !vm.programs.is_empty() {
        let emit = cx.emitter();
        for program in &vm.programs {
            list = list.child(program_row(program, p, &emit));
        }
    }
    if let Some(more) = &vm.more {
        let show = vec![super::devices::ButtonVm {
            label: "Show All".to_owned(),
            action: DevicesAction::ShowAllApps,
            enabled: true,
            destructive: false,
        }];
        let text = RowText { id: "apps-more", title: more, subtitle: "", info: "" };
        list = list.child(row(
            cx,
            text,
            explain,
            Some(buttons(cx, "apps-more", &show, act).into_any_element()),
            None,
        ));
    }
    // With app windows off the Mac app has nothing to list, and a heading over no card says nothing.
    if vm.message.is_some() || !vm.programs.is_empty() || vm.more.is_some() {
        out.push(list.into_any_element());
    }
    out.push(
        div()
            .px(px(6.0))
            .text_size(px(12.5))
            .text_color(p.muted)
            .child(vm.footnote.clone())
            .into_any_element(),
    );
}

/// A row that only says something, with a button at its end.
fn said(words: &str, end: Option<AnyElement>, cx: &PageCx) -> Div {
    let p = cx.p;
    div()
        .w_full()
        .min_h(px(48.0))
        .py(px(10.0))
        .border_t_1()
        .border_color(p.rule)
        .flex()
        .items_center()
        .gap(px(12.0))
        .child(div().flex_1().min_w_0().text_color(p.subtext).child(words.to_owned()))
        .children(end)
}

const ICON_SIZE: f32 = 32.0;

/// A program: its icon, name and windows, Open, and whether it is in the launcher.
fn program_row(vm: &ProgramVm, p: &Palette, emit: &SharedEmit) -> Div {
    let icon: AnyElement = match &vm.icon {
        Some(image) => {
            img(image.clone()).size(px(ICON_SIZE)).object_fit(ObjectFit::Contain).into_any_element()
        }
        None => div()
            .size(px(ICON_SIZE))
            .rounded(px(9.0))
            .bg(p.surface1)
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(14.0))
            .text_color(p.subtext)
            .child(vm.name.chars().next().map(String::from).unwrap_or_default())
            .into_any_element(),
    };
    let open_emit = Rc::clone(emit);
    let open_id = vm.id.clone();
    let open = clickable_btn(
        SharedString::from(format!("app-open-{}", vm.id)),
        if vm.opening { "Opening…" } else { "Open" },
        BtnKind::Secondary,
        vm.can_open && !vm.opening,
        p,
        move |_, w, cx| open_emit(act(DevicesAction::OpenApp(open_id.clone())), w, cx),
    );
    let launcher_emit = Rc::clone(emit);
    let launcher_id = vm.id.clone();
    let next_in_launcher = !vm.in_launcher;
    let launcher = toggle_switch(
        SharedString::from(format!("app-launcher-{}", vm.id)),
        vm.in_launcher,
        true,
        p,
        move |_, w, cx| {
            launcher_emit(act(DevicesAction::Launcher(launcher_id.clone(), next_in_launcher)), w, cx)
        },
    );
    let row = div()
        .w_full()
        .py(px(9.0))
        .border_t_1()
        .border_color(p.rule)
        .flex()
        .items_center()
        .gap(px(12.0))
        .child(div().flex_shrink_0().child(icon))
        .child(row_words(&vm.name, &vm.subtitle, p).flex_1().min_w_0())
        .child(open);
    #[cfg(target_os = "macos")]
    let row = if let Some((machine, installed)) = vm.mac_shortcut.clone() {
        let emit = Rc::clone(emit);
        let id = vm.id.clone();
        row.child(clickable_btn(
            SharedString::from(format!("app-mac-{id}")),
            if installed { "Remove from Mac" } else { "Add to Mac" },
            BtnKind::Secondary,
            true,
            p,
            move |_, w, cx| {
                emit(act(DevicesAction::MacShortcut(machine.clone(), id.clone(), !installed)), w, cx)
            },
        ))
    } else {
        row
    };
    row.child(div().text_size(px(12.5)).text_color(p.muted).child(if cfg!(target_os = "macos") {
        "In Dock Menu"
    } else {
        "In Launcher"
    }))
    .child(launcher)
}
