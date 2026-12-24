//! What the Windows app's own cards show: its Hardware, Network, Storage and Sharing.
//!
//! States of `GUESTHOUSE_APP_PREVIEW` that only these pages have:
//!
//! - `staged`: Network and Storage have changes to save too. `refused`: what the service or a page
//!   says is wrong with them. `locked`: nothing can be changed, as while a machine runs.
//! - `hyper-v`, `hyper-v-restart`: what bridging waits for. `platform`, `platform-turning`, `platform-restart`: what
//!   Guesthouse's own VMM waits for.
//! - `pairing`: pairing is open. `pair-code`: a device waits for an answer. `viewed`: a device has the
//!   screen, and AI tools are let in.
//! - `bare`: a machine with no forwards, folders, snapshots or devices yet.

use guesthouse_ui::{
    HardwareDraftVm, NetworkDraftVm, PlatformVm, PortForwardVm, RemoteDeviceVm, SharedFolderVm, SharingVm,
    SnapshotVm, StorageVm, UiAction,
};

/// Whether the preview is asked for `state`.
pub fn asked(state: &str) -> bool {
    std::env::var("GUESTHOUSE_APP_PREVIEW").is_ok_and(|now| now == state)
}

pub fn hardware() -> HardwareDraftVm {
    let hint = if asked("locked") {
        Some("Turn off the machine to edit hardware.")
    } else {
        asked("refused").then_some(
            "Windows gives virtual machines at most 60 GB now, as other machines and this PC need the rest. \
             Choose less memory, or shut another machine down first.",
        )
    };
    HardwareDraftVm {
        memory_gb: 16,
        memory_min_gb: 2,
        memory_max_gb: 128,
        cpus: 8,
        cpus_min: 1,
        cpus_max: 32,
        gpu_mode: "Auto".to_owned(),
        gpu_modes: ["Auto", "NVIDIA GeForce RTX 5090", "AMD Radeon(TM) Graphics", "None"]
            .map(String::from)
            .to_vec(),
        gpu_name: "NVIDIA GeForce RTX 5090".to_owned(),
        show_dlss: true,
        dlss: true,
        show_tpm: true,
        tpm: true,
        show_native: true,
        native_refused: platform().map(|_| {
            "Guesthouse's own VMM needs Windows' feature \"Windows Hypervisor Platform\", which is off."
                .to_owned()
        }),
        can_change_native: !asked("locked") && platform().is_none(),
        platform: platform(),
        dirty: asked("refused"),
        can_edit: !asked("locked"),
        apply_hint: hint.map(String::from),
        ..HardwareDraftVm::default()
    }
}

fn platform() -> Option<PlatformVm> {
    let row = |about: &str, button: &str, can_press, action| PlatformVm {
        about: about.to_owned(),
        button: button.to_owned(),
        can_press,
        action,
    };
    let on = UiAction::EnableHypervisorPlatform;
    if asked("platform") {
        let about = "Guesthouse's own VMM runs on this feature of Windows, which is off. Turning it on takes a few \
                     minutes, and then Windows has to restart.";
        Some(row(about, "Turn On…", true, on))
    } else if asked("platform-turning") {
        Some(row(
            "Being turned on, 40% done. No machine can start until it's done.",
            "Turning On…",
            false,
            on,
        ))
    } else {
        let about = "It's turned on. Windows has to restart to finish.";
        asked("platform-restart").then(|| row(about, "Restart Windows…", true, UiAction::RestartWindows))
    }
}

pub fn network() -> NetworkDraftVm {
    let forward = |id: &str, host: &str, guest: &str| PortForwardVm {
        id: id.to_owned(),
        protocol: "tcp".to_owned(),
        host_port: host.to_owned(),
        guest_port: guest.to_owned(),
    };
    let waits = asked("hyper-v") || asked("hyper-v-restart");
    let mut modes = vec![("shared".to_owned(), "Shared NAT".to_owned())];
    if !waits {
        let adapters = ["Ethernet", "Wi-Fi", "Thunderbolt Networking"];
        modes.extend(adapters.map(|name| (format!("bridged:{name}"), name.to_owned())));
    }
    NetworkDraftVm {
        enabled: true,
        selected_mode: "shared".to_owned(),
        modes,
        forwards: if asked("bare") {
            Vec::new()
        } else {
            vec![forward("0", "8080", "80"), forward("1", "2222", "22")]
        },
        new_host_port: if asked("staged") { "33890".to_owned() } else { String::new() },
        new_guest_port: if asked("staged") { "3389".to_owned() } else { String::new() },
        hyper_v_needed: asked("hyper-v"),
        restart_pending: asked("hyper-v-restart"),
        forwards_problem: asked("refused").then(|| "Give each forward both ports, 1 to 65535.".to_owned()),
        dirty: asked("staged") || asked("refused"),
        can_edit: !asked("locked"),
        ..NetworkDraftVm::default()
    }
}

pub fn storage() -> StorageVm {
    let share = |index: usize, path: &str, read_only| SharedFolderVm {
        index,
        name: format!("Share {}", index + 1),
        host_path: path.to_owned(),
        read_only,
    };
    let snapshot = |name: &str, created: &str| SnapshotVm {
        name: name.to_owned(),
        created_label: created.to_owned(),
        size_label: "Snapshot".to_owned(),
    };
    let (locked, bare, refused) = (asked("locked"), asked("bare"), asked("refused"));
    let mut shares = vec![share(0, r"D:\Projects", false), share(1, r"C:\Users\Public\Documents", true)];
    if refused {
        shares.push(share(2, "", false));
    }
    StorageVm {
        can_edit: !locked,
        shares: if bare { Vec::new() } else { shares },
        shares_problem: refused.then(|| "Give each shared folder a path, or remove it.".to_owned()),
        snapshots: if bare {
            Vec::new()
        } else {
            vec![snapshot("Before the update", "ID 3"), snapshot("Clean state", "Current state")]
        },
        snapshot_name_input: if asked("staged") { "With the driver".to_owned() } else { String::new() },
        can_snapshot: asked("staged"),
        can_rollback: !locked,
        disk_gb: if asked("staged") { 160 } else { 128 },
        disk_current_gb: Some(128),
        disk_current_label: "Now 128 GB at most (disks only grow; guest expands at next start).".to_owned(),
        can_grow: asked("staged"),
        disk_folder: r"C:\ProgramData\Guesthouse\Machines\Windows 11".to_owned(),
        disk_problem: refused.then(|| "The disk couldn't be moved: drive E: has 12 GB free.".to_owned()),
        can_move: !locked && !refused,
        can_duplicate: !locked && !refused,
        dirty: asked("staged") || refused,
        ..StorageVm::default()
    }
}

pub fn sharing() -> SharingVm {
    let permissions = [
        ("input", "Control", true),
        ("clipboard", "Clipboard", true),
        ("files", "Files", false),
        ("sound", "Sound", true),
        ("mic", "Microphone", false),
        ("camera", "Camera", false),
    ];
    let device = |name: &str, line: &str, print: &str| RemoteDeviceVm {
        fingerprint: print.to_owned(),
        name: name.to_owned(),
        line: line.to_owned(),
        permissions: permissions.map(|(what, label, on)| (what.to_owned(), label.to_owned(), on)).to_vec(),
    };
    let off = SharingVm {
        rv_toggle_enabled: true,
        rv_status: "Off".to_owned(),
        mcp_can_toggle: true,
        mcp_status: "Off".to_owned(),
        ..SharingVm::default()
    };
    if asked("bare") {
        return off;
    }
    let (viewed, waits) = (asked("viewed"), asked("pair-code"));
    let open = waits || asked("pairing");
    SharingVm {
        rv_enabled: true,
        rv_status: if viewed {
            "iPad is viewing this machine.".to_owned()
        } else {
            "Ready. A paired device can connect.".to_owned()
        },
        rv_can_unpair: true,
        rv_address: Some("192.168.1.20:7792".to_owned()),
        rv_fingerprint: Some("9f2c41ab07d35e8812c4f6a09b7de35140ce7782ab1f4d6690e2c3b85a7714fd".to_owned()),
        rv_note: asked("refused").then(|| "Another program on this PC uses port 7792.".to_owned()),
        rv_viewer_note: viewed.then(|| {
            "One device shows this machine at a time, so iPad has its screen and the machine's window here has \
             lost it. Open screen takes it back, and iPad's view ends. Neither connects again by itself."
                .to_owned()
        }),
        rv_held_note: open.then(|| "Clipboard sharing with this PC pauses until pairing closes.".to_owned()),
        rv_pairing_open: open,
        rv_can_open_pairing: !open,
        rv_pairing_status: if waits {
            Some("42 s left to answer".to_owned())
        } else if open {
            Some("Closes in 1:45".to_owned())
        } else {
            Some("Closed. Nobody paired in time.".to_owned())
        },
        rv_pending_device: waits.then(|| ("Living Room TV".to_owned(), "482 913".to_owned())),
        rv_devices: vec![
            device("iPad", if viewed { "Viewing now · 9f2c 41ab" } else { "Paired · 9f2c 41ab" }, "9f2c41ab"),
            device("Work Laptop", "Paired · 07d3 5e88", "07d35e88"),
        ],
        mcp_enabled: viewed,
        mcp_clients: if viewed {
            vec![("Claude Desktop".to_owned(), true), ("Cursor".to_owned(), false)]
        } else {
            Vec::new()
        },
        mcp_config_snippet: if viewed { MCP_CONFIG.to_owned() } else { String::new() },
        ..off
    }
}

const MCP_CONFIG: &str = r#"{
  "mcpServers": {
    "ruxn": {
      "command": "C:\\Program Files\\Guesthouse\\ruxn-mcp.exe",
      "args": ["--transport", "stdio"]
    }
  }
}"#;
