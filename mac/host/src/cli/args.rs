// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Command-line argument parser for `guesthouse-vm`.

use crate::cli::Problem;
use crate::extra_disks::DiskController;
use crate::network::Protocol;

/// Parsed `guesthouse-vm` subcommand and options.
#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Help,
    List { json: bool },
    Status(String),
    McpScreen(String),
    Start { machine: String, wait: bool },
    Stop(String),
    Off(String),
    Log { machine: String, lines: usize },
    ShowCommand(String),
    New { name: String, options: NewOptions },
    Remove { machine: String, yes: bool },
    Duplicate { machine: String, name: Option<String>, throwaway: bool, delete_when_stopped: bool },
    Export { machine: String, file: String },
    Import { file: String, name: Option<String> },
    Snapshots(String),
    TakeSnapshot { machine: String, name: String },
    GoBack { machine: String, snapshot: Option<String>, yes: bool },
    DeleteSnapshot { machine: String, snapshot: String, yes: bool },
    Show(String),
    Set { machine: String, key: String, value: String },
    Forward { machine: String, action: ForwardAction },
    Disk { machine: String, action: DiskAction },
    Idle { machine: String, minutes: Option<u64> },
    Lean(String),
    ScanAll(String),
    Usb(UsbAction),
    Telemetry,
    CheckUpdate { nightly: bool },
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct NewOptions {
    pub kind: Option<String>,
    pub disk_path: Option<String>,
    pub iso: Option<String>,
    pub disk_gb: Option<u64>,
    pub disk_folder: Option<String>,
    pub cores: Option<u32>,
    pub memory_mb: Option<u64>,
    pub user: Option<String>,
    pub remote_desktop: Option<bool>,
    pub ssh: Option<bool>,
    pub lean: Option<bool>,
    pub code: Option<String>,
    pub vars: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ForwardAction {
    Add { protocol: Protocol, host: u16, guest: u16 },
    Remove { protocol: Protocol, host: u16, guest: u16 },
}

#[derive(Debug, PartialEq, Eq)]
pub enum DiskAction {
    List,
    Controller { index: usize, controller: DiskController },
    Add { size_gb: u64, folder: Option<String>, label: Option<String> },
    Attach { path: String, read_only: bool, label: Option<String> },
    Grow { size_gb: u64 },
    Remove { index: usize, delete_file: bool },
}

#[derive(Debug, PartialEq, Eq)]
pub enum UsbAction {
    List { machine: Option<String> },
    Attach { machine: String, device_id: String },
    Detach { machine: String, device_id: String },
}

fn usage_err(msg: impl Into<String>) -> Problem {
    Problem::Usage(msg.into())
}

fn need<'a>(args: &'a [String], i: usize, what: &str) -> Result<&'a str, Problem> {
    args.get(i).map(String::as_str).ok_or_else(|| usage_err(format!("Missing {what}.")))
}

fn parse_bool_word(word: &str) -> Result<bool, Problem> {
    match word.to_ascii_lowercase().as_str() {
        "on" | "true" | "yes" | "1" => Ok(true),
        "off" | "false" | "no" | "0" => Ok(false),
        _ => Err(usage_err(format!("Expected on or off, got `{word}`."))),
    }
}

fn parse_protocol(word: &str) -> Result<Protocol, Problem> {
    match word.to_ascii_lowercase().as_str() {
        "tcp" => Ok(Protocol::Tcp),
        "udp" => Ok(Protocol::Udp),
        _ => Err(usage_err(format!("Expected tcp or udp, got `{word}`."))),
    }
}

fn parse_u64(word: &str, what: &str) -> Result<u64, Problem> {
    word.parse().map_err(|_| usage_err(format!("Invalid {what}: `{word}`.")))
}

fn parse_u32(word: &str, what: &str) -> Result<u32, Problem> {
    word.parse().map_err(|_| usage_err(format!("Invalid {what}: `{word}`.")))
}

fn parse_u16(word: &str, what: &str) -> Result<u16, Problem> {
    word.parse().map_err(|_| usage_err(format!("Invalid {what}: `{word}`.")))
}

/// Parses CLI arguments (without program name `argv[0]`).
pub fn parse(args: &[String]) -> Result<Command, Problem> {
    let Some(cmd) = args.first().map(String::as_str) else {
        return Ok(Command::Help);
    };
    let rest = &args[1..];
    match cmd {
        "-h" | "--help" | "help" => Ok(Command::Help),
        "list" | "ls" => {
            if rest.is_empty() {
                Ok(Command::List { json: false })
            } else if rest.len() == 1 && rest[0] == "--json" {
                Ok(Command::List { json: true })
            } else {
                Err(usage_err("list accepts only optional `--json`."))
            }
        }
        "mcp-screen" => one_arg(rest, "machine", Command::McpScreen),
        "status" => one_arg(rest, "machine", Command::Status),
        "show" => one_arg(rest, "machine", Command::Show),
        "command" => one_arg(rest, "machine", Command::ShowCommand),
        "stop" => one_arg(rest, "machine", Command::Stop),
        "off" => one_arg(rest, "machine", Command::Off),
        "snapshots" => one_arg(rest, "machine", Command::Snapshots),
        "lean" => one_arg(rest, "machine", Command::Lean),
        "scan-all" => one_arg(rest, "machine", Command::ScanAll),
        "share" | "telemetry" => exact_no_extra(rest, Command::Telemetry),
        "start" => parse_start(rest),
        "log" => parse_log(rest),
        "new" => parse_new(rest),
        "remove" | "rm" => parse_remove(rest),
        "duplicate" => parse_duplicate(rest),
        "export" => {
            let machine = need(rest, 0, "machine")?.to_owned();
            let file = need(rest, 1, "output file")?.to_owned();
            ensure_consumed(rest, 2)?;
            Ok(Command::Export { machine, file })
        }
        "import" => parse_import(rest),
        "take-snapshot" => {
            let machine = need(rest, 0, "machine")?.to_owned();
            let name = need(rest, 1, "snapshot name")?.to_owned();
            ensure_consumed(rest, 2)?;
            Ok(Command::TakeSnapshot { machine, name })
        }
        "go-back" => parse_go_back(rest),
        "delete-snapshot" => parse_delete_snapshot(rest),
        "set" => {
            let machine = need(rest, 0, "machine")?.to_owned();
            let key = need(rest, 1, "setting name")?.to_owned();
            let value = need(rest, 2, "setting value")?.to_owned();
            ensure_consumed(rest, 3)?;
            Ok(Command::Set { machine, key, value })
        }
        "forward" => parse_forward(rest),
        "disk" => parse_disk(rest),
        "idle" => parse_idle(rest),
        "usb" => parse_usb(rest),
        "check-update" => parse_check_update(rest),
        other => Err(usage_err(format!("Unknown command `{other}`."))),
    }
}

fn exact_no_extra(rest: &[String], command: Command) -> Result<Command, Problem> {
    ensure_consumed(rest, 0)?;
    Ok(command)
}

fn ensure_consumed(rest: &[String], used: usize) -> Result<(), Problem> {
    if let Some(extra) = rest.get(used) {
        return Err(usage_err(format!("Unexpected argument `{extra}`.")));
    }
    Ok(())
}

fn one_arg(rest: &[String], what: &str, make: fn(String) -> Command) -> Result<Command, Problem> {
    let val = need(rest, 0, what)?.to_owned();
    ensure_consumed(rest, 1)?;
    Ok(make(val))
}

fn parse_start(rest: &[String]) -> Result<Command, Problem> {
    let machine = need(rest, 0, "machine")?.to_owned();
    let mut wait = true;
    for flag in &rest[1..] {
        if flag == "--no-wait" {
            wait = false;
        } else {
            return Err(usage_err(format!("Unexpected flag `{flag}` for start.")));
        }
    }
    Ok(Command::Start { machine, wait })
}

fn parse_log(rest: &[String]) -> Result<Command, Problem> {
    let machine = need(rest, 0, "machine")?.to_owned();
    let mut lines = 40usize;
    let mut i = 1;
    while i < rest.len() {
        if rest[i] == "--lines" {
            let n = need(rest, i + 1, "line count")?;
            lines = parse_u64(n, "line count")? as usize;
            i += 2;
        } else {
            return Err(usage_err(format!("Unexpected argument `{}` for log.", rest[i])));
        }
    }
    Ok(Command::Log { machine, lines })
}

fn parse_remove(rest: &[String]) -> Result<Command, Problem> {
    let machine = need(rest, 0, "machine")?.to_owned();
    let mut yes = false;
    for flag in &rest[1..] {
        if flag == "--yes" || flag == "-y" {
            yes = true;
        } else {
            return Err(usage_err(format!("Unexpected argument `{flag}` for remove.")));
        }
    }
    Ok(Command::Remove { machine, yes })
}

fn parse_duplicate(rest: &[String]) -> Result<Command, Problem> {
    let machine = need(rest, 0, "machine")?.to_owned();
    let mut name = None;
    let mut throwaway = false;
    let mut delete_when_stopped = false;
    let mut i = 1;
    while i < rest.len() {
        match rest[i].as_str() {
            "--name" => {
                name = Some(need(rest, i + 1, "copy name")?.to_owned());
                i += 2;
            }
            "--throwaway" => {
                throwaway = true;
                i += 1;
            }
            "--delete-when-stopped" => {
                delete_when_stopped = true;
                i += 1;
            }
            other => return Err(usage_err(format!("Unexpected argument `{other}` for duplicate."))),
        }
    }
    if delete_when_stopped && !throwaway {
        return Err(usage_err("--delete-when-stopped requires --throwaway."));
    }
    Ok(Command::Duplicate { machine, name, throwaway, delete_when_stopped })
}

fn parse_import(rest: &[String]) -> Result<Command, Problem> {
    let file = need(rest, 0, "archive file")?.to_owned();
    let mut name = None;
    let mut i = 1;
    while i < rest.len() {
        if rest[i] == "--name" {
            name = Some(need(rest, i + 1, "machine name")?.to_owned());
            i += 2;
        } else {
            return Err(usage_err(format!("Unexpected argument `{}` for import.", rest[i])));
        }
    }
    Ok(Command::Import { file, name })
}

fn parse_go_back(rest: &[String]) -> Result<Command, Problem> {
    let machine = need(rest, 0, "machine")?.to_owned();
    let mut snapshot = None;
    let mut yes = false;
    for arg in &rest[1..] {
        if arg == "--yes" || arg == "-y" {
            yes = true;
        } else if snapshot.is_none() && !arg.starts_with('-') {
            snapshot = Some(arg.clone());
        } else {
            return Err(usage_err(format!("Unexpected argument `{arg}` for go-back.")));
        }
    }
    Ok(Command::GoBack { machine, snapshot, yes })
}

fn parse_delete_snapshot(rest: &[String]) -> Result<Command, Problem> {
    let machine = need(rest, 0, "machine")?.to_owned();
    let snapshot = need(rest, 1, "snapshot")?.to_owned();
    let mut yes = false;
    for flag in &rest[2..] {
        if flag == "--yes" || flag == "-y" {
            yes = true;
        } else {
            return Err(usage_err(format!("Unexpected argument `{flag}` for delete-snapshot.")));
        }
    }
    Ok(Command::DeleteSnapshot { machine, snapshot, yes })
}

fn parse_forward(rest: &[String]) -> Result<Command, Problem> {
    let machine = need(rest, 0, "machine")?.to_owned();
    let verb = need(rest, 1, "add or remove")?;
    let protocol = parse_protocol(need(rest, 2, "tcp or udp")?)?;
    let host = parse_u16(need(rest, 3, "host port")?, "host port")?;
    let guest = parse_u16(need(rest, 4, "guest port")?, "guest port")?;
    ensure_consumed(rest, 5)?;
    let action = match verb {
        "add" => ForwardAction::Add { protocol, host, guest },
        "remove" => ForwardAction::Remove { protocol, host, guest },
        other => return Err(usage_err(format!("Expected add or remove, got `{other}`."))),
    };
    Ok(Command::Forward { machine, action })
}

fn parse_disk(rest: &[String]) -> Result<Command, Problem> {
    let machine = need(rest, 0, "machine")?.to_owned();
    let sub = need(rest, 1, "disk subcommand")?;
    let args = &rest[2..];
    let action = match sub {
        "list" => {
            ensure_consumed(args, 0)?;
            DiskAction::List
        }
        "add" => {
            let size_gb = parse_u64(need(args, 0, "size in GiB")?, "disk size")?;
            let (mut folder, mut label, mut i) = (None, None, 1);
            while i < args.len() {
                match args[i].as_str() {
                    "--folder" => {
                        folder = Some(need(args, i + 1, "folder path")?.to_owned());
                        i += 2;
                    }
                    "--label" => {
                        label = Some(need(args, i + 1, "label")?.to_owned());
                        i += 2;
                    }
                    other => return Err(usage_err(format!("Unexpected argument `{other}` for disk add."))),
                }
            }
            DiskAction::Add { size_gb, folder, label }
        }
        "attach" => {
            let path = need(args, 0, "disk image path")?.to_owned();
            let (mut read_only, mut label, mut i) = (false, None, 1);
            while i < args.len() {
                match args[i].as_str() {
                    "--read-only" => {
                        read_only = true;
                        i += 1;
                    }
                    "--label" => {
                        label = Some(need(args, i + 1, "label")?.to_owned());
                        i += 2;
                    }
                    other => {
                        return Err(usage_err(format!("Unexpected argument `{other}` for disk attach.")));
                    }
                }
            }
            DiskAction::Attach { path, read_only, label }
        }
        "grow" => {
            let size_gb = parse_u64(need(args, 0, "new size in GiB")?, "disk size")?;
            ensure_consumed(args, 1)?;
            DiskAction::Grow { size_gb }
        }
        "remove" | "controller" => {
            let pos = parse_u64(need(args, 0, "extra disk number (1-based)")?, "disk number")?;
            if pos == 0 {
                return Err(usage_err("Extra disk numbers start at 1 (see `disk MACHINE list`)."));
            }
            if sub == "controller" {
                let name = need(args, 1, "controller")?;
                ensure_consumed(args, 2)?;
                let controller = serde_json::from_value(name.into())
                    .map_err(|_| usage_err("Expected nvme, virtio-blk or virtio-blk-iothread."))?;
                return Ok(Command::Disk {
                    machine,
                    action: DiskAction::Controller { index: (pos - 1) as usize, controller },
                });
            }
            let mut delete_file = false;
            for flag in &args[1..] {
                if flag == "--delete" {
                    delete_file = true;
                } else {
                    return Err(usage_err(format!("Unexpected argument `{flag}` for disk remove.")));
                }
            }
            DiskAction::Remove { index: (pos - 1) as usize, delete_file }
        }
        other => return Err(usage_err(format!("Unknown disk command `{other}`."))),
    };
    Ok(Command::Disk { machine, action })
}

fn parse_idle(rest: &[String]) -> Result<Command, Problem> {
    let machine = need(rest, 0, "machine")?.to_owned();
    let mut minutes = None;
    let mut i = 1;
    while i < rest.len() {
        if rest[i] == "--minutes" {
            minutes = Some(parse_u64(need(rest, i + 1, "minutes")?, "minutes")?);
            i += 2;
        } else {
            return Err(usage_err(format!("Unexpected argument `{}` for idle.", rest[i])));
        }
    }
    Ok(Command::Idle { machine, minutes })
}

fn parse_usb(rest: &[String]) -> Result<Command, Problem> {
    let sub = need(rest, 0, "list, attach, or detach")?;
    let args = &rest[1..];
    let action = match sub {
        "list" => {
            let machine = args.first().cloned();
            if args.len() > 1 {
                return Err(usage_err(format!("Unexpected argument `{}` for usb list.", args[1])));
            }
            UsbAction::List { machine }
        }
        "attach" => {
            let machine = need(args, 0, "machine")?.to_owned();
            let device_id = need(args, 1, "USB device id")?.to_owned();
            ensure_consumed(args, 2)?;
            UsbAction::Attach { machine, device_id }
        }
        "detach" => {
            let machine = need(args, 0, "machine")?.to_owned();
            let device_id = need(args, 1, "USB device id")?.to_owned();
            ensure_consumed(args, 2)?;
            UsbAction::Detach { machine, device_id }
        }
        other => return Err(usage_err(format!("Unknown usb subcommand `{other}`."))),
    };
    Ok(Command::Usb(action))
}

fn parse_check_update(rest: &[String]) -> Result<Command, Problem> {
    let mut nightly = false;
    for flag in rest {
        if flag == "--nightly" {
            nightly = true;
        } else {
            return Err(usage_err(format!("Unexpected flag `{flag}` for check-update.")));
        }
    }
    Ok(Command::CheckUpdate { nightly })
}

fn parse_new(rest: &[String]) -> Result<Command, Problem> {
    let name = need(rest, 0, "machine name")?.to_owned();
    let mut opts = NewOptions::default();
    let mut i = 1;
    while i < rest.len() {
        match rest[i].as_str() {
            "--kind" => {
                opts.kind = Some(need(rest, i + 1, "kind")?.to_owned());
                i += 2;
            }
            "--disk-image" => {
                opts.disk_path = Some(need(rest, i + 1, "disk image path")?.to_owned());
                i += 2;
            }
            "--iso" => {
                opts.iso = Some(need(rest, i + 1, "ISO path")?.to_owned());
                i += 2;
            }
            "--disk" => {
                opts.disk_gb = Some(parse_u64(need(rest, i + 1, "disk GiB")?, "disk size")?);
                i += 2;
            }
            "--disk-folder" => {
                opts.disk_folder = Some(need(rest, i + 1, "disk folder")?.to_owned());
                i += 2;
            }
            "--cores" => {
                opts.cores = Some(parse_u32(need(rest, i + 1, "cores")?, "cores")?);
                i += 2;
            }
            "--ram" => {
                let gib = parse_u64(need(rest, i + 1, "RAM GiB")?, "RAM size")?;
                opts.memory_mb = Some(gib.saturating_mul(1024));
                i += 2;
            }
            "--user" => {
                opts.user = Some(need(rest, i + 1, "username")?.to_owned());
                i += 2;
            }
            "--remote-desktop" => {
                opts.remote_desktop = Some(parse_bool_word(need(rest, i + 1, "on or off")?)?);
                i += 2;
            }
            "--ssh" => {
                opts.ssh = Some(parse_bool_word(need(rest, i + 1, "on or off")?)?);
                i += 2;
            }
            "--lean" => {
                opts.lean = Some(parse_bool_word(need(rest, i + 1, "on or off")?)?);
                i += 2;
            }
            "--code" => {
                opts.code = Some(need(rest, i + 1, "UEFI code fd")?.to_owned());
                i += 2;
            }
            "--vars" => {
                opts.vars = Some(need(rest, i + 1, "UEFI vars fd")?.to_owned());
                i += 2;
            }
            other => return Err(usage_err(format!("Unknown flag `{other}` for new."))),
        }
    }
    Ok(Command::New { name, options: opts })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| (*w).to_owned()).collect()
    }

    #[test]
    fn parses_lifecycle_and_snapshot_commands() {
        assert_eq!(parse(&[]).unwrap(), Command::Help);
        assert_eq!(parse(&s(&["list"])).unwrap(), Command::List { json: false });
        assert_eq!(parse(&s(&["list", "--json"])).unwrap(), Command::List { json: true });
        assert_eq!(parse(&s(&["mcp-screen", "win11"])).unwrap(), Command::McpScreen("win11".into()));
        assert_eq!(
            parse(&s(&["start", "win11", "--no-wait"])).unwrap(),
            Command::Start { machine: "win11".into(), wait: false }
        );
        assert_eq!(
            parse(&s(&["log", "win11", "--lines", "100"])).unwrap(),
            Command::Log { machine: "win11".into(), lines: 100 }
        );
        assert_eq!(
            parse(&s(&["go-back", "win11", "clean", "--yes"])).unwrap(),
            Command::GoBack { machine: "win11".into(), snapshot: Some("clean".into()), yes: true }
        );
        assert_eq!(
            parse(&s(&["go-back", "win11"])).unwrap(),
            Command::GoBack { machine: "win11".into(), snapshot: None, yes: false }
        );
    }

    #[test]
    fn parses_new_set_forward_disk_usb_and_rejects_bad_flags() {
        let cmd = parse(&s(&[
            "new",
            "lab",
            "--disk-image",
            "/tmp/a.img",
            "--cores",
            "6",
            "--ram",
            "8",
            "--code",
            "/tmp/code.fd",
            "--vars",
            "/tmp/vars.fd",
        ]))
        .unwrap();
        assert!(matches!(cmd, Command::New { name, .. } if name == "lab"));

        assert_eq!(
            parse(&s(&["forward", "vm", "add", "tcp", "2222", "22"])).unwrap(),
            Command::Forward {
                machine: "vm".into(),
                action: ForwardAction::Add { protocol: Protocol::Tcp, host: 2222, guest: 22 },
            }
        );
        assert_eq!(
            parse(&s(&["disk", "vm", "add", "64", "--folder", "/Volumes/SSD"])).unwrap(),
            Command::Disk {
                machine: "vm".into(),
                action: DiskAction::Add { size_gb: 64, folder: Some("/Volumes/SSD".into()), label: None },
            }
        );
        assert_eq!(
            parse(&s(&["usb", "attach", "vm", "046d:c52b@14100000"])).unwrap(),
            Command::Usb(UsbAction::Attach { machine: "vm".into(), device_id: "046d:c52b@14100000".into() })
        );
        assert!(parse(&s(&["duplicate", "vm", "--delete-when-stopped"])).is_err());
        assert!(parse(&s(&["bogus"])).is_err());
    }
}
