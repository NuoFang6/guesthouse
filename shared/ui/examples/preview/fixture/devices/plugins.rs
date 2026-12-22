//! The Plugins page, which only the Linux app has: every kind of row a plugin and its settings make.

use super::{asked, button, choice, danger, note, question, switch};
use guesthouse_ui::areas::devices::{
    ButtonVm, CardVm, DevicesAction, DevicesChoice, DevicesField, DevicesRow, DevicesSwitch, FieldVm, NoteVm,
};

const NOTE: &str = "Only install plugins you trust. Their programs run with your Linux account’s access.";

/// A plugin's row. `buttons` come after the one that turns it on or off.
fn plugin(
    (id, title): (&str, &str),
    (state, description): (&str, &str),
    on: bool,
    fits: bool,
    buttons: Vec<ButtonVm<DevicesAction>>,
) -> NoteVm<DevicesAction> {
    let turn = if on {
        button("Turn Off", DevicesAction::PluginOff(id.to_owned()), true)
    } else {
        button("Turn On", DevicesAction::PluginOn(id.to_owned()), fits)
    };
    let all = [vec![turn], buttons].concat();
    note(&format!("plugin-{id}"), title, (state, description), all)
}

pub fn plugins() -> Option<CardVm<DevicesRow>> {
    let log = |id: &str| button("Log", DevicesAction::PluginLog(id.to_owned()), true);
    let license = |id: &str| button("License", DevicesAction::PluginLicense(id.to_owned()), true);
    let remove = |id: &str| danger("Remove", DevicesAction::RemovePlugin(id.to_owned()), true);
    let sentences = "Its program, bin/lights, runs on this PC as you, and can do anything you can.\n\
                     What you allow here is what Guesthouse hands it. It doesn't limit what its program can do on \
                     this PC.\nIt hears when this machine starts, stops and pauses.\nIt sees the frames of this \
                     machine's screen while it runs.\nIt keeps 3 settings for this machine.\nIt runs while the \
                     machine does.";
    let first = if asked("reviewed") {
        DevicesRow::PluginReview {
            trust: false,
            question: question(
                "plugin-zip-consent",
                "Install Desk Lights for Windows 11?",
                sentences,
                ("Install and Turn On", false),
            ),
            license: Some(DevicesAction::PluginZipLicense),
            permissions: vec!["Machine events", "Screen frames"],
        }
    } else {
        DevicesRow::Note(note(
            "plugin-add",
            "Add a Plugin",
            ("Choose a ZIP to install on this machine, or add an unpacked folder.", ""),
            vec![
                button("Choose ZIP", DevicesAction::AddPluginZip, true),
                button("Choose Folder", DevicesAction::AddPlugin, true),
            ],
        ))
    };
    let mut rows = vec![first];
    if asked("asked") {
        rows.push(DevicesRow::Question(question(
            "plugin-remove",
            "Remove Desk Lights?",
            "It goes from every machine, and your copy of it is deleted.",
            ("Remove", true),
        )));
    }
    let lights = plugin(
        ("lights", "Desk Lights 1.4.0"),
        ("Running. 12 lamps follow the screen.", "Colors the lamps on your desk after the machine's screen."),
        true,
        true,
        vec![log("lights"), license("lights"), remove("lights")],
    );
    rows.push(DevicesRow::PluginHeader { note: lights, id: "lights".to_owned(), expanded: true });
    rows.push(switch(
        DevicesSwitch::PluginSetting(0),
        "Follow the Screen",
        ("For this machine", ""),
        (true, true),
    ));
    rows.push(choice(
        DevicesChoice::PluginSetting(1),
        "Brightness",
        ("For this machine", ""),
        &["Low", "Medium", "High"],
        true,
    ));
    rows.push(DevicesRow::Field(FieldVm {
        field: DevicesField::PluginSetting(2),
        title: "Bridge Address".to_owned(),
        subtitle: "For every machine".to_owned(),
        info: String::new(),
        value: "192.168.1.40".to_owned(),
        placeholder: String::new(),
        button: button("Set", DevicesAction::Take(DevicesField::PluginSetting(2)), true),
        error: None,
    }));
    rows.push(DevicesRow::PluginTrust { id: "lights".to_owned(), trusted: false, editable: true });
    rows.push(DevicesRow::Note(plugin(
        ("example", "Machine events 0.1.0"),
        ("Off for this machine.", "Shows the latest machine event in the Plugins tab."),
        false,
        true,
        vec![log("example")],
    )));
    rows.push(DevicesRow::Note(plugin(
        ("captions", "Live Captions 2.0.0"),
        ("Live Captions needs Guesthouse 9.0 or newer, and this is 0.22.0.", ""),
        false,
        false,
        vec![log("captions"), remove("captions")],
    )));
    rows.push(DevicesRow::Note(note(
        "plugin-problem-0",
        "Not a plugin",
        ("old-notes: there is no plugin.toml in it.", ""),
        Vec::new(),
    )));
    Some(CardVm { title: "Plugins".to_owned(), note: NOTE.to_owned(), rows })
}
