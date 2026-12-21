// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Snapshots beside the agent, with `fake_qemu` standing in for QEMU: refused while the agent runs the
//! machine, taken and gone back to once it is off, and a going back a crash cut short finished before
//! the machine starts.
#![cfg(target_os = "macos")]

mod support;

use guesthouse_core::agent::{Agent, Config};
use guesthouse_core::protocol::Response;
use guesthouse_core::snapshots;
use guesthouse_snapshot_core::mac_host::{DISK, FOLDER, GOING_BACK_SUFFIX, INDEX, Index};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

const FAKE_QEMU: &str = env!("CARGO_BIN_EXE_fake_qemu");
const WAIT: Duration = Duration::from_secs(15);

/// A support folder with one startable machine, `win`, removed afterwards.
struct Support(PathBuf);

impl Drop for Support {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Support {
    fn new() -> Support {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("ghs-{}-{number}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        let folder = path.join("Machines").join("win");
        fs::create_dir_all(&folder).unwrap();
        for (file, text) in [("code.fd", "code"), ("vars.fd", "first"), ("disk.img", "clean")] {
            fs::write(folder.join(file), text).unwrap();
        }
        let json = r#"{"name": "win", "kind": "windows", "cores": 2, "memory_mb": 512, "disk": "disk.img",
            "firmware_code": "code.fd", "firmware_vars": "vars.fd"}"#;
        fs::write(folder.join("machine.json"), json).unwrap();
        Support(path)
    }

    fn machines(&self) -> PathBuf {
        self.0.join("Machines")
    }

    fn file(&self, name: &str) -> PathBuf {
        self.machines().join("win").join(name)
    }

    fn agent(&self) -> Agent {
        Agent::new(Config {
            machines: self.machines(),
            qemu: Some(PathBuf::from(FAKE_QEMU)),
            rmhost: None,
            pvg_host: Some(support::graphics_process(&self.0)),
            share: None,
            vdec: None,
            install: Default::default(),
            signed: false,
            shutdown_timeout: Duration::from_millis(1500),
            second_press_after: Duration::from_millis(300),
            start_timeout: Duration::from_secs(10),
        })
    }
}

fn op(agent: &Agent, op: &str) -> Response {
    let text = agent.handle(&format!(r#"{{"v":1,"id":1,"op":"{op}","machine":"win"}}"#));
    serde_json::from_str(&text).unwrap()
}

/// Waits until the agent says the machine is `state`.
fn wait_for(agent: &Agent, state: &str) {
    let deadline = Instant::now() + WAIT;
    while Instant::now() < deadline {
        let listed: Response = serde_json::from_str(&agent.handle(r#"{"v":1,"id":1,"op":"list"}"#)).unwrap();
        if listed.machines.unwrap().iter().any(|machine| machine.machine == "win" && machine.state == state) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("win never got to {state}");
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
}

#[test]
fn snapshots_wait_for_the_machine_the_agent_runs_to_be_off() {
    let support = Support::new();
    let machines = support.machines();
    let clean = snapshots::take(&machines, "win", "Clean", 1).unwrap();
    let agent = support.agent();
    assert!(op(&agent, "start").ok);
    wait_for(&agent, "running");
    assert_eq!(snapshots::take(&machines, "win", "While running", 2), Err("Shut win down first.".into()));
    assert_eq!(snapshots::go_back(&machines, "win", clean), Err("Shut win down first.".into()));

    assert!(op(&agent, "shutdown").ok);
    wait_for(&agent, "off");
    fs::write(support.file("disk.img"), "written while it ran").unwrap();
    snapshots::go_back(&machines, "win", clean).unwrap();
    assert_eq!(read(&support.file("disk.img")), "clean");
}

#[test]
fn a_start_finishes_a_going_back_a_crash_cut_short() {
    let support = Support::new();
    let machines = support.machines();
    let clean = snapshots::take(&machines, "win", "Clean", 1).unwrap();
    fs::write(support.file("disk.img"), "later").unwrap();
    // As a crash leaves it once the snapshot's disk is beside the machine's and the index says so.
    let index_path = support.file(FOLDER).join(INDEX);
    let mut index: Index = serde_json::from_str(&read(&index_path)).unwrap();
    index.going_back = Some(clean);
    fs::write(&index_path, serde_json::to_string(&index).unwrap()).unwrap();
    let kept = support.file(FOLDER).join(clean.to_string()).join(DISK);
    fs::copy(kept, support.file(&format!("disk.img{GOING_BACK_SUFFIX}"))).unwrap();

    let agent = support.agent();
    assert!(op(&agent, "start").ok);
    wait_for(&agent, "running");
    assert_eq!(read(&support.file("disk.img")), "clean", "the machine started on the snapshot's disk");
    assert!(!support.file(&format!("disk.img{GOING_BACK_SUFFIX}")).exists());
    assert!(op(&agent, "shutdown").ok);
    wait_for(&agent, "off");
}

#[test]
fn the_agent_takes_a_snapshot_of_the_machine_it_runs_and_going_back_waits_for_it_to_be_off() {
    let support = Support::new();
    let machines = support.machines();
    let agent = support.agent();
    assert!(op(&agent, "start").ok);
    wait_for(&agent, "running");
    let line = r#"{"v":1,"id":2,"op":"snapshot","machine":"win","name":"While running"}"#;
    let answer: Response = serde_json::from_str(&agent.handle(line)).unwrap();
    assert!(answer.ok, "{answer:?}");
    let taken = answer.snapshot.unwrap();
    // fake_qemu has no guest helper, so the guest was not asked to write its disks out.
    let running = taken.running.unwrap();
    assert!(!running.flushed && running.held_ms.is_some_and(|ms| ms < 1000), "{running:?}");
    wait_for(&agent, "running");
    let listed = snapshots::list(&machines, "win").unwrap();
    assert_eq!((listed[0].id, listed[0].running), (taken.id, Some(running)));

    fs::write(support.file("disk.img"), "written after the snapshot").unwrap();
    assert_eq!(snapshots::go_back(&machines, "win", taken.id), Err("Shut win down first.".into()));
    assert!(op(&agent, "shutdown").ok);
    wait_for(&agent, "off");
    snapshots::go_back(&machines, "win", taken.id).unwrap();
    assert_eq!(read(&support.file("disk.img")), "clean");
}
