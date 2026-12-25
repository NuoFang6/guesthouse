// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The same with the VMM's window behind it, which puts zeros where a processor can't go on.

use super::*;

/// A piece has an eighth of a second to come back.
const A_WHILE: Duration = Duration::from_millis(500);

#[test]
fn a_wide_read_goes_on_and_finds_zeros() {
    for (what, end) in [
        (What::Private, End::Killed),
        (What::Private, End::GivenBack),
        (What::ItsSection, End::Killed),
        (What::ItsSection, End::GivenBack),
        (What::Renderer, End::Killed),
    ] {
        let mut shown = Shown::new(what);
        let (handle, address) = (shown.handle(), shown.address);
        let read = read_behind(true, Reads::WideSays, handle.as_handle(), address, || {
            std::thread::sleep(Duration::from_millis(50));
            let _ = shown.end(what, end);
            std::thread::sleep(A_WHILE);
        });
        let Some((said, exit, ())) = read else { return };
        assert_eq!(exit, WhpExit::Cancelled, "{what:?} {end:?}");
        assert!(said.own > 0 && said.zeros > 0, "{what:?} {end:?}: own {}, zeros {}", said.own, said.zeros);
        assert_eq!((said.ones, said.later, said.others.len()), (0, 0, 0), "{what:?} {end:?}");
    }
}

/// Neither may set back what the other has waited already.
#[test]
fn two_threads_that_take_turns_go_on_too() {
    let mut shown = Shown::new(What::Private);
    let (handle, address) = (shown.handle(), shown.address);
    let read = read_behind(true, Reads::InTurns, handle.as_handle(), address, || {
        std::thread::sleep(Duration::from_millis(50));
        let _ = shown.end(What::Private, End::GivenBack);
        std::thread::sleep(2 * A_WHILE);
    });
    let Some((said, exit, ())) = read else { return };
    assert_eq!(exit, WhpExit::Cancelled);
    assert!(said.own > 0 && said.zeros > 0, "own {}, zeros {}", said.own, said.zeros);
    assert_eq!((said.ones, said.others.len()), (0, 0));
}

/// The guest's program loses what it had there, and nobody else does.
#[test]
fn a_wide_write_goes_on_where_it_may_only_read() {
    let process = Process::new();
    let section = section(INVALID_HANDLE_VALUE, PAGE_READWRITE, BYTES);
    let ours = View::of(&section, FILE_MAP_WRITE);
    ours.write(&pattern(OWN));
    let before = ours.read();
    let address = process.view(&section, 0, PAGE_READONLY);
    let wait = || std::thread::sleep(A_WHILE);
    let read = read_behind(true, Reads::WideWriteSays, process.0.as_handle(), address, wait);
    let Some((said, exit, ())) = read else { return };
    assert_eq!(exit, WhpExit::Cancelled);
    assert!(said.zeros > 0, "it never got on");
    assert_eq!((said.own, said.ones, said.others.len()), (0, 0, 0));
    assert_eq!((before, ours.read()), (OWN | 0x4000, OWN | 0x4000));
}

/// Shown memory is for reading and writing, not for running.
#[test]
#[ignore = "it only says what happens"]
fn a_guest_that_runs_shown_memory() {
    const HALT: u8 = 0xf4;
    let process = Process::new();
    let address = process.fill(None, &vec![HALT; BYTES]);
    for has_window in [false, true] {
        let wait = || std::thread::sleep(A_WHILE);
        let read = read_behind(has_window, Reads::Runs, process.0.as_handle(), address, wait);
        let Some((_, exit, ())) = read else { return };
        println!("window {has_window}: {exit:?}");
    }
}
