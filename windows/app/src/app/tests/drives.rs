//! The person's say on which drive a machine starts from: it's asked about before a start when only the
//! drive's number was kept, with the drive that has the number now shown.

use super::window::after;
use super::*;
use guesthouse_control::{DriveSource, HostDrive, HostPartition};
use guesthouse_ui::DialogKind;
use guesthouse_ui::UiAction;
use std::sync::mpsc::Receiver;

fn arch_drive() -> HostDrive {
    let part = |number: u32, kind: &str, name: &str, size: u64| HostPartition {
        number,
        size,
        kind: kind.into(),
        name: name.into(),
        guid: format!("part {number}"),
        ..HostPartition::default()
    };
    HostDrive {
        number: 1,
        name: "Samsung SSD 990 PRO 2TB".into(),
        size: 2_000_398_934_016,
        partitions: vec![
            part(1, "EFI system", "", 1_000_000_000),
            part(2, "Linux root", "arch", 500_000_000_000),
            part(3, "Windows data", "", 900_000_000_000),
        ],
        serial: "serial".into(),
        guid: "table".into(),
        ..HostDrive::default()
    }
}

/// It isn't live, so that nothing here asks the service that this PC may have.
fn main_with(drive: DriveSource) -> (Main, Receiver<Job>) {
    let arch = Machine { name: "arch".into(), system: System::Linux, drive: Some(drive), ..machine() };
    let mut main = test_main(vec![arch]);
    let (jobs, asked) = std::sync::mpsc::channel();
    main.jobs = jobs;
    (main, asked)
}

fn listed(main: &mut Main, drives: Result<Vec<HostDrive>, String>) -> guesthouse_ui::DialogVm {
    main.update(Message::Drive(DriveMessage::Listed(drives)));
    view_model::build(main).dialog.expect("the question")
}

#[test]
fn a_machine_with_only_a_drives_number_is_asked_about_before_it_starts() {
    let (mut main, _asked) = main_with(DriveSource::numbered(1, &[1, 2]));
    let shown = after(&mut main, [UiAction::StartMachine("arch".into())]);
    let dialog = shown.dialog.unwrap();
    assert_eq!(dialog.kind, DialogKind::ConfirmDrive("arch".into()));
    assert!(!dialog.confirm_enabled, "there's nothing to confirm yet");
    assert!(shown.machines[0].storage.drive_unconfirmed);

    let dialog = listed(&mut main, Ok(vec![arch_drive()]));
    assert!(dialog.confirm_enabled);
    let lines: Vec<&str> = dialog.body.lines().collect();
    assert_eq!(
        lines[..3],
        [
            "Samsung SSD 990 PRO 2TB (2.0 TB), drive 1 now:",
            "• Partition 1: EFI system, 1 GB",
            "• Partition 2: Linux root, arch, 500 GB",
        ]
    );
    let found = main.drive_confirm.as_ref().and_then(|ask| ask.found.clone()).unwrap().ok().unwrap();
    assert_eq!(Some(found.source), arch_drive().source(&[1, 2]), "what is shown is what is confirmed");

    let shown = after(&mut main, [UiAction::CancelDialog]);
    assert!(shown.dialog.is_none() && main.drive_confirm.is_none());
}

#[test]
fn a_drive_that_isnt_there_cant_be_confirmed() {
    let (mut main, _asked) = main_with(DriveSource::numbered(1, &[1, 2]));
    after(&mut main, [UiAction::StartMachine("arch".into())]);
    let dialog = listed(&mut main, Ok(vec![HostDrive { number: 2, ..arch_drive() }]));
    assert!(!dialog.confirm_enabled && dialog.body.contains("no drive with partitions 1, 2 of drive 1"));
    let dialog = listed(&mut main, Err("Only an administrator may.".into()));
    assert!(!dialog.confirm_enabled && dialog.body == "Only an administrator may.");
}

#[test]
fn a_machine_whose_drive_is_known_starts_at_once_and_can_be_confirmed_again() {
    let (mut main, asked) = main_with(arch_drive().source(&[1, 2]).unwrap());
    // Only the job it's given, on a channel of the test's own.
    main.live = true;
    let shown = after(&mut main, [UiAction::StartMachine("arch".into())]);
    main.live = false;
    assert_eq!(asked.try_iter().collect::<Vec<_>>(), [Job::Start("arch".into())]);
    let storage = &shown.machines[0].storage;
    assert!(!storage.drive_unconfirmed);
    let summary = storage.drive_summary.as_deref().unwrap();
    assert!(summary.contains("partitions 1, 2 of Samsung SSD 990 PRO 2TB (2.0 TB)"), "{summary}");
    let shown = after(&mut main, [UiAction::ConfirmDrive]);
    assert_eq!(shown.dialog.unwrap().title, "Is this arch's drive?");
}

#[test]
fn a_new_machines_choice_says_what_tells_the_drive_apart() {
    let drives = Some(Ok(vec![arch_drive()]));
    let mut form = Form { choice: Some(Choice::Drive), name: "arch".into(), drives, ..Form::default() };
    form.choose_partition(1, 2, true);
    assert_eq!(form.machine().unwrap().drive, arch_drive().source(&[2]));
}

/// Two drives of one model, partitioned the same way, look the same by name, size and partitions.
#[test]
fn a_drive_that_isnt_the_machines_is_said_to_be_another() {
    let ask = |drives: Vec<HostDrive>| {
        let (mut main, _asked) = main_with(arch_drive().source(&[1, 2]).unwrap());
        after(&mut main, [UiAction::ConfirmDrive]);
        listed(&mut main, Ok(drives)).body
    };
    let twin = HostDrive { serial: "another".into(), guid: "another".into(), ..arch_drive() };
    let said = ask(vec![twin.clone()]);
    let first = "This is another drive than the one arch started from until now, Samsung SSD 990 PRO 2TB (2.0 TB), \
                 which isn't here as it was.\nSamsung SSD 990 PRO 2TB (2.0 TB), drive 1 now:";
    assert!(said.starts_with(first), "{said}");
    // With its own there too, under another number, that one is shown.
    let own = ask(vec![twin, HostDrive { number: 4, ..arch_drive() }]);
    assert!(own.starts_with("Samsung SSD 990 PRO 2TB (2.0 TB), drive 4 now:"), "{own}");
    let mut anew = arch_drive();
    anew.partitions[1].guid = "made anew".into();
    assert!(ask(vec![anew]).starts_with("These are other partitions than the ones arch started from"));
    let mut grown = arch_drive();
    grown.partitions[1].size += 1 << 30;
    assert!(ask(vec![grown]).starts_with("Samsung SSD 990 PRO 2TB (2.0 TB), drive 1 now:"));
}

#[test]
fn of_two_drives_that_say_the_same_none_can_be_confirmed() {
    let (mut main, _asked) = main_with(arch_drive().source(&[1, 2]).unwrap());
    after(&mut main, [UiAction::ConfirmDrive]);
    let said = listed(&mut main, Ok(vec![arch_drive(), HostDrive { number: 4, ..arch_drive() }]));
    assert!(
        said.body.contains("Drives 1 and 4 both say that they are Samsung SSD 990 PRO 2TB"),
        "{}",
        said.body
    );
}
