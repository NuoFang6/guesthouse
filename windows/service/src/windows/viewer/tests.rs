//! A window on a machine whose guest restarts, with stand-ins for the viewer and for the VMMs.

use super::*;
use guesthouse_host_windows::native_vmm::Pipes;
use std::cell::{Cell, RefCell};

/// The VMM that is started with this tag.
fn runs(tag: &str) -> Now {
    Now::Runs(Reach { pipes: Pipes::new(r"\\.\pipe\", "guesthouse-test", tag), process: 7, memory: None })
}

/// What a viewer is given, by the tags of the VMMs, and what is logged, while it's with the machine as each of `then`
/// says, one after the other. It stays open for all of them. `opens` says which tries to open a VMM succeed, and
/// `takes` whether the viewer can be given one.
fn followed(then: Vec<Now>, opens: impl Fn(usize) -> bool, takes: bool) -> (Vec<String>, Vec<String>, usize) {
    let (at, tries) = (Cell::new(0), Cell::new(0));
    let (given, logged) = (RefCell::new(Vec::new()), RefCell::new(Vec::new()));
    let Now::Runs(first) = runs("a") else { unreachable!() };
    follow(
        first.pipes.frames,
        || at.get() == then.len(),
        || {
            at.set(at.get() + 1);
            then[at.get() - 1].clone()
        },
        |reach| {
            tries.set(tries.get() + 1);
            let tag = reach.pipes.frames.rsplit('-').next().unwrap().to_owned();
            opens(tries.get()).then_some(tag).ok_or_else(|| "not yet".into())
        },
        |tag| {
            given.borrow_mut().push(tag);
            takes.then_some(()).ok_or_else(|| "its input is closed".into())
        },
        |error| logged.borrow_mut().push(error.to_owned()),
    );
    (given.into_inner(), logged.into_inner(), at.get())
}

#[test]
fn a_window_gets_each_next_vmm_of_its_machine_once() {
    let then =
        vec![runs("a"), runs("a"), Now::Waits, runs("b"), runs("b"), Now::Waits, Now::Waits, runs("c")];
    let looks = then.len();
    let (given, logged, looked) = followed(then, |_| true, true);
    assert_eq!((given, looked), (vec!["b".to_owned(), "c".into()], looks));
    assert!(logged.is_empty(), "{logged:?}");
}

#[test]
fn a_window_whose_machine_has_stopped_is_given_nothing_more() {
    let (given, _, looked) = followed(vec![runs("a"), Now::Waits, Now::Gone, runs("b")], |_| true, true);
    assert_eq!((given, looked), (vec![], 3));
}

#[test]
fn a_vmm_that_cannot_be_given_yet_is_tried_again_and_that_is_logged_once() {
    let then = (0..5).map(|_| runs("b")).collect();
    let (given, logged, _) = followed(then, |attempt| attempt >= 4, true);
    assert_eq!((given, logged), (vec!["b".to_owned()], vec!["not yet".to_owned()]));
}

#[test]
fn a_viewer_that_cannot_be_given_a_vmm_is_not_given_it_again() {
    let (given, logged, looked) = followed((0..5).map(|_| runs("b")).collect(), |_| true, false);
    assert_eq!((given, looked), (vec!["b".to_owned()], 1));
    assert_eq!(logged, ["its input is closed"]);
}

/// It has no pipe yet when the service knows of it, and the viewer that is given its name wouldn't wait.
#[test]
fn a_vmm_without_a_place_for_a_viewer_is_not_given() {
    let Now::Runs(reach) = runs(&format!("none-{}", std::process::id())) else { unreachable!() };
    let refused = own_handoff("win", &reach, std::process::id(), false).unwrap_err();
    assert!(refused.contains("no place"), "{refused}");
}
