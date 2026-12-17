//! `guesthouse-vm pause` and `continue`: the words, the switch that hides them, and what each says
//! of a machine that is not where it would act. The tasks themselves are `actions::pause`'s tests.

use super::*;

fn failed(said: (String, std::result::Result<(), Problem>)) -> String {
    match said.1 {
        Err(Problem::Failed(failure)) => failure.0,
        other => panic!("{other:?}"),
    }
}

#[test]
fn pause_and_continue_take_a_machine_and_nothing_else() {
    assert!(usage_of("pause").contains("pause needs a machine."));
    assert!(usage_of("pause a b").contains("pause takes only a machine."));
    assert!(usage_of("continue").contains("continue needs a machine."));
    assert!(usage_of("continue a --no-wait").contains("continue has no option --no-wait."));
}

#[test]
fn headless_reconciles_a_machine_continued_from_outside() {
    let scratch = Scratch::new();
    let mut context = scratch_context(&scratch);
    context.monitor = std::sync::Arc::new(crate::monitor::stand_in::RecordingMonitor::answering(Some(
        serde_json::json!({"return": {"status": "running"}}),
    )));
    let lab = make(&context, "lab", "Lab", Kind::Plain);
    context.make_run_folder(None).unwrap();
    running(&context, &lab, 40);
    crate::pause::write_note(&context, &lab).unwrap();
    let (out, res) = said(&context, "status lab");
    assert!(res.is_ok());
    assert!(out.contains("State: Running\n"), "{out}");
    assert!(!crate::pause::on_purpose(&context, &lab, None));
}

#[test]
fn only_a_running_machine_is_paused_and_only_a_paused_one_continued() {
    let scratch = Scratch::new();
    let context = scratch_context(&scratch);
    let lab = make(&context, "lab", "Lab", Kind::Plain);
    assert_eq!(failed(said(&context, "pause lab")), "Lab is off. Only a running machine can be paused.");
    assert_eq!(failed(said(&context, "continue lab")), "Lab is off, not paused.");
    context.make_run_folder(None).unwrap();
    running(&context, &lab, 40);
    assert_eq!(said(&context, "continue lab"), ("Lab is already running.\n".to_owned(), Ok(())));
    crate::pause::write_note(&context, &lab).unwrap();
    assert_eq!(said(&context, "pause lab"), ("Lab is already paused.\n".to_owned(), Ok(())));
    assert!(said(&context, "status lab").0.contains("State: Paused\n"));
    assert_eq!(said(&context, "list").0, "Lab  lab  plain  Paused\n");
}

#[test]
fn what_needs_the_guest_of_a_paused_machine_says_so() {
    let scratch = Scratch::new();
    let context = scratch_context(&scratch);
    let lab = make(&context, "lab", "Lab", Kind::Windows);
    context.make_run_folder(None).unwrap();
    running(&context, &lab, 40);
    crate::pause::write_note(&context, &lab).unwrap();
    assert_eq!(failed(said(&context, "start lab")), "Lab is paused. continue lets it go on.");
    for command in ["idle lab", "windows lab"] {
        assert_eq!(failed(said(&context, command)), crate::pause::PAUSED, "{command}");
    }
}
