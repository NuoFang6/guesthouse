//! What the Display area shows of a made-up machine: the Display page, and on the Linux app the GPU of
//! Hardware and the Graphics card, in those apps' words.
//!
//! States of `GUESTHOUSE_APP_PREVIEW` that only these pages have: `custom-rate`, a refresh rate that
//! was typed, and refused on Linux, and `explained`, the longer explanation of a row open.

use super::windows::asked;
use guesthouse_ui::{
    MachineVm,
    areas::display::{
        ButtonVm, CardVm, ChoiceVm, DisplayAction, DisplayArea, DisplayChoice, DisplayRow, DisplaySwitch,
        NoteVm, RateVm, ScreenSizeVm, SwitchVm,
    },
};

/// Fills the area as the Mac app does where `mac`, else as the Linux app does.
pub fn dress(m: &mut MachineVm, mac: bool) {
    let running = m.status.is_active();
    let mut area = if mac { on_a_mac(m.is_windows, running) } else { on_linux(m.is_windows, running) };
    if asked("explained") {
        area.explained = Some("MatchWindow".to_owned());
    }
    if asked("custom-rate")
        && let Some(rate) = &mut area.rate
    {
        rate.chosen = rate.labels.len() - 1;
        rate.custom = Some("999".to_owned());
        // The Mac app says it in a toast and keeps the range here.
        if !mac {
            rate.note = Some("A refresh rate is from 30 to 360 Hz.".to_owned());
            rate.note_is_error = true;
        }
    }
    m.areas.display = area;
}

/// `(key, title, subtitle, explanation, on)`.
type Switch = (DisplaySwitch, &'static str, &'static str, &'static str, bool);

fn switch((key, title, subtitle, info, on): Switch) -> DisplayRow {
    DisplayRow::Switch(SwitchVm {
        key,
        title: title.to_owned(),
        subtitle: subtitle.to_owned(),
        info: info.to_owned(),
        on,
        can_edit: true,
    })
}

fn choice(key: DisplayChoice, title: &str, about: (&str, &str), labels: &[&str]) -> DisplayRow {
    DisplayRow::Choice(ChoiceVm {
        key,
        title: title.to_owned(),
        subtitle: about.0.to_owned(),
        info: about.1.to_owned(),
        labels: labels.iter().map(|label| (*label).to_owned()).collect(),
        chosen: 0,
        can_edit: true,
    })
}

fn note(
    id: &str,
    title: &str,
    (subtitle, info): (&str, &str),
    button: Option<(&str, DisplayAction)>,
) -> DisplayRow {
    DisplayRow::Note(NoteVm {
        id: id.to_owned(),
        title: title.to_owned(),
        subtitle: subtitle.to_owned(),
        info: info.to_owned(),
        block: None,
        buttons: button
            .map(|(label, action)| ButtonVm {
                label: label.to_owned(),
                action,
                enabled: true,
                destructive: false,
            })
            .into_iter()
            .collect(),
    })
}

fn sizes(can_edit: bool) -> ScreenSizeVm {
    let sizes = ["1920x1080", "2560x1440", "3840x2160"].map(String::from).to_vec();
    ScreenSizeVm { sizes, chosen: 1, can_edit }
}

fn rate(subtitle: &str, info: &str, note: Option<&str>) -> RateVm {
    let labels = ["60 Hz", "90 Hz", "120 Hz", "144 Hz", "165 Hz", "240 Hz", "Custom"];
    RateVm {
        labels: labels.map(String::from).to_vec(),
        chosen: 2,
        subtitle: subtitle.to_owned(),
        info: info.to_owned(),
        can_edit: true,
        custom: None,
        note: note.map(String::from),
        note_is_error: false,
    }
}

fn on_a_mac(windows: bool, running: bool) -> DisplayArea {
    let driver = note(
        "mac_driver",
        "Guesthouse Graphics Driver",
        (
            "Installed 1.1.0 · Published 1.2.0",
            "The driver is prepared while the guest is off and installed at its next start.",
        ),
        Some(("Update Driver", DisplayAction::InstallDriver)),
    );
    let tools = if running {
        "Kosmodrom: running 1.1.0.0\nClipboard helper: running\nOsmose: running\n\
         Video decoder: registered (32/64-bit)\nShared drive: missing. Choose a shared folder and restart \
         Windows to use it."
    } else {
        "Update the guest agent and session helpers at the next start."
    };
    let tools = note(
        "mac_windows_tools",
        "Guesthouse Tools",
        (tools, "Windows reports its state when you open Display. Registration does not test playback."),
        None,
    );
    DisplayArea {
        // The guest follows the window here, so the sizes wait until it doesn't.
        screen: Some(sizes(false)),
        rate: Some(rate(
            "Used for fixed resolution or initial window boot",
            "Host screen refresh rate cap sent to the guest graphics device (30–240 Hz).",
            Some("Range: 30–240 Hz"),
        )),
        display_rows: if windows { vec![driver, tools] } else { Vec::new() },
        viewer: Some(CardVm {
            title: "Viewer".to_owned(),
            note: "Shared live with the standalone Metal screen window.".to_owned(),
            rows: vec![
                switch((
                    DisplaySwitch::MatchWindow,
                    "Match Window Size",
                    "Resize guest resolution as you drag the viewer window",
                    "When off, guest uses the fixed resolution above.",
                    true,
                )),
                switch((
                    DisplaySwitch::SharpRetina,
                    "Sharp Retina Scaling",
                    "Render at native 2x Retina pixels (200% DPI)",
                    "Standard (1x) uses less GPU memory if needed.",
                    true,
                )),
                switch((
                    DisplaySwitch::Fullscreen,
                    "Open Fullscreen",
                    "Start this machine's screen in macOS Fullscreen",
                    "Takes a full Space or chosen external display.",
                    false,
                )),
                switch((
                    DisplaySwitch::Overlay,
                    "Show Screen Statistics",
                    "Display FPS, resolution, and transport status in viewer",
                    "",
                    false,
                )),
                choice(
                    DisplayChoice::FullscreenMonitor,
                    "Fullscreen Display",
                    ("Which Mac monitor fullscreen windows open on", ""),
                    &["Automatic (Window Screen)", "Built-in Retina Display", "Studio Display"],
                ),
            ],
        }),
        ..DisplayArea::default()
    }
}

fn on_linux(windows: bool, running: bool) -> DisplayArea {
    let now = if running { "Now 2560x1440 at 120 Hz." } else { "Set at each start" };
    let mut area = DisplayArea { viewer: Some(linux_viewer()), ..DisplayArea::default() };
    let mut graphics = vec![switch((
        DisplaySwitch::DirectFrames,
        "Direct Frames",
        "Off if the picture goes wrong",
        "Hands the guest's frames to your desktop as they are, so they can reach the display sooner, and HDR \
         can where the desktop shows it. Turn it off if the picture goes wrong.",
        true,
    ))];
    let mut gpu = Vec::new();
    if windows {
        area.screen = Some(sizes(true));
        area.rate = Some(rate(
            now,
            "Windows gets the rate each time the machine starts, or at once if it runs on the display driver. \
             Its basic display has only one.",
            None,
        ));
        area.display_rows = vec![
            switch((DisplaySwitch::Hdr, "HDR", "At the next start, or at once if it's running", "", false)),
            note(
                "display-driver",
                "Display Driver",
                (
                    "Goes into Windows at the next start",
                    "Guesthouse's display driver is signed on each machine with a certificate made for it, which \
                     Windows trusts as a root. Its private key is deleted before the install.",
                ),
                running.then_some(("Install Driver", DisplayAction::InstallDriver)),
            ),
        ];
        graphics.extend(windows_graphics());
        gpu.push(note(
            "windows-card",
            "Card",
            (
                "NVIDIA GeForce RTX 5090",
                "Windows here was installed for this card's maker. It can move to another card of the same maker \
                 while it's off. For another maker's card, make a new machine.",
            ),
            None,
        ));
    } else {
        gpu.push(switch((
            DisplaySwitch::GpuPreview,
            "GPU",
            "A preview",
            "If it can't start, or with it off, Ubuntu boots with a plain screen and says why.",
            true,
        )));
        gpu.push(choice(
            DisplayChoice::AmdCard,
            "Card",
            (
                "",
                "An AMD card gives the guest a virtio GPU on it. The guest builds its Mesa for it once, and again \
                 when its distro updates Mesa.",
            ),
            &["NVIDIA, forwarded", "AMD Radeon RX 9070 XT", "AMD Radeon 780M Graphics"],
        ));
    }
    area.gpu = Some(CardVm { title: "GPU".to_owned(), note: String::new(), rows: gpu });
    area.graphics = Some(CardVm { title: "Graphics".to_owned(), note: String::new(), rows: graphics });
    area
}

fn linux_viewer() -> CardVm<DisplayRow> {
    let rows = [
        (
            DisplaySwitch::Overlay,
            "Performance Overlay",
            "Ctrl+Alt+P turns it on and off",
            "Shows frames a second and the host GPU's load over the screen.",
            false,
        ),
        (
            DisplaySwitch::HideBar,
            "Hide the Bar",
            "It comes back at the window's top edge",
            "The bar over the screen hides, and comes back when the pointer rests at the top edge of the window.",
            true,
        ),
        (DisplaySwitch::Fullscreen, "Open in Fullscreen", "Ctrl+Alt+Return leaves it", "", false),
        (
            DisplaySwitch::MatchWindow,
            "Match the Window",
            "Windows' screen follows the window's size",
            "Windows' screen takes the size of the viewer's window. The screen size above is what it starts with.",
            true,
        ),
    ];
    CardVm { title: "Viewer".to_owned(), note: String::new(), rows: rows.map(switch).to_vec() }
}

fn windows_graphics() -> [DisplayRow; 3] {
    [
        (
            DisplaySwitch::WindowSpeed,
            "Faster Programs in a Window",
            "Off if a program's window flickers",
            "Windows copies every frame of a program that draws in a window, unless it counts the program as a \
             game. On, no program outside the Windows folder is held back that way, which can double its frame \
             rate. Takes effect when the machine starts.",
            true,
        ),
        (
            DisplaySwitch::Dlss,
            "DLSS",
            "Off for games whose anti-cheat refuses it",
            "NVIDIA's NVAPI won't tell DLSS which card it's on in a virtual machine, so Guesthouse puts its own \
             NVAPI in Windows' place for it. Takes effect when the machine starts.",
            true,
        ),
        (
            DisplaySwitch::StreamClocks,
            "Full Memory Clock While Viewed",
            "Faster pictures on other devices, at the card's idle power",
            "While another device views this machine's screen, the card's memory clock is held at its highest. \
             Turned off, the card clocks itself. Takes effect at once.",
            false,
        ),
    ]
    .map(switch)
}
