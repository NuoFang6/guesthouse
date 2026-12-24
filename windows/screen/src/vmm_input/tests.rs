use super::*;
use crate::link::tests::{LIMIT, Served, answer_all};
use guesthouse_frames_core::input::{AXIS_HORIZONTAL, key_from_scan_code};
use guesthouse_hcs::serial::Server;
use std::collections::HashSet;
use std::fs::File;
use std::sync::mpsc::{Receiver, channel};
use std::time::Instant;

fn started() -> (VmmInput, File) {
    let served = Served::new();
    let port = SerialPort::open(&served.name, &[Server::Process(std::process::id())]).unwrap();
    (VmmInput::start(port).unwrap(), served.client())
}

fn wait_until(is_so: impl Fn() -> bool) {
    let started = Instant::now();
    while !is_so() {
        assert!(started.elapsed() < LIMIT, "it never happened");
        thread::sleep(Duration::from_millis(1));
    }
}

fn next(commands: &Receiver<Value>) -> Vec<Value> {
    commands.recv_timeout(LIMIT).unwrap()["arguments"]["events"].as_array().unwrap().clone()
}

const A: u32 = 30;

fn key(down: bool) -> Input {
    Input::Key { code: A, down }
}

#[test]
fn nothing_typed_before_the_vmm_answers_is_sent_later() {
    let (input, pipe) = started();
    input.send(key(true), None);
    input.send(key(false), None);
    let (sender, commands) = channel();
    let serving = thread::spawn(move || answer_all(pipe, &sender));
    wait_until(|| input.shared.queue().open);
    input.send(Input::Key { code: 48, down: true }, None);
    assert_eq!(commands.recv_timeout(LIMIT).unwrap()["execute"], "qmp_capabilities");
    assert_eq!(next(&commands), words(Input::Key { code: 48, down: true }));
    drop(input);
    serving.join().unwrap();
}

#[test]
fn what_waits_is_the_last_place_of_the_pointer_and_every_release() {
    let (input, _pipe) = started();
    // The VMM says nothing, but this one takes what comes all the same.
    input.shared.queue().open = true;
    for x in 0..100 {
        input.send(Input::MoveTo { x: f64::from(x), y: 0.0 }, Some((100, 100)));
    }
    let last = Input::MoveTo { x: on_tablet(99.0, 100), y: on_tablet(0.0, 100) };
    assert_eq!(input.shared.queue().events, [last]);
    for _ in 0..2 * MOST_WAITING {
        input.send(key(true), None);
    }
    input.send(key(false), None);
    let queue = input.shared.queue();
    assert_eq!((queue.events.len(), queue.events.back()), (MOST_WAITING + 1, Some(&key(false))));
}

#[test]
fn the_pointer_reaches_every_corner_and_needs_a_picture() {
    assert_eq!([0.0, 959.5, 1919.0, 5000.0].map(|x| on_tablet(x, 1920)), [9.0, 16384.0, 32758.0, 32767.0]);
    assert_eq!(on_tablet(-50.0, 1920), 0.0);
    let (input, _pipe) = started();
    input.shared.queue().open = true;
    input.send(Input::MoveTo { x: 1.0, y: 1.0 }, None);
    assert!(input.shared.queue().events.is_empty());
}

#[test]
fn a_wheel_turns_once_for_each_step_the_way_it_was_turned() {
    let names = |axis, steps| -> Vec<(String, bool)> {
        let data = |event: Value| event["data"].clone();
        words(Input::Scroll { axis, steps })
            .into_iter()
            .map(data)
            .map(|data| (data["button"].as_str().unwrap().to_owned(), data["down"].as_bool().unwrap()))
            .collect()
    };
    let step = |name: &str| [(name.to_owned(), true), (name.to_owned(), false)];
    assert_eq!(names(AXIS_VERTICAL, 2), [step("wheel-down"), step("wheel-down")].concat());
    assert_eq!(names(AXIS_VERTICAL, -1), step("wheel-up"));
    assert_eq!(names(AXIS_HORIZONTAL, 1), step("wheel-right"));
    assert_eq!(names(AXIS_HORIZONTAL, -1), step("wheel-left"));
    assert_eq!(names(AXIS_VERTICAL, 0), []);
    assert_eq!(names(AXIS_VERTICAL, i32::MIN).len(), 2 * MOST_STEPS as usize);
}

/// The VMM's table is in `shared/vmm/src/control/qmp_words.rs`.
#[test]
fn every_key_a_window_has_gets_a_number_of_its_own_that_the_vmm_knows_it_by() {
    let keys: HashSet<u32> = [false, true]
        .into_iter()
        .flat_map(|extended| (0..256).filter_map(move |scan| key_from_scan_code(scan, extended)))
        .collect();
    assert!(keys.len() > 100, "{}", keys.len());
    let numbers: HashSet<u32> = keys.iter().filter_map(|key| number(*key)).collect();
    assert_eq!(numbers.len(), keys.len());
    // A, Num Lock, right Ctrl, Up, Pause, the left Windows key, and the yen sign's.
    let some = [(A, A), (69, 69), (97, 0x9d), (103, 0xc8), (119, 0xc6), (125, 0xdb), (124, 124)];
    for (key, known_by) in some {
        assert_eq!(number(key), Some(known_by), "key {key}");
    }
    // F13, which would be Print Screen there.
    assert_eq!(number(183), None);
}

#[test]
fn a_pause_holds_back_what_comes_after_it_and_nothing_else() {
    const LENGTH: Duration = Duration::from_millis(300);
    let (input, pipe) = started();
    let (sender, commands) = channel();
    let serving = thread::spawn(move || answer_all(pipe, &sender));
    wait_until(|| input.shared.queue().open);
    assert_eq!(commands.recv_timeout(LIMIT).unwrap()["execute"], "qmp_capabilities");
    let started = Instant::now();
    let ctrl = Input::Key { code: 29, down: true };
    input.send(ctrl, None);
    input.pause(LENGTH, None);
    input.send(key(true), None);
    input.send(key(false), None);
    assert_eq!(next(&commands), words(ctrl));
    // The key and its release may come in one command or two.
    let mut later = next(&commands);
    assert!(started.elapsed() >= LENGTH, "it didn't wait");
    if later.len() == 1 {
        later.extend(next(&commands));
    }
    assert_eq!(later, [words(key(true)), words(key(false))].concat());

    // Two that are asked for while the VMM is busy with neither are both kept.
    let started = Instant::now();
    for _ in 0..2 {
        input.send(ctrl, None);
        input.pause(LENGTH, None);
    }
    input.send(key(true), None);
    let mut told = Vec::new();
    while told.len() < 3 {
        told.extend(next(&commands));
        assert!(told.len() < 2 || started.elapsed() >= LENGTH, "the first one is lost");
    }
    assert!(started.elapsed() >= 2 * LENGTH, "one of them is lost");
    assert_eq!(told, [words(ctrl), words(ctrl), words(key(true))].concat());

    // A viewer that closes doesn't wait for it.
    let started = Instant::now();
    input.pause(LIMIT, None);
    drop(input);
    assert!(started.elapsed() < LIMIT / 2, "it waited");
    serving.join().unwrap();
}

#[test]
fn a_key_that_waits_for_an_answer_goes_once_it_is_here_and_the_later_ones_behind_it() {
    const REST: Duration = Duration::from_millis(100);
    let (input, pipe) = started();
    let (sender, commands) = channel();
    let serving = thread::spawn(move || answer_all(pipe, &sender));
    wait_until(|| input.shared.queue().open);
    assert_eq!(commands.recv_timeout(LIMIT).unwrap()["execute"], "qmp_capabilities");
    let other = Input::Key { code: 48, down: true };
    let started = Instant::now();
    input.pause(LIMIT, Some(2));
    input.send(key(true), None);
    input.send(other, None);
    wait_until(|| input.shared.queue().waits.is_some());
    // An earlier text's isn't the one.
    input.answered(1, started);
    assert!(commands.recv_timeout(REST).is_err(), "it didn't wait");
    let answered = Instant::now();
    input.answered(2, answered + REST);
    let mut told = next(&commands);
    assert!(answered.elapsed() >= REST, "it had no rest");
    if told.len() == 1 {
        told.extend(next(&commands));
    }
    assert_eq!(told, [words(key(true)), words(other)].concat());

    // The answer to a later text, while the key isn't even next.
    input.pause(REST, None);
    input.send(other, None);
    input.pause(LIMIT, Some(3));
    input.send(key(true), None);
    input.answered(4, started);
    assert_eq!([next(&commands), next(&commands)].concat(), [words(other), words(key(true))].concat());
    assert!(started.elapsed() < LIMIT, "it waited for nothing");
    drop(input);
    serving.join().unwrap();
}
