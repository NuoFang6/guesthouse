//! Pause and Continue as the service answers them, and what else a paused machine takes.

use super::native_vmm::{has_it, native};
use super::network::{start_and_run, stop};
use super::places::refused_with;
use super::remote_view::windows_machine;
use super::*;

fn pause(service: &Arc<Service<Pretend>>) -> Vec<Answer> {
    ask(service, Request::Pause { name: "WIN".into() })
}

fn go_on(service: &Arc<Service<Pretend>>) -> Vec<Answer> {
    ask(service, Request::Continue { name: "WIN".into() })
}

/// A machine that is set up, on Guesthouse's own VMM and without a card, which runs.
fn running(test: &str) -> Setup {
    let setup = setup(test, has_it());
    windows_machine(&setup, "win");
    assert_eq!(change(&setup.service, MachineSettings { card: Card::None, ..native() }), [Answer::Ok]);
    start_and_run(&setup.service, "win");
    setup
}

#[test]
fn a_machine_is_paused_and_goes_on() {
    let setup = running("pause");
    let service = &setup.service;
    assert_eq!(pause(service), [Answer::Ok]);
    assert_eq!(status(service)[0].state, State::Paused);
    assert_eq!(go_on(service), [Answer::Ok]);
    assert_eq!(status(service)[0].state, State::Running);
    let asked = [("guesthouse-win".to_owned(), true), ("guesthouse-win".to_owned(), false)];
    assert_eq!(*service.work.paused.lock().unwrap(), asked);

    // It can be shut down from there, and is then no more paused than any other.
    assert_eq!(pause(service), [Answer::Ok]);
    stop(service, "win");
    assert_eq!(status(service)[0].state, State::Off);
    assert_eq!(refused_with(&go_on(service)), "win isn't running.");
}

#[test]
fn nothing_that_needs_a_stopped_machine_is_done_to_a_paused_one() {
    let setup = running("pause-busy");
    let service = &setup.service;
    assert_eq!(pause(service), [Answer::Ok]);
    let name = || "win".to_owned();
    for request in [
        Request::Snapshot { name: name(), label: "x".into() },
        Request::Delete { name: name() },
        Request::Grow { name: name(), size_gb: 200 },
    ] {
        let said = format!("{request:?}");
        assert_eq!(refused_with(&ask(service, request)), "win is paused. Stop it first.", "{said}");
    }
    assert_eq!(refused_with(&ask(service, Request::Start { name: name() })), "win is paused.");
    refused_with(&change(service, MachineSettings { card: Card::None, memory_mb: 4096, ..native() }));
    assert_eq!(status(service)[0].state, State::Paused);
    assert_eq!(status(service)[0].memory_mb, 8192);

    // Force Stop needn't have it go on.
    assert_eq!(ask(service, Request::End { name: name() }), [Answer::Ok]);
    assert_eq!(service.work.ended.lock().unwrap().last().map(String::as_str), Some("guesthouse-win"));
    assert_eq!(service.work.paused.lock().unwrap().len(), 1);
    stop(service, "win");
}

#[test]
fn what_cannot_be_paused_is_refused_with_why() {
    let setup = setup("pause-not", has_it());
    let service = &setup.service;
    assert_eq!(refused_with(&pause(service)), "There is no machine called WIN.");
    windows_machine(&setup, "win");
    assert_eq!(refused_with(&pause(service)), "win isn't running.");
    start_and_run(service, "win");
    for answer in [pause(service), go_on(service)] {
        assert!(refused_with(&answer).contains("on Hyper-V, where Guesthouse can't pause"), "{answer:?}");
    }
    stop(service, "win");

    assert_eq!(change(service, native()), [Answer::Ok]);
    // It can't be given one there, but may have it from before.
    service.machines().lock().get_mut("win").unwrap().settings.card = Card::Default;
    start_and_run(service, "win");
    assert!(refused_with(&pause(service)).contains("graphics card"));
    let disk = service.machines().store.disk("win");
    Record { installed: false, ..Record::load(&disk).unwrap() }.save(&disk).unwrap();
    assert_eq!(refused_with(&pause(service)), "win is being set up, so it can't be paused.");
    assert!(service.work.paused.lock().unwrap().is_empty(), "the VMM was asked");
    assert_eq!(status(service)[0].state, State::Running);
    stop(service, "win");
}

#[test]
fn what_the_vmm_says_against_it_is_passed_on() {
    let setup = running("pause-keeps");
    let service = &setup.service;
    *service.work.keeps.lock().unwrap() = Some("is shutting down.".into());
    assert_eq!(refused_with(&pause(service)), "win is shutting down.");
    assert_eq!(refused_with(&go_on(service)), "win is shutting down.");
    assert_eq!(status(service)[0].state, State::Running);
    stop(service, "win");
}
