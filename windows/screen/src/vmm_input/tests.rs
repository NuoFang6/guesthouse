use super::*;
use crate::link::tests::{LIMIT, Served, answer_all};
use guesthouse_basics::capped_line::read_capped_line;
use guesthouse_frames_core::input::{AXIS_HORIZONTAL, key_from_scan_code};
use guesthouse_hcs::serial::Server;
use std::collections::HashSet;
use std::fs::File;
use std::io::{BufReader, Write};
use std::sync::mpsc::{Receiver, Sender, channel};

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

/// The next command that isn't what every client says first.
fn next_command(commands: &Receiver<Value>) -> Value {
    loop {
        let command = commands.recv_timeout(LIMIT).unwrap();
        if command != json!({"execute": "qmp_capabilities"}) && command["execute"] != "query-mice" {
            return command;
        }
    }
}

/// Answers as a VMM with both pointers. `refuses` is one where another client has the input.
fn serve(mut pipe: File, commands: &Sender<Value>, refuses: bool) {
    let mut from = BufReader::new(pipe.try_clone().unwrap());
    while let Ok(Some(line)) = read_capped_line(&mut from, 1 << 16) {
        let command: Value = serde_json::from_str(&line).unwrap();
        let answer = match command["execute"].as_str().unwrap() {
            "query-mice" => json!({"return": [
                {"name": TABLET, "index": 1, "absolute": true},
                {"name": MOUSE, "index": 2, "absolute": false},
            ]}),
            "input-send-event" if refuses => json!({"error": {"class": NOT_ITS_TURN, "desc": "no"}}),
            _ => json!({"return": {}}),
        };
        let _ = commands.send(command);
        let _ = pipe.write_all(format!("{answer}\n").as_bytes());
    }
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
    assert_eq!(commands.recv_timeout(LIMIT).unwrap()["execute"], "query-mice");
    assert_eq!(next(&commands), words_of(Input::Key { code: 48, down: true }));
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
    assert_eq!(input.shared.queue().events, [Event::Input(last)]);
    for _ in 0..2 * MOST_WAITING {
        input.send(key(true), None);
    }
    input.send(key(false), None);
    let queue = input.shared.queue();
    let last = Event::Input(key(false));
    assert_eq!((queue.events.len(), queue.events.back()), (MOST_WAITING + 1, Some(&last)));
}

#[test]
fn a_captured_pointer_moves_by_steps_that_add_up_until_it_is_let_go() {
    let (input, _pipe) = started();
    assert!(!input.capture(true), "nobody has answered yet");
    input.shared.queue().open = true;
    assert!(!input.capture(true), "there is no mouse");
    input.moved(1, 1);
    assert!(input.shared.queue().events.is_empty());
    input.shared.queue().mice = Some(Mice { tablet: 1, mouse: 2 });
    assert!(input.capture(true) && input.capture(true));
    for _ in 0..1000 {
        input.moved(3, -2);
        input.send(Input::MoveTo { x: 1.0, y: 1.0 }, Some((100, 100)));
    }
    let click = Input::Button { code: BUTTON_LEFT, down: true };
    input.send(click, None);
    input.moved(1, 0);
    assert!(input.capture(false));
    input.moved(5, 5);
    let sent = [
        Event::Mouse(true),
        Event::Moved(3000, -2000),
        Event::Input(click),
        Event::Moved(1, 0),
        Event::Mouse(false),
    ];
    assert_eq!(input.shared.queue().events, sent);
}

#[test]
fn a_motion_is_as_many_events_as_it_takes_and_no_more() {
    let moves = |x, y| -> Vec<(String, i64)> {
        let data = |event: Value| {
            assert_eq!(event["type"], "rel");
            (event["data"]["axis"].as_str().unwrap().to_owned(), event["data"]["value"].as_i64().unwrap())
        };
        steps(x, y).into_iter().map(data).collect()
    };
    assert_eq!(moves(0, 0), []);
    assert_eq!(moves(-7, 0), [("x".to_owned(), -7)]);
    assert_eq!(moves(2, 40_000), [("x".to_owned(), 2), ("y".to_owned(), 32767), ("y".to_owned(), 7233)]);
    assert_eq!(moves(i32::MIN, i32::MAX).len(), 2 * MOST_MOVES as usize);
}

#[test]
fn the_vmm_hears_of_the_window_and_the_mouse_in_the_order_that_they_came() {
    let (input, pipe) = started();
    input.typed_in(true);
    let (sender, commands) = channel();
    let serving = thread::spawn(move || serve(pipe, &sender, false));
    wait_until(|| input.shared.queue().open);
    let turn_is = |name: &str| json!({"execute": "qmp_capabilities", "arguments": {"enable": [name]}});
    assert_eq!(next_command(&commands), turn_is("guesthouse-input-now"));
    assert!(input.capture(true));
    assert_eq!(next_command(&commands)["arguments"]["command-line"], "mouse_set 2");
    input.moved(4, 0);
    assert_eq!(next(&commands), steps(4, 0));
    assert!(input.capture(false));
    assert_eq!(next_command(&commands)["arguments"]["command-line"], "mouse_set 1");
    input.taken(LIMIT).unwrap();
    // Said once for each change.
    input.typed_in(true);
    input.typed_in(false);
    assert_eq!(next_command(&commands), turn_is("guesthouse-input-later"));
    // At once, as after a VMM that was busy: what was typed in the window is still its own.
    let both = |is_so, down| {
        let mut queue = input.shared.queue();
        queue.events.push_back(Event::Input(key(down)));
        queue.typed_in = Some(is_so);
        drop(queue);
        input.shared.came.notify_one();
    };
    both(true, true);
    assert_eq!(next_command(&commands), turn_is("guesthouse-input-now"));
    assert_eq!(next(&commands), words_of(key(true)));
    both(false, false);
    assert_eq!(next(&commands), words_of(key(false)));
    assert_eq!(next_command(&commands), turn_is("guesthouse-input-later"));
    drop(input);
    serving.join().unwrap();
}

#[test]
fn a_fast_mouse_sends_no_more_than_the_vmm_takes_and_loses_no_step() {
    let (input, pipe) = started();
    let (sender, commands) = channel();
    let serving = thread::spawn(move || serve(pipe, &sender, false));
    wait_until(|| input.shared.queue().open);
    assert!(input.capture(true));
    // Six times as many as the fastest mice say.
    let (started, apart) = (Instant::now(), Duration::from_micros(20));
    let steps = 10_000;
    for step in 0..steps {
        while started.elapsed() < apart * step {}
        input.moved(1, 0);
    }
    input.taken(LIMIT).unwrap();
    let most = started.elapsed().as_micros() / MOTIONS_APART.as_micros() + 1;
    drop(input);
    serving.join().unwrap();
    let moves: Vec<Value> =
        commands.iter().filter(|command| command["execute"] == "input-send-event").collect();
    assert!(moves.len() as u128 <= most, "{} in {most} ms", moves.len());
    let events = moves.iter().flat_map(|command| command["arguments"]["events"].as_array().unwrap());
    assert_eq!(events.map(|event| event["data"]["value"].as_i64().unwrap()).sum::<i64>(), i64::from(steps));
}

#[test]
fn a_program_is_told_that_a_window_has_the_input_and_that_the_vmm_has_gone() {
    let (input, pipe) = started();
    assert!(input.ready(Duration::from_millis(1)).is_err(), "nobody has answered yet");
    let (sender, _commands) = channel();
    let serving = thread::spawn(move || serve(pipe, &sender, true));
    input.ready(LIMIT).unwrap();
    input.taken(LIMIT).unwrap();
    input.send(key(true), None);
    assert_eq!(input.taken(LIMIT), Err(IN_USE.to_owned()));
    input.ready(LIMIT).unwrap();
    input.taken(LIMIT).unwrap();
    drop(input);
    serving.join().unwrap();

    let (input, pipe) = started();
    drop(pipe);
    assert!(input.taken(LIMIT).unwrap_err().contains("gone"));
    assert!(input.is_gone());
}

#[test]
fn a_list_of_mice_without_both_is_none() {
    let mouse = |name: &str, index: Value| json!({"name": name, "index": index});
    let both = json!([mouse(TABLET, json!(1)), mouse(MOUSE, json!(2))]);
    assert_eq!(mice_in(&both), Some(Mice { tablet: 1, mouse: 2 }));
    let mut long = vec![mouse("another", json!(3)); MOST_MICE];
    long.extend(both.as_array().unwrap().clone());
    let odd = json!([mouse(TABLET, json!("1; quit")), mouse(MOUSE, json!(-2))]);
    for list in [json!([mouse(TABLET, json!(1))]), json!(long), odd, json!({}), Value::Null] {
        assert_eq!(mice_in(&list), None, "{list}");
    }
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
        words_of(Input::Scroll { axis, steps })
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
    let names: HashSet<String> = keys.iter().filter_map(|key| Some(name_of(*key)?.to_string())).collect();
    assert_eq!(names.len(), keys.len());
    // A, Num Lock, right Ctrl, Up, Pause, the left Windows key, and the yen sign's.
    let some = [(A, A), (69, 69), (97, 0x9d), (103, 0xc8), (119, 0xc6), (125, 0xdb), (124, 124)];
    for (key, known_by) in some {
        assert_eq!(number(key), Some(known_by), "key {key}");
    }
    // F13, whose number would be Print Screen there.
    assert_eq!(number(183), None);
    assert_eq!(name_of(183), Some(json!({"type": "qcode", "data": "f13"})));
    assert_eq!(name_of(194), Some(json!({"type": "qcode", "data": "f24"})));
    assert_eq!((number(164), number(158)), (Some(0xa2), Some(0xea)), "play/pause, and back");
}

#[test]
fn a_pause_holds_back_what_comes_after_it_and_nothing_else() {
    const LENGTH: Duration = Duration::from_millis(300);
    let (input, pipe) = started();
    let (sender, commands) = channel();
    let serving = thread::spawn(move || answer_all(pipe, &sender));
    wait_until(|| input.shared.queue().open);
    assert_eq!(commands.recv_timeout(LIMIT).unwrap()["execute"], "qmp_capabilities");
    assert_eq!(commands.recv_timeout(LIMIT).unwrap()["execute"], "query-mice");
    let started = Instant::now();
    let ctrl = Input::Key { code: 29, down: true };
    input.send(ctrl, None);
    input.pause(LENGTH, None);
    input.send(key(true), None);
    input.send(key(false), None);
    assert_eq!(next(&commands), words_of(ctrl));
    // The key and its release may come in one command or two.
    let mut later = next(&commands);
    assert!(started.elapsed() >= LENGTH, "it didn't wait");
    if later.len() == 1 {
        later.extend(next(&commands));
    }
    assert_eq!(later, [words_of(key(true)), words_of(key(false))].concat());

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
    assert_eq!(told, [words_of(ctrl), words_of(ctrl), words_of(key(true))].concat());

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
    assert_eq!(commands.recv_timeout(LIMIT).unwrap()["execute"], "query-mice");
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
    assert_eq!(told, [words_of(key(true)), words_of(other)].concat());

    // The answer to a later text, while the key isn't even next.
    input.pause(REST, None);
    input.send(other, None);
    input.pause(LIMIT, Some(3));
    input.send(key(true), None);
    input.answered(4, started);
    assert_eq!([next(&commands), next(&commands)].concat(), [words_of(other), words_of(key(true))].concat());
    assert!(started.elapsed() < LIMIT, "it waited for nothing");
    drop(input);
    serving.join().unwrap();
}

/// Another window may have the input meanwhile, but not before the key that waits is sent.
#[test]
fn whose_turn_it_is_waits_only_for_a_key_that_waits() {
    let (input, pipe) = started();
    let (sender, commands) = channel();
    let serving = thread::spawn(move || answer_all(pipe, &sender));
    wait_until(|| input.shared.queue().open);
    let started = Instant::now();
    input.pause(LIMIT, Some(1));
    input.typed_in(true);
    assert_eq!(next_command(&commands), turn(true));
    input.send(key(true), None);
    input.typed_in(false);
    assert!(commands.recv_timeout(Duration::from_millis(100)).is_err(), "it left before the key");
    input.answered(1, Instant::now());
    assert_eq!(next(&commands), words_of(key(true)));
    assert_eq!(next_command(&commands), turn(false));
    assert!(started.elapsed() < LIMIT, "it waited for nothing");
    drop(input);
    serving.join().unwrap();
}
