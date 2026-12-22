//! The sheets the Mac and Linux apps open, and the Windows app's report. States:
//!
//! - `about`, `log`, `log-reading`, `log-empty`, `keys`.
//! - `license`: a plugin's terms. `permission`: what one of its permissions is.
//! - `report`: Send Report, ready to go. `report-gathering`, `report-thin` (little to go on),
//!   `report-long` (a report of many files), `report-unsent` (it couldn't be sent), `report-sending`,
//!   `report-sent`, `report-saved`. The Mac app can't send one, so there the last ones but `report-saved`
//!   look as `report` does.
//! - On the Windows app `report` is its own sheet, and `report-gathering`, `report-unsent`,
//!   `report-sent` and `report-saved` are its stages.

use guesthouse_ui::{
    AppModel, ReportVm,
    areas::dialogs::{
        AboutVm, DialogsSheet, LogVm, PluginDetailsVm, ReportSendVm, ReportSheetVm, ShortcutsVm,
    },
};

/// The Linux app's icon, as its About has it.
const ICON: &[u8] = include_bytes!(
    "../../../../../linux/app/data/icons/hicolor/scalable/apps/io.github.xnixy.Guesthouse.svg"
);
const REPORT_ID: &str = "GH-7Q2M-4XKD";
const WHAT: &str = "The screen went black after I made the window bigger.";
const KINDS: [&str; 6] =
    ["Won't start", "Crashed", "Picture is wrong", "Slow", "Install failed", "Something else"];

/// Shows the state named `state`, if it is one of these.
pub fn stage(model: &mut AppModel, state: &str) {
    let mac = model.areas.dialogs.mac_settings.is_some();
    // The Windows app has a sheet of its own for its report, and none of the others.
    if !model.areas_only {
        if state.starts_with("report") {
            model.report = windows_report(state);
        }
        return;
    }
    let machines = model.machines.iter().map(|m| m.name.clone()).collect();
    let Some(sheet) = sheet(state, machines, mac) else { return };
    model.report.open = false;
    model.areas.dialogs.open = Some(sheet);
}

fn sheet(state: &str, machines: Vec<String>, mac: bool) -> Option<DialogsSheet> {
    let details = |title, name: &str, text: &str| {
        DialogsSheet::PluginDetails(PluginDetailsVm { title, name: name.to_owned(), text: text.into() })
    };
    Some(match state {
        "about" if mac => {
            DialogsSheet::About(AboutVm { version: "Version 0.22.0 (2200)".to_owned(), icon_svg: None })
        }
        "about" => DialogsSheet::About(AboutVm { version: "0.22.0".to_owned(), icon_svg: Some(ICON) }),
        "log" => DialogsSheet::Log(log(Some(log_text()), mac)),
        "log-reading" => DialogsSheet::Log(log(None, mac)),
        "log-empty" => DialogsSheet::Log(log(Some(String::new()), mac)),
        "keys" => DialogsSheet::Shortcuts(if mac { mac_keys() } else { linux_keys() }),
        "license" => details("License and notices", "Pad bridge 1.2.0", TERMS),
        "permission" => details("Windows installation", "Pad bridge 1.2.0 · guest-install", PERMISSION),
        _ => DialogsSheet::Report(report(state.strip_prefix("report")?, machines, mac)),
    })
}

fn log(text: Option<String>, mac: bool) -> LogVm {
    let path = if mac {
        "/Users/me/Library/Application Support/Guesthouse/agent.log"
    } else {
        "/home/me/.local/state/guesthouse/guesthouse.log"
    };
    LogVm { path: path.to_owned(), text, read: 1 }
}

fn log_text() -> String {
    let mut lines = Vec::new();
    for hour in 8..14 {
        lines.extend([
            format!("{hour:02}:02:11 Windows 11: started on the NVIDIA GeForce RTX 5090"),
            format!("{hour:02}:02:19 Windows 11: the guest's agent answered"),
            format!("{hour:02}:14:40 Ubuntu was exported to /home/me/Backups/ubuntu.guesthouse"),
            format!("{hour:02}:31:07 app: could not remember a setting: the disk is full"),
            format!(
                "{hour:02}:47:52 Test Bench stopped by itself. QEMU's last words: qemu-system-x86_64: could \
                 not open the drive: it is in use by another process"
            ),
            format!("{hour:02}:58:03 Ubuntu was shut down from inside the guest."),
        ]);
    }
    lines.join("\n")
}

fn keys(groups: &[(&str, &[(&str, &str)])]) -> ShortcutsVm {
    let owned = |rows: &[(&str, &str)]| {
        rows.iter().map(|(title, keys)| ((*title).to_owned(), (*keys).to_owned())).collect()
    };
    ShortcutsVm { groups: groups.iter().map(|(title, rows)| ((*title).to_owned(), owned(rows))).collect() }
}

fn mac_keys() -> ShortcutsVm {
    keys(&[
        (
            "Window & Navigation",
            &[
                ("Command Palette", "Cmd+K"),
                ("New Machine", "Cmd+N"),
                ("Settings", "Cmd+,"),
                ("Keyboard Shortcuts", "Cmd+?"),
                ("Switch Machine Tab", "Cmd+1 to Cmd+8"),
            ],
        ),
        ("Machine", &[("Start Selected Machine", "Cmd+Return"), ("Open Screen Viewer", "Cmd+Shift+O")]),
    ])
}

fn linux_keys() -> ShortcutsVm {
    keys(&[
        (
            "Library",
            &[
                ("New Machine", "Ctrl+N"),
                ("Settings of the Selected Machine", "Ctrl+,"),
                ("Command Palette", "Ctrl+K"),
                ("Keyboard Shortcuts", "Ctrl+?"),
                ("Quit", "Ctrl+Q"),
            ],
        ),
        (
            "Guest Screen",
            &[
                ("Give Back the Keyboard and Leave Fullscreen", "Ctrl+Alt+G"),
                ("Fullscreen", "Ctrl+Alt+Enter"),
                ("Capture the Mouse", "Ctrl+Alt+M"),
                ("Performance Overlay", "Ctrl+Alt+P"),
            ],
        ),
    ])
}

const TERMS: &str = "LICENSE
MIT License

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the \"Software\"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in
all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED \"AS IS\", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

NOTICE.txt
The names of the pads are trademarks of their owners.";

const PERMISSION: &str = "Installs its own service in Windows, as LOCAL SERVICE.
Runs setup.exe /quiet once, as SYSTEM.

Windows files · version 1.2.0
pad-service.exe
setup.exe

Review the programs and accounts before approving. Installers can make system-wide changes inside Windows.";

fn report(stage: &str, mut machines: Vec<String>, mac: bool) -> ReportSheetVm {
    let (nobody, kinds) = if mac {
        let kinds = ["Won't start", "Crashed", "Picture / Graphics", "Slow", "Install failed", "Other"];
        ("No specific machine", kinds)
    } else {
        ("None, it's about the app", KINDS)
    };
    machines.push(nobody.to_owned());
    let contents = match stage {
        "-gathering" if mac => "Gathering logs…".to_owned(),
        "-gathering" => "Gathering what goes in…".to_owned(),
        _ if mac => "Includes scrubbed app/agent logs and hardware summary.".to_owned(),
        "-long" => holds(18),
        _ => holds(3),
    };
    // The Mac app only saves a report.
    let mut send = (!mac).then(ReportSendVm::default);
    if let Some(send) = &mut send {
        send.sending = stage == "-sending";
        send.id = (stage == "-sent").then(|| REPORT_ID.to_owned());
        send.problem = (stage == "-unsent").then(|| {
            "It wasn't sent. The server gave no answer. It is still in \
             /home/me/.local/share/guesthouse/reports/report-2026-12-21.zip, and Save to File… keeps a copy."
                .to_owned()
        });
    }
    ReportSheetVm {
        machines,
        machine: 0,
        kinds: kinds.map(str::to_owned).to_vec(),
        kind: 2,
        guest_serial: true,
        guest_logs: !matches!(stage, "-thin"),
        thin: (stage == "-thin").then(|| {
            "The machine isn't running, so the report has nothing from inside the guest. The fullest report \
             comes with it running: start it, make the problem happen if you can, then send."
                .to_owned()
        }),
        description: if stage == "-gathering" { String::new() } else { WHAT.to_owned() },
        contact: String::new(),
        contents,
        ready: stage != "-gathering",
        saved: (stage == "-saved").then(|| {
            let home = if mac { "/Users/me" } else { "/home/me" };
            format!("{home}/Desktop/report-2026-12-21.zip")
        }),
        send,
    }
}

/// What a report holds, with this many files of the machine's runs.
fn holds(runs: usize) -> String {
    let mut lines: Vec<String> = ["app/guesthouse.log", "app/app.json", "machine/machine.json"]
        .into_iter()
        .chain(["host/facts.txt", "host/checks.txt"])
        .map(str::to_owned)
        .collect();
    lines.extend((0..runs).map(|slot| format!("runs/slot-{slot}/daemon.out")));
    lines.extend(
        [
            "description.txt, summary.json, manifest.txt",
            "",
            "Not in it:",
            "host/kernel-log.txt: this user may not read the kernel's log",
            "  to get it yourself: sudo dmesg",
        ]
        .map(str::to_owned),
    );
    lines.join("\n")
}

fn windows_report(state: &str) -> ReportVm {
    let mut vm = ReportVm {
        open: true,
        machines: ["None (general)", "Windows 11", "Test Bench"].map(str::to_owned).to_vec(),
        machine_index: 1,
        kinds: KINDS.map(str::to_owned).to_vec(),
        kind_index: 2,
        stage_label: "Write details".to_owned(),
        note: WHAT.to_owned(),
        ..ReportVm::default()
    };
    if state == "report-gathering" {
        vm.stage_label = "Preparing diagnostics...".to_owned();
        vm.busy = true;
    } else if state != "report" {
        vm.stage_label = "Bundle ready".to_owned();
        vm.is_ready = true;
        vm.logs_preview =
            r"Archive ready: C:\ProgramData\Guesthouse\reports\report-2026-12-21.zip (184320 bytes)"
                .to_owned();
    }
    match state {
        "report-unsent" => vm.error = Some("The report wasn't sent: the server gave no answer.".to_owned()),
        "report-sent" => {
            vm.sent_id = Some(REPORT_ID.to_owned());
            vm.done_message = Some(format!(
                "Report uploaded (ID: {REPORT_ID}). You can open a GitHub issue referencing it."
            ));
        }
        "report-saved" => {
            vm.done_message = Some(r"Saved bundle to C:\Users\me\Desktop\report-2026-12-21.zip".to_owned());
        }
        _ => {}
    }
    vm
}
