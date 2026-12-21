use super::*;
use crate::actions::tests::{machine, plain_task_context};
use crate::agent::stand_in::ScriptedAgent;
use crate::testing::Scratch;
use crate::vm_host::stand_in::RecordingHost;
use std::sync::Arc;

fn prepare_files(scratch: &Scratch) {
    for name in FILES {
        scratch.write(&format!("program/guest/{name}"), format!("body:{name}"));
    }
    scratch.write(&format!("program/guest/{INSTALL_SCRIPT}"), "Write-Output 'ok'");
}

#[test]
fn parses_newer_version_and_agent_pid_replies() {
    assert_eq!(extract_newer_version("tools newer 0.99.0 (agent 412)"), Some("0.99.0".to_owned()));
    assert_eq!(extract_newer_version("tools installed (agent 9)"), None);
    assert_eq!(extract_agent_pid("agent updated (agent 77)"), Some(77));
    assert_eq!(extract_agent_pid("tools current"), None);
}

#[test]
fn keeps_current_tools_and_marks_behind_on_error() {
    let scratch = Scratch::new();
    let mut context = plain_task_context(&scratch);
    let vm = machine(&context);
    prepare_files(&scratch);
    crate::agent::make_token(&context, &vm).unwrap();
    context.agent = Arc::new(ScriptedAgent::answering(&["tools current (agent 10)"]));
    let host = RecordingHost::default();
    let mut task = Task::new(&context, &host, "start", vm.clone());
    assert!(keep_guest_tools(&mut task));
    assert!(!task.tools_behind);
    assert!(task.tools_newer.is_none());

    context.agent = Arc::new(ScriptedAgent::answering(&["failed: access denied"]));
    let mut task = Task::new(&context, &host, "start", vm);
    assert!(!keep_guest_tools(&mut task));
    assert!(task.tools_behind);
}

#[test]
fn waits_for_new_pid_after_agent_update_and_leaves_newer_tools() {
    let scratch = Scratch::new();
    let mut context = plain_task_context(&scratch);
    let vm = machine(&context);
    prepare_files(&scratch);
    crate::agent::make_token(&context, &vm).unwrap();
    context.agent = Arc::new(ScriptedAgent::answering(&["agent updated (agent 100)", "100", "200"]));
    let host = RecordingHost::default();
    let mut task = Task::new(&context, &host, "start", vm.clone());
    assert!(keep_guest_tools(&mut task));
    assert!(!task.tools_behind);

    context.agent = Arc::new(ScriptedAgent::answering(&["tools newer 9.9.9 (agent 5)"]));
    let mut task = Task::new(&context, &host, "start", vm);
    assert!(!keep_guest_tools(&mut task));
    assert_eq!(task.tools_newer.as_deref(), Some("9.9.9"));
}

#[test]
fn retries_once_after_handover_completes() {
    let scratch = Scratch::new();
    let mut context = plain_task_context(&scratch);
    let vm = machine(&context);
    prepare_files(&scratch);
    crate::agent::make_token(&context, &vm).unwrap();
    context.agent = Arc::new(ScriptedAgent::answering(&[
        "handing over (agent 1)",
        "handover running",
        "ok handed over",
        "tools installed (agent 2)",
    ]));
    let host = RecordingHost::default();
    let mut task = Task::new(&context, &host, "start", vm);
    assert!(keep_guest_tools(&mut task));
    assert!(!task.tools_behind);
}
