use super::*;
use guesthouse_basics::capped_line::read_capped_line;
use std::io::{BufReader, Write};
use std::process::{Command, Stdio};

const TOKEN: &str = "0123456789abcdef0123456789abcdef";
const ID: &str = "00112233aabbccdd";

fn ask(id: &str, token: &str, script: &str) -> String {
    format!("ask {id} {token} {}", base64_encode(script.as_bytes()))
}

#[test]
fn options_are_the_guests_own_unless_given() {
    let options = Options::parse(&[]).unwrap();
    assert_eq!(options.port, 8765);
    assert_eq!(options.host_address, "10.0.2.2");
    assert!(!options.restart_on_change && !options.any_machine);
    let words: Vec<String> =
        ["--port", "9000", "--token-file", "t.txt", "--any-machine", "--restart-on-change"]
            .map(String::from)
            .into();
    let options = Options::parse(&words).unwrap();
    assert_eq!((options.port, options.token_file.as_str()), (9000, "t.txt"));
    assert!(options.restart_on_change && options.any_machine);
    assert!(Options::parse(&["--port".into()]).is_err());
    assert!(Options::parse(&["--nope".into()]).is_err());
}

#[test]
fn a_token_file_is_read_as_powershell_read_it() {
    assert_eq!(token_of(b"\xEF\xBB\xBF abc \r\n"), "abc");
    assert_eq!(token_of(b""), "");
}

/// A change of token is a script the running agent runs, which writes the file: the next request has to
/// carry the new one, and a file that can't be read or is empty takes nothing away.
#[test]
fn a_new_token_in_the_file_is_the_running_agents() {
    let next = "fedcba9876543210fedcba9876543210";
    let line = |token: &str| format!("{token} {}", base64_encode("'up'".as_bytes()));
    let now = token_now(Some(format!("{next}\r\n").as_bytes()), TOKEN);
    assert_eq!(network_script(&line(next), &now).as_deref(), Some("'up'"));
    assert_eq!(network_script(&line(TOKEN), &now), None, "the old one is refused");
    for nothing in [None, Some(&b""[..]), Some(b"\r\n"), Some(b"\xEF\xBB\xBF")] {
        assert_eq!(token_now(nothing, TOKEN), TOKEN);
    }
}

#[test]
fn the_network_runs_only_what_carries_the_token() {
    let line = format!("{TOKEN} {}", base64_encode("'up'".as_bytes()));
    assert_eq!(network_script(&line, TOKEN).as_deref(), Some("'up'"));
    assert_eq!(network_script(&line, "other"), None);
    assert_eq!(network_script(&line, ""), None, "an agent with no token runs nothing");
    assert_eq!(network_script(TOKEN, TOKEN), None, "no script");
    assert_eq!(network_script(&format!("{TOKEN} !!"), TOKEN), None, "not Base64");
}

#[test]
fn the_port_says_hello_back_and_runs_an_ask_once() {
    let mut state = PortState::default();
    assert_eq!(
        read_port_line(Some(&format!("hello {ID}")), &mut state, TOKEN),
        Some(PortLine::Say(format!("hello {ID}")))
    );
    let request = ask(ID, TOKEN, "'up'");
    assert_eq!(
        read_port_line(Some(&request), &mut state, TOKEN),
        Some(PortLine::Run { id: ID.into(), script: "'up'".into() })
    );
    assert_eq!(read_port_line(Some(&request), &mut state, TOKEN), None, "only once");
}

#[test]
fn the_port_runs_no_ask_from_before_its_hello() {
    let mut state = PortState::default();
    assert_eq!(read_port_line(Some(&ask(ID, TOKEN, "'up'")), &mut state, TOKEN), None);
    read_port_line(Some(&format!("hello {ID}")), &mut state, TOKEN);
    assert_eq!(
        read_port_line(Some(&ask("ffffffffffffffff", TOKEN, "'up'")), &mut state, TOKEN),
        None,
        "another ID"
    );
    read_port_line(Some(&format!("hello {ID}")), &mut state, TOKEN);
    assert_eq!(read_port_line(None, &mut state, TOKEN), None);
    assert_eq!(state.hello, None, "the host's end went");
    assert_eq!(read_port_line(Some(&ask(ID, TOKEN, "'up'")), &mut state, TOKEN), None);
}

#[test]
fn the_port_refuses_a_wrong_token_and_takes_no_odd_line() {
    let mut state = PortState::default();
    read_port_line(Some(&format!("hello {ID}")), &mut state, TOKEN);
    assert_eq!(
        read_port_line(Some(&ask(ID, "wrong", "'up'")), &mut state, TOKEN),
        Some(PortLine::Say(format!("refused {ID}")))
    );
    for odd in [
        "hello",
        "hello 0011",
        "hello 00112233AABBCCDD",
        "Hello 00112233aabbccdd",
        "hello 00112233aabbccdd x",
    ] {
        assert_eq!(read_port_line(Some(odd), &mut state, TOKEN), None, "{odd}");
    }
    assert_eq!(
        read_port_line(Some(&format!("hello {ID}\r")), &mut state, TOKEN),
        Some(PortLine::Say(format!("hello {ID}"))),
        "a line end from Windows"
    );
}

#[test]
fn an_answer_is_held_to_what_the_host_takes() {
    assert_eq!(port_answer(ID, "up"), format!("answer {ID} dXA="));
    let long = "a".repeat(PORT_MOST_ANSWER + 10);
    let answer = port_answer(ID, &long);
    let sent = base64_decode(answer.rsplit(' ').next().unwrap()).unwrap();
    assert_eq!(sent.len(), PORT_MOST_ANSWER);
}

#[test]
fn lines_come_whole_across_reads_and_long_ones_go() {
    let mut lines = LineSplitter::new(8);
    assert!(lines.push(b"hel").is_empty());
    assert_eq!(lines.push(b"lo\r\nab\n"), ["hello", "ab"]);
    assert!(lines.push(b"0123456789").is_empty());
    assert_eq!(lines.push(b"abc\nok\n"), ["ok"], "the long line is dropped to its end");
    lines.push(b"half");
    lines.reset();
    assert_eq!(lines.push(b"new\n"), ["new"]);
}

#[test]
fn the_controller_is_known_in_both_forms() {
    assert!(is_serial_controller(r"PCI\VEN_1AF4&DEV_1003&SUBSYS_00031AF4&REV_00\3&1"));
    assert!(is_serial_controller(r"pci\ven_1af4&dev_1043&subsys_11001af4&rev_01\3&2"));
    assert!(!is_serial_controller(r"PCI\VEN_1AF4&DEV_1000&SUBSYS_00011AF4"));
}

#[test]
fn a_worker_answer_needs_its_mark() {
    assert_eq!(worker_answer("m1 dXA=\r\n", "m1").as_deref(), Some("up"));
    assert_eq!(worker_answer("dXA=", "m1"), None);
    assert_eq!(worker_answer("m1x dXA=", "m1"), None);
    assert!(worker_script("m1").contains("'m1 '"));
}

/// The worker, in PowerShell 7 where this machine has it: each line runs in the same process, a
/// function one script makes is gone for the next, what a script has the console say isn't taken for
/// its answer, and a failure is said.
#[test]
fn the_worker_runs_scripts_one_after_another() {
    let Ok(mut worker) = Command::new("pwsh")
        .args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded_command(&worker_script("m9"))])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
    else {
        eprintln!("no pwsh here");
        return;
    };
    let mut input = worker.stdin.take().unwrap();
    let mut output = BufReader::new(worker.stdout.take().unwrap());
    let mut run = |script: &str| {
        writeln!(input, "{}", base64_encode(script.as_bytes())).unwrap();
        input.flush().unwrap();
        loop {
            let line = read_capped_line(&mut output, 1 << 20).unwrap().expect("the worker ended");
            if let Some(answer) = worker_answer(&line, "m9") {
                return answer;
            }
        }
    };
    let first = run("$PID");
    assert_eq!(run("$PID"), first, "one process");
    assert_eq!(run("Write-Host 'noise'; 'said'").trim(), "said");
    assert_eq!(run("function Made { 1 }; 'made'").trim(), "made");
    assert!(run("Made").contains("Made"), "a function made by one script is not there for the next");
    assert!(run("throw 'broke'").contains("broke"));
    assert_eq!(run("'é ✓'").trim(), "é ✓");
    drop(input);
    worker.wait().unwrap();
}
