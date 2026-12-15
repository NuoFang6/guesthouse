//! New Machine's second step: what the disc or system makes, the system and desktop to install, its
//! disc or image, the machine's sizes and where its disk goes, its card, the account, remote access,
//! lean Windows and the recipe.

use super::{bar, button, buttons, dim, group, heading, on_monitor_button, sheet};
use crate::areas::PageCx;
use crate::areas::display_view::rows::{Explain, RowText, row};
use crate::areas::new_machine::{
    AccountVm, ChoiceVm, DetailsVm, NewMachineAction, NewMachineDialogVm, NewMachineField, NumberVm,
};
use crate::components::{BtnKind, setting_row, stepper, toggle_switch};
use crate::text_input::TextFieldId;
use gpui::{Div, IntoElement, ParentElement, Styled, div, px};

const DISK_STEP: i32 = 16;
const FIELD_WIDTH: f32 = 260.0;

pub(super) fn page(dialog: &NewMachineDialogVm, details: &DetailsVm, cx: &PageCx) -> Div {
    let mut body = div().w_full().flex().flex_col().gap(px(18.0));
    let choices: Vec<Div> = [
        ("System", "nm-system", &details.system, NewMachineAction::ChooseSystem as fn(usize) -> _),
        ("Desktop", "nm-desktop", &details.desktop, NewMachineAction::ChooseDesktop),
    ]
    .into_iter()
    .filter_map(|(title, id, choice, action)| {
        choice.as_ref().map(|choice| choice_row(title, id, choice, !dialog.creating, action, cx))
    })
    .collect();
    if !choices.is_empty() {
        body = body.child(group(None, "", choices, cx));
    }
    if let Some(rows) = source_rows(details, cx) {
        body = body.child(group(None, "", rows, cx));
    }
    body =
        body.child(hardware(details, dialog.can_create, cx).opacity(if details.ready { 1.0 } else { 0.5 }));
    if let Some(account) = &details.account {
        let rows = vec![
            field_row("User name", NewMachineField::User, &account.user, &account.user_problem, cx),
            password_row(account, cx),
        ];
        body = body.child(group(Some("Account"), &account.note, rows, cx));
    }
    if let Some(access) = &details.access {
        let rows = vec![
            switch_row(
                "Remote Desktop",
                &access.remote_desktop_note,
                access.remote_desktop,
                true,
                NewMachineAction::ToggleRemoteDesktop,
                cx,
            ),
            switch_row("SSH", &access.ssh_note, access.ssh, access.can_ssh, NewMachineAction::ToggleSsh, cx),
        ];
        body = body.child(group(Some("Remote Access"), &access.note, rows, cx));
    }
    if let Some((on, line)) = &details.lean {
        let row = switch_with_show(
            "Lean Windows",
            line,
            *on,
            NewMachineAction::ToggleLean,
            NewMachineAction::ShowLean,
            cx,
        );
        body = body.child(group(None, "", vec![row], cx));
    }
    if let Some((on, line)) = &details.skip_scanning {
        let row = switch_with_show(
            "Leave Folders Out of Virus Scanning",
            line,
            *on,
            NewMachineAction::ToggleSkipScanning,
            NewMachineAction::ShowSkipScanning,
            cx,
        );
        body = body.child(group(None, "", vec![row], cx));
    }
    if let Some(recipes) = &details.recipes {
        let chips = cx.choices("nm-recipe", &recipes.labels, recipes.chosen, true, |n| {
            super::act(NewMachineAction::ChooseRecipe(n))
        });
        let show = button(
            cx,
            "nm-recipe-show",
            "Show",
            BtnKind::Secondary,
            recipes.can_show,
            NewMachineAction::ShowRecipe,
        );
        let row = div()
            .w_full()
            .py(px(8.0))
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(div().text_size(px(13.0)).text_color(cx.p.text).child("Set up for"))
                    .child(show),
            )
            .child(chips)
            .children((!recipes.subtitle.is_empty()).then(|| dim(&recipes.subtitle, cx)));
        body = body.child(group(None, &recipes.note, vec![row], cx));
    }
    let cancel =
        button(cx, "nm-cancel", "Cancel", BtnKind::Secondary, !dialog.creating, NewMachineAction::Cancel);
    let back = button(cx, "nm-back", "‹ Back", BtnKind::Ghost, !dialog.creating, NewMachineAction::Back);
    let label = if dialog.creating { "Creating…" } else { "Create" };
    let create = on_monitor_button(
        cx,
        "nm-create",
        label,
        BtnKind::Primary,
        dialog.can_create,
        NewMachineAction::Create,
    );
    let mut under = div().w_full().flex().flex_col().gap(px(8.0));
    if let Some(note) = &dialog.note {
        under = under.child(dim(note, cx));
    }
    under = under.child(bar([cancel, create]));
    // Back at the top left, where GTK's header bar has its arrow.
    let top = div()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(div().flex().ml(px(-8.0)).child(back))
        .child(heading(None, &details.verdict_title, &details.verdict_text, cx));
    sheet("nm-details", top, body, under, cx)
}

/// The disc's row, or Android's image and Play services.
fn source_rows(details: &DetailsVm, cx: &PageCx) -> Option<Vec<Div>> {
    let mut rows = Vec::new();
    if let (Some(disc), Some(windows)) = (&details.disc, &details.windows_iso) {
        rows.push(windows_iso(disc, windows, cx));
    } else if let Some(disc) = &details.disc {
        let mut items = Vec::new();
        if disc.can_download {
            items.push(button(
                cx,
                "nm-disc-download",
                "Download",
                BtnKind::Secondary,
                disc.can_choose,
                NewMachineAction::DownloadDisc,
            ));
        }
        items.push(button(
            cx,
            "nm-disc-choose",
            "Choose",
            BtnKind::Secondary,
            disc.can_choose,
            NewMachineAction::ChooseDisc,
        ));
        rows.push(setting_row("Disc", &disc.subtitle, buttons(items), cx.p));
    }
    if let Some(image) = &details.image {
        let items = [
            button(
                cx,
                "nm-image-download",
                "Download",
                BtnKind::Secondary,
                image.can_choose,
                NewMachineAction::DownloadImage,
            ),
            button(
                cx,
                "nm-image-choose",
                "Choose",
                BtnKind::Secondary,
                image.can_choose,
                NewMachineAction::ChooseImage,
            ),
        ];
        rows.push(setting_row("Image", &image.subtitle, buttons(items), cx.p));
    }
    if let Some(play) = details.play {
        // With GTK's info button, which says what microG does and doesn't.
        let switch = toggle_switch(
            "nm-switch-play",
            play,
            true,
            cx.p,
            cx.on(super::act(NewMachineAction::TogglePlay)),
        );
        let open = details.play_open.then_some("nm-play");
        let explain = Explain { open, action: &|_| super::act(NewMachineAction::ExplainPlay) };
        let text = RowText {
            id: "nm-play",
            title: "Play Services",
            subtitle: "Through microG, open source",
            info: &details.play_note,
        };
        rows.push(row(cx, text, &explain, Some(switch.into_any_element()), None));
    }
    (!rows.is_empty()).then_some(rows)
}

fn windows_iso(
    disc: &super::super::new_machine::SourceRowVm,
    windows: &super::super::new_machine::WindowsIsoVm,
    cx: &PageCx,
) -> Div {
    use crate::areas::new_machine::Secret;
    use crate::components::clickable_btn;
    let get = button(
        cx,
        "nm-disc-download",
        "Get Windows 11 from Microsoft",
        BtnKind::Secondary,
        disc.can_choose,
        NewMachineAction::DownloadDisc,
    );
    let choose = button(
        cx,
        "nm-disc-choose",
        "Choose an ISO",
        BtnKind::Secondary,
        disc.can_choose,
        NewMachineAction::ChooseDisc,
    );
    let mut row = div()
        .w_full()
        .py(px(8.0))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(buttons([get, choose]))
        .child(dim(&disc.subtitle, cx));
    if let Some(fraction) = windows.progress {
        row =
            row.child(div().w_full().h(px(6.0)).rounded_full().bg(cx.p.surface1).child(
                div().h_full().rounded_full().bg(cx.p.accent).w(gpui::relative(fraction.clamp(0., 1.))),
            ));
    }
    if windows.paste {
        let emit = (cx.emit)();
        let paste = clickable_btn(
            "nm-windows-paste",
            "Paste Link and Download",
            BtnKind::Primary,
            disc.can_choose,
            cx.p,
            move |_, window, app| {
                let text = app.read_from_clipboard().and_then(|item| item.text()).unwrap_or_default();
                emit(super::act(NewMachineAction::PasteWindowsLink(Secret(text))), window, app);
            },
        );
        row = row.child(div().flex().child(paste));
    }
    if windows.confirm {
        row = row.child(div().flex().child(button(
            cx,
            "nm-windows-own",
            "Use My Own ISO",
            BtnKind::Secondary,
            disc.can_choose,
            NewMachineAction::TrustWindowsIso,
        )));
    }
    row
}

/// The name, the sizes, where the disk goes, the card and its driver.
/// GTK's draft settings were applied once the machine was made, before its first start; here the
/// machine is made, not started, and its own settings are what the row opens.
const ALL_SETTINGS: &str = "Display, network, sharing and more. Open makes the machine without starting it.";

fn hardware(details: &DetailsVm, can_create: bool, cx: &PageCx) -> Div {
    let ready = details.ready;
    let mut rows = vec![
        field_row("Name", NewMachineField::Name, &details.name, &None, cx),
        number_row("Cores", "nm-cores", &details.cores, ready, 1, NewMachineAction::Cores, cx),
        number_row("RAM in GiB", "nm-ram", &details.ram, ready, 1, NewMachineAction::Ram, cx),
        number_row("Disk in GiB", "nm-disk", &details.disk, ready, DISK_STEP, NewMachineAction::Disk, cx),
    ];
    let mut place = Vec::new();
    if details.can_keep_place {
        place.push(button(
            cx,
            "nm-place-keep",
            "With the Machine",
            BtnKind::Ghost,
            ready,
            NewMachineAction::KeepPlace,
        ));
    }
    place.push(button(
        cx,
        "nm-place-choose",
        "Choose",
        BtnKind::Secondary,
        ready,
        NewMachineAction::ChoosePlace,
    ));
    rows.push(setting_row("Disk Location", &details.place, buttons(place), cx.p));
    if details.show_all_settings {
        let open = on_monitor_button(
            cx,
            "nm-all-settings",
            "Open",
            BtnKind::Secondary,
            can_create,
            NewMachineAction::AllSettings,
        );
        rows.push(setting_row("All Settings", ALL_SETTINGS, buttons(vec![open]), cx.p));
    }
    if let Some((labels, chosen, note)) = &details.cards {
        let chips =
            cx.choices("nm-card", labels, *chosen, ready, |n| super::act(NewMachineAction::ChooseCard(n)));
        rows.push(
            div()
                .w_full()
                .py(px(8.0))
                .border_t_1()
                .border_color(cx.p.border)
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(div().text_size(px(13.0)).text_color(cx.p.text).child("Card"))
                .child(dim(note, cx))
                .child(chips),
        );
    }
    if let Some(driver) = &details.driver {
        let right =
            match driver.progress {
                Some(share) => div().w(px(140.0)).h(px(6.0)).rounded_full().bg(cx.p.surface1).child(
                    div().h_full().rounded_full().bg(cx.p.accent).w(px(140.0 * share.clamp(0.0, 1.0))),
                ),
                None => button(
                    cx,
                    "nm-driver-choose",
                    "Choose",
                    BtnKind::Secondary,
                    driver.can_choose,
                    NewMachineAction::ChooseDriver,
                ),
            };
        let subtitle = format!("{} {}", driver.subtitle, driver.more);
        rows.push(setting_row(&driver.title, subtitle.trim(), right.into_any_element(), cx.p));
    }
    group(None, "", rows, cx)
}

/// A titled row of chips with a line about the chosen one under them.
fn choice_row(
    title: &str,
    id: &str,
    choice: &ChoiceVm,
    enabled: bool,
    action: fn(usize) -> NewMachineAction,
    cx: &PageCx,
) -> Div {
    let chips = cx.choices(id, &choice.labels, choice.chosen, enabled, move |n| super::act(action(n)));
    div()
        .w_full()
        .py(px(8.0))
        .border_t_1()
        .border_color(cx.p.border)
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(div().text_size(px(13.0)).text_color(cx.p.text).child(title.to_string()))
        .child(chips)
        .children((!choice.subtitle.is_empty()).then(|| dim(&choice.subtitle, cx)))
}

fn number_row(
    title: &str,
    id: &str,
    number: &NumberVm,
    ready: bool,
    step: i32,
    action: fn(i32) -> NewMachineAction,
    cx: &PageCx,
) -> Div {
    let control = stepper(
        id,
        &number.value.to_string(),
        ready && number.can_less,
        ready && number.can_more,
        cx.p,
        cx.on(super::act(action(-step))),
        cx.on(super::act(action(step))),
    );
    setting_row(title, &number.subtitle, control.into_any_element(), cx.p)
}

/// A labelled field in a row; a problem with what is in it shows under it, in red.
fn field_row(title: &str, field: NewMachineField, value: &str, problem: &Option<String>, cx: &PageCx) -> Div {
    let id = match field {
        NewMachineField::Name => "nm-name",
        NewMachineField::User => "nm-user",
        NewMachineField::Password => "nm-password",
    };
    let input = div().w(px(FIELD_WIDTH)).child(cx.text_field(id, TextFieldId::NewMachine(field), value, ""));
    let subtitle = problem.clone().unwrap_or_default();
    let row = setting_row(title, &subtitle, input.into_any_element(), cx.p);
    if problem.is_some() { row.text_color(cx.p.red) } else { row }
}

fn switch_row(
    title: &str,
    line: &str,
    on: bool,
    enabled: bool,
    action: NewMachineAction,
    cx: &PageCx,
) -> Div {
    let id = format!("nm-switch-{title}");
    let switch = toggle_switch(id, on, enabled, cx.p, cx.on(super::act(action)));
    setting_row(title, line, switch.into_any_element(), cx.p)
}

fn switch_with_show(
    title: &str,
    line: &str,
    on: bool,
    toggle: NewMachineAction,
    show: NewMachineAction,
    cx: &PageCx,
) -> Div {
    let switch = toggle_switch(format!("nm-switch-{title}"), on, true, cx.p, cx.on(super::act(toggle)));
    let show = button(cx, format!("nm-show-{title}"), "Show", BtnKind::Secondary, true, show);
    setting_row(title, line, buttons([show, div().child(switch)]), cx.p)
}

/// The password as GTK's password row has it: dots, and Show or Hide beside them.
fn password_row(account: &AccountVm, cx: &PageCx) -> Div {
    let field = TextFieldId::NewMachine(NewMachineField::Password);
    let input =
        div().w(px(FIELD_WIDTH - 70.0)).child(cx.text_field("nm-password", field, &account.password.0, ""));
    let label = if account.revealed { "Hide" } else { "Show" };
    let show = button(cx, "nm-password-show", label, BtnKind::Ghost, true, NewMachineAction::TogglePassword);
    // A fixed width, so the field stays put as Show turns to Hide.
    let right = div().flex().items_center().gap(px(6.0)).child(input).child(div().w(px(56.0)).child(show));
    let subtitle = account.password_problem.clone().unwrap_or_default();
    let row = setting_row("Password", &subtitle, right.into_any_element(), cx.p);
    if account.password_problem.is_some() { row.text_color(cx.p.red) } else { row }
}
