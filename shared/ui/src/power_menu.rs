//! Split Power Pill (`Shut Down ▾`) and human-readable ACPI / Force Restart popover (#1003).

use crate::areas::dialogs::{DialogsAction, MacUiAction, PowerAsk};
use crate::components::pill_btn;
use crate::model::{MachineVm, PowerEntryVm, UiAction};
use crate::theme::Palette;
use gpui::{
    ClickEvent, CursorStyle, Div, FontWeight, InteractiveElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, px,
};

/// Plain-English description shown under each power option in the popover.
fn subtitle(ask: PowerAsk) -> &'static str {
    match ask {
        PowerAsk::ShutDown => "Safely saves and powers off (ACPI)",
        PowerAsk::Restart => "Cleanly reboots the system (ACPI)",
        PowerAsk::ForceRestart => "Immediate hard reboot if frozen",
        PowerAsk::ForceOff => "Cut power immediately",
        PowerAsk::Pause => "Freeze this machine in memory",
        PowerAsk::Continue => "Resume from paused state",
    }
}

fn is_destructive(ask: PowerAsk) -> bool {
    matches!(ask, PowerAsk::ForceOff)
}

fn is_caution(ask: PowerAsk) -> bool {
    matches!(ask, PowerAsk::ForceRestart)
}

/// Renders the machine's power control: a split `Shut Down ▾` pill when the host supplies
/// [`MachineVm::power_menu`] entries (ACPI shutdown/restart, force restart/off), or a plain
/// full-pill stop button otherwise.
pub fn render_power_control(
    m: &MachineVm,
    p: &Palette,
    menu_open: bool,
    on_toggle_menu: impl Fn(&ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
    emit_clone: impl Fn() -> Box<dyn Fn(UiAction, &mut gpui::Window, &mut gpui::App)> + Copy,
) -> Div {
    let key = m.key().to_owned();
    let e_stop = emit_clone();
    if m.power_menu.is_empty() {
        return div().child(pill_btn("power-stop-plain", &m.stop_label, true, p, move |_, w, cx| {
            e_stop(UiAction::StopMachine(key.clone()), w, cx)
        }));
    }

    let hover_bg = p.hover_bg;
    let border = if menu_open { p.accent } else { p.border_strong };
    let left = div()
        .id("power-split-main")
        .h_full()
        .rounded_l_full()
        .pl(px(15.0))
        .pr(px(12.0))
        .flex()
        .items_center()
        .cursor(CursorStyle::PointingHand)
        .hover(move |s| s.bg(hover_bg))
        .text_size(px(12.5))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(p.text)
        .on_click(move |_, w, cx| e_stop(UiAction::StopMachine(key.clone()), w, cx))
        .child(m.stop_label.clone());

    let divider = div().w(px(1.0)).h(px(16.0)).bg(p.border_strong).flex_shrink_0();

    let chevron = div()
        .id("power-split-chevron")
        .h_full()
        .rounded_r_full()
        .px(px(11.0))
        .flex()
        .items_center()
        .justify_center()
        .cursor(CursorStyle::PointingHand)
        .hover(move |s| s.bg(hover_bg).text_color(p.text))
        .text_size(px(11.0))
        .text_color(p.muted)
        .on_click(on_toggle_menu)
        .child("▾");

    div()
        .flex_shrink_0()
        .h(px(34.0))
        .rounded_full()
        .overflow_hidden()
        .bg(p.card_bg)
        .border_1()
        .border_color(border)
        .flex()
        .items_center()
        .child(left)
        .child(divider)
        .child(chevron)
}

/// Renders the floating ACPI & Force Restart popover menu.
pub fn render_power_popover(
    m: &MachineVm,
    p: &Palette,
    on_pick: impl Fn(UiAction, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
) -> gpui::Stateful<Div> {
    let mut box_el = div()
        .id("power-menu-popover")
        .w(px(268.0))
        .rounded(px(14.0))
        .bg(p.modal_bg)
        .border_1()
        .border_color(p.border_strong)
        .shadow_lg()
        .p(px(6.0))
        .flex()
        .flex_col()
        .gap(px(2.0))
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(|_, _, cx| cx.stop_propagation());

    let mut divided = false;
    for (idx, entry) in m.power_menu.iter().enumerate() {
        let force = is_destructive(entry.ask) || is_caution(entry.ask);
        if force && !divided && idx > 0 {
            divided = true;
            box_el = box_el.child(div().h(px(1.0)).mx(px(6.0)).my(px(4.0)).bg(p.rule));
        }
        box_el = box_el.child(power_row(idx, m.key(), entry, p, on_pick.clone()));
    }
    box_el
}

fn power_row(
    idx: usize,
    machine_key: &str,
    entry: &PowerEntryVm,
    p: &Palette,
    on_pick: impl Fn(UiAction, &mut gpui::Window, &mut gpui::App) + 'static,
) -> gpui::Stateful<Div> {
    let fg = if !entry.enabled {
        p.muted
    } else if is_destructive(entry.ask) {
        p.red
    } else if is_caution(entry.ask) {
        p.amber
    } else {
        p.text
    };
    let hover_bg = p.hover_bg;
    let action = UiAction::Dialogs(DialogsAction::Mac(MacUiAction::Power(machine_key.to_owned(), entry.ask)));

    let mut row = div()
        .id(SharedString::from(format!("power-pop-item-{idx}")))
        .w_full()
        .px(px(10.0))
        .py(px(8.0))
        .rounded(px(9.0))
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(
            div()
                .text_size(px(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(fg)
                .child(entry.label.clone()),
        )
        .child(div().text_size(px(11.0)).text_color(p.muted).child(subtitle(entry.ask)));

    if entry.enabled {
        row = row
            .cursor(CursorStyle::PointingHand)
            .hover(move |s| s.bg(hover_bg))
            .on_click(move |_, w, cx| on_pick(action.clone(), w, cx));
    }
    row
}
