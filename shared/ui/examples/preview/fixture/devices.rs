//! What the Devices area shows of a made-up machine: the rest of Hardware, and the Apps, Plugins and
//! Advanced pages, in the Mac and the Linux app's words.
//!
//! States of `GUESTHOUSE_APP_PREVIEW` that only these pages have:
//!
//! - `asked`: the question of each page is open. `reviewed`: a plugin's permissions are, to agree to.
//! - `apps-off`: app windows is off. `apps-many`: more programs than are drawn at once.
//! - `shown`: a row's explanation, with its text to copy. `renamed`: a name that isn't taken.

mod apps;
mod linux;
mod mac;
mod plugins;

use super::windows::asked;
use guesthouse_ui::{
    MachineVm,
    areas::devices::{
        ButtonVm, CardVm, ChoiceVm, DevicesAction, DevicesChoice, DevicesRow, DevicesStepper, DevicesSwitch,
        NoteVm, QuestionVm, StepperVm, SwitchVm,
    },
};

/// Fills the area as the Mac app does where `mac`, else as the Linux app does.
pub fn dress(m: &mut MachineVm, mac: bool) {
    let running = m.status.is_active();
    let mut area = if mac { mac::area(m, running) } else { linux::area(m, running) };
    if asked("shown") {
        area.explained = Some("lean".to_owned());
    }
    m.areas.devices = area;
}

// The kinds of row, each from its words. `about` is the subtitle and the longer explanation.

fn switch(key: DevicesSwitch, title: &str, about: (&str, &str), (on, can_edit): (bool, bool)) -> DevicesRow {
    DevicesRow::Switch(SwitchVm {
        key,
        title: title.to_owned(),
        subtitle: about.0.to_owned(),
        info: about.1.to_owned(),
        on,
        can_edit,
    })
}

fn stepper(key: DevicesStepper, title: &str, about: (&str, &str), value: &str, off: bool) -> DevicesRow {
    DevicesRow::Stepper(StepperVm {
        key,
        title: title.to_owned(),
        subtitle: about.0.to_owned(),
        info: about.1.to_owned(),
        value: value.to_owned(),
        can_less: off,
        can_more: off,
    })
}

fn choice(
    key: DevicesChoice,
    title: &str,
    about: (&str, &str),
    labels: &[&str],
    can_edit: bool,
) -> DevicesRow {
    DevicesRow::Choice(ChoiceVm {
        key,
        title: title.to_owned(),
        subtitle: about.0.to_owned(),
        info: about.1.to_owned(),
        labels: labels.iter().map(|label| (*label).to_owned()).collect(),
        chosen: 0,
        can_edit,
    })
}

fn note(
    id: &str,
    title: &str,
    about: (&str, &str),
    buttons: Vec<ButtonVm<DevicesAction>>,
) -> NoteVm<DevicesAction> {
    NoteVm {
        id: id.to_owned(),
        title: title.to_owned(),
        subtitle: about.0.to_owned(),
        info: about.1.to_owned(),
        block: None,
        buttons,
    }
}

fn button(label: &str, action: DevicesAction, enabled: bool) -> ButtonVm<DevicesAction> {
    ButtonVm { label: label.to_owned(), action, enabled, destructive: false }
}

fn danger(label: &str, action: DevicesAction, enabled: bool) -> ButtonVm<DevicesAction> {
    ButtonVm { destructive: true, ..button(label, action, enabled) }
}

fn question(id: &str, title: &str, body: &str, confirm: (&str, bool)) -> QuestionVm {
    QuestionVm {
        id: id.to_owned(),
        title: title.to_owned(),
        body: body.to_owned(),
        block: None,
        confirm: Some((confirm.0.to_owned(), confirm.1)),
    }
}

fn card(title: &str, note: &str, rows: Vec<DevicesRow>) -> Option<CardVm<DevicesRow>> {
    Some(CardVm { title: title.to_owned(), note: note.to_owned(), rows })
}
