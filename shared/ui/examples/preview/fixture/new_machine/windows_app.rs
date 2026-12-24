//! More of the Windows app's New Machine than `sheets.rs` shows: the systems it really offers, a drive to
//! start from, and a machine being made.

use super::super::sheets;
use guesthouse_ui::{AppModel, DriveOptionVm, DrivePartitionVm, NewMachineVm, NewSystemOption};

const CHECKED: &str = "Downloaded and checked by Guesthouse";
/// Each system's id and name, whether it takes an installer, and its line.
const SYSTEMS: [(&str, &str, bool, &str); 7] = [
    ("ubuntu", "Ubuntu 26.04", false, CHECKED),
    ("fedora", "Fedora 45", false, CHECKED),
    ("debian", "Debian 13", false, CHECKED),
    ("arch linux", "Arch Linux", false, CHECKED),
    ("windows", "Windows 11", true, "From your ISO, or its install.wim or install.esd"),
    ("linux-iso", "Another Linux ISO", true, "An Ubuntu or Fedora installer ISO you pick"),
    ("drive", "Start from a drive (experimental)", false, "A system on this PC's own partitions"),
];
const WINDOWS: usize = 4;
const DRIVE: usize = 6;

pub fn stage(model: &mut AppModel, state: &str) {
    let form = match state {
        "new-iso" => NewMachineVm {
            installer_path: String::new(),
            missing_lines: vec!["A name no other machine has.".to_owned(), "A Windows image.".to_owned()],
            ..form(WINDOWS)
        },
        "new-drive" => NewMachineVm {
            drive_mode: true,
            is_linux: false,
            name: "drive".to_owned(),
            drive_options: drives(),
            plan_lines: lines(&[
                "Starts the system on the partitions you choose as a guest, in place. Nothing is installed or \
                 copied.",
                "Windows can't use those partitions while it runs.",
                "It draws with the card only if the system has Guesthouse's guest drivers.",
            ]),
            ..form(DRIVE)
        },
        "new-native" => NewMachineVm {
            show_native: true,
            native: true,
            can_change_native: true,
            card_index: 1,
            card_note: Some(
                "Changed to None, as Guesthouse's own VMM can't give a machine a card yet. It goes back to Auto when \
                 Native Backend is turned off. A Linux machine that is made without a card can't be given one \
                 later."
                    .to_owned(),
            ),
            ..form(0)
        },
        "new-making" => NewMachineVm {
            creating: true,
            making_lines: making(),
            download_label: Some("Downloading Ubuntu 26.04".to_owned()),
            download_pct: Some(41),
            ..form(0)
        },
        "new-refused" => NewMachineVm {
            making_lines: making(),
            error: Some("The download stopped: releases.ubuntu.com closed the connection.".to_owned()),
            ..form(0)
        },
        _ => return,
    };
    model.new_machine = form;
}

fn lines(all: &[&str]) -> Vec<String> {
    all.iter().map(|line| (*line).to_owned()).collect()
}

/// The systems the form lists, which the app knows before the form opens too.
pub fn systems() -> Vec<NewSystemOption> {
    let system = |&(id, label, needs_installer, hint): &(&str, &str, bool, &str)| NewSystemOption {
        id: id.to_owned(),
        label: label.to_owned(),
        needs_installer,
        hint: hint.to_owned(),
    };
    SYSTEMS.iter().map(system).collect()
}

fn form(system_index: usize) -> NewMachineVm {
    let windows = system_index == WINDOWS;
    NewMachineVm {
        systems: systems(),
        system_index,
        editions: lines(&[
            "Auto (Pro or first)",
            "Windows 11 Pro",
            "Windows 11 Home",
            "Windows 11 Pro for Workstations",
            "Windows 11 Education",
            "Windows 11 Enterprise",
        ]),
        desktops: lines(&["None, a server", "GNOME", "KDE Plasma", "Sway", "Hyprland"]),
        desktop_index: 1,
        cards: lines(&["Auto (Default)", "None (CPU only)", "NVIDIA GeForce RTX 5080", "AMD Radeon 610M"]),
        location: String::new(),
        user: String::new(),
        name: if windows { "win11" } else { "ubuntu" }.to_owned(),
        plan_lines: lines(&[
            "Downloads Ubuntu 26.04's installer, about 3 GB, from releases.ubuntu.com.",
            "Installs it on a 128 GB disk with no questions, with guest as its administrator.",
            "Its first boot sets it up without the card, and it has its card from the next boot on.",
            "About 30 minutes, longer when Mesa is built on the guest.",
        ]),
        ..sheets::new_machine(!windows)
    }
}

fn making() -> Vec<String> {
    lines(&[
        "Making the machine's folder",
        "Making a 128 GB disk",
        "Reading Ubuntu's signed list of its installers",
        "The list's signature is Ubuntu's own",
        "Downloading ubuntu-26.04-live-server-amd64.iso from releases.ubuntu.com",
        "1.2 of 3.0 GB",
    ])
}

fn drives() -> Vec<DriveOptionVm> {
    let part = |number, label: &str, mounted, selected| DrivePartitionVm {
        number,
        label: label.to_owned(),
        mounted,
        selected,
    };
    vec![
        DriveOptionVm {
            drive: 0,
            label: "Samsung SSD 990 PRO 2TB (drive 0, 2 TB)".to_owned(),
            is_windows_drive: true,
            checked_note: None,
            partitions: Vec::new(),
        },
        DriveOptionVm {
            drive: 1,
            label: "WD_BLACK SN850X 1000GB (drive 1, 1 TB)".to_owned(),
            is_windows_drive: false,
            checked_note: Some("[Ready] Fedora 45, with Guesthouse's guest drivers".to_owned()),
            partitions: vec![
                part(1, "#1 · EFI system · 629 MB", false, true),
                part(2, "#2 · Linux · root · 512 GB", false, true),
                part(3, "#3 · Basic data · Games · 487 GB (mounted D:)", true, false),
            ],
        },
    ]
}
