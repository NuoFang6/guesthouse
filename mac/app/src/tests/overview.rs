// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The cards beside a machine's picture: what it is made of, and the Mac's memory.

use std::sync::Arc;

use guesthouse_core::telemetry::{MachineTelemetry, TelemetrySnapshot};
use guesthouse_ui::model::{MemoryShareVm, SpecsVm};

use super::{make_test_app, write_test_machine};
use crate::shell::native::MockShell;

const GB: u64 = 1 << 30;

#[test]
fn the_specs_are_the_machine_s_own_and_what_is_not_known_is_left_out() {
    let tmp = tempfile::tempdir().unwrap();
    write_test_machine(tmp.path(), "work", "Work", "linux");
    let folder = tmp.path().join("Machines/work");
    let disk = std::fs::File::create(folder.join("disk.img")).unwrap();
    disk.set_len(64 * GB).unwrap();
    let mut app = make_test_app(tmp.path(), Arc::new(MockShell::new()));
    let specs = |app: &crate::app::App| app.build_model().machines[0].specs.clone();
    let whole = SpecsVm {
        graphics: "Kosmodrom".into(),
        processor: "4 cores".into(),
        memory: "4 GB".into(),
        disk: "64 GB".into(),
        network: "Shared".into(),
    };
    assert_eq!(specs(&app), whole);

    // Its disk is on a volume that isn't there now.
    std::fs::remove_file(folder.join("disk.img")).unwrap();
    assert_eq!(specs(&app), SpecsVm { disk: String::new(), ..whole });

    let file = folder.join("machine.json");
    let mut config: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    config["cores"] = 1.into();
    config["memory_mb"] = 1536.into();
    config["network"] = serde_json::json!({ "mode": "none" });
    std::fs::write(&file, config.to_string()).unwrap();
    app.reload_machines();
    let now = specs(&app);
    assert_eq!((now.processor.as_str(), now.memory.as_str()), ("1 core", "1.5 GB"));
    assert_eq!(now.network, "None");
}

#[test]
fn the_memory_card_waits_for_a_reading_and_follows_the_machine_s_state() {
    let tmp = tempfile::tempdir().unwrap();
    write_test_machine(tmp.path(), "a", "One", "linux");
    write_test_machine(tmp.path(), "b", "Two", "windows");
    let mut app = make_test_app(tmp.path(), Arc::new(MockShell::new()));
    assert!(app.build_model().machines.iter().all(|m| m.memory.is_none()));

    let machine = |id: &str, held: Option<u64>| MachineTelemetry {
        id: id.into(),
        name: id.into(),
        kind: "linux".into(),
        running: held.is_some(),
        allocated_memory_mb: 4096,
        resident_memory_bytes: held,
        graphics_memory_bytes: None,
        frames_published: None,
    };
    app.telemetry = Some(TelemetrySnapshot {
        host_total_memory_bytes: 48 * GB,
        host_available_memory_bytes: 32 * GB,
        host_cpu_count: 12,
        total_guest_allocated_mb: 4096,
        total_guest_resident_bytes: 3 * GB,
        machines: vec![machine("a", Some(3 * GB)), machine("b", None)],
    });
    for entry in &mut app.machines {
        entry.state = if entry.machine.id == "a" { "running" } else { "off" }.into();
    }
    let model = app.build_model();
    let memory = |id: &str| model.machines.iter().find(|m| m.id == id).unwrap().memory;
    let share = MemoryShareVm { total: 48 << 10, host: 13 << 10, others: 0, machine: 3 << 10 };
    assert_eq!(memory("a"), Some(share));
    // The one that is off: what it is set to have, beside what the other holds.
    assert_eq!(memory("b"), Some(MemoryShareVm { others: 3 << 10, machine: 4 << 10, ..share }));
}
