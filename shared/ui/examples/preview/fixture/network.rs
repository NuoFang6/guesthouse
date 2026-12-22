//! What the Network and Sharing pages show of a made-up machine: its network and port forwards, its
//! clipboard and folders, Remote View, Remote Access and AI tools. The words are the hosts' own.
//!
//! `GUESTHOUSE_APP_PREVIEW` also takes the names of what these pages can be in the middle of, each on
//! the first machine: `bridged`, `held` (traffic through one interface), `forward` (one being
//! added) and `no-network`, which are off, and `pairing`, `pairing-open`, `remove-device`,
//! `mac-folders` and `old-token` (its Overview and Hardware too).

use guesthouse_ui::{
    MachineStatus, MachineVm,
    areas::network::{
        AddForwardVm, BridgeHelpVm, BridgeVm, CardShareVm, ChoiceVm, EntryVm, ForwardsVm, LargeMtuVm, McpVm,
        NetworkAdvancedVm, NetworkVm, PasstVm, RemoteAccessVm, ServiceVm, SharingVm, TokenVm, VirtioFsVm,
        remote::{ConnectVm, DeviceVm, PairingVm, PermissionVm, RemoteViewVm},
    },
};

const SECOND_ADAPTER: &str = "The guest sees a second network adapter, which only Guesthouse uses.";

/// Shuts a machine down, for a state about what can only change while it is off.
pub fn turn_off(m: &mut MachineVm) {
    m.status = MachineStatus::Off;
    m.can_start = true;
    m.can_stop = false;
    m.can_screen = false;
    m.preview_image = None;
}

fn strings(all: &[&str]) -> Vec<String> {
    all.iter().map(|each| (*each).to_owned()).collect()
}

fn saved(value: &str) -> EntryVm {
    EntryVm { value: value.to_owned(), saved: value.to_owned() }
}

/// Fills the area as the Mac app does where `mac`, else as the Linux app does.
pub fn dress(m: &mut MachineVm, mac: bool) {
    let state = std::env::var("GUESTHOUSE_APP_PREVIEW").unwrap_or_default();
    let state = state.as_str();
    if matches!(state, "bridged" | "held" | "forward" | "no-network" | "mac-folders") {
        turn_off(m);
    }
    let off = m.status == MachineStatus::Off;
    let windows = m.is_windows;
    let area = &mut m.areas.network;
    area.network = Some(network(state, mac, off, windows));
    area.forwards = Some(forwards(state, mac, off, windows));
    area.advanced = Some(NetworkAdvancedVm {
        note: (!off).then(|| {
            if mac {
                "Shut down the machine to change MAC address."
            } else {
                "The VM must be off to change these."
            }
            .to_owned()
        }),
        passt: (!mac && state != "bridged").then(|| PasstVm {
            on: true,
            can_toggle: off && state != "held",
            subtitle: if state == "held" {
                "Always on while traffic goes only through one interface"
            } else {
                "Needs no root"
            }
            .to_owned(),
        }),
        mac: if state == "bridged" {
            EntryVm { value: "52:54:00:4e:21:7b".to_owned(), saved: "52:54:00:4e:21:7a".to_owned() }
        } else {
            saved("52:54:00:4e:21:7a")
        },
        can_edit: off,
    });
    area.sharing = Some(sharing(state, mac, off, windows));
    area.remote_view = (mac || windows).then(|| remote_view(state, mac, off));
    area.remote_access = (mac || windows).then(|| remote_access(mac, off, windows));
    area.mcp = Some(McpVm { allowed: off });
    if state == "old-token" {
        area.token = Some(TokenVm {});
        area.card_share = Some(vec![card_share()]);
    }
}

fn network(state: &str, mac: bool, off: bool, windows: bool) -> NetworkVm {
    let modes = if mac { ["Shared (NAT)", "None", "Bridged (vmnet)"] } else { ["NAT", "None", "Bridged"] };
    let shown = match state {
        "bridged" => "Bridged",
        "no-network" => "None",
        _ => "NAT",
    };
    let mode = modes.iter().position(|mode| mode.contains(shown)).unwrap_or(0);
    let (mode_short, mode_long) = match (shown, mac) {
        ("Bridged", true) => (
            "Bridged directly to a host network interface via Apple vmnet.",
            "Appears as a separate device on your LAN.",
        ),
        ("None", true) => ("No network interface attached to this machine.", ""),
        (_, true) => (
            "Guest shares this Mac's internet connection via QEMU user-mode NAT.",
            "Inbound access from the Mac uses Port Forwards below.",
        ),
        ("Bridged", false) => ("On this PC's network, with an address from its router", SECOND_ADAPTER),
        ("None", false) => {
            ("No internet", "Guesthouse can still reach the guest, and a shared folder still works.")
        }
        _ if state == "held" => ("Uses passt, through wg0 and nothing else", SECOND_ADAPTER),
        _ => ("Uses passt", SECOND_ADAPTER),
    };
    let bridge = (shown == "Bridged").then(|| {
        if mac {
            BridgeVm {
                name: EntryVm { value: "en1".to_owned(), saved: "en0".to_owned() },
                status: "Available: en0, en1, en5, bridge0".to_owned(),
                help: None,
            }
        } else {
            BridgeVm {
                name: saved("br0"),
                status: "There is no bridge named br0 on this PC.".to_owned(),
                help: Some(BridgeHelpVm {
                    open: true,
                    body: "Make br0 with enp5s0 in it, with NetworkManager.".to_owned(),
                    commands: Some(
                        "nmcli connection add type bridge ifname br0 con-name br0\n\
                         nmcli connection add type bridge-slave ifname enp5s0 master br0\n\
                         nmcli connection up br0"
                            .to_owned(),
                    ),
                }),
            }
        }
    });
    NetworkVm {
        modes: strings(&modes),
        mode,
        mode_short: mode_short.to_owned(),
        mode_long: mode_long.to_owned(),
        note: (!off).then(|| {
            if mac {
                "Shut down the machine to change network mode."
            } else {
                "The VM must be off to change these. Running now with passt."
            }
            .to_owned()
        }),
        can_edit: off,
        through: (shown == "NAT").then(|| {
            let mut names = vec!["Any"];
            names.extend(if mac {
                &["en0", "en1", "en2", "en3", "en5", "ap1", "awdl0", "llw0", "utun0", "utun1", "utun2"][..]
            } else {
                &["enp5s0", "wg0"][..]
            });
            ChoiceVm { chosen: if state == "held" { names.len() - 1 } else { 0 }, names: strings(&names) }
        }),
        dns: (state == "held" && !mac)
            .then(|| EntryVm { value: "10.64.0.1".to_owned(), saved: String::new() }),
        bridge,
        large_mtu: (mac && !windows && shown == "NAT").then(|| LargeMtuVm {
            on: true,
            unavailable: (!off).then(|| "Waiting for the agent to reconnect.".to_owned()),
        }),
    }
}

fn forwards(state: &str, mac: bool, off: bool, windows: bool) -> ForwardsVm {
    let row = |protocol: &str, host: u16, guest: u16| {
        (format!("{protocol} {host} → {guest}"), format!("127.0.0.1:{host} reaches guest port {guest}"))
    };
    ForwardsVm {
        rows: match state {
            "bridged" | "no-network" => Vec::new(),
            _ if windows => vec![row("TCP", 13389, 3389), row("TCP", 2222, 22), row("UDP", 27015, 27015)],
            _ => vec![row("TCP", 2222, 22)],
        },
        can_edit: off,
        adding: (state == "forward").then(|| AddForwardVm {
            protocols: strings(&["TCP", "UDP"]),
            protocol: 0,
            host: "8080".to_owned(),
            guest: String::new(),
            message: if mac {
                "Enter host and guest port numbers (1–65535)."
            } else {
                "A program on this PC connects to the host port, and reaches the guest port."
            }
            .to_owned(),
            can_add: false,
        }),
    }
}

fn sharing(state: &str, mac: bool, off: bool, windows: bool) -> SharingVm {
    let folder = if mac { "/Users/me/Shared" } else { "/home/me/Shared" };
    let mut out = SharingVm {
        clipboard: Some(true),
        drag_files: (!mac && windows).then_some(true),
        // The Linux app gives a Linux guest no folder.
        folder: if !mac && !windows {
            String::new()
        } else if mac || off {
            folder.to_owned()
        } else {
            format!("{folder}. The VM must be off to change this.")
        },
        folder_place: match (mac, windows) {
            (true, true) if !off => "on Q:",
            (true, _) => "at http://10.0.2.4/3f9c0a7be41d55e2/",
            (false, _) => "as a drive, from its next start, for files up to 4 GiB",
        }
        .to_owned(),
        has_folder: (mac || windows) && state != "mac-folders",
        read_only: windows,
        can_edit: off,
        ..SharingVm::default()
    };
    if mac && !windows {
        out.virtiofs = Some(VirtioFsVm { on: true, can_toggle: off, project_files: Some(true) });
    }
    #[cfg(target_os = "macos")]
    if mac {
        use guesthouse_ui::areas::network::MacFoldersVm;
        let folders = ["Desktop", "Documents", "Downloads", "Movies", "Music", "Pictures"];
        let modes = strings(&["Off", "Read Only", "Read & Write"]);
        out.mac_folders = windows.then(|| MacFoldersVm {
            enabled: state == "mac-folders",
            folders: folders
                .iter()
                .enumerate()
                .map(|(n, name)| {
                    ((*name).to_owned(), ChoiceVm { names: modes.clone(), chosen: [1, 1, 2, 0, 0, 1][n] })
                })
                .collect(),
        });
        out.drive = windows.then(|| if off { saved("") } else { saved("Q") });
        out.quarantine = true;
    }
    out
}

fn remote_access(mac: bool, off: bool, windows: bool) -> RemoteAccessVm {
    let service = |name: &str, mac_line: &str, linux_line: &str, on| ServiceVm {
        name: name.to_owned(),
        note: if mac { mac_line } else { linux_line }.to_owned(),
        on,
        can_toggle: !mac || !off,
    };
    let mut rows = Vec::new();
    if windows {
        let words = ("Windows RDP on guest port 3389", "On guest port 3389");
        rows.push(service("Remote Desktop", words.0, words.1, true));
    }
    let ssh = if mac { "SSH Server" } else { "SSH" };
    rows.push(service(ssh, "OpenSSH on guest port 22", "Windows keeps what it has", !windows));
    RemoteAccessVm { rows }
}

fn remote_view(state: &str, mac: bool, off: bool) -> RemoteViewVm {
    const NETWORK: &str = "Devices on the same network can reach this machine's screen once they are paired.";
    const REMOVED: &str = "It will be disconnected and will have to be paired again to view this machine.";
    let device = |name: &str, tag: &str, connected: bool, expanded: bool| DeviceVm {
        fingerprint: tag.replace(' ', ""),
        name: name.to_owned(),
        line: format!("{} · {tag}", if connected { "Viewing now" } else { "Not connected" }),
        connected,
        expanded,
        confirming: (state == "remove-device" && !connected).then(|| format!("Remove {name}? {REMOVED}")),
        permissions: [
            ("input", "Control", true),
            ("clipboard", "Clipboard", connected),
            ("files", "Files", false),
            ("sound", "Sound", true),
            ("mic", "Microphone", false),
            ("camera", "Camera", false),
        ]
        .map(|(what, label, on)| PermissionVm { what: what.to_owned(), label: label.to_owned(), on })
        .to_vec(),
    };
    let pairing = match state {
        "pairing" => PairingVm::Waiting {
            title: "Galaxy Tab wants to pair".to_owned(),
            detail: "Code 482 917, 43 s left to answer\nCheck that this code matches the one shown on the \
                     device before you press Accept."
                .to_owned(),
        },
        "pairing-open" => PairingVm::Open {
            left: "Closes in 1:35".to_owned(),
            steps: "1. In remoteman on the other device, add a computer and enter the address above.\n\
                    2. If remoteman shows a fingerprint, check that it matches the one above.\n\
                    3. The device waits, and its name and a code appear here. Check that the code matches \
                    the one on the device, then press Accept. Pairing closes when the device has been \
                    answered, or when the time is up."
                .to_owned(),
        },
        _ => PairingVm::Closed { text: "Closed. iPad was paired.".to_owned(), can_open: !off },
    };
    RemoteViewVm {
        description: if mac {
            NETWORK.to_owned()
        } else {
            format!(
                "A preview: so far it has only run on my PC, with a Windows machine on an NVIDIA card and on \
                 one AMD card. {NETWORK}"
            )
        },
        allowed: true,
        headline: if off {
            "On. The screen is shared once the machine is running."
        } else {
            "Pixel 9 is viewing this machine."
        }
        .to_owned(),
        connect: (!off).then(|| {
            let address = if mac { "studio.local:7300" } else { "192.168.1.20:7300\nor studio.local:7300" };
            let copied = address.lines().next().unwrap_or_default();
            ConnectVm {
                address: Some((address.to_owned(), copied.to_owned())),
                port: Some("7300".to_owned()),
                fingerprint: Some("3f9c 0a7b e41d 55e2…".to_owned()),
            }
        }),
        pairing: Some(pairing),
        devices: Some(vec![
            device("Pixel 9", "aa11 bb22", !off, !off),
            device("iPad", "dd44 ee55", false, false),
        ]),
    }
}

/// A card two machines run on, as the Linux app reads it.
fn card_share() -> CardShareVm {
    let row = |name: &str, line: &str| (name.to_owned(), line.to_owned());
    CardShareVm {
        name: "NVIDIA GeForce RTX 5090".to_owned(),
        note: Some(
            "Each machine's GPU time is the driver's last one-second sample of its processes. Its video \
             memory is first what the guest has allocated, which its cap holds, then what the driver \
             charges its processes with, the daemon's own work included, which is what the card gives it."
                .to_owned(),
        ),
        rows: vec![
            row("Whole card", "Load 37%, video engine 4%, video memory 9.0 of 32 GiB"),
            row("Windows 11", "Graphics 31%, video 3%. Video memory 5.2 of 8 GiB, 6.0 GiB on the card"),
            row("Test Bench", "Graphics 2%. Video memory 0.6 of 8 GiB, 0.9 GiB on the card"),
        ],
    }
}
