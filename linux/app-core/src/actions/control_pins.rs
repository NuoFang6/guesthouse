//! What a running VM is asked through QEMU's monitor, and what the app makes of each answer: which
//! command, on which socket, in which order.

use super::tests::{machine, plain_task_context};
use super::*;
use crate::monitor::{Command as Qmp, Monitor};
use crate::testing::Scratch;
use crate::vm_host::stand_in::RecordingHost;
use serde_json::{Value, json};
use std::os::fd::BorrowedFd;
use std::path::Path;
use std::sync::{Arc, Mutex};

/// A monitor that gives every command the same answer, and keeps each with the socket it came to.
struct Listening {
    answer: Option<Value>,
    heard: Mutex<Vec<(String, Qmp)>>,
}

impl Listening {
    fn heard(&self) -> Vec<(String, Qmp)> {
        std::mem::take(&mut *self.heard.lock().unwrap())
    }

    fn names(&self) -> Vec<String> {
        self.heard().into_iter().map(|(_, command)| command.name).collect()
    }
}

impl Monitor for Listening {
    fn ask(&self, socket: &Path, command: &Qmp) -> Option<Value> {
        let socket = socket.file_name().unwrap().to_string_lossy().into_owned();
        self.heard.lock().unwrap().push((socket, command.clone()));
        self.answer.clone()
    }

    fn ask_handing(&self, _socket: &Path, _file: BorrowedFd<'_>, _commands: &[Qmp]) -> Vec<Value> {
        Vec::new()
    }
}

fn answering(scratch: &Scratch, answer: Option<Value>) -> (Context, Arc<Listening>) {
    let mut context = plain_task_context(scratch);
    let monitor = Arc::new(Listening { answer, heard: Mutex::default() });
    context.monitor = monitor.clone();
    (context, monitor)
}

fn refused() -> Value {
    json!({"error": {"class": "GenericError", "desc": "no"}})
}

fn in_state(status: &str) -> Value {
    json!({"return": {"status": status, "running": status == "running"}})
}

#[test]
fn a_force_restart_fails_only_when_qemu_says_nothing() {
    for (answer, works) in [(Some(json!({"return": {}})), true), (Some(refused()), true), (None, false)] {
        let scratch = Scratch::new();
        let (context, monitor) = answering(&scratch, answer.clone());
        let host = RecordingHost::default();
        let mut task = Task::new(&context, &host, "force_restart", machine(&context));
        let done = force_restart(&mut task);
        assert_eq!(done.is_ok(), works, "{answer:?}");
        if let Err(failure) = done {
            assert_eq!(failure.0, "Could not reach QEMU to force restart the machine.");
        }
        assert_eq!(monitor.heard(), [("qmp.sock".to_owned(), Qmp::bare("system_reset"))]);
    }
}

#[test]
fn a_vm_left_paused_is_let_go_and_only_qemus_word_says_it_runs() {
    const RUNS: &str = "The VM had been left paused. It is running again.";
    const STAYS: &str = "The VM is paused and would not resume.";
    // The last answers "cont" but not where the guest stands, which isn't taken for running.
    for (answer, said) in [
        (Some(in_state("running")), RUNS),
        (Some(in_state("paused")), STAYS),
        (Some(refused()), STAYS),
        (None, STAYS),
        (Some(json!({"return": {}})), STAYS),
    ] {
        let scratch = Scratch::new();
        let (context, monitor) = answering(&scratch, answer.clone());
        let host = RecordingHost::default();
        let mut task = Task::new(&context, &host, "resume", machine(&context));
        resume(&mut task).unwrap();
        assert_eq!(task.error, said, "{answer:?}");
        assert_eq!(monitor.names(), ["cont", "query-status"]);
    }
}

#[test]
fn a_key_goes_to_the_watch_monitor_and_leaves_the_main_one_free() {
    let scratch = Scratch::new();
    let (context, monitor) = answering(&scratch, None);
    crate::vm_host::send_key(&context, "spc");
    let key = Qmp::new("send-key", json!({"keys": [{"type": "qcode", "data": "spc"}]}));
    assert_eq!(monitor.heard(), [("watch.sock".to_owned(), key)]);
}
