// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Core calls that can take long run off the loop thread: the action returns while the call still
//! runs (each job here waits at a gate the test opens), the machine shows what it is busy with, a
//! second action on it is refused, and the result or the error shows once it comes back.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicUsize;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use guesthouse_core::{auto_snapshot, snapshots};
use guesthouse_ui::areas::devices::DevicesAction;
use guesthouse_ui::areas::storage::{StorageAction, StorageArea};
use guesthouse_ui::{TextFieldId, UiAction};

use super::write_test_machine;
use crate::actions::work::{self, Kind};
use crate::app::App;
use crate::app::message::AppMsg;
use crate::args::{AgentMode, LaunchOptions};
use crate::shell::native::MockShell;

/// The app with its message queue kept, and the gate every job waits at before it calls the core.
struct Rig {
    app: App,
    rx: Receiver<AppMsg>,
    gate: Sender<()>,
}

impl Rig {
    fn new(support: &Path) -> Self {
        let (tx, rx) = mpsc::channel();
        let opts = LaunchOptions {
            agent_mode: Some(AgentMode::Socket),
            fake_agent: Some(PathBuf::from("/nonexistent/fake-agent")),
            ..Default::default()
        };
        let mut app = App::new(
            &opts,
            support.to_path_buf(),
            true,
            Arc::new(MockShell::new()),
            tx,
            Arc::new(AtomicUsize::new(0)),
        );
        let (gate, waits) = mpsc::channel();
        app.areas.work.gate = Some(Arc::new(Mutex::new(waits)));
        Self { app, rx, gate }
    }

    /// Handles `action` as the loop does, and says it came back at once: the job is held at the
    /// gate, so an action that waited for the core would wait the gate's 20 s out.
    fn act(&mut self, action: UiAction) {
        let t = Instant::now();
        self.app.handle_message(AppMsg::Ui(action));
        assert!(t.elapsed() < Duration::from_secs(2), "the action waited for the core call");
    }

    /// Lets the job held at the gate call the core, and handles messages until its result is in.
    fn finish(&mut self) {
        self.gate.send(()).unwrap();
        loop {
            let msg = self.rx.recv_timeout(Duration::from_secs(20)).expect("the result came back");
            let done = matches!(msg, AppMsg::Work(_));
            self.app.handle_message(msg);
            if done {
                return;
            }
        }
    }

    fn storage(&self) -> StorageArea {
        let model = self.app.build_model();
        model.machines.into_iter().find(|vm| vm.id == "vm").unwrap().areas.storage
    }

    fn toast(&self) -> (String, bool) {
        self.app.toast.as_ref().map(|(text, bad, _)| (text.clone(), *bad)).unwrap_or_default()
    }

    fn storage_act(&mut self, action: StorageAction) {
        self.act(UiAction::Storage(action));
    }
}

fn disk_of(support: &Path) -> PathBuf {
    support.join("Machines/vm/disk.img")
}

/// A stopped machine `vm` with one snapshot of its disk taken, and the disk changed since.
fn machine_with_snapshot(support: &Path, name: &str) -> u64 {
    write_test_machine(support, "vm", "Work", "windows");
    let snap = snapshots::take(&support.join("Machines"), "vm", name, auto_snapshot::unix_now()).unwrap();
    std::fs::write(disk_of(support), b"changed since").unwrap();
    snap
}

#[test]
fn going_back_to_a_snapshot_runs_off_the_loop_and_the_machine_waits_for_it() {
    let tmp = tempfile::tempdir().unwrap();
    let snap = machine_with_snapshot(tmp.path(), "Before");
    let mut rig = Rig::new(tmp.path());
    rig.app.selected = Some("vm".into());
    let free = rig.storage();
    assert!(free.snapshots.as_ref().unwrap().can_take && free.copies.as_ref().unwrap().can);

    rig.storage_act(StorageAction::AskGoBack(snap.to_string()));
    rig.storage_act(StorageAction::Confirm);
    // Returned while the core has not gone back yet; the cards say what runs and their buttons wait.
    assert_eq!(std::fs::read(disk_of(tmp.path())).unwrap(), b"changed since");
    assert_eq!(work::of(&rig.app, "vm"), Some(Kind::GoBack));
    let busy = rig.storage();
    let snaps = busy.snapshots.unwrap();
    assert!(!snaps.can_take);
    assert_eq!(snaps.why_not.as_deref(), Some("Reverting to the snapshot…"));
    assert!(!busy.disk.unwrap().can_grow && !busy.copies.unwrap().can && !busy.extra_disks.unwrap().can_add);

    // A second action on the machine is refused meanwhile: another go back, a snapshot, a start,
    // a delete, and the window's close.
    rig.storage_act(StorageAction::AskGoBack(snap.to_string()));
    assert!(rig.app.areas.storage.asking.is_none(), "no second ask opens");
    assert!(rig.toast().0.starts_with("Wait until this has finished: Reverting"), "{:?}", rig.toast());
    rig.app.toast = None;
    rig.app.start_machine("vm");
    assert!(rig.toast().0.contains("Reverting"), "a start waits: {:?}", rig.toast());
    rig.app.toast = None;
    rig.act(UiAction::Devices(DevicesAction::Remove));
    assert!(rig.app.areas.devices.confirm_remove.is_none(), "no delete while it reverts");
    rig.act(UiAction::CloseWindow);
    assert!(!rig.app.closing.load(std::sync::atomic::Ordering::Relaxed), "the window stays");
    assert!(rig.toast().0.contains("before quitting"), "{:?}", rig.toast());
    assert_eq!(rig.app.areas.work.holding().load(std::sync::atomic::Ordering::Relaxed), 1);

    rig.finish();
    assert_eq!(std::fs::read(disk_of(tmp.path())).unwrap(), vec![0u8; 4096], "gone back");
    assert_eq!(rig.toast(), ("Revert Snapshot updated".into(), false));
    assert_eq!(work::of(&rig.app, "vm"), None);
    let free = rig.storage();
    assert!(free.snapshots.as_ref().unwrap().can_take && free.snapshots.unwrap().why_not.is_none());
    assert_eq!(rig.app.areas.work.holding().load(std::sync::atomic::Ordering::Relaxed), 0);

    // The error path: the snapshot is gone by the time the core looks; the toast says so, as before.
    rig.storage_act(StorageAction::AskGoBack(snap.to_string()));
    rig.storage_act(StorageAction::Confirm);
    snapshots::delete(&tmp.path().join("Machines"), "vm", snap).unwrap();
    rig.finish();
    let (text, bad) = rig.toast();
    assert!(bad && text.contains("snapshot"), "{text}");
    assert_eq!(work::of(&rig.app, "vm"), None);

    // With nothing running, the window closes.
    rig.act(UiAction::CloseWindow);
    assert!(rig.app.closing.load(std::sync::atomic::Ordering::Relaxed));
}

#[test]
fn the_fallback_banner_goes_back_off_the_loop_once() {
    let tmp = tempfile::tempdir().unwrap();
    machine_with_snapshot(tmp.path(), &format!("{}configuration change", auto_snapshot::PREFIX));
    let mut rig = Rig::new(tmp.path());
    let t = Instant::now();
    crate::actions::library::handle_banner_action(&mut rig.app, "vm", "revert_auto_snapshot");
    assert!(t.elapsed() < Duration::from_secs(2));
    assert_eq!(work::of(&rig.app, "vm"), Some(Kind::GoBack));
    assert_eq!(std::fs::read(disk_of(tmp.path())).unwrap(), b"changed since");
    crate::actions::library::handle_banner_action(&mut rig.app, "vm", "revert_auto_snapshot");
    assert!(rig.toast().0.starts_with("Wait until"), "a second click waits: {:?}", rig.toast());

    rig.finish();
    assert_eq!(rig.toast(), ("Reverted to fallback snapshot".into(), false));
    assert_eq!(std::fs::read(disk_of(tmp.path())).unwrap(), vec![0u8; 4096]);
    assert_eq!(work::of(&rig.app, "vm"), None);
}

#[test]
fn deleting_a_snapshot_and_growing_the_disk_run_off_the_loop() {
    let tmp = tempfile::tempdir().unwrap();
    let snap = machine_with_snapshot(tmp.path(), "Old");
    let mut rig = Rig::new(tmp.path());
    let machines = tmp.path().join("Machines");

    rig.storage_act(StorageAction::AskDeleteSnapshot(snap.to_string()));
    rig.storage_act(StorageAction::Confirm);
    assert_eq!(snapshots::list(&machines, "vm").unwrap().len(), 1, "not yet deleted");
    assert_eq!(rig.storage().snapshots.unwrap().why_not.as_deref(), Some("Deleting the snapshot…"));
    rig.storage_act(StorageAction::TakeSnapshot);
    assert!(rig.app.areas.storage.asking.is_none(), "no snapshot while one is deleted");
    rig.finish();
    assert!(snapshots::list(&machines, "vm").unwrap().is_empty());
    assert_eq!(rig.toast(), ("Delete Snapshot updated".into(), false));
    assert!(rig.app.areas.storage.snapshots["vm"].is_empty(), "the list shown is read again");

    rig.storage_act(StorageAction::AskGrowDisk);
    rig.act(UiAction::TextChanged {
        field: TextFieldId::Storage(guesthouse_ui::areas::storage::StorageField::GrowSize),
        value: "2".into(),
    });
    rig.storage_act(StorageAction::Confirm);
    assert_eq!(std::fs::metadata(disk_of(tmp.path())).unwrap().len(), 13, "not yet grown");
    assert_eq!(rig.storage().disk.unwrap().why_not.as_deref(), Some("Growing the disk…"));
    rig.storage_act(StorageAction::AskGrowDisk);
    assert!(rig.app.areas.storage.asking.is_none(), "no second grow meanwhile");
    rig.finish();
    assert_eq!(std::fs::metadata(disk_of(tmp.path())).unwrap().len(), 2 << 30);
    assert_eq!(rig.toast(), ("Grow Disk updated".into(), false));

    // The error path: the core's own refusal arrives as the toast it was before.
    rig.storage_act(StorageAction::AskGrowDisk);
    rig.act(UiAction::TextChanged {
        field: TextFieldId::Storage(guesthouse_ui::areas::storage::StorageField::GrowSize),
        value: "1".into(),
    });
    rig.storage_act(StorageAction::Confirm);
    rig.finish();
    let (text, bad) = rig.toast();
    assert!(bad && text.contains("can only grow"), "{text}");
}

#[test]
fn a_duplicate_is_made_once_however_often_it_is_confirmed() {
    let tmp = tempfile::tempdir().unwrap();
    write_test_machine(tmp.path(), "vm", "Work", "windows");
    let mut rig = Rig::new(tmp.path());
    rig.storage_act(StorageAction::Duplicate);
    rig.storage_act(StorageAction::Confirm);
    assert_eq!(rig.storage().copies.unwrap().why_not.as_deref(), Some("Copying for the duplicate…"));
    let on_disk = || guesthouse_core::store::list(&tmp.path().join("Machines")).unwrap().machines.len();
    assert_eq!(on_disk(), 1, "not yet copied");
    rig.storage_act(StorageAction::Duplicate);
    rig.storage_act(StorageAction::Confirm);
    assert!(rig.toast().0.starts_with("Wait until"), "{:?}", rig.toast());
    rig.finish();
    assert_eq!(rig.app.machines.len(), 2, "one copy, and the list read again");
    assert!(rig.toast().0.starts_with("Duplicated as"), "{:?}", rig.toast());
    assert!(rig.rx.try_recv().into_iter().all(|m| !matches!(m, AppMsg::Work(_))), "no second job ran");
}

#[test]
fn removing_an_extra_disk_with_its_file_runs_off_the_loop() {
    let tmp = tempfile::tempdir().unwrap();
    write_test_machine(tmp.path(), "vm", "Work", "windows");
    let made =
        guesthouse_core::extra_disks::create_disk(&tmp.path().join("Machines"), "vm", 1, None, None).unwrap();
    let mut rig = Rig::new(tmp.path());
    let path = rig.app.machines[0].machine.extra_disks[0].path.clone();

    rig.storage_act(StorageAction::AskRemoveDisk(path.clone()));
    rig.storage_act(StorageAction::RemoveDisk { delete: true });
    assert!(Path::new(&made.path).is_file(), "not yet removed");
    assert_eq!(rig.storage().extra_disks.unwrap().why_not.as_deref(), Some("Removing the extra disk…"));
    rig.storage_act(StorageAction::AskRemoveDisk(path));
    assert!(rig.app.areas.storage.asking.is_none(), "no second removal meanwhile");
    rig.finish();
    assert!(!Path::new(&made.path).exists());
    assert_eq!(rig.toast(), ("Remove Extra Disk updated".into(), false));
    assert!(rig.app.machines[0].machine.extra_disks.is_empty(), "the list read again");
}

#[test]
fn a_snapshot_and_an_export_mark_the_machine_until_they_are_done() {
    use crate::actions::storage::{PathFor, chosen_path};
    let tmp = tempfile::tempdir().unwrap();
    write_test_machine(tmp.path(), "vm", "Work", "windows");
    let mut rig = Rig::new(tmp.path());

    rig.storage_act(StorageAction::TakeSnapshot);
    rig.storage_act(StorageAction::Confirm);
    assert_eq!(rig.storage().snapshots.unwrap().why_not.as_deref(), Some("Taking a snapshot…"));
    assert!(snapshots::list(&tmp.path().join("Machines"), "vm").unwrap().is_empty(), "not yet taken");
    rig.storage_act(StorageAction::Export);
    assert!(rig.app.path.is_none(), "no save panel meanwhile");
    rig.finish();
    assert!(rig.app.agent.sent.lock().unwrap().iter().all(|line| !line.contains(r#""snapshot""#)));
    assert_eq!(rig.toast(), ("Snapshot 'Checkpoint' taken".into(), false));
    assert_eq!(rig.app.areas.storage.snapshots["vm"].len(), 1);

    let bundle = tmp.path().join("work.guesthouse");
    let t = Instant::now();
    chosen_path(&mut rig.app, PathFor::ExportBundle("vm".into()), vec![bundle.clone()]);
    assert!(t.elapsed() < Duration::from_secs(2));
    assert_eq!(rig.storage().copies.unwrap().why_not.as_deref(), Some("Exporting…"));
    assert!(!bundle.exists(), "not yet exported");
    rig.act(UiAction::CloseWindow);
    assert!(!rig.app.closing.load(std::sync::atomic::Ordering::Relaxed), "the window stays");
    rig.finish();
    assert!(bundle.exists() && rig.toast().0.starts_with("Exported to"), "{:?}", rig.toast());
}

// USB: `system_profiler` and QMP.

fn devices(rig: &Rig) -> guesthouse_ui::areas::devices::DevicesArea {
    let model = rig.app.build_model();
    model.machines.into_iter().find(|vm| vm.id == "vm").unwrap().areas.devices
}

#[test]
fn the_usb_list_is_read_off_the_loop_and_a_second_look_waits() {
    let tmp = tempfile::tempdir().unwrap();
    write_test_machine(tmp.path(), "vm", "Work", "windows");
    let mut rig = Rig::new(tmp.path());
    let usb = |rig: &Rig| devices(rig).usb.unwrap();

    rig.act(UiAction::Devices(DevicesAction::LookAtUsb));
    assert_eq!(usb(&rig).note, "Looking for USB devices…");
    rig.act(UiAction::Devices(DevicesAction::LookAtUsb));
    assert!(rig.toast().0.starts_with("Wait until this has finished: Looking"), "{:?}", rig.toast());
    assert_eq!(
        rig.app.areas.work.holding().load(std::sync::atomic::Ordering::Relaxed),
        0,
        "quitting may cut it"
    );
    rig.app.toast = None;
    rig.finish();
    assert_eq!(usb(&rig).note, "Start the machine to hot-plug USB devices.");
    assert!(rig.toast().0.is_empty(), "this Mac's list came back without an error: {:?}", rig.toast());

    // The error path: the machine's folder is gone by the time the core looks.
    rig.act(UiAction::Devices(DevicesAction::LookAtUsb));
    std::fs::remove_file(tmp.path().join("Machines/vm/machine.json")).unwrap();
    rig.finish();
    assert!(rig.toast().1, "the core's error shows: {:?}", rig.toast());
    assert_eq!(work::of(&rig.app, "vm"), None);
}

/// Stands in for a running machine's QEMU on its QMP socket for `calls` conversations: the
/// greeting, the capabilities, and an empty answer to the one command asked.
fn stand_in_qmp(support: &Path, calls: usize) -> (Arc<Mutex<Vec<String>>>, std::thread::JoinHandle<()>) {
    use std::io::{BufReader, Write};
    let run = guesthouse_core::store::run_folder(&support.join("Machines"), "vm");
    std::fs::create_dir_all(&run).unwrap();
    let listener = std::os::unix::net::UnixListener::bind(run.join("qmp.sock")).unwrap();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let kept = Arc::clone(&asked);
    let server = std::thread::spawn(move || {
        for _ in 0..calls {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            writeln!(stream, r#"{{"QMP": {{"version": {{}}, "capabilities": []}}}}"#).unwrap();
            for _ in 0..2 {
                let line =
                    guesthouse_basics::capped_line::read_capped_line(&mut reader, 4096).unwrap().unwrap();
                kept.lock().unwrap().push(line.trim().to_owned());
                writeln!(stream, r#"{{"return": []}}"#).unwrap();
            }
        }
    });
    (asked, server)
}

#[test]
fn usb_attach_and_detach_ask_qemu_off_the_loop() {
    let tmp = tempfile::tempdir().unwrap();
    write_test_machine(tmp.path(), "vm", "Work", "windows");
    let mut rig = Rig::new(tmp.path());
    let running = |rig: &mut Rig| rig.app.machines[0].state = "running".into();
    rig.app.areas.devices.usb_devices = vec![guesthouse_core::usb::UsbDevice {
        id: "usb-1234-5678-1".into(),
        vendor_id: 0x1234,
        product_id: 0x5678,
        vendor_hex: "1234".into(),
        product_hex: "5678".into(),
        name: "Stick".into(),
        manufacturer: None,
        serial: None,
        location_id: "0x1".into(),
        roles: Vec::new(),
        attached: false,
    }];
    // device_add, then the list's qom-list.
    let (asked, qemu) = stand_in_qmp(tmp.path(), 2);

    running(&mut rig);
    rig.act(UiAction::Devices(DevicesAction::AttachUsb("usb-1234-5678-1".into())));
    let card = devices(&rig).usb.unwrap();
    assert_eq!(card.note, "Attaching the USB device…");
    assert!(asked.lock().unwrap().is_empty(), "QEMU not asked yet");
    let button = |card: &guesthouse_ui::areas::devices::CardVm<guesthouse_ui::areas::devices::DevicesRow>| {
        card.rows.iter().find_map(|row| match row {
            guesthouse_ui::areas::devices::DevicesRow::Note(note) if note.id == "usb-usb-1234-5678-1" => {
                Some(note.buttons[0].enabled)
            }
            _ => None,
        })
    };
    assert_eq!(button(&card), Some(false), "the device's button waits");
    rig.act(UiAction::Devices(DevicesAction::DetachUsb("usb-1234-5678-1".into())));
    assert!(rig.toast().0.starts_with("Wait until this has finished: Attaching"), "{:?}", rig.toast());
    rig.finish();
    assert_eq!(rig.toast(), ("Attached Stick".into(), false));
    qemu.join().unwrap();
    let asked = asked.lock().unwrap().clone();
    assert!(asked[1].contains("device_add") && asked[1].contains("usb-host"), "{asked:?}");
    assert!(asked[3].contains("qom-list"), "{asked:?}");

    // The error path: no QEMU answers any more.
    running(&mut rig);
    rig.act(UiAction::Devices(DevicesAction::DetachUsb("usb-1234-5678-1".into())));
    assert_eq!(devices(&rig).usb.unwrap().note, "Detaching the USB device…");
    rig.finish();
    assert!(rig.toast().1, "QEMU's silence shows as before: {:?}", rig.toast());
    assert_eq!(work::of(&rig.app, "vm"), None);
}

// Use an Existing Disk: a clone, or a copy from another volume.

#[test]
fn use_an_existing_disk_creates_off_the_loop_and_the_sheet_waits() {
    let tmp = tempfile::tempdir().unwrap();
    let disk = tmp.path().join("old.img");
    std::fs::write(&disk, vec![0u8; 4096]).unwrap();
    let mut rig = Rig::new(tmp.path());
    rig.act(UiAction::OpenNewMachine);
    use crate::actions::new_machine::MacNewKind;
    let disk_index = MacNewKind::ALL.iter().position(|&k| k == MacNewKind::Disk).unwrap();
    rig.act(UiAction::NewMachine(guesthouse_ui::areas::new_machine::NewMachineAction::Pick(disk_index)));
    rig.app.areas.new_machine.source_path = disk.display().to_string();
    rig.act(UiAction::NewMachine(guesthouse_ui::areas::new_machine::NewMachineAction::Create));

    let dialog = rig.app.build_model().areas.new_machine.dialog.unwrap();
    assert!(dialog.creating && !dialog.can_create, "Creating… and greyed");
    assert!(rig.toast().0.is_empty(), "no answer from the core yet");
    assert!(!tmp.path().join("Machines").exists(), "nothing made yet");
    rig.act(UiAction::NewMachine(guesthouse_ui::areas::new_machine::NewMachineAction::Create));
    rig.act(UiAction::NewMachine(guesthouse_ui::areas::new_machine::NewMachineAction::Cancel));
    rig.act(UiAction::CloseModal);
    assert!(rig.app.areas.new_machine.open && rig.app.areas.new_machine.creating, "the sheet stays");
    rig.act(UiAction::CloseWindow);
    assert!(!rig.app.closing.load(std::sync::atomic::Ordering::Relaxed), "the window stays");

    rig.finish();
    assert!(!rig.app.areas.new_machine.creating);
    // The sheet takes the firmware the app's QEMU has, Homebrew's last; without any, the error
    // shows as the toast it did before.
    let dirs = crate::actions::new_machine::firmware_dirs_for(&rig.app);
    let firmware = crate::actions::new_machine::find_firmware_files(&dirs).is_ok();
    if firmware {
        assert_eq!(rig.toast(), ("Created machine".into(), false));
        assert!(!rig.app.areas.new_machine.open && rig.app.machines.len() == 1);
    } else {
        let (text, bad) = rig.toast();
        assert!(bad && text.contains("firmware"), "{text}");
        assert!(rig.app.areas.new_machine.open && rig.app.machines.is_empty());
    }
    assert!(rig.rx.try_recv().into_iter().all(|m| !matches!(m, AppMsg::Work(_))), "no second job ran");
}

#[test]
fn live_snapshot_uses_the_agent_and_waits_for_its_reply() {
    use crate::agent::{AgentEvent, AgentPacket, parse_agent_line};
    use guesthouse_core::protocol::Response;
    for state in ["running", "paused"] {
        let tmp = tempfile::tempdir().unwrap();
        write_test_machine(tmp.path(), "vm", "Work", "linux");
        let mut rig = Rig::new(tmp.path());
        let packet =
            |app: &mut App, packet| app.handle_message(AppMsg::Agent(AgentEvent::Packet(Box::new(packet))));
        let old = format!(r#"{{"v":1,"event":"state","machine":"vm","state":"{state}"}}"#);
        packet(&mut rig.app, parse_agent_line(&old).unwrap());
        assert!(!rig.storage().snapshots.unwrap().can_take);
        rig.app.agent_connected = true;
        let card = rig.storage().snapshots.unwrap();
        assert!(card.can_take && !card.can_manage);
        assert!(card.take_body.contains("power cut") && card.take_body.contains("unsaved"));
        assert!(card.take_body.contains(if state == "paused" { "stays paused" } else { "keeps running" }));
        rig.storage_act(StorageAction::AskGoBack("0".into()));
        assert!(rig.app.areas.storage.asking.is_none());
        rig.storage_act(StorageAction::AskDeleteSnapshot("0".into()));
        assert!(rig.app.areas.storage.asking.is_none());
        rig.storage_act(StorageAction::TakeSnapshot);
        rig.storage_act(StorageAction::Confirm);
        let sent = rig.app.agent.sent.lock().unwrap().clone();
        let line: serde_json::Value = serde_json::from_str(sent.last().unwrap()).unwrap();
        let id = line["id"].as_u64().unwrap();
        assert_eq!(
            line,
            serde_json::json!({"v":1,"id":id,"op":"snapshot","machine":"vm","name":"Checkpoint"})
        );
        let card = rig.storage().snapshots.unwrap();
        assert!(!card.can_take);
        assert_eq!(card.why_not.as_deref(), Some("Taking a snapshot…"));
        rig.storage_act(StorageAction::TakeSnapshot);
        assert!(rig.app.areas.storage.asking.is_none());
        assert_eq!(sent, *rig.app.agent.sent.lock().unwrap());
        assert!(work::hold_close(&mut rig.app));
        packet(&mut rig.app, parse_agent_line(r#"{"v":1,"id":0,"ok":true}"#).unwrap());
        assert_eq!(work::of(&rig.app, "vm"), Some(Kind::TakeSnapshot));
        packet(&mut rig.app, AgentPacket::Reply(Arc::new(Response::error(id, "unknown variant snapshot"))));
        assert_eq!(rig.toast(), ("unknown variant snapshot".into(), true));
        assert!(!work::hold_close(&mut rig.app));
        rig.storage_act(StorageAction::TakeSnapshot);
        rig.storage_act(StorageAction::Confirm);
        let sent: serde_json::Value =
            serde_json::from_str(rig.app.agent.sent.lock().unwrap().last().unwrap()).unwrap();
        let reply = serde_json::json!({"v":1, "id":sent["id"], "ok":true, "snapshot":{"id":0,"running":{"flushed":false}}});
        packet(&mut rig.app, parse_agent_line(&reply.to_string()).unwrap());
        assert_eq!(rig.toast(), ("Snapshot 'Checkpoint' taken".into(), false));
        assert!(!work::hold_close(&mut rig.app));
        rig.storage_act(StorageAction::TakeSnapshot);
        rig.storage_act(StorageAction::Confirm);
        rig.app.handle_message(AppMsg::Agent(AgentEvent::Disconnected { why: "EOF".into() }));
        assert_eq!(work::of(&rig.app, "vm"), None);
        assert!(!rig.storage().snapshots.unwrap().can_take);
    }
}

#[test]
fn live_snapshot_list_distinguishes_a_running_snapshot_and_warns_before_revert() {
    let tmp = tempfile::tempdir().unwrap();
    let id = machine_with_snapshot(tmp.path(), "Earlier");
    let mut rig = Rig::new(tmp.path());
    let title = |rig: &Rig| rig.storage().snapshots.unwrap().snapshots.unwrap()[0].subtitle.clone();
    assert!(!title(&rig).contains("While running"));
    let snap = &mut rig.app.areas.storage.snapshots.get_mut("vm").unwrap()[0];
    snap.running = Some(snapshots::Running { flushed: false, held_ms: Some(123) });
    snap.left_out
        .push(snapshots::LeftOut { path: "outside.img".into(), why: snapshots::LeftOutWhy::OtherVolume });
    let text = title(&rig);
    assert!(text.contains("While running") && text.contains("not flushed"), "{text}");
    rig.storage_act(StorageAction::AskGoBack(id.to_string()));
    let Some((_, guesthouse_ui::areas::storage::StorageAsk::GoBack { body, .. })) =
        rig.app.areas.storage.asking
    else {
        panic!()
    };
    assert!(
        body.contains("power cut") && body.contains("outside.img") && body.contains("another volume"),
        "{body}"
    );
}

#[test]
fn live_snapshot_notice_blocks_a_second_request_until_the_agent_finishes() {
    use crate::agent::{AgentEvent, parse_agent_line};
    let tmp = tempfile::tempdir().unwrap();
    write_test_machine(tmp.path(), "vm", "Work", "linux");
    let mut rig = Rig::new(tmp.path());
    rig.app.agent_connected = true;
    let tell = |rig: &mut Rig, line| {
        rig.app.handle_message(AppMsg::Agent(AgentEvent::Packet(Box::new(parse_agent_line(line).unwrap()))))
    };
    tell(&mut rig, r#"{"v":1,"event":"state","machine":"vm","state":"running","snapshotting":true}"#);
    assert_eq!(rig.storage().snapshots.unwrap().why_not.as_deref(), Some("Taking a snapshot…"));
    rig.storage_act(StorageAction::TakeSnapshot);
    assert!(rig.app.areas.storage.asking.is_none());
    tell(&mut rig, r#"{"v":1,"event":"state","machine":"vm","state":"running"}"#);
    assert!(rig.storage().snapshots.unwrap().can_take);
}

#[test]
fn data_disk_controller_is_a_stopped_linux_choice_and_changes_only_the_named_attachment() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("Machines");
    write_test_machine(tmp.path(), "vm", "Work", "linux");
    for _ in 0..2 {
        guesthouse_core::extra_disks::create_disk(&dir, "vm", 1, None, None).unwrap();
    }
    use guesthouse_ui::areas::storage::DiskControllerVm::{Nvme, VirtioThread};
    let mut rig = Rig::new(tmp.path());
    let disks = rig.storage().extra_disks.unwrap();
    assert!(disks.note.contains("random"));
    let path = disks.disks[1].path.clone();
    let choose = |io_thread| StorageAction::SetDiskController { path: path.clone(), io_thread };
    let choices = |rig: &Rig| {
        rig.storage().extra_disks.unwrap().disks.into_iter().map(|d| d.controller).collect::<Vec<_>>()
    };
    assert_eq!(choices(&rig), [Some(Nvme), Some(Nvme)]);
    rig.storage_act(StorageAction::SetDiskController {
        path: disk_of(tmp.path()).display().to_string(),
        io_thread: true,
    });
    assert_eq!(work::of(&rig.app, "vm"), None);
    rig.storage_act(choose(true));
    assert_eq!(work::of(&rig.app, "vm"), Some(Kind::DiskController));
    assert_eq!(choices(&rig), [None, None]);
    rig.finish();
    assert_eq!(choices(&rig), [Some(Nvme), Some(VirtioThread)]);
    let settings = dir.join("vm/machine.json");
    let read = || serde_json::from_slice::<serde_json::Value>(&std::fs::read(&settings).unwrap()).unwrap();
    assert_eq!(read()["extra_disks"][1]["controller"], "virtio-blk-iothread");
    rig.storage_act(choose(false));
    rig.finish();
    assert!(read()["extra_disks"][1].get("controller").is_none());
    for state in ["running", "paused", "starting", "stopping", "installing"] {
        rig.app.machines[0].state = state.into();
        assert_eq!(choices(&rig), [None, None]);
        rig.storage_act(choose(true));
        assert_eq!(work::of(&rig.app, "vm"), None);
    }
    let mut win = read();
    win["kind"] = "windows".into();
    std::fs::write(&settings, win.to_string()).unwrap();
    rig.app.reload_machines();
    assert_eq!(choices(&rig), [None, None]);
    rig.storage_act(choose(true));
    assert_eq!(work::of(&rig.app, "vm"), None);
}

#[test]
fn disc_card_follows_the_machine_and_waits_for_the_change() {
    let tmp = tempfile::tempdir().unwrap();
    write_test_machine(tmp.path(), "vm", "Work", "linux");
    let mut rig = Rig::new(tmp.path());
    let empty = rig.storage().disc.unwrap();
    assert!(empty.can_choose && !empty.can_eject);
    rig.app.machines[0].state = "starting".into();
    assert!(!rig.storage().disc.unwrap().can_choose);
    rig.app.agent_connected = true;
    rig.app.machines[0].state = "running".into();
    assert!(rig.storage().disc.unwrap().can_choose);
    rig.app.machines[0].state = "paused".into();
    assert!(!rig.storage().disc.unwrap().can_choose);
    rig.app.machines[0].state = "installing".into();
    assert!(!rig.storage().disc.unwrap().can_choose);
}

#[test]
fn stopped_disc_uses_the_worker_and_live_eject_waits_for_its_own_reply() {
    use crate::actions::storage::{PathFor, chosen_path};
    use crate::agent::{AgentEvent, AgentPacket};
    use guesthouse_core::protocol::{MachineState, Response};
    let tmp = tempfile::tempdir().unwrap();
    write_test_machine(tmp.path(), "vm", "Work", "linux");
    let iso = tmp.path().join("My disc.iso");
    std::fs::write(&iso, [0; 2048]).unwrap();
    let mut rig = Rig::new(tmp.path());
    chosen_path(&mut rig.app, PathFor::Iso("vm".into()), vec![iso.clone()]);
    assert_eq!(work::of(&rig.app, "vm"), Some(Kind::InsertDisc));
    assert!(!rig.storage().disc.unwrap().can_choose);
    rig.finish();
    assert_eq!(rig.storage().disc.unwrap().subtitle, "My disc.iso");
    rig.storage_act(StorageAction::Eject);
    rig.finish();
    assert!(!rig.storage().disc.unwrap().can_eject);
    chosen_path(&mut rig.app, PathFor::Iso("vm".into()), vec![iso.clone()]);
    rig.finish();

    rig.app.agent_connected = true;
    let packet =
        |app: &mut App, packet| app.handle_message(AppMsg::Agent(AgentEvent::Packet(Box::new(packet))));
    packet(
        &mut rig.app,
        AgentPacket::State(MachineState::new("vm", &guesthouse_core::state::Status::Running)),
    );
    let sent = |app: &App| -> serde_json::Value {
        serde_json::from_str(app.agent.sent.lock().unwrap().last().unwrap()).unwrap()
    };
    rig.storage_act(StorageAction::Eject);
    let first = sent(&rig.app);
    assert_eq!(first["op"], "disc");
    assert_eq!(first["force"], false);
    assert!(!rig.storage().disc.unwrap().can_eject);
    rig.storage_act(StorageAction::Eject);
    assert_eq!(first, sent(&rig.app));
    packet(&mut rig.app, AgentPacket::Reply(Arc::new(Response::ok(0))));
    assert_eq!(work::of(&rig.app, "vm"), Some(Kind::EjectDisc));
    let refused = Response::error(first["id"].as_u64().unwrap(), guesthouse_core::control::DISC_LOCKED);
    packet(&mut rig.app, AgentPacket::Reply(Arc::new(refused)));
    assert_eq!(rig.storage().disc.unwrap().eject_label, "Force Eject");
    rig.storage_act(StorageAction::Eject);
    let second = sent(&rig.app);
    assert_eq!(second["force"], true);
    let old = Response::error(second["id"].as_u64().unwrap(), "unknown variant disc");
    packet(&mut rig.app, AgentPacket::Reply(Arc::new(old)));
    assert_eq!(rig.toast(), ("unknown variant disc".into(), true));
    assert_eq!(rig.storage().disc.unwrap().eject_label, "Eject");
    chosen_path(&mut rig.app, PathFor::Iso("vm".into()), vec![iso.clone()]);
    assert_eq!(sent(&rig.app)["path"], iso.to_str().unwrap());
    assert_eq!(work::of(&rig.app, "vm"), Some(Kind::InsertDisc));
    rig.app.handle_message(AppMsg::Agent(AgentEvent::Disconnected { why: "EOF".into() }));
    assert_eq!(work::of(&rig.app, "vm"), None);
    assert!(!rig.storage().disc.unwrap().can_choose);
}

#[test]
fn the_close_choice_is_saved_before_quitting() {
    use guesthouse_ui::areas::devices::{DevicesChoice, DevicesRow};
    let tmp = tempfile::tempdir().unwrap();
    write_test_machine(tmp.path(), "vm", "Work", "linux");
    let mut rig = Rig::new(tmp.path());
    let row = |rig: &Rig| {
        let card = rig.app.build_model().machines.remove(0).areas.devices.startup.unwrap();
        card.rows
            .into_iter()
            .find_map(|r| match r {
                DevicesRow::Choice(c) if c.key == DevicesChoice::OnClose => Some(c),
                _ => None,
            })
            .unwrap()
    };
    assert_eq!(row(&rig).chosen, 0);
    rig.act(UiAction::Devices(DevicesAction::Choose(DevicesChoice::OnClose, 2)));
    assert!(!row(&rig).can_edit);
    rig.act(UiAction::CloseWindow);
    assert!(!rig.app.closing.load(std::sync::atomic::Ordering::Relaxed));
    rig.finish();
    assert_eq!(row(&Rig::new(tmp.path())).chosen, 2);
}

#[test]
fn pause_on_sleep_is_saved_in_the_background_for_running_windows_and_linux_machines() {
    use guesthouse_ui::areas::devices::{DevicesRow, DevicesSwitch};
    let toggle = UiAction::Devices(DevicesAction::Toggle(DevicesSwitch::PauseOnSleep));
    let row = |rig: &Rig| {
        let card = rig.app.build_model().machines.remove(0).areas.devices.startup.unwrap();
        card.rows
            .into_iter()
            .find_map(|r| match r {
                DevicesRow::Switch(s) if s.key == DevicesSwitch::PauseOnSleep => Some(s),
                _ => None,
            })
            .unwrap()
    };
    for kind in ["windows", "linux"] {
        let tmp = tempfile::tempdir().unwrap();
        write_test_machine(tmp.path(), "vm", "Work", kind);
        let mut rig = Rig::new(tmp.path());
        rig.app.selected = Some("vm".into());
        assert!(!row(&rig).on);
        rig.app.machines[0].state = "installing".into();
        assert!(!row(&rig).can_edit);
        rig.act(toggle.clone());
        assert_eq!(work::of(&rig.app, "vm"), None);
        rig.app.machines[0].state = "running".into();
        assert!(row(&rig).can_edit);
        rig.act(toggle.clone());
        assert_eq!(work::of(&rig.app, "vm"), Some(Kind::PauseOnSleep));
        assert!(!row(&rig).can_edit);
        rig.act(toggle.clone());
        rig.finish();
        assert!(row(&rig).on && row(&rig).can_edit);
        assert!(Rig::new(tmp.path()).app.machines[0].machine.pause_on_sleep);
        rig.act(toggle.clone());
        rig.finish();
        assert!(!row(&rig).on);
    }
}

#[test]
fn large_mtu_probe_controls_the_linux_nat_switch_and_it_takes_effect_on_start() {
    let tmp = tempfile::tempdir().unwrap();
    write_test_machine(tmp.path(), "vm", "Work", "linux");
    let mut rig = Rig::new(tmp.path());
    rig.app.agent_connected = true;
    rig.act(UiAction::SelectTab(guesthouse_ui::TabId::Network));
    let request = {
        let sent = rig.app.agent.sent.lock().unwrap();
        serde_json::from_str::<serde_json::Value>(sent.last().expect("MTU probe")).unwrap()
    };
    assert_eq!(request["op"], "check_user_mtu");
    use crate::agent::{AgentEvent, AgentPacket};
    use guesthouse_core::protocol::Response;
    use guesthouse_ui::{TabId, areas::network::NetworkAction};
    let row = |rig: &Rig| rig.app.build_model().machines.remove(0).areas.network.network.unwrap().large_mtu;
    let toggle = UiAction::Network(NetworkAction::ToggleLargeMtu);
    let answer = |rig: &mut Rig, id, supported| {
        let mut reply = Response::ok(id);
        reply.user_mtu = supported;
        rig.app
            .handle_message(AppMsg::Agent(AgentEvent::Packet(Box::new(AgentPacket::Reply(Arc::new(reply))))));
    };
    let id = request["id"].as_u64().unwrap();
    assert!(row(&rig).unwrap().on);
    assert!(row(&rig).unwrap().unavailable.is_some());
    answer(&mut rig, id, Some(false));
    assert!(row(&rig).unwrap().unavailable.unwrap().contains("0020"));
    rig.act(toggle.clone());
    assert_eq!(work::of(&rig.app, "vm"), None);
    rig.act(UiAction::SelectTab(TabId::Storage));
    rig.act(UiAction::SelectTab(TabId::Network));
    let latest = |rig: &Rig| {
        let lines = rig.app.agent.sent.lock().unwrap();
        serde_json::from_str::<serde_json::Value>(lines.last().unwrap()).unwrap()["id"].as_u64().unwrap()
    };
    let second = latest(&rig);
    assert_ne!(id, second);
    answer(&mut rig, id, Some(true));
    assert!(row(&rig).unwrap().unavailable.is_some());
    answer(&mut rig, second, Some(true));
    assert!(row(&rig).unwrap().unavailable.is_none());
    rig.app.machines[0].state = "installing".into();
    rig.act(toggle.clone());
    assert_eq!(work::of(&rig.app, "vm"), None);
    rig.app.machines[0].state = "running".into();
    rig.act(toggle.clone());
    assert_eq!(work::of(&rig.app, "vm"), Some(Kind::LargeMtu));
    assert!(row(&rig).unwrap().unavailable.is_some());
    rig.finish();
    assert!(!row(&rig).unwrap().on);
    let machines = tmp.path().join("Machines");
    let stored = || guesthouse_core::store::find(&machines, "vm").unwrap().launch.unwrap().large_mtu;
    assert!(!stored());
    // The test agent is absent. Its disconnect can arrive while the job runs.
    rig.app.handle_message(AppMsg::Agent(AgentEvent::Disconnected { why: "test".into() }));
    assert!(row(&rig).unwrap().unavailable.is_some());
    rig.app.agent_connected = true;
    rig.act(UiAction::SelectTab(TabId::Network));
    let old = latest(&rig);
    answer(&mut rig, old, None);
    assert!(row(&rig).unwrap().unavailable.unwrap().contains("agent"));
    rig.act(UiAction::SelectTab(TabId::Storage));
    rig.act(UiAction::SelectTab(TabId::Network));
    let current = latest(&rig);
    answer(&mut rig, current, Some(true));
    rig.act(toggle.clone());
    assert_eq!(work::of(&rig.app, "vm"), Some(Kind::LargeMtu));
    rig.finish();
    assert!(stored());
    rig.act(UiAction::Network(NetworkAction::ChooseMode(1)));
    assert!(row(&rig).is_none());
    assert!(guesthouse_core::store::set_large_mtu(&machines, "vm", true).is_err());
    write_test_machine(tmp.path(), "vm", "Work", "windows");
    rig.app.reload_machines();
    assert!(row(&rig).is_none());
    rig.act(toggle);
    assert_eq!(work::of(&rig.app, "vm"), None);
    assert!(guesthouse_core::store::set_large_mtu(&machines, "vm", true).is_err());
}

#[test]
fn windows_express_checks_the_iso_off_the_ui_thread_and_rejects_bad_media() {
    use crate::actions::new_machine::{self, PathFor};
    use guesthouse_ui::areas::new_machine::NewMachineAction;
    let tmp = tempfile::tempdir().unwrap();
    let mut rig = Rig::new(tmp.path());
    rig.act(UiAction::OpenNewMachine);
    rig.act(UiAction::NewMachine(NewMachineAction::Pick(0)));
    let file = tmp.path().join("partial.iso");
    std::fs::write(&file, b"incomplete").unwrap();
    new_machine::chosen_path(&mut rig.app, PathFor::Disc, vec![file]);
    let sheet = rig.app.build_model().areas.new_machine.dialog.unwrap();
    assert!(!sheet.can_create && !sheet.details.unwrap().disc.unwrap().can_choose);
    rig.finish();
    let sheet = rig.app.build_model().areas.new_machine.dialog.unwrap();
    assert!(!sheet.can_create && sheet.note.unwrap().contains("too small"));
    assert!(sheet.details.unwrap().disc.unwrap().can_choose);
}

#[test]
fn a_changed_custom_iso_and_a_bad_link_return_to_the_picker() {
    use crate::actions::new_machine::WindowsDisc;
    use guesthouse_ui::areas::new_machine::{NewMachineAction as Action, Secret};
    let tmp = tempfile::tempdir().unwrap();
    let mut rig = Rig::new(tmp.path());
    rig.act(UiAction::OpenNewMachine);
    rig.act(UiAction::NewMachine(Action::Pick(0)));
    let file = tmp.path().join("own.iso");
    std::fs::write(&file, b"new contents").unwrap();
    rig.app.areas.new_machine.source_path = file.display().to_string();
    rig.app.areas.new_machine.windows_disc = WindowsDisc::Unknown("a".repeat(64));
    rig.act(UiAction::NewMachine(Action::TrustWindowsIso));
    rig.finish();
    let dialog = rig.app.build_model().areas.new_machine.dialog.unwrap();
    assert!(!dialog.can_create && dialog.note.unwrap().contains("changed"));
    rig.act(UiAction::NewMachine(Action::DownloadDisc));
    let paste = Action::PasteWindowsLink(Secret("https://example.invalid/a?private".into()));
    assert!(!format!("{paste:?}").contains("private"));
    rig.act(UiAction::NewMachine(paste));
    rig.finish();
    let dialog = rig.app.build_model().areas.new_machine.dialog.unwrap();
    let note = dialog.note.unwrap();
    assert!(!dialog.can_create && note.contains("changed its download page") && !note.contains("private"));
    assert!(dialog.details.unwrap().disc.unwrap().can_choose);
    assert!(!tmp.path().join("Downloads/Windows").exists());
}
