//! The Mac app's Devices area.

use super::apps::osmose;
use super::{asked, button, card, choice, danger, note, question, stepper, switch};
use guesthouse_ui::{
    MachineVm,
    areas::devices::{
        DevicesAction, DevicesArea, DevicesChoice, DevicesField, DevicesRow, DevicesStepper, DevicesSwitch,
        FieldVm,
    },
};

pub fn area(m: &MachineVm, running: bool) -> DevicesArea {
    let off = !running;
    let locked = |note: &'static str| if off { "" } else { note };
    let mut processor = vec![
        stepper(
            DevicesStepper::Cores,
            "CPU Cores",
            ("Host has 18 cores", "Virtual CPUs assigned to this machine."),
            "8 cores",
            off,
        ),
        stepper(
            DevicesStepper::Ram,
            "Memory",
            ("Host limit ~46 GB", "Memory allocated to this VM while running."),
            "16 GB",
            off,
        ),
    ];
    if !m.is_windows {
        processor.extend([
            switch(
                DevicesSwitch::Tso,
                "x86 Memory Ordering (TSO)",
                (
                    "x86 programs under FEX run faster. Takes effect at the next start.",
                    "The Mac runs this machine's processors in x86's order of memory accesses (total store order) \
                     and tells the guest so when it starts. Arm programs run as before.",
                ),
                (true, true),
            ),
            switch(
                DevicesSwitch::MemoryGiveBack,
                "Give Free Memory Back",
                (
                    "Memory the guest does not use goes back to the Mac. Takes effect at the next start.",
                    "When the guest needs memory again it takes it back first, up to its size.",
                ),
                (false, true),
            ),
        ]);
    }
    let usb = |id: &str, name: &str, attached: bool| {
        let (label, action) = if attached {
            ("Detach", DevicesAction::DetachUsb(id.to_owned()))
        } else {
            ("Attach", DevicesAction::AttachUsb(id.to_owned()))
        };
        DevicesRow::Note(note(&format!("usb-{id}"), name, (id, ""), vec![button(label, action, running)]))
    };
    let maintenance = "The machine must be running for in-guest maintenance actions.";
    DevicesArea {
        processor: card(
            "Processor & Memory",
            locked("Shut the VM down to change cores or memory."),
            processor,
        ),
        sound: card(
            "Sound",
            "",
            vec![switch(
                DevicesSwitch::Sound,
                "Audio Output (CoreAudio)",
                ("Play guest sound through this Mac's speakers/headphones", ""),
                (true, off),
            )],
        ),
        usb: card(
            "USB Devices",
            if running {
                "Attach or detach USB devices live."
            } else {
                "Start the machine to hot-plug USB devices."
            },
            vec![usb("046d:c52b", "Unifying Receiver", false), usb("0781:5583", "Ultra Fit", true)],
        ),
        security: card(
            "Security",
            locked("Shut down the machine to change vTPM or Secure Boot."),
            vec![
                switch(
                    DevicesSwitch::Tpm,
                    "Virtual TPM 2.0",
                    ("/opt/homebrew/bin/swtpm", "Required by Windows 11 BitLocker / security checks."),
                    (true, off),
                ),
                switch(
                    DevicesSwitch::SecureBoot,
                    "Secure Boot",
                    ("UEFI Secure Boot firmware", ""),
                    (false, off),
                ),
            ],
        ),
        startup: card(
            "Startup & Sleep",
            "",
            vec![
                switch(
                    DevicesSwitch::StartWithPc,
                    "Start With This Mac",
                    ("Automatically boot this machine when Guesthouse starts at login", ""),
                    (false, true),
                ),
                switch(
                    DevicesSwitch::PauseOnSleep,
                    "Pause When This Mac Sleeps",
                    (
                        "Resume automatically when the Mac wakes",
                        "Applies the next time this Mac sleeps. The machine stays in memory. If you paused it \
                         yourself, it stays paused.",
                    ),
                    (true, true),
                ),
                choice(
                    DevicesChoice::OnClose,
                    "When Closing the Screen or Quitting",
                    (
                        "Pause keeps memory in use. Choose Continue to resume.",
                        "Default keeps the machine running when its screen closes and uses the app setting on quit.",
                    ),
                    &["Default", "Keep Running", "Pause", "Shut Down"],
                    true,
                ),
            ],
        ),
        guest: m
            .is_windows
            .then(|| {
                card(
                    "Guest Tools",
                    if running { "" } else { maintenance },
                    vec![
                        DevicesRow::Note(note(
                            "lean-win",
                            "Lean Windows",
                            ("Remove bundled bloatware apps from guest accounts", ""),
                            vec![button("Run Lean Again", DevicesAction::RunLeanAgain, running)],
                        )),
                        DevicesRow::Note(note(
                            "defender-excl",
                            "Defender Scan Exclusions",
                            ("Skip heavy antivirus scanning on shared folders", ""),
                            vec![button("Apply Exclusions", DevicesAction::ScanAgain, running)],
                        )),
                    ],
                )
            })
            .flatten(),
        machine: card("Machine", "", mac_machine(&m.name, off)),
        apps: m.is_windows.then(|| osmose(running)),
        ..DevicesArea::default()
    }
}

fn mac_machine(name: &str, off: bool) -> Vec<DevicesRow> {
    let refused = asked("renamed");
    let folder =
        format!("~/Library/Application Support/Guesthouse/Machines/{name} (ID: 6f1c22e0-41d7-4b0e-9a55)");
    let mut rows = vec![
        DevicesRow::Field(FieldVm {
            field: DevicesField::Name,
            title: "Name".to_owned(),
            subtitle: "As the library, the menu bar and the screen's window show it".to_owned(),
            info:
                "Only the name changes. The machine keeps its folder and its ID, so its disk, snapshots and \
                   settings stay as they are. A window already open shows the new name when it opens again."
                    .to_owned(),
            value: if refused { "Ubuntu".to_owned() } else { name.to_owned() },
            placeholder: name.to_owned(),
            button: button("Rename", DevicesAction::Rename, refused),
            error: refused.then(|| "Another machine is already called Ubuntu.".to_owned()),
        }),
        DevicesRow::Note(note(
            "tech-details",
            "Machine Folder",
            (&folder, ""),
            vec![button("Show in Finder", DevicesAction::ShowInFinder, true)],
        )),
        DevicesRow::Note(note(
            "start-over-row",
            "Start Over",
            ("Reinstall the guest OS from scratch, replacing this disk", ""),
            vec![danger("Start Over…", DevicesAction::StartOver, off)],
        )),
        DevicesRow::Note(note(
            "remove-row",
            "Delete Machine",
            ("Move this machine folder and disk image to the Mac Trash", ""),
            vec![danger("Delete to Trash…", DevicesAction::Remove, off)],
        )),
    ];
    if asked("asked") {
        rows.push(DevicesRow::Question(question(
            "confirm-trash",
            &format!("Move \"{name}\" to the Trash?"),
            "Its folder, virtual disk, and snapshots will be moved to Trash.",
            ("Move to Trash", true),
        )));
    }
    rows
}
