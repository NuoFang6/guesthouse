//! The Linux app's Devices area.

use super::apps::app_windows;
use super::plugins::plugins;
use super::{asked, button, card, choice, danger, note, question, stepper, switch};
use guesthouse_ui::{
    GuestKind, MachineIcon, MachineVm,
    areas::devices::{
        DevicesAction, DevicesArea, DevicesChoice, DevicesRow, DevicesStepper, DevicesSwitch, IconPickerVm,
    },
};

/// Switches only the Linux app has, whose keys only a Linux build has: another's stand in for them.
#[cfg(target_os = "linux")]
const ONLY_ON_LINUX: (DevicesSwitch, DevicesSwitch) =
    (DevicesSwitch::AutomaticRam, DevicesSwitch::Microphone);
#[cfg(not(target_os = "linux"))]
const ONLY_ON_LINUX: (DevicesSwitch, DevicesSwitch) =
    (DevicesSwitch::PluginSetting(900), DevicesSwitch::PluginSetting(901));

/// What the Printers card's buttons send, which only a Linux build has too.
#[cfg(target_os = "linux")]
const PRINTERS: DevicesAction = DevicesAction::Printers;
#[cfg(not(target_os = "linux"))]
const PRINTERS: DevicesAction = DevicesAction::ResetIcon;

pub fn area(m: &MachineVm, running: bool) -> DevicesArea {
    let off = !running;
    let kind = if m.is_windows { "Windows" } else { "Ubuntu" };
    let locked = if off { "" } else { "The VM must be off to change these." };
    let mut sound = vec![switch(
        DevicesSwitch::Sound,
        "Sound",
        (
            "Through PipeWire",
            "Off, the guest's sound card plays nothing, and QEMU gets no way to your audio server or any other \
             socket of your desktop's.",
        ),
        (true, off),
    )];
    sound.push(switch(
        ONLY_ON_LINUX.1,
        "Microphone",
        (
            "Through PipeWire",
            "Off by default. Gives Windows a microphone mapped to this PC's default audio input.",
        ),
        (false, off),
    ));
    DevicesArea {
        icon: Some(IconPickerVm {
            current: m.icon,
            default: MachineIcon::default_for(if m.is_windows {
                GuestKind::Windows
            } else {
                GuestKind::Linux
            }),
            reset_label: format!("Reset to the {kind} Icon"),
        }),
        processor: card(
            "Processor and Memory",
            if off { "" } else { "Power off to change the CPU size, RAM or pinning." },
            linux_processor(off),
        ),
        video_memory: m
            .is_windows
            .then(|| {
                let about = (
                    "In GiB, 0 for none",
                    "The most video memory one program in Windows can have. A program that goes past it loses its \
                     GPU device, and others carry on. 0 is no cap.",
                );
                let cap = stepper(DevicesStepper::Vram, "Video Memory Cap", about, "0", off);
                card("Video Memory", locked, vec![cap])
            })
            .flatten(),
        sound: m.is_windows.then(|| card("Sound", locked, sound)).flatten(),
        printers: (m.is_windows && running).then(|| card("Printers", "", linux_printers())).flatten(),
        usb: card(
            "USB Devices",
            if running {
                "Attach moves a device to the VM. Streaming keeps it on this PC."
            } else {
                "The VM must be running to attach one"
            },
            linux_usb(running),
        ),
        security: card(
            "Security",
            "",
            vec![switch(
                DevicesSwitch::NoJail,
                "Start Without a Jail",
                (
                    "Only on a PC with no Landlock",
                    "Only on a PC whose kernel has no Landlock, where QEMU and the daemon then run as you with \
                     nothing around them. A guest that broke out would have your account.",
                ),
                (false, true),
            )],
        ),
        startup: card("Starting", "", linux_startup()),
        guest: card(
            "Guest",
            if running { "" } else { "The machine has to be running for these: they run in the guest." },
            linux_guest(m, running),
        ),
        machine: card(
            "Machine",
            if off { "" } else { "Shut the VM down first." },
            linux_machine(&m.name, off),
        ),
        plugins: plugins(),
        apps: m.is_windows.then(|| app_windows(&m.name, running)),
        ..DevicesArea::default()
    }
}

fn linux_printers() -> Vec<DevicesRow> {
    vec![
        DevicesRow::Note(note(
            "local-printers",
            "Shared printers",
            (
                "Add or remove a Windows copy. Linux keeps the printer.",
                "Add a CUPS queue already shared over IPPS. Remove only Windows copies added here, even if the \
                 printer is offline.",
            ),
            vec![button("Close", PRINTERS, true)],
        )),
        DevicesRow::Note(note(
            "windows-printer-0",
            "Office",
            ("ipps://desk.local/printers/Office", ""),
            vec![button("Remove from Windows", PRINTERS, true)],
        )),
        DevicesRow::Note(note(
            "local-printer-0",
            "Labels",
            ("ipps://desk.local/printers/Labels", ""),
            vec![button("Add to Windows", PRINTERS, true)],
        )),
    ]
}

fn linux_processor(off: bool) -> Vec<DevicesRow> {
    vec![
        choice(
            DevicesChoice::Profile,
            "Performance Profile",
            (
                "4 cores, 8 GiB",
                "Sets the cores, the RAM and Core Pinning below in one go, sized for this PC. On this PC: Light: 4 \
                 cores, 8 GiB. Balanced: 8 cores, 16 GiB. Gaming: 8 cores, 32 GiB, pinned.",
            ),
            &["Light", "Balanced", "Gaming"],
            off,
        ),
        stepper(DevicesStepper::Cores, "Cores", ("This PC has 16", ""), "4", off),
        stepper(DevicesStepper::Ram, "RAM", ("Up to 56 GiB", "8 GiB stay with this PC."), "8 GiB", off),
        switch(
            ONLY_ON_LINUX.0,
            "Set RAM automatically",
            (
                "Adjusts to demand. Restarting Windows stops this VM.",
                "Start with half on PCs up to 32 GiB, or 16 GiB on larger PCs. Turn this off to restore the saved \
                 amount.",
            ),
            (false, off),
        ),
        switch(
            DevicesSwitch::VcachePin,
            "Core Pinning",
            (
                "On the V-Cache cores, CPUs 0-7,16-23",
                "Keeps the VM on the CPU's best cores for a game. The other cores are left to this PC.",
            ),
            (false, off),
        ),
        switch(
            DevicesSwitch::EntireCpu,
            "Use the entire CPU",
            (
                "16 cores · 32 threads · Shared with Linux",
                "Guesthouse counts available threads at startup. Linux can use the same cores.",
            ),
            (true, off),
        ),
        choice(
            DevicesChoice::CpuPlacement,
            "CPU mode",
            (
                "Linux can use every available thread",
                "Automatic prefers 3D V-Cache under light load. High demand or missing samples restore all \
                 available threads.",
            ),
            &["Standard", "Automatic"],
            true,
        ),
        choice(
            DevicesChoice::HostScheduling,
            "Host Scheduling",
            (
                "Keep the current Linux scheduling policy",
                "Background requests SCHED_BATCH for this VM's standard vCPU threads. Automatic uses Linux CPU \
                 pressure. Default releases the request. CPU placement stays the same.",
            ),
            &["Default", "Background", "Automatic"],
            true,
        ),
    ]
}

fn linux_startup() -> Vec<DevicesRow> {
    vec![
        switch(
            DevicesSwitch::StartWithPc,
            "Start With This PC",
            (
                "When Guesthouse starts at login",
                "Starts this machine when Guesthouse starts at login. That is turned on in Preferences.",
            ),
            (true, true),
        ),
        switch(
            DevicesSwitch::PauseOnSleep,
            "Pause When This PC Sleeps",
            (
                "Pause when this PC sleeps and continue on wake",
                "Holds a systemd-logind delay lock so this machine pauses before suspend and continues on wake.",
            ),
            (false, true),
        ),
        choice(
            DevicesChoice::OnClose,
            "When Closing",
            (
                "What happens when the screen closes or Guesthouse quits",
                "Applies when closing this machine's screen window or quitting Guesthouse.",
            ),
            &["Default", "Keep Running", "Pause", "Shut Down"],
            true,
        ),
    ]
}

fn linux_usb(running: bool) -> Vec<DevicesRow> {
    let device = |id: &str, name: &str, about: &str, inside: bool| {
        let move_it = if inside {
            button("Detach", DevicesAction::DetachUsb(id.to_owned()), running)
        } else {
            button("Attach", DevicesAction::AttachUsb(id.to_owned()), running)
        };
        DevicesRow::Note(note(&format!("usb-{id}"), name, (about, ""), vec![move_it]))
    };
    let mut rows = vec![
        device("046d:085e", "BRIO Ultra HD Webcam", "046d:085e · Camera · Microphone", false),
        device("0781:5583", "Ultra Fit", "0781:5583. This PC is using it: disk", false),
        device("054c:0ce6", "DualSense Wireless Controller", "054c:0ce6 · Gamepad", true),
    ];
    if asked("asked") {
        rows.push(DevicesRow::Question(question(
            "usb-in-use",
            "Attach Ultra Fit?",
            "This PC is using it: disk. It stops working here until it is detached or the VM stops. If it is a \
             disk, unmount it first.",
            ("Attach", false),
        )));
    }
    rows
}

fn linux_guest(m: &MachineVm, running: bool) -> Vec<DevicesRow> {
    let folder = m.name.to_lowercase().replace(' ', "-");
    let file = format!("/home/me/.config/guesthouse/machines/{folder}/password");
    let mut account = note(
        "account",
        "Account",
        ("", "Windows signs in by itself. The password is for permission prompts, Remote Desktop and SSH."),
        vec![button("Copy Path", DevicesAction::Copy(file.clone()), true)],
    );
    account.subtitle = format!("guest, with its password in {file}");
    if !m.is_windows {
        account.info =
            "For a console login if the desktop won't start. The app gets in with its own key.".to_owned();
        return vec![DevicesRow::Note(account)];
    }
    let show = |id: &str| button("Show", DevicesAction::Explain(id.to_owned()), true);
    let mut recipe = note(
        "recipe",
        "Game Streaming",
        ("From Guesthouse. All 4 steps ran.", ""),
        vec![show("recipe"), button("Run Again", DevicesAction::RunRecipeAgain, running)],
    );
    recipe.block =
        Some("winget install --id Valve.Steam\nwinget install --id LizardByte.Sunshine".to_owned());
    let mut lean = note(
        "lean",
        "Lean Windows",
        (
            "Made without Windows' extra apps",
            "Made without the apps Windows adds for every account. Run Again takes out any that came back.",
        ),
        vec![show("lean"), button("Run Again", DevicesAction::RunLeanAgain, running)],
    );
    lean.block = Some(
        "- Phone Link (Microsoft.YourPhone): a program that runs in the background\n\
         - Teams (free) (MSTeams): a program that runs in the background\n\
         - News (Microsoft.BingNews): updates from the Store"
            .to_owned(),
    );
    let scanning = note(
        "scanning",
        "Virus Scanning",
        (r"Defender doesn't scan D:\Games. Everything else is scanned.", ""),
        vec![button("Scan Them Again", DevicesAction::ScanAgain, running)],
    );
    [account, recipe, lean, scanning].map(DevicesRow::Note).to_vec()
}

fn linux_machine(name: &str, off: bool) -> Vec<DevicesRow> {
    let delete = danger("Delete", DevicesAction::Remove, off);
    let mut rows =
        vec![DevicesRow::Note(note("remove", "Delete Machine", ("Its disk too", ""), vec![delete]))];
    if asked("asked") {
        rows.push(DevicesRow::Question(question(
            "remove-question",
            &format!("Delete {name}?"),
            "This deletes its disk and everything on it, in /var/lib/guesthouse-vms/win11. It cannot be undone.",
            ("Delete", true),
        )));
    }
    rows
}
