//! The repo's own guest folder: everything the app sends is there, and nothing that must not be.

#![cfg(target_os = "linux")]

use std::fs;
use std::path::PathBuf;

const SENT_TO_THE_GUEST: [&str; 35] = [
    "SetupComplete.cmd",
    "amd-media-foundation.ps1",
    "api-check.ps1",
    "autounattend.xml",
    "check.ps1",
    "clipboard-ask.ps1",
    "console.ps1",
    "display-remove.ps1",
    "display-name.ps1",
    "display.ps1",
    "finish.ps1",
    "guest-rights.ps1",
    "guest-tools.ps1",
    "handover.ps1",
    "helper-link.ps1",
    "helper-start.ps1",
    "helper-stop.ps1",
    "idle.ps1",
    "lean-check.ps1",
    "lean-start.ps1",
    "lean.ps1",
    "logon-secret.ps1",
    "nv-files.ps1",
    "nv-media-foundation.ps1",
    "nv-profiles.ps1",
    "nv-store.ps1",
    "nvme-ready.ps1",
    "scan-exclusions.ps1",
    "session.ps1",
    "setmode.ps1",
    "setup.ps1",
    "share-start.ps1",
    "uninstall.ps1",
    "window-size-ask.ps1",
    "window-speed.ps1",
];

fn guest_file(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../guest/windows").join(name)
}

/// A file of the viewer's helpers, which are Guesthouse's program in the guest.
fn viewer_file(name: &str) -> String {
    fs::read_to_string(guest_file("app/src/viewer").join(name)).unwrap()
}

/// Verifies session helpers authenticate with per-start keys and never touch the agent token.
#[test]
fn no_helper_in_the_users_session_is_given_the_token() {
    let start = fs::read_to_string(guest_file("helper-start.ps1")).unwrap();
    assert!(!start.contains("icacls") && !start.contains("token"), "{start}");
    assert!(start.contains("Start-ViewerHelper -Name $helperName -Port $helper.Port "), "{start}");
    let viewer = viewer_file("../viewer.rs") + &viewer_file("windows.rs");
    assert!(!viewer.contains("token.txt"));
    assert!(viewer.contains("pub fn read_key() -> Option<String> {"), "each helper reads its key");
    assert!(viewer.contains("key_from(&String::from_utf8_lossy(&input))"));
    for ask in ["clipboard-ask.ps1", "window-size-ask.ps1"] {
        let text = fs::read_to_string(guest_file(ask)).unwrap();
        assert!(text.contains("$helper = Connect-ViewerHelper 87"), "{ask}");
        assert!(!text.contains("token.txt") && !text.contains("WriteLine($key"), "{ask}");
    }
    // The program makes the key and gives it to the helper on its input: no script has it.
    let session = fs::read_to_string(guest_file("session.ps1")).unwrap();
    assert!(session.contains("Invoke-InSession (\"start $Name $Port $(Get-HelperLeft $Deadline)\""));
    for name in SENT_TO_THE_GUEST {
        let text = fs::read(guest_file(name)).unwrap();
        assert!(
            !String::from_utf8_lossy(&text).contains("token.txt /grant"),
            "{name} lets someone read the token"
        );
    }
    let rights = fs::read_to_string(guest_file("guest-rights.ps1")).unwrap();
    assert!(
        rights.contains("$token = Join-Path $Folder 'token.txt'")
            && rights.contains("Set-TokenRules $token $ownerSid")
    );
}

#[test]
fn everything_the_app_sends_is_in_the_repo() {
    for name in SENT_TO_THE_GUEST {
        assert!(guest_file(name).is_file(), "{name} is missing");
    }
}

/// The registry entries are Windows' own to share with other programs, so the script may only ever
/// touch the ones under its own name, and never names a folder the user didn't make or install into.
#[test]
fn the_window_speed_script_removes_only_its_own_entries() {
    let script = fs::read_to_string(guest_file("window-speed.ps1")).unwrap();
    assert!(script.contains("$ours = 'guesthouse-window-speed-'"));
    let removals: Vec<&str> = script.lines().filter(|line| line.contains("Remove-Item")).collect();
    assert_eq!(removals.len(), 2, "{removals:?}");
    assert!(removals[0].trim_start().starts_with("Our-Entries $key |"), "{}", removals[0]);
    assert!(removals[1].contains("SubKeyCount -eq 0") && removals[1].contains("ValueCount -eq 0"));
    assert!(script.contains("$_.FullName -ne $windows"), "Windows' own folder gets no entry");
    assert!(script.contains("WOW6432Node"), "a 32-bit program reads its own copy of the key");
}

/// Which transforms NVIDIA's driver has for a card, what they're called and which files they're in
/// is the driver's to say, and the user brings the driver. The script holds none of that: it reads
/// the INF in the guest, for the card the host names, and writes only through the one function that
/// takes an entry read from it.
#[test]
fn the_transforms_script_registers_only_what_the_drivers_inf_asks_for() {
    let script = fs::read_to_string(guest_file("nv-media-foundation.ps1")).unwrap();
    let code: Vec<&str> = script.lines().filter(|line| !line.trim_start().starts_with('#')).collect();
    let id = regex::Regex::new("[0-9A-Fa-f]{8}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}").unwrap();
    for line in &code {
        assert!(!id.is_match(line), "a transform's ID is in the script: {line}");
        assert!(!line.to_lowercase().contains(".dll"), "a driver file is named in the script: {line}");
    }
    assert!(script.contains("[IO.File]::ReadAllLines($inf,"));
    assert!(script.trim_end().ends_with("\nRegister-Transforms $store $card"));
    assert!(!script.contains("$card ="), "the card is the host's to name");
    let writes: Vec<&&str> = code.iter().filter(|line| line.contains(".SetValue(")).collect();
    assert_eq!(writes.len(), 2, "{writes:?}");
    assert!(writes.iter().all(|line| line.contains("$key.SetValue($entry.Name, ")), "{writes:?}");
    assert_eq!(script.matches("Write-Entry $entry").count(), 1, "only an entry from the INF is written");
    for removal in ["Remove-Item", "DeleteSubKey", "DeleteValue"] {
        assert!(!script.contains(removal), "nothing in the registry is removed: {removal}");
    }
}

/// The switch for hardware transforms is Windows' own, and every maker's transforms go by it, so one
/// that someone set otherwise has to last through every start. A transform's own entries follow the
/// INF, as that is how a changed driver's are taken.
#[test]
fn the_transforms_script_leaves_the_switch_as_someone_set_it() {
    let script = fs::read_to_string(guest_file("nv-media-foundation.ps1")).unwrap();
    let left = "if ($has -eq 'other' -and $entry.Key -match $switchKey) {";
    let (before, after) = script.split_once(left).expect("a switch value with other data is left");
    assert!(!before.contains("Write-Entry $entry"), "it is left before anything is written");
    assert!(after.trim_start().starts_with("$left++"), "and counted, so the start says so");
    assert!(script.contains("if (-not ($written -or $failed -or $left)) { return \"kept $all in "));
}

#[test]
fn the_amd_transforms_script_holds_no_ids_deletes_nothing_and_leaves_the_switch_alone() {
    let script = fs::read_to_string(guest_file("amd-media-foundation.ps1")).unwrap();
    let code: Vec<&str> = script.lines().filter(|line| !line.trim_start().starts_with('#')).collect();
    let id = regex::Regex::new("[0-9A-Fa-f]{8}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}").unwrap();
    for line in &code {
        assert!(!id.is_match(line), "a transform's ID is in the script: {line}");
        assert!(!line.to_lowercase().contains(".dll"), "a driver file is named in the script: {line}");
    }
    for removal in ["Remove-Item", "DeleteSubKey", "DeleteValue"] {
        assert!(!script.contains(removal), "nothing in the registry is removed: {removal}");
    }
    let left = "if ($has -eq 'other' -and $entry.key -match $switchKey) {";
    let (before, after) = script.split_once(left).expect("a switch value with other data is left");
    assert!(!before.contains("Write-Entry $entry"), "it is left before anything is written");
    assert!(after.trim_start().starts_with("$left++"), "and counted, so the start says so");
    assert!(script.contains("if (-not ($written -or $failed -or $left)) { \"kept $all in "));
}

/// The helpers for dragged files and app windows listen on the guest's network, so both the firewall
/// rule and the helper itself keep each to this PC's end of QEMU's private link. Nothing else gets in,
/// not a program on the guest itself, and only a caller that shows it has the key is served.
#[test]
fn the_files_and_app_windows_helpers_only_answer_the_host() {
    let start = fs::read_to_string(guest_file("helper-start.ps1")).unwrap();
    let rules: Vec<&str> = start.lines().filter(|line| line.contains("New-NetFirewallRule")).collect();
    assert_eq!(rules.len(), 1, "{rules:?}");
    assert!(rules[0].contains("-LocalPort $helper.Port -RemoteAddress 10.0.2.2"), "{}", rules[0]);
    assert!(start.contains("'files'       = @{ Port = 8767; Rule = 'gpupv-files' }"));
    assert!(start.contains("'app-windows' = @{ Port = 8769; Rule = 'gpupv-app-windows' }"));
    assert!(start.contains("-Tell:([bool]$helper.Rule)"), "the host is told the key of those it reaches");
    let files = viewer_file("windows/files.rs");
    assert!(files.contains("const HOST: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 2);"));
    assert!(files.contains("Helper::new(key, IpAddr::V4(HOST), "));
    let state = viewer_file("windows/app_windows/state.rs");
    assert!(state.contains("pub const HOST_ADDRESS: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 2);"));
    let link = viewer_file("windows/app_windows/link.rs");
    assert!(link.contains("if from.ip() != IpAddr::V4(HOST_ADDRESS) {"));
    assert!(!link.contains("is_loopback"), "a program in the guest is not let in");
    assert!(link.contains("> UNAUTHENTICATED_MAX {"), "connections that have not shown the key are capped");
}

/// A helper is started under its name by the helper of the user's session, which ends it by that name
/// in whichever session it runs, so nothing is left holding the helper's port. A helper that can't
/// listen ends, as the next one couldn't either, and a loop that went on would keep a core busy.
#[test]
fn a_stopped_helper_leaves_nothing_and_one_that_cannot_listen_leaves() {
    let stop = fs::read_to_string(guest_file("helper-stop.ps1")).unwrap();
    assert!(stop.contains("Stop-ViewerHelper $helperName 2000 $helperDeadline"), "{stop}");
    assert!(stop.contains("Stop-ViewerHelper $helperName 0 $helperDeadline"), "{stop}");
    let serve = viewer_file("windows.rs");
    assert!(serve.contains("let Ok(listener) = TcpListener::bind(address) else { return 1 };"));
    assert!(serve.contains("let Ok((stream, _)) = listener.accept() else { return 1 };"));
    let link = viewer_file("windows/app_windows/link.rs");
    assert!(link.contains("let Ok((client, from)) = listener.accept() else { std::process::exit(1) };"));
}

/// Verifies the install check recognizes the agent service or fallback scheduled task.
#[test]
fn the_install_check_looks_for_the_agents_service() {
    let check = fs::read_to_string(guest_file("check.ps1")).unwrap();
    assert!(check.contains(
        "(Get-Service -Name 'GuesthouseAgent' -ea 0).StartType -ne 'Automatic' -and -not (Get-ScheduledTask gpupv-agent -ea 0)"
    ));
    let setup = fs::read_to_string(guest_file("setup.ps1")).unwrap();
    assert!(setup.contains("Register-ScheduledTask -TaskName 'gpupv-agent'"), "the fallback");
}

#[test]
fn the_answer_file_holds_no_password() {
    let answers = fs::read_to_string(guest_file("autounattend.xml")).unwrap();
    assert_eq!(answers.matches("<Value>@PASSWORD@</Value>").count(), 2);
    assert_eq!(answers.matches("<PlainText>true</PlainText>").count(), 2);
}

#[test]
fn the_account_is_named_by_the_host_everywhere_the_scripts_need_it() {
    let answers = fs::read_to_string(guest_file("autounattend.xml")).unwrap();
    assert_eq!(answers.matches("@USER@").count(), 4, "full name, name, display name and the sign-in");
    assert!(!answers.contains(">gpupv<"), "the default name belongs to the app, not the template");
    for name in ["finish.ps1", "check.ps1"] {
        let script = fs::read_to_string(guest_file(name)).unwrap();
        assert!(script.contains("$user = '@USER@'"), "{name} takes the name from the host");
        assert!(!script.contains("gpupv$"), "{name} still matches the default name by hand");
    }
}

/// Verifies console display work runs via the session helper without per-account logon tasks.
#[test]
fn the_consoles_work_is_the_session_helpers() {
    let take_over = guest_file("../drivers/windows-display/setup/install-take-over.ps1");
    for path in [guest_file("finish.ps1"), take_over.clone()] {
        let script = fs::read_to_string(&path).unwrap();
        assert!(!script.contains("Register-ScheduledTask"), "{} makes a task", path.display());
    }
    let install = fs::read_to_string(take_over).unwrap();
    assert!(install.contains("take-over.txt"), "the take-over's size is kept for console.ps1");
    let console = fs::read_to_string(guest_file("console.ps1")).unwrap();
    assert!(console.contains("take-over.txt") && console.contains("setmode.ps1"), "{console}");
    let rights = fs::read_to_string(guest_file("guest-rights.ps1")).unwrap();
    assert!(!rights.contains("@USER@"), "the rights name no account");
    for gone in ["Grant-SessionFile", "Set-LogonTaskForEveryone", "S-1-5-4"] {
        assert!(!rights.contains(gone), "the rights still have {gone}");
    }
    let shown =
        fs::read_to_string(guest_file("../drivers/windows-display/setup/take-over-display.ps1")).unwrap();
    assert!(!shown.contains("$Log") && !shown.contains("Out-File"), "the take-over writes no file");
    // Hosts don't put remoteman in a guest whose take-over they can't see tells the displays apart.
    assert!(shown.contains(guesthouse_remote_view_core::install::TAKE_OVER_MARK), "{shown}");
    let report = fs::read_to_string(guest_file("report.ps1")).unwrap();
    assert!(report.contains("'console.log'") && report.contains(r"$dataDir\cap\console.log"));
}

/// Windows names its groups in its own language, so a script that asks for one by its English
/// name works on an English Windows only.
#[test]
fn no_script_finds_a_group_by_its_english_name() {
    for name in SENT_TO_THE_GUEST.iter().filter(|name| name.ends_with(".ps1")) {
        let script = fs::read_to_string(guest_file(name)).unwrap();
        for line in script.lines().filter(|line| !line.trim_start().starts_with('#')) {
            assert!(!line.contains("Administrators"), "{name} names the Administrators group: {line}");
        }
    }
    let check = fs::read_to_string(guest_file("check.ps1")).unwrap();
    assert!(check.contains("-SID $administrators"), "the check finds the group by its number");
    assert!(check.contains("$administrators = 'S-1-5-32-544'"));
}

/// Windows is installed without a licence, and the only keys the answer file can carry are Microsoft's
/// KMS client keys, which pick an edition and activate nothing. The template itself carries none: the
/// edition and its key are filled in from the disc the machine installs from.
#[test]
fn the_only_keys_are_the_published_ones_that_activate_nothing() {
    let answers = fs::read_to_string(guest_file("autounattend.xml")).unwrap();
    assert!(!answers.contains("<ProductKey>"), "the template picks its key when it is filled");
    assert!(answers.contains("<Value>@EDITION@</Value>"));
    assert!(answers.contains("@PRODUCT_KEY@"));
    let keys: Vec<&str> = guesthouse_app_core::iso::WINDOWS_EDITIONS.iter().map(|(_, key)| *key).collect();
    assert_eq!(
        keys,
        ["W269N-WFGWX-YVC9B-4J6C9-T83GX", "KBN8V-HFGQ4-MGXVD-347P6-PDQGT", "MH37W-N47XK-V7XM9-C7227-GCQG9"],
        "adding another key is a decision, and one that would activate Windows is not one this makes"
    );
}

#[test]
fn only_the_host_reaches_the_agent() {
    let setup = fs::read_to_string(guest_file("setup.ps1")).unwrap();
    assert!(setup.contains("-RemoteAddress 10.0.2.2"));
    // The agent's own tests (app/tests/agent.rs) hold it to answering that address alone.
    let options = fs::read_to_string(guest_file("app/src/agent.rs")).unwrap();
    assert!(options.contains(r#"host_address: "10.0.2.2".into()"#));
}

#[test]
fn no_token_is_kept_in_the_folder() {
    assert!(!guest_file(".token").exists());
    assert!(!guest_file("token.txt").exists());
}

/// A task in the user's session that starts PowerShell by itself gets a window from the default
/// terminal, which is Windows Terminal on Windows 11, and Windows Terminal doesn't hide it for
/// -WindowStyle Hidden: an empty PowerShell window stays open as long as the helper runs. Each one
/// launches PowerShell hidden, while SYSTEM agent/handover and session helpers run windowless.
#[test]
fn no_task_in_the_user_s_session_opens_a_window() {
    for name in SENT_TO_THE_GUEST.iter().filter(|name| name.ends_with(".ps1")) {
        let script = fs::read_to_string(guest_file(name)).unwrap();
        for line in script.lines().filter(|line| line.contains("New-ScheduledTaskAction")) {
            if ["setup.ps1", "guest-tools.ps1"].contains(name) {
                assert!(script.contains("-User 'SYSTEM'"), "{line}");
                continue;
            }
            if *name == "handover.ps1" {
                assert!(script.contains("Set-ScheduledTask -TaskName $oldTask -Action"), "{line}");
                continue;
            }
            assert!(
                line.contains("-Execute conhost.exe -Argument ")
                    && line.contains("--headless powershell.exe"),
                "{name}: {line}"
            );
            assert!(!line.contains("WindowStyle"), "{name}: {line}");
        }
    }
}
