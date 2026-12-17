//! The look's three cases, against a monitor that says what QEMU's state is and a daemon that leaves
//! its note as the real one does.

use super::*;
use crate::gpu_maker::GpuMaker;
use crate::machine::Kind;
use crate::monitor::stand_in::RecordingMonitor;
use crate::parking::Parking;
use crate::parking::stand_in::{RecordingDaemon, fake_daemon};
use crate::processes::stand_in::fake_process;
use crate::slots;
use crate::tasks::{TaskRecord, write_task};
use crate::testing::{Scratch, scratch_context};
use serde_json::json;
use std::sync::Arc;

fn gpu_guest() -> Machine {
    Machine { kind: Kind::Windows, gpu_maker: Some(GpuMaker::Amd), ..Machine::new("lab", "Lab", "/d", "/v") }
}

fn plain() -> Machine {
    Machine { kind: Kind::Plain, ..Machine::new("lab", "Lab", "/d", "/v") }
}

/// A context whose QEMU in the first slot says `state`, whose machine is noted paused if `noted`, and
/// whose daemon is parked if `parked`, and that daemon.
fn looked_at(
    scratch: &Scratch,
    machine: &Machine,
    state: &str,
    noted: bool,
    parked: bool,
    failing: &[Op],
) -> (Context, Arc<RecordingDaemon>) {
    let mut context = scratch_context(scratch);
    context.make_run_folder(None).unwrap();
    context.monitor = Arc::new(RecordingMonitor::answering(Some(json!({"return": {"status": state}}))));
    let daemon = Arc::new(RecordingDaemon::failing(failing));
    context.parking = daemon.clone();
    fake_daemon(&context, slots::first());
    if noted {
        crate::pause::write_note(&context, machine).unwrap();
    }
    if parked {
        RecordingDaemon::default().ask(&context.run_folder(None), Op::Park).unwrap();
    }
    (context, daemon)
}

fn look(context: &Context, machine: &Machine) -> io::Result<Reconciled> {
    reconcile(context, machine, slots::first())
}

#[test]
fn a_cont_from_outside_clears_the_note_and_unparks_the_daemon() {
    let scratch = Scratch::new();
    let vm = gpu_guest();
    let (context, daemon) = looked_at(&scratch, &vm, "running", true, true, &[]);
    assert_eq!(look(&context, &vm).unwrap(), Reconciled::NoteCleared);
    assert_eq!(daemon.asked(), [Op::Unpark]);
    assert!(!on_purpose(&context, &vm, None) && !context.daemon_parked(None));
    assert_eq!(look(&context, &vm).unwrap(), Reconciled::Nothing, "in line now");
    assert!(daemon.asked().is_empty());
}

#[test]
fn a_machine_no_daemon_serves_only_loses_its_note() {
    let scratch = Scratch::new();
    let vm = plain();
    let (context, daemon) = looked_at(&scratch, &vm, "running", true, false, &[]);
    assert_eq!(look(&context, &vm).unwrap(), Reconciled::NoteCleared);
    assert!(daemon.asked().is_empty() && !on_purpose(&context, &vm, None));
}

#[test]
fn a_daemon_that_is_not_parked_under_a_paused_guest_is_parked_again() {
    let scratch = Scratch::new();
    let vm = gpu_guest();
    let (context, daemon) = looked_at(&scratch, &vm, "paused", true, false, &[]);
    assert_eq!(look(&context, &vm).unwrap(), Reconciled::Parked);
    assert_eq!(daemon.asked(), [Op::Park]);
    assert!(context.daemon_parked(None) && on_purpose(&context, &vm, None));
}

#[test]
fn a_daemon_parked_under_a_running_guest_with_no_note_is_unparked() {
    let scratch = Scratch::new();
    let vm = gpu_guest();
    let (context, daemon) = looked_at(&scratch, &vm, "running", false, true, &[]);
    assert_eq!(look(&context, &vm).unwrap(), Reconciled::Unparked);
    assert_eq!(daemon.asked(), [Op::Unpark]);
    assert!(!context.daemon_parked(None));
}

#[test]
fn what_is_in_line_is_left_as_it_is() {
    let vm = gpu_guest();
    for (state, noted, parked) in
        [("running", false, false), ("paused", true, true), ("paused", false, false)]
    {
        let scratch = Scratch::new();
        let (context, daemon) = looked_at(&scratch, &vm, state, noted, parked, &[]);
        assert_eq!(look(&context, &vm).unwrap(), Reconciled::Nothing, "{state} {noted} {parked}");
        assert!(daemon.asked().is_empty());
    }
    // A plain machine has no daemon to park.
    let scratch = Scratch::new();
    let (context, daemon) = looked_at(&scratch, &plain(), "paused", true, false, &[]);
    assert_eq!(look(&context, &plain()).unwrap(), Reconciled::Nothing);
    assert!(daemon.asked().is_empty());
}

#[test]
fn a_note_left_by_a_daemon_that_has_gone_is_not_a_parked_daemon() {
    let scratch = Scratch::new();
    let vm = gpu_guest();
    let (context, daemon) = looked_at(&scratch, &vm, "running", false, false, &[]);
    let folder = guesthouse_daemon::slot::control_beside(&context.run_folder(None));
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join(guesthouse_daemon::slot::PARKED_NOTE), "99\n").unwrap();
    assert_eq!(look(&context, &vm).unwrap(), Reconciled::Nothing);
    assert!(daemon.asked().is_empty());
}

#[test]
fn a_working_task_is_left_to_finish() {
    let scratch = Scratch::new();
    let vm = gpu_guest();
    // As a pause between its note and its stop.
    let (context, daemon) = looked_at(&scratch, &vm, "running", true, false, &[]);
    fake_process(&context, 50, &["/p/guesthouse-task", "pause", "lab"], &[], "");
    let record =
        TaskRecord { action: "pause".into(), machine: vm.id.clone(), pid: 50, ..TaskRecord::default() };
    write_task(&context, None, &record).unwrap();
    assert_eq!(look(&context, &vm).unwrap(), Reconciled::Nothing);
    assert!(daemon.asked().is_empty() && on_purpose(&context, &vm, None));
}

#[test]
fn a_daemon_that_does_not_answer_is_an_error_and_the_note_still_goes() {
    let scratch = Scratch::new();
    let vm = gpu_guest();
    let (context, daemon) = looked_at(&scratch, &vm, "running", true, true, &[Op::Unpark]);
    assert!(look(&context, &vm).is_err());
    assert!(!on_purpose(&context, &vm, None), "the note went");
    assert_eq!(daemon.asked(), [Op::Unpark]);
    // The next look tries again, as the daemon is still parked.
    assert!(look(&context, &vm).is_err());
    assert_eq!(daemon.asked(), [Op::Unpark]);
}

#[test]
fn a_busy_monitor_says_nothing_and_nothing_is_done() {
    let scratch = Scratch::new();
    let vm = gpu_guest();
    let (mut context, daemon) = looked_at(&scratch, &vm, "running", true, true, &[]);
    context.monitor = Arc::new(RecordingMonitor::answering(None));
    assert_eq!(look(&context, &vm).unwrap(), Reconciled::Nothing);
    assert!(daemon.asked().is_empty() && on_purpose(&context, &vm, None));
}
