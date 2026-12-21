// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
use super::*;
use crate::report::bundle::prepare;
use crate::report::collect::{Collection, Places};
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("gh-report-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// A support folder with one machine that has run, and a home folder.
fn world(name: &str) -> (PathBuf, Places) {
    let root = scratch(name);
    let support = root.join("Library/Application Support/Guesthouse");
    let machine = support.join("Machines/windows-11");
    let run = support.join("Run/windows-11");
    fs::create_dir_all(&machine).unwrap();
    fs::create_dir_all(&run).unwrap();
    fs::create_dir_all(machine.join("remote-view")).unwrap();
    fs::write(
        machine.join("machine.json"),
        r#"{"name":"Quill's Windows","kind":"windows","cores":4,"password":"hunter2"}"#,
    )
    .unwrap();
    fs::write(
        machine.join("install.json"),
        r#"{"machine":"windows-11","guest":"windows","state":"done","account":"quill"}"#,
    )
    .unwrap();
    fs::write(machine.join("remote-view/identity.key"), "PRIVATE KEY MATERIAL").unwrap();
    fs::write(machine.join("answers.iso"), "k7mn-p3xq-ab9d-w4ht").unwrap();
    fs::write(run.join("qemu.log"), format!("started {}/Library/x password=hunter2\n", root.display()))
        .unwrap();
    fs::write(run.join("serial.log"), "guesthouse: system installed\n").unwrap();
    fs::write(run.join("rmhost.log"), format!("rmhost: paired {} Phone\n", "9f2c41ab".repeat(8))).unwrap();
    fs::create_dir_all(support.join("Run")).unwrap();
    fs::write(crate::agent_log::path(&support), "agent up\n").unwrap();
    let home = root.clone();
    (root, Places { support, home })
}

fn request() -> Request {
    Request {
        machine: Some("windows-11".into()),
        kind: "wont-start".into(),
        description: "It went black. k7mn-p3xq-ab9d-w4ht".into(),
        contact: "on the Discord".into(),
        include_serial: true,
        include_guest_logs: false,
        machine_running: false,
        app_version: "0.1.0".into(),
        driver_version: None,
    }
}

fn collection_for(request: &Request, places: &Places) -> Collection {
    // Only what the files give: the system's own log and crash reports are not asked for here.
    let mut found = Collection::default();
    let run = places.support.join("Run/windows-11");
    for (name, file) in [
        ("machine/qemu.log", "qemu.log"),
        ("machine/serial.log", "serial.log"),
        ("machine/rmhost.log", "rmhost.log"),
    ] {
        found.add(name, fs::read_to_string(run.join(file)).unwrap());
        found.has_run_logs = true;
    }
    found.add(
        "machine/machine.json",
        collect::without_private_fields(
            &fs::read_to_string(places.support.join("Machines/windows-11/machine.json")).unwrap(),
        ),
    );
    found
        .add("host/facts.txt", format!("Guesthouse: {}\nChip: Apple M5\nmacOS: 27.2\n", request.app_version));
    found
}

#[test]
fn the_report_holds_the_parts_with_the_macs_names_and_secrets_taken_out() {
    let (root, places) = world("bundle");
    let user = std::env::var("USER").unwrap_or_default();
    let found = collection_for(&request(), &places);
    let prepared = prepare(&request(), &found, &places).unwrap();
    let read = |name: &str| fs::read_to_string(prepared.folder.join(name)).unwrap();
    let all: String = prepared.files.iter().map(|(name, _)| read(name)).collect();
    // Nothing that was to be taken out is left anywhere in it.
    for secret in ["hunter2", "k7mn-p3xq-ab9d-w4ht", &"9f2c41ab".repeat(8), root.to_str().unwrap(), "Quill"] {
        assert!(!all.contains(secret), "{secret} is still in the report:\n{all}");
    }
    if user.len() >= 3 {
        assert!(!all.contains(&user) || user == "root");
    }
    assert!(read("machine/qemu.log").contains("password=<hidden>"));
    assert!(read("machine/rmhost.log").contains("<fingerprint> Phone"));
    assert!(read("machine/machine.json").contains("<hidden>"), "the private field is not left in");
    // The manifest says who reads it and for how long, and what is not in it.
    let manifest = read("manifest.txt");
    assert!(manifest.contains("A Guesthouse bug report from a Mac."));
    assert!(manifest.contains("deleted after 30 days"));
    assert!(manifest.contains("Never in it") || prepared.notes.is_empty());
    // The sort facts are the Mac's, never the machine's name.
    assert_eq!(prepared.summary.get("host"), Some("macos"));
    assert_eq!(prepared.summary.get("kind"), Some("wont-start"));
    assert_eq!(prepared.summary.get("card"), Some("Apple M5"));
    assert_eq!(prepared.summary.get("os"), Some("macOS 27.2"));
    assert!(!prepared.summary.to_json().contains("Quill"));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn the_archive_is_a_tar_gz_of_the_same_files() {
    let (root, places) = world("archive");
    let found = collection_for(&request(), &places);
    let prepared = prepare(&request(), &found, &places).unwrap();
    let listing = Command::new("tar").arg("-tzf").arg(&prepared.archive).output().unwrap();
    let listing = String::from_utf8_lossy(&listing.stdout).into_owned();
    for wanted in ["machine/qemu.log", "description.txt", "summary.json", "manifest.txt"] {
        assert!(listing.lines().any(|line| line.ends_with(wanted)), "{wanted} not in {listing}");
    }
    // What is never gathered is not in it, so cannot be: the keys, the answer disc.
    assert!(!listing.contains("identity.key") && !listing.contains("answers.iso"));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn only_the_newest_three_reports_are_kept() {
    let (root, places) = world("kept");
    let found = collection_for(&request(), &places);
    let reports = places.support.join("Reports");
    fs::create_dir_all(reports.join("guesthouse-report-20200101-000001")).unwrap();
    fs::create_dir_all(reports.join("guesthouse-report-20200101-000002")).unwrap();
    fs::create_dir_all(reports.join("guesthouse-report-20200101-000003")).unwrap();
    prepare(&request(), &found, &places).unwrap();
    let folders: Vec<_> = fs::read_dir(&reports).unwrap().flatten().filter(|e| e.path().is_dir()).collect();
    assert_eq!(folders.len(), 3);
    assert!(!reports.join("guesthouse-report-20200101-000001").exists());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn what_a_machine_that_is_not_running_is_told_is_the_linux_apps_sentence() {
    let wont = ProblemKind::WontStart;
    assert!(before_sending(false, false, false, wont).is_none(), "a report about the app needs nothing");
    let none_running = before_sending(true, false, false, ProblemKind::Crashed).unwrap();
    assert!(
        none_running
            .starts_with("This report has no logs of the machine running, and logs from inside the guest")
    );
    assert!(
        before_sending(true, false, false, wont).unwrap().contains("If it won't start at all, send anyway.")
    );
    assert!(before_sending(true, true, true, wont).is_none());
}

#[test]
fn the_report_goes_where_the_others_go_in_the_others_words() {
    // The shared crate's own tests read the Linux sources; here only that this host uses them.
    assert_eq!(guesthouse_report_core::contract::report_address(), "https://files.ruxn.com/r/guesthouse");
}

#[test]
fn a_machine_folder_cannot_name_a_way_out() {
    let (root, places) = world("way-out");
    let mut asked = request();
    asked.machine = Some("../Machines/windows-11".into());
    let found = collect::collect(&asked, &places);
    assert!(found.items.iter().all(|(name, _)| !name.starts_with("machine/")));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn guest_logs_are_collected_over_agent_socket_when_asked_and_noted_when_declined() {
    let root = scratch("gl");
    let support = root.clone();
    fs::create_dir_all(support.join("Machines/win")).unwrap();
    fs::create_dir_all(support.join("Run/win")).unwrap();
    fs::write(support.join("Machines/win/machine.json"), r#"{"name":"W","kind":"windows"}"#).unwrap();
    let places = Places { support: support.clone(), home: root.clone() };

    let mut opted_out = Request { machine: Some("win".into()), include_guest_logs: false, ..request() };
    let found = collect::collect(&opted_out, &places);
    assert!(found.missing.iter().any(|(name, _)| name == "guest/logs"));

    let sock = support.join("Run/win/agent.sock");
    // An agent from before the report: it answers that it doesn't know it, then gives its own logs.
    let old = stand_in_agent(&sock, |op| match op {
        "report" => r#"{"ok":false,"error":"Unknown operation: report"}"#.to_owned(),
        _ => r#"{"ok":true,"logs":[{"name":"guesthouse-driver.log","text":"wddm ok\n"}]}"#.to_owned(),
    });
    opted_out.include_guest_logs = true;
    let found = collect::collect(&opted_out, &places);
    old.join().unwrap();
    assert!(
        found.items.iter().any(|(name, text)| name == "guest/guesthouse-driver.log" && text == "wddm ok\n")
    );
    assert!(found.notes.iter().any(|note| note.contains("older than this report")));

    // A newer one runs the report script and the guest's names come out of its answer.
    let said = "=== names\r\nDESKTOP-QUILL7\r\nquillon\r\n=== log agent.log\r\nstarted for quillon\r\n\
                === programs\r\n2026-12-12T10:00:00 Application Error 1000: Faulting application name: \
                b1-Win64-Shipping.exe | Faulting module name: d3d12.dll\r\n=== end\r\n";
    let reply = serde_json::json!({ "ok": true, "text": said }).to_string();
    let new = stand_in_agent(&sock, move |op| {
        assert_eq!(op, "report");
        reply.clone()
    });
    let found = collect::collect(&opted_out, &places);
    new.join().unwrap();
    let text = |part: &str| found.items.iter().find(|(name, _)| name == part).map(|(_, text)| text.clone());
    assert_eq!(text("guest/agent.log").as_deref(), Some("started for <guest-user>\n"));
    assert!(text("guest/programs.txt").unwrap().contains("Faulting module name: d3d12.dll"));
    assert!(!found.items.iter().any(|(_, text)| text.contains("QUILL7") || text.contains("quillon")));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn native_vmm_log_is_collected_and_redacted_in_the_report_bundle() {
    let (root, places) = world("vmm-log");
    let run = places.support.join("Run/windows-11");
    fs::remove_file(run.join("qemu.log")).unwrap();
    fs::write(run.join(crate::vmm::BACKEND_MARKER_FILE), "guesthouse-vmm\n").unwrap();
    fs::write(
        run.join(crate::vmm::NATIVE_LOG_FILE),
        format!(
            "guesthouse-vmm: started {}/Library/x for Quill's Windows password=hunter2 code=k7mn-p3xq-ab9d-w4ht fp={}\n",
            root.display(),
            "9f2c41ab".repeat(8)
        ),
    )
    .unwrap();

    // Native-only run collects machine/vmm.log without reporting machine/qemu.log as missing.
    let req = request();
    let found = collect::collect(&req, &places);
    assert!(found.has_run_logs);
    assert!(found.items.iter().any(|(name, _)| name == "machine/vmm.log"));
    assert!(!found.missing.iter().any(|(name, _)| name == "machine/qemu.log"));

    let prepared = prepare(&req, &found, &places).unwrap();
    let vmm_log = fs::read_to_string(prepared.folder.join("machine/vmm.log")).unwrap();
    assert!(vmm_log.contains("password=<hidden>"), "{vmm_log}");
    assert!(vmm_log.contains("<fingerprint>"), "{vmm_log}");
    for secret in ["hunter2", "k7mn-p3xq-ab9d-w4ht", &"9f2c41ab".repeat(8), root.to_str().unwrap(), "Quill"] {
        assert!(!vmm_log.contains(secret), "{secret} leaked into machine/vmm.log:\n{vmm_log}");
    }
    let listing = Command::new("tar").arg("-tzf").arg(&prepared.archive).output().unwrap();
    let listing = String::from_utf8_lossy(&listing.stdout);
    assert!(listing.lines().any(|line| line.ends_with("machine/vmm.log")), "{listing}");

    // When both vmm.log and qemu.log exist, both are collected and redacted.
    fs::write(run.join(crate::vmm::QEMU_LOG_FILE), "qemu fallback password=hunter2\n").unwrap();
    let both = collect::collect(&req, &places);
    assert!(both.items.iter().any(|(name, _)| name == "machine/vmm.log"));
    assert!(both.items.iter().any(|(name, _)| name == "machine/qemu.log"));
    let prepared_both = prepare(&req, &both, &places).unwrap();
    assert!(
        fs::read_to_string(prepared_both.folder.join("machine/qemu.log"))
            .unwrap()
            .contains("password=<hidden>")
    );
    let _ = fs::remove_dir_all(root);
}

/// Answers the requests on `socket` with what `answer` makes of each `op`, until an answer that
/// is not "unknown operation": an old agent is asked twice, a new one once.
fn stand_in_agent(
    socket: &std::path::Path,
    answer: impl Fn(&str) -> String + Send + 'static,
) -> std::thread::JoinHandle<()> {
    use std::io::{BufRead, BufReader, Write};
    let _ = fs::remove_file(socket);
    let listener = std::os::unix::net::UnixListener::bind(socket).unwrap();
    std::thread::spawn(move || {
        for _ in 0..2 {
            let Ok((stream, _)) = listener.accept() else { return };
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap()).read_line(&mut line).unwrap();
            let request: serde_json::Value = serde_json::from_str(&line).unwrap();
            let op = request["op"].as_str().unwrap_or_default().to_owned();
            let reply = answer(&op);
            let mut writer = stream;
            writeln!(writer, "{reply}").unwrap();
            if !reply.contains("Unknown operation") {
                return;
            }
        }
    })
}
