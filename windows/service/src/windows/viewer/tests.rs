//! What a viewer gets when the VMM lets go of its pipe for the input.

use std::cell::Cell;

use super::*;

/// Pipes that have all ended. The first `taken` times that one is opened there is no place, and the viewer closes
/// after `turns`. Gives how often one was opened, and the pipes that the viewer was told of.
fn gone_on(turns: u32, taken: u32, tell: impl Fn(u64) -> Result<(), String>) -> (u32, Vec<u64>) {
    let (turn, opened) = (Cell::new(0), Cell::new(0));
    let mut told = Vec::new();
    go_on_with_others(
        "win",
        (),
        || turn.replace(turn.get() + 1) == turns,
        |()| true,
        || {
            opened.set(opened.get() + 1);
            if opened.get() <= taken { Err("no place".into()) } else { Ok(((), u64::from(opened.get()))) }
        },
        |given| {
            told.push(given);
            tell(given)
        },
    );
    (opened.get(), told)
}

#[test]
fn a_viewer_gets_another_pipe_each_time_and_waits_for_a_place() {
    assert_eq!(gone_on(3, 0, |_| Ok(())), (3, vec![1, 2, 3]));
    assert_eq!(gone_on(5, 3, |_| Ok(())), (5, vec![4, 5]));
}

#[test]
fn a_viewer_that_cannot_be_told_of_a_pipe_gets_no_more_of_them() {
    assert_eq!(gone_on(10, 0, |_| Err("closed".into())), (1, vec![1]));
    assert_eq!(gone_on(10, 2, |_| Err("closed".into())), (3, vec![3]));
}

#[test]
fn only_a_window_of_a_linux_guest_gets_the_clipboard() {
    let window = ["--card", "a card"];
    assert_eq!(Gets::by(&window, true), Gets::InputAndClipboard);
    assert_eq!(Gets::by(&window, false), Gets::Input);
    let mcp_pipe = super::super::mcp_screen::MCP_PIPE;
    assert_eq!(Gets::by(&[mcp_pipe, r"\\.\pipe\x", "--linux"], true), Gets::Input);
    assert_eq!(Gets::by(&[SNAPSHOT], true), Gets::Nothing);
}
