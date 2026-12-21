// A machine `m` with a disk and firmware settings, a fake QMP and a fake guest helper, both saying
// what they were asked into one channel, so the order across the two is the order it happened in.

use super::*;
use crate::agent::Config;
use serde_json::Value;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

const WAIT: Duration = Duration::from_secs(5);
/// Long enough for something that should not be said to have been said.
const QUIET: Duration = Duration::from_millis(300);

/// What the fake QEMU and guest do.
#[derive(Clone, Copy)]
struct Fakes {
    /// QEMU's guest runs (`query-status`).
    runs: bool,
    /// A QMP command QEMU refuses.
    refuse: &'static str,
    /// The guest's helper knows `sync`; else it answers as one from before it.
    syncs: bool,
}

const UP: Fakes = Fakes { runs: true, refuse: "", syncs: true };

fn fake_qmp(run: &Path, fakes: Fakes, said: Sender<String>) {
    let listener = UnixListener::bind(run.join("qmp.sock")).unwrap();
    thread::spawn(move || {
        let mut lost_stop = false;
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            let mut writer = stream.try_clone().unwrap();
            let mut lines = BufReader::new(stream).lines();
            writeln!(writer, r#"{{"QMP": {{"version": {{}}, "capabilities": []}}}}"#).unwrap();
            let _capabilities = lines.next();
            writeln!(writer, r#"{{"return": {{}}}}"#).unwrap();
            let Some(Ok(line)) = lines.next() else { continue };
            let request: Value = serde_json::from_str(&line).unwrap();
            let command = request["execute"].as_str().unwrap_or_default().to_string();
            let _ = said.send(format!("qmp {command}"));
            if fakes.refuse == "lost-stop" && (command == "stop" || (lost_stop && command == "query-status"))
            {
                lost_stop = true;
                continue;
            }
            let reply = match command.as_str() {
                "query-status" => format!(r#"{{"return": {{"running": {}, "status": "x"}}}}"#, fakes.runs),
                name if name == fakes.refuse => {
                    r#"{"error": {"class": "GenericError", "desc": "no"}}"#.into()
                }
                _ => r#"{"return": {}}"#.into(),
            };
            let _ = writeln!(writer, "{reply}");
        }
    });
}

fn fake_guest(run: &Path, fakes: Fakes, said: Sender<String>) {
    let listener = UnixListener::bind(run.join("agent.sock")).unwrap();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            let mut writer = stream.try_clone().unwrap();
            for line in BufReader::new(stream).lines() {
                let Ok(line) = line else { break };
                let request: Value = serde_json::from_str(&line).unwrap();
                let op = request["op"].as_str().unwrap_or_default().to_string();
                let _ = said.send(format!("guest {op}"));
                let reply = match op.as_str() {
                    "sync" if fakes.syncs => {
                        assert!(request["sync_id"].is_u64());
                        json!({"ok": true, "sync_id": request["sync_id"]})
                    }
                    "hello" => serde_json::json!({"ok": true, "guest": "linux", "version": 3,
                        "clock_ms": now_ms()}),
                    _ => serde_json::json!({"ok": false, "error": format!("Unknown operation: {op}")}),
                };
                let _ = writeln!(writer, "{reply}");
            }
        }
    });
}

/// The Mac's time in milliseconds, which the fake guest's clock keeps exactly.
fn now_ms() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis()
}

fn config(machines: PathBuf) -> Config {
    Config {
        machines,
        qemu: None,
        rmhost: None,
        pvg_host: None,
        share: None,
        vdec: None,
        install: Default::default(),
        signed: false,
        shutdown_timeout: WAIT,
        second_press_after: WAIT,
        start_timeout: WAIT,
    }
}

struct World {
    _dir: tempfile::TempDir,
    agent: Agent,
    heard: Receiver<String>,
    folder: PathBuf,
}

impl World {
    /// Machine `m` listed as `status`, with QEMU and its guest as `fakes` say.
    fn new(status: Status, fakes: Fakes) -> World {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let machines = dir.path().join("Machines");
        let folder = machines.join("m");
        std::fs::create_dir_all(&folder).unwrap();
        let settings = json!({"name": "Fedora", "kind": "linux", "cores": 2, "memory_mb": 2048,
            "disk": "disk.img", "firmware_code": "code.fd", "firmware_vars": "vars.fd"});
        std::fs::write(folder.join(crate::store::MACHINE_FILE), settings.to_string()).unwrap();
        std::fs::write(folder.join("disk.img"), vec![0x11; 1 << 20]).unwrap();
        std::fs::write(folder.join("vars.fd"), "vars").unwrap();
        let run = crate::store::run_folder(&machines, "m");
        std::fs::create_dir_all(&run).unwrap();
        let (said, heard) = mpsc::channel();
        fake_qmp(&run, fakes, said.clone());
        fake_guest(&run, fakes, said);
        let agent = Agent::new(config(machines));
        lock(&agent.shared.slots).entry("m".into()).or_default().status = Some(status);
        World { _dir: dir, agent, heard, folder }
    }

    fn ask(&self, name: &str) -> Value {
        let line = json!({"v": 1, "id": 1, "op": "snapshot", "machine": "m", "name": name}).to_string();
        serde_json::from_str(&self.agent.handle(&line)).unwrap()
    }

    /// What QEMU and the guest were asked, in order, until nothing more comes.
    fn said(&self) -> Vec<String> {
        let mut said = Vec::new();
        while let Ok(line) = self.heard.recv_timeout(QUIET) {
            said.push(line);
        }
        said
    }

    fn state(&self) -> String {
        lock(&self.agent.shared.slots).get("m").map(|slot| slot.status().name()).unwrap_or_default()
    }

    fn snapshots(&self) -> Vec<snapshots::Shown> {
        snapshots::list(&self.agent.shared.config.machines, "m").unwrap()
    }
}

#[test]
fn a_running_machine_is_synced_then_held_cloned_and_let_go_and_its_clock_checked() {
    let world = World::new(Status::Running, UP);
    let answer = world.ask("Before the update");
    assert_eq!(answer["ok"], true, "{answer}");
    let running = &answer["snapshot"]["running"];
    assert_eq!(running["flushed"], true);
    assert!(running["held_ms"].as_u64().is_some_and(|ms| ms < 1000), "{answer}");
    let said = world.said();
    assert_eq!(said[..4], ["guest sync", "qmp query-status", "qmp stop", "qmp cont"], "{said:?}");
    // After `cont`, the clock is looked at as after Continue.
    assert_eq!(said[4..], ["guest hello"], "{said:?}");
    assert_eq!(world.state(), "running");
    let shown = world.snapshots();
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].id, answer["snapshot"]["id"].as_u64().unwrap());
    assert!(shown[0].running.is_some_and(|running| running.flushed));
    assert!(world.folder.join("Snapshots").join(shown[0].id.to_string()).join("disk.img").is_file());
}

#[test]
fn a_helper_from_before_sync_leaves_the_snapshot_crash_consistent_and_says_so() {
    let world = World::new(Status::Running, Fakes { syncs: false, ..UP });
    let answer = world.ask("Old helper");
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(answer["snapshot"]["running"]["flushed"], false);
    assert_eq!(world.said()[..4], ["guest sync", "qmp query-status", "qmp stop", "qmp cont"]);
}

#[test]
fn a_paused_machine_is_neither_asked_to_sync_nor_continued() {
    let world = World::new(Status::Paused, Fakes { runs: false, ..UP });
    let answer = world.ask("While paused");
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(answer["snapshot"]["running"], json!({"flushed": false}));
    assert_eq!(world.said(), ["qmp query-status"]);
    assert_eq!(world.state(), "paused");
}

#[test]
fn what_qemu_says_decides_not_the_listing() {
    // Listed paused, but the pause has not reached QEMU yet: it is held for the clones, and let go.
    let world = World::new(Status::Paused, UP);
    assert_eq!(world.ask("Pause on its way")["ok"], true);
    assert_eq!(world.said()[..3], ["qmp query-status", "qmp stop", "qmp cont"]);
}

#[test]
fn when_qemu_will_not_go_on_the_snapshot_is_kept_and_the_machine_is_listed_paused() {
    let world = World::new(Status::Running, Fakes { refuse: "cont", ..UP });
    let answer = world.ask("Stuck");
    assert_eq!(answer["ok"], true, "{answer}");
    let said = world.said();
    assert_eq!(said[..3], ["guest sync", "qmp query-status", "qmp stop"]);
    assert_eq!(said[3..], ["qmp cont", "qmp cont", "qmp cont"], "tried as Continue tries");
    assert_eq!(world.state(), "paused", "so the app offers Continue");
    assert_eq!(world.snapshots().len(), 1);
}

#[test]
fn an_unconfirmed_stop_aborts_the_snapshot_and_undoes_the_temporary_hold() {
    let world = World::new(Status::Running, Fakes { refuse: "lost-stop", ..UP });
    assert_eq!(world.ask("Unconfirmed")["ok"], false);
    assert_eq!(
        world.said()[..5],
        ["guest sync", "qmp query-status", "qmp stop", "qmp query-status", "qmp cont"]
    );
    assert!(world.snapshots().is_empty());
    assert_eq!(world.state(), "running");
}

#[test]
fn when_qemu_will_not_hold_the_machine_no_snapshot_is_taken_and_nothing_continued() {
    let world = World::new(Status::Running, Fakes { refuse: "stop", ..UP });
    let answer = world.ask("Unheld");
    assert_eq!(answer["ok"], false);
    assert!(answer["error"].as_str().unwrap().contains("could not be held"), "{answer}");
    let said = world.said();
    assert!(!said.iter().any(|line| line == "qmp cont"), "{said:?}");
    assert_eq!(world.state(), "running");
    assert!(world.snapshots().is_empty());
}

#[test]
fn a_machine_starting_or_shutting_down_is_refused_and_a_stopped_one_is_cloned_without_qemu() {
    for (status, why) in [
        (Status::Starting, "the machine is still starting; take the snapshot once it runs"),
        (Status::ShuttingDown { stalled: false }, "the machine is shutting down"),
    ] {
        let world = World::new(status, UP);
        let answer = world.ask("No");
        assert_eq!((answer["ok"].clone(), answer["error"].clone()), (json!(false), json!(why)));
        assert!(world.said().is_empty());
    }
    let world = World::new(Status::Stopped, UP);
    let answer = world.ask("Off");
    assert_eq!(answer["ok"], true, "{answer}");
    assert!(answer["snapshot"].get("running").is_none(), "{answer}");
    assert!(world.said().is_empty(), "a stopped machine has no QEMU to ask");
}

#[test]
fn both_helpers_write_the_disks_out_when_asked() {
    use crate::guest_channel::scripts::{LINUX_AGENT_SCRIPT, WIN_AGENT_SCRIPT};
    let linux = LINUX_AGENT_SCRIPT.split("\n    if op == \"sync\":\n").nth(1).unwrap();
    assert!(
        linux
            .trim_start()
            .lines()
            .find(|line| !line.trim_start().starts_with('#'))
            .unwrap()
            .contains("os.sync()")
    );
    let windows = WIN_AGENT_SCRIPT.split("\n        'sync' {\n").nth(1).unwrap();
    let windows = windows.split("\n        }\n").next().unwrap();
    let flush = windows.find("Write-VolumeCache -DriveLetter $letter -ErrorAction Stop").unwrap();
    for check in ["$disk.IsReadOnly", "$partition.IsReadOnly", "[GhVioPort]::ReadOnlyVolume"] {
        assert!(windows[..flush].contains(check), "{windows}");
    }
    assert!(windows.contains("if ($failure) { throw $failure }"));
    assert!(windows.contains("return @{ ok = $true }"));
}

#[test]
fn live_snapshot_notices_bracket_success_and_failure_without_changing_power() {
    for refuse in ["", "stop"] {
        let world = World::new(Status::Running, Fakes { refuse, ..UP });
        let (tx, rx) = mpsc::channel();
        let _subscription = world.agent.subscribe(tx);
        assert_eq!(world.ask("Now")["ok"], refuse.is_empty());
        let notices: Vec<Value> = rx.try_iter().map(|line| serde_json::from_str(&line).unwrap()).collect();
        assert_eq!(notices.len(), 2);
        assert!(notices.iter().all(|n| n["state"] == "running" && n["machine"] == "m"));
        assert_eq!(notices[0]["snapshotting"], true);
        assert!(notices[1].get("snapshotting").is_none());
        assert!(!world.agent.list()[0].snapshotting);
    }
}

#[test]
fn live_disc_changes_and_snapshots_exclude_each_other_across_clients() {
    let world = World::new(Status::Running, UP);
    let agent = &world.agent;
    let drive = lock(&agent.shared.slots)["m"].disc.clone();
    {
        let _changing = lock(&drive);
        let response = world.ask("During disc change");
        assert_eq!(response["ok"], false);
        assert!(response["error"].as_str().unwrap().contains("disc change"));
        assert!(!agent.list()[0].snapshotting);
    }
    lock(&agent.shared.slots).get_mut("m").unwrap().snapshotting = true;
    assert!(agent.change_disc("m", None, false).unwrap_err().contains("snapshot"));
    assert!(world.said().is_empty());
    assert!(world.snapshots().is_empty());
    lock(&agent.shared.slots).get_mut("m").unwrap().snapshotting = false;
    assert_eq!(world.ask("After disc change")["ok"], true);
}

#[test]
fn live_apfs_snapshot_roundtrip_over_native_vmm_sock_clones_disk_and_vars() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let machines = dir.path().join("Machines");
    let folder = machines.join("fed");
    std::fs::create_dir_all(&folder).unwrap();
    let settings = json!({
        "name": "Fedora",
        "kind": "linux",
        "cores": 4,
        "memory_mb": 4096,
        "disk": "disk.img",
        "firmware_code": "code.fd",
        "firmware_vars": "vars.fd",
        "vmm": "auto"
    });
    std::fs::write(folder.join(crate::store::MACHINE_FILE), settings.to_string()).unwrap();
    let disk_payload = vec![0x5Au8; 1 << 20];
    std::fs::write(folder.join("disk.img"), &disk_payload).unwrap();
    std::fs::write(folder.join("vars.fd"), b"uefi-vars-native").unwrap();

    let run = crate::store::run_folder(&machines, "fed");
    std::fs::create_dir_all(&run).unwrap();
    std::fs::write(run.join(crate::vmm::BACKEND_MARKER_FILE), "guesthouse-vmm\n").unwrap();
    std::fs::write(run.join(crate::vmm::NATIVE_PID_FILE), format!("{}\n", std::process::id())).unwrap();

    let (said, heard) = mpsc::channel::<String>();
    let vmm_said = said.clone();
    let vmm_listener = UnixListener::bind(run.join(crate::vmm::NATIVE_CONTROL_SOCKET)).unwrap();
    thread::spawn(move || {
        let mut running = true;
        for stream in vmm_listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut line = String::new();
            if BufReader::new(stream.try_clone().unwrap()).read_line(&mut line).unwrap_or(0) == 0 {
                continue;
            }
            let req: Value = serde_json::from_str(&line).unwrap();
            let op = req["op"].as_str().unwrap_or_default().to_owned();
            let _ = vmm_said.send(format!("vmm {op}"));
            let reply = match op.as_str() {
                "status" => json!({"ok": true, "running": running}),
                "stop" => {
                    running = false;
                    json!({"ok": true})
                }
                "cont" => {
                    running = true;
                    json!({"ok": true})
                }
                other => json!({"ok": false, "error": format!("unexpected {other}")}),
            };
            let _ = writeln!(stream, "{reply}");
        }
    });
    fake_guest(&run, UP, said);

    // Offline snapshot MUST be refused because vmm.pid + responsive vmm.sock proves the VM is live.
    assert!(
        snapshots::take(&machines, "fed", "Offline refused", 1).unwrap_err().contains("Shut Fedora down")
    );

    // Agent adopts the standalone native VM from vmm.pid + vmm.sock as Running!
    let agent = Agent::new(config(machines.clone()));
    let listed = agent.list().into_iter().find(|m| m.machine == "fed").unwrap();
    assert_eq!(listed.state, "running");

    // Drain initial adoption status probe messages before snapshotting.
    while heard.recv_timeout(Duration::from_millis(50)).is_ok() {}

    let req = json!({"v": 1, "id": 1, "op": "snapshot", "machine": "fed", "name": "Native Live"}).to_string();
    let answer: Value = serde_json::from_str(&agent.handle(&req)).unwrap();
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(answer["snapshot"]["running"]["flushed"], true);

    let mut ops = Vec::new();
    while let Ok(op) = heard.recv_timeout(QUIET) {
        ops.push(op);
    }
    assert_eq!(ops[..4], ["guest sync", "vmm status", "vmm stop", "vmm cont"], "{ops:?}");
    assert_eq!(ops[4..], ["guest hello"], "{ops:?}");

    let snap_id = answer["snapshot"]["id"].as_u64().unwrap();
    let snap_dir = folder.join("Snapshots").join(snap_id.to_string());
    assert_eq!(std::fs::read(snap_dir.join("disk.img")).unwrap(), disk_payload);
    assert_eq!(std::fs::read(snap_dir.join("vars.fd")).unwrap(), b"uefi-vars-native");
}
