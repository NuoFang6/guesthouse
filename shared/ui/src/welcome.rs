//! The window with no machine in it yet: the two systems most people start with, each one press away.

use crate::areas::PageCx;
use crate::areas::new_machine::NewMachineAction;
use crate::components::{BtnKind, large_btn, surface};
use crate::icon_tiles;
use crate::local::Act;
use crate::model::{AppModel, GuestKind, MachineIcon, NewSystemOption, UiAction};
use gpui::{Div, FontWeight, ParentElement, Styled, div, img, px};

const CARD: f32 = 250.0;

/// Opens New Machine on `kind`'s system. The host answers in this order, so its sheet is open when it
/// hears which.
fn open_on(kind: GuestKind, model: &AppModel) -> Vec<UiAction> {
    let windows = kind == GuestKind::Windows;
    // The Windows app's form lists its systems before it opens; the Mac and Linux apps leave the list
    // empty and have the kinds as a first step, Windows and then a Linux.
    let systems = &model.new_machine.systems;
    let pick = if systems.is_empty() {
        Some(UiAction::NewMachine(NewMachineAction::Pick(usize::from(!windows))))
    } else {
        let id = if windows { "windows" } else { "ubuntu" };
        systems.iter().position(|system| system.id == id).map(UiAction::SelectNewSystem)
    };
    [UiAction::OpenNewMachine].into_iter().chain(pick).collect()
}

/// The Linux card's line: which ones the host sets up.
fn linux_about(model: &AppModel) -> String {
    if let Some(words) = &model.host.first_linux {
        return words.clone();
    }
    // The form lists them with their versions, among systems that are made from something else.
    let set_up = |s: &&NewSystemOption| !s.needs_installer && s.id != "drive";
    let names = model.new_machine.systems.iter().filter(set_up).map(|s| short_name(&s.label));
    match names.collect::<Vec<_>>().as_slice() {
        [] => "Installed and set up for you".to_owned(),
        [one] => one.clone(),
        [first @ .., last] => format!("{} or {last}", first.join(", ")),
    }
}

/// "Fedora" of "Fedora 45", and "Arch" of "Arch Linux".
fn short_name(label: &str) -> String {
    let version = |word: &str| word.starts_with(|c: char| c.is_ascii_digit());
    let words: Vec<_> = label.split(' ').take_while(|word| !version(word) && *word != "Linux").collect();
    words.join(" ")
}

pub(crate) fn render_welcome(cx: &PageCx) -> Div {
    let computer = if cfg!(target_os = "macos") { "Mac" } else { "PC" };
    let card = |id: &'static str, kind, title: &'static str, about: String, label, button| {
        let icon = MachineIcon::default_for(kind);
        let open = cx.act(open_on(kind, cx.model).into_iter().map(Act::Send).collect());
        surface(cx.p)
            .w(px(CARD))
            .rounded(px(20.0))
            .px(px(20.0))
            .pt(px(22.0))
            .pb(px(18.0))
            .flex()
            .flex_col()
            .items_center()
            .text_center()
            .child(img(icon_tiles::tile(icon, 52.0)).size(px(52.0)))
            .child(div().mt(px(12.0)).text_size(px(16.0)).font_weight(FontWeight::SEMIBOLD).child(title))
            .child(div().mt(px(3.0)).mb(px(16.0)).text_color(cx.p.muted).child(about))
            .child(large_btn(id, label, button, true, cx.p, open).w_full())
    };
    div()
        .w_full()
        .flex_1()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .child(div().text_size(px(28.0)).font_weight(FontWeight::SEMIBOLD).child("Add your first machine"))
        .child(
            div()
                .mt(px(6.0))
                .text_size(px(15.0))
                .text_color(cx.p.muted)
                .child(format!("It gets its own window, disk and network on this {computer}.")),
        )
        .child(
            div()
                .mt(px(28.0))
                .flex()
                .flex_wrap()
                .justify_center()
                .gap(px(16.0))
                .child(card(
                    "welcome-windows",
                    GuestKind::Windows,
                    "Windows 11",
                    "Installed and set up for you".to_owned(),
                    "Install Windows",
                    BtnKind::Primary,
                ))
                .child(card(
                    "welcome-linux",
                    GuestKind::Linux,
                    "Linux",
                    linux_about(cx.model),
                    "Install Linux",
                    BtnKind::Secondary,
                )),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::HostText;

    #[test]
    fn each_card_opens_new_machine_on_its_own_system() {
        let mut model = AppModel::default();
        let pick = |n| vec![UiAction::OpenNewMachine, UiAction::NewMachine(NewMachineAction::Pick(n))];
        assert_eq!(open_on(GuestKind::Windows, &model), pick(0));
        assert_eq!(open_on(GuestKind::Linux, &model), pick(1));

        // The Windows app has Ubuntu first, and Windows after the other Linuxes.
        let system = |id: &str| NewSystemOption { id: id.to_owned(), ..NewSystemOption::default() };
        model.new_machine.systems = ["ubuntu", "fedora", "windows"].map(system).to_vec();
        let select = |n| vec![UiAction::OpenNewMachine, UiAction::SelectNewSystem(n)];
        assert_eq!(open_on(GuestKind::Windows, &model), select(2));
        assert_eq!(open_on(GuestKind::Linux, &model), select(0));
    }

    #[test]
    fn the_linux_card_only_names_what_the_host_offers() {
        let mut model = AppModel { host: HostText::linux(), ..AppModel::default() };
        assert_eq!(linux_about(&model), "Ubuntu, set up for you");
        model.host = HostText::windows();
        let system = |(id, label, needs_installer): (&str, &str, bool)| NewSystemOption {
            id: id.into(),
            label: label.into(),
            needs_installer,
            hint: String::new(),
        };
        let mut systems = vec![
            ("ubuntu", "Ubuntu 26.04", false),
            ("fedora", "Fedora 45", false),
            ("arch linux", "Arch Linux", false),
            ("windows", "Windows 11", true),
            ("linux-iso", "Another Linux ISO", true),
            ("drive", "Start from a drive (experimental)", false),
        ];
        model.new_machine.systems = systems.iter().copied().map(system).collect();
        assert_eq!(linux_about(&model), "Ubuntu, Fedora or Arch");
        systems.drain(1..3);
        model.new_machine.systems = systems.into_iter().map(system).collect();
        assert_eq!(linux_about(&model), "Ubuntu");
    }
}
