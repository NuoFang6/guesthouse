//! What a window is given while its machine's guest restarts and its VMM lets go of its pipe for the input, with
//! stand-ins for the viewer and for the VMMs.

use super::*;
use guesthouse_host_windows::native_vmm::Pipes;
use std::cell::{Cell, RefCell};

/// The VMM that is started with this tag.
fn reach(tag: &str) -> Reach {
    Reach {
        pipes: Pipes::new(r"\\.\pipe\", "guesthouse-test", tag),
        process: 7,
        memory: None,
        helper: None,
        view: None,
        machine: None,
    }
}

fn runs(tag: &str) -> Now {
    Now::Runs(Box::new(reach(tag)))
}

fn tag(reach: &Reach) -> String {
    reach.pipes.frames.rsplit('-').next().unwrap().to_owned()
}

/// A viewer that stays open while its machine is as each of `then` says, one after the other.
struct StandIn {
    then: Vec<Now>,
    looks: Cell<usize>,
    /// The looks at which the VMM lets go of the input that the viewer has.
    lets_go: Vec<usize>,
    /// Which tries to open something succeed.
    opens: fn(usize) -> bool,
    tries: Cell<usize>,
    /// Whether the viewer can be given anything.
    takes: bool,
    given: RefCell<Vec<String>>,
    logged: RefCell<Vec<String>>,
}

impl StandIn {
    fn new(then: Vec<Now>) -> Self {
        Self {
            then,
            looks: Cell::default(),
            lets_go: Vec::new(),
            opens: |_| true,
            tries: Cell::default(),
            takes: true,
            given: RefCell::default(),
            logged: RefCell::default(),
        }
    }

    fn opened<T>(&self, what: T) -> Result<T, String> {
        self.tries.set(self.tries.get() + 1);
        (self.opens)(self.tries.get()).then_some(what).ok_or_else(|| "not yet".into())
    }

    fn given(&self, what: String) -> Result<(), String> {
        self.given.borrow_mut().push(what);
        self.takes.then_some(()).ok_or_else(|| "its input is closed".into())
    }

    /// What it's given, by the tags of the VMMs. It has all of the VMM `a` at first.
    fn followed(&self) -> Vec<String> {
        follow(self, reach("a").pipes.frames, Some(("a".into(), 0)));
        self.given.borrow().clone()
    }
}

impl Window for StandIn {
    type Vmm = String;
    /// Which VMM's it is, and the look at which it was opened.
    type Input = (String, usize);

    fn has_closed(&self) -> bool {
        self.looks.get() == self.then.len()
    }

    fn now(&self) -> Now {
        self.looks.set(self.looks.get() + 1);
        self.then[self.looks.get() - 1].clone()
    }

    fn open(&self, reach: &Reach) -> Result<String, String> {
        self.opened(tag(reach))
    }

    fn give(&self, vmm: String) -> Result<Option<Self::Input>, String> {
        self.given(vmm.clone())?;
        Ok(Some((vmm, self.looks.get())))
    }

    fn has_ended(&self, (_, opened): &Self::Input) -> bool {
        self.lets_go.iter().any(|look| opened < look && *look <= self.looks.get())
    }

    fn open_input(&self, reach: &Reach) -> Result<Self::Input, String> {
        self.opened((tag(reach), self.looks.get()))
    }

    fn give_input(&self, (vmm, _): &Self::Input) -> Result<(), String> {
        self.given(format!("{vmm}'s input"))
    }

    fn log(&self, what: &str) {
        self.logged.borrow_mut().push(what.to_owned());
    }
}

#[test]
fn a_window_gets_each_next_vmm_of_its_machine_once() {
    let then =
        vec![runs("a"), runs("a"), Now::Waits, runs("b"), runs("b"), Now::Waits, Now::Waits, runs("c")];
    let window = StandIn::new(then);
    assert_eq!(window.followed(), ["b", "c"]);
    assert_eq!(window.looks.get(), window.then.len());
    assert!(window.logged.borrow().is_empty(), "{:?}", window.logged);
}

#[test]
fn a_window_whose_machine_has_stopped_is_given_nothing_more() {
    let window = StandIn::new(vec![runs("a"), Now::Waits, Now::Gone, runs("b")]);
    assert_eq!((window.followed(), window.looks.get()), (vec![], 3));
}

#[test]
fn a_vmm_that_cannot_be_given_yet_is_tried_again_and_that_is_logged_once() {
    let then = (0..5).map(|_| runs("b")).collect();
    let window = StandIn { opens: |attempt| attempt >= 4, ..StandIn::new(then) };
    assert_eq!(window.followed(), ["b"]);
    assert_eq!(*window.logged.borrow(), ["not yet"]);
}

#[test]
fn a_viewer_that_cannot_be_given_a_vmm_is_not_given_it_again() {
    let window = StandIn { takes: false, ..StandIn::new((0..5).map(|_| runs("b")).collect()) };
    assert_eq!((window.followed(), window.looks.get()), (vec!["b".to_owned()], 1));
    assert_eq!(*window.logged.borrow(), ["its input is closed"]);
}

#[test]
fn a_viewer_gets_another_input_each_time_and_waits_for_a_place() {
    let then = || (0..7).map(|_| runs("a")).collect();
    let window = StandIn { lets_go: vec![2, 3, 6], ..StandIn::new(then()) };
    assert_eq!(window.followed(), ["a's input"; 3]);
    let window = StandIn { lets_go: vec![2], opens: |attempt| attempt >= 4, ..StandIn::new(then()) };
    assert_eq!(window.followed(), ["a's input"]);
    assert_eq!(window.logged.borrow().iter().filter(|said| said.contains("not yet")).count(), 1);
}

#[test]
fn a_viewer_that_cannot_be_told_of_an_input_gets_no_more_of_them() {
    let then = (0..5).map(|_| runs("a")).collect();
    let window = StandIn { lets_go: vec![1, 2, 3], takes: false, ..StandIn::new(then) };
    assert_eq!((window.followed(), window.looks.get()), (vec!["a's input".to_owned()], 1));
}

/// The input goes with a VMM that ends, and it's the whole next one that the window gets then.
#[test]
fn a_window_that_lost_its_input_with_the_vmm_gets_the_next_vmm_and_its_inputs() {
    let then = vec![runs("a"), runs("a"), Now::Waits, runs("b"), runs("b"), runs("b")];
    let window = StandIn { lets_go: vec![2, 6], opens: |attempt| attempt != 1, ..StandIn::new(then) };
    assert_eq!(window.followed(), ["b", "b's input"]);
    // One failure right before the VMM's end is nothing to tell of.
    assert!(!window.logged.borrow().iter().any(|said| said.contains("not yet")), "{:?}", window.logged);
}

/// It has no pipe yet when the service knows of it, and the viewer that is given its name wouldn't wait.
#[test]
fn a_vmm_without_a_place_for_a_viewer_is_not_given() {
    let reach = reach(&format!("none-{}", std::process::id()));
    let refused = own_handoff("win", &reach, std::process::id(), Gets::Input).err().unwrap();
    assert!(refused.contains("no place"), "{refused}");
}

#[test]
fn only_a_window_of_a_linux_guest_gets_the_clipboard() {
    let window = ["--card", "a card"];
    assert_eq!(Gets::by(&window, true), Gets::InputAndClipboard);
    assert_eq!(Gets::by(&window, false), Gets::Input);
    let mcp_pipe = super::super::mcp_screen::MCP_PIPE;
    assert_eq!(Gets::by(&[mcp_pipe, r"\\.\pipe\x", "--linux"], true), Gets::InputAndHelper);
    assert_eq!(Gets::by(&[SNAPSHOT], true), Gets::Nothing);
}
