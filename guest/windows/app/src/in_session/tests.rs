use super::*;
use crate::broker::{Request, parse_request};
use crate::viewer::builtin;
use std::collections::VecDeque;

const KEY: &str = "00112233445566778899aabbccddeeff";

/// A guest whose service gives these answers in turn, each after some time, and nothing past them.
#[derive(Default)]
struct Told {
    answers: VecDeque<(Option<String>, u64)>,
    asked: Vec<(String, Duration)>,
    keys: Vec<String>,
    /// The process a start makes, and when it listens; no time is never.
    listens_at: Option<Duration>,
    ends_at: Option<Duration>,
    clock: Duration,
    no_key: bool,
    no_folder: bool,
}

impl Told {
    fn new(answers: &[(&str, u64)]) -> Self {
        let answers = answers.iter().map(|(answer, ms)| (Some((*answer).to_owned()), *ms)).collect();
        Self { answers, ..Self::default() }
    }

    /// The lines asked, as the service reads them.
    fn requests(&self) -> Vec<Request> {
        self.asked.iter().map(|(line, _)| parse_request(line).unwrap_or_else(|| panic!("{line}"))).collect()
    }
}

impl Guest for Told {
    fn ask(&mut self, line: &str, wait: Duration) -> Option<String> {
        self.asked.push((line.to_owned(), wait));
        let (answer, ms) = self.answers.pop_front().unwrap_or_default();
        let took = Duration::from_millis(ms);
        self.clock += took.min(wait);
        answer.filter(|_| took <= wait)
    }
    fn new_key(&mut self) -> Option<String> {
        (!self.no_key).then(|| KEY.to_owned())
    }
    fn keep_key(&mut self, name: &str, key: &str) -> Result<(), String> {
        if self.no_folder {
            return Err("access is denied".to_owned());
        }
        self.keys.push(format!("kept {name} {key}"));
        Ok(())
    }
    fn forget_key(&mut self, name: &str) {
        self.keys.push(format!("forgot {name}"));
    }
    fn script(&self, name: &str) -> String {
        format!(r"C:\Program Files\Guesthouse\{name}.ps1")
    }
    fn listens(&mut self, process: u32, port: u16) -> bool {
        (process, port) == (4242, 8766) && self.listens_at.is_some_and(|at| self.clock >= at)
    }
    fn runs(&mut self, process: u32) -> bool {
        process == 4242 && self.ends_at.is_none_or(|at| self.clock < at)
    }
    fn spent(&self) -> Duration {
        self.clock
    }
    fn pause(&mut self, time: Duration) {
        self.clock += time;
    }
}

fn ok(code: i32, output: &str) -> String {
    let output = if output.is_empty() { "-".to_owned() } else { encode(output) };
    format!("ok 1 {} {code} {output}", encode(r"WIN\Zoë"))
}

const START: [&str; 4] = ["start", "clipboard", "8766", "25000"];

#[test]
fn a_script_is_asked_for_as_the_service_takes_it() {
    let mut guest = Told::new(&[(&ok(3, "one\r\ntwo ✓\r\n"), 400)]);
    let file = r"C:\Program Files\Guesthouse\display.ps1";
    let said = answer(&["script", "25"], &format!("\u{feff}{file}\r\n"), &mut guest).unwrap();
    assert_eq!(said, "ran 1 3\nWIN\\Zoë\none\r\ntwo ✓\r\n");
    let request = &guest.requests()[0];
    assert_eq!((request.verb.as_str(), request.target.as_str()), ("run", "console"));
    assert_eq!((request.wait, request.within), (25_000, 90_000));
    assert_eq!(guest.asked[0].1, Duration::from_secs(92), "the service says first that time is up");
    let arguments = decode(request.command.split(' ').nth(2).unwrap()).unwrap();
    assert_eq!(arguments, format!("-NoProfile -NonInteractive -ExecutionPolicy Bypass -File \"{file}\""));
}

#[test]
fn a_command_goes_as_powershell_takes_it_whole() {
    let mut guest = Told::new(&[(&ok(0, ""), 1)]);
    let script = "net use \"Z:\" '\\\\10.0.2.4\\qemu'\n'done'";
    assert_eq!(answer(&["command", "20"], script, &mut guest).unwrap(), "ran 1 0\nWIN\\Zoë\n");
    let command = guest.requests()[0].command.clone();
    let arguments = decode(command.split(' ').nth(2).unwrap()).unwrap();
    let encoded =
        arguments.strip_prefix("-NoProfile -NonInteractive -ExecutionPolicy Bypass -EncodedCommand ");
    assert_eq!(encoded, Some(encoded_command(script).as_str()));
}

#[test]
fn what_did_not_run_says_why() {
    let why = encode("its helper didn't connect");
    let unreached = format!("unreached {why}");
    let cases = [
        (Some("none"), "nobody\nnobody is logged in", false),
        (Some("late"), "not\nits time ran out before it reached the session", false),
        (
            Some(unreached.as_str()),
            "not\nthe session's helper wasn't there: its helper didn't connect",
            false,
        ),
        (Some("unreached ??"), "not\nthe session's helper wasn't there", false),
        (Some("lost"), "not\nthe session's helper didn't answer", true),
        (Some("refused"), "not\nthe service refused it", false),
        (Some("ok 1 ?? 0 -"), "not\nthe service said something else", true),
        (Some("what"), "not\nthe service said something else", true),
        (None, "not\nthe service didn't answer", true),
    ];
    for (said, told, may_run) in cases {
        let went = Went::of(said);
        assert_eq!(went.told(), told);
        assert_eq!(matches!(went, Went::Not { may_have_run: true, .. }), may_run, "{said:?}");
    }
}

/// The session a request goes to: the console's, or else the lowest in use, or else the lowest.
#[test]
fn the_user_is_the_one_a_request_goes_to() {
    let user = |list: &str| answer(&["user"], "", &mut Told::new(&[(list, 1)])).unwrap();
    assert_eq!(user("sessions\n2\tactive\tWIN\\Bo\t-\thelper\n3\tactive\tWIN\\Al\tconsole\t-"), r"WIN\Al");
    assert_eq!(user("sessions\n1\tdisconnected\tWIN\\Al\t-\t-\n4\tactive\tWIN\\Bo\t-\thelper"), r"WIN\Bo");
    assert_eq!(user("sessions\n2\tdisconnected\tWIN\\Al\t-\t-\n3\tdisconnected\tWIN\\Bo\t-\t-"), r"WIN\Al");
    assert_eq!(user("sessions"), "");
    assert_eq!(answer(&["user"], "", &mut Told::default()).unwrap(), "");
}

#[test]
fn a_helper_that_listens_has_its_key_kept_and_told_only_where_asked() {
    for (words, told) in
        [(&START[..], "started".to_owned()), (&[&START[..], &["tell"]].concat(), format!("started {KEY}"))]
    {
        let mut guest = Told::new(&[(&ok(4242, "started"), 900)]);
        guest.listens_at = Some(Duration::from_millis(1700));
        assert_eq!(answer(words, "", &mut guest).unwrap(), told);
        assert_eq!(guest.keys, [format!("kept clipboard {KEY}")]);
        let request = &guest.requests()[0];
        assert_eq!((request.verb.as_str(), request.within), ("start", 21_000));
        let sent: Vec<&str> = request.command.split(' ').collect();
        assert_eq!(sent[1], "clipboard");
        // The session's helper runs this program for a script of that name in Guesthouse's folder.
        assert_eq!(builtin(&decode(sent[2]).unwrap()), Some("clipboard"));
        assert_eq!(decode(sent[3]).as_deref(), Some(KEY), "the helper reads the key first");
    }
}

/// Nothing that may run is left with a key nobody kept, and nothing is asked to end that never ran.
#[test]
fn a_start_that_failed_leaves_nothing_running() {
    let unreached = format!("unreached {}", encode("no helper"));
    let refused = ok(-1, "Access is denied");
    let cases = [
        ("none", "nobody is logged in", false),
        ("late", "not started: its time ran out before it reached the session", false),
        (unreached.as_str(), "not started: the session's helper wasn't there: no helper", false),
        (refused.as_str(), "not started: Access is denied", false),
        ("lost", "not started: the session's helper didn't answer", true),
    ];
    for (said, told, ended) in cases {
        let mut guest = Told::new(&[(said, 10)]);
        assert_eq!(answer(&START, "", &mut guest).unwrap(), told);
        let verbs: Vec<String> = guest.requests().into_iter().map(|request| request.verb).collect();
        assert_eq!(verbs, if ended { &["start", "stop"][..] } else { &["start"] }, "{said}");
        assert!(!guest.keys.iter().any(|did| did.starts_with("kept")), "{said}");
    }
    // One whose key can't be kept is of no use to anyone.
    let mut guest = Told::new(&[(&ok(4242, "started"), 10)]);
    guest.listens_at = Some(Duration::ZERO);
    guest.no_folder = true;
    let said = answer(&START, "", &mut guest).unwrap();
    assert_eq!(said, "not started: its key was not kept: access is denied");
    assert_eq!(guest.requests()[1].command, "stop clipboard 0");
}

#[test]
fn a_helper_that_does_not_listen_is_ended_inside_the_hosts_wait() {
    let mut guest = Told::new(&[(&ok(4242, "started"), 500)]);
    assert_eq!(answer(&START, "", &mut guest).unwrap(), "not listening");
    assert_eq!(guest.requests()[1].command, "stop clipboard 0");
    let (_, wait) = guest.asked[1];
    assert!(wait >= Duration::from_secs(3), "time was kept to end it: {wait:?}");
    assert!(guest.clock + wait <= Duration::from_secs(25), "{:?} and {wait:?}", guest.clock);

    // One that ended by itself is not waited for.
    let mut guest = Told::new(&[(&ok(4242, "started"), 500)]);
    guest.ends_at = Some(Duration::from_secs(1));
    assert_eq!(answer(&START, "", &mut guest).unwrap(), "not listening");
    assert!(guest.clock < Duration::from_secs(2), "{:?}", guest.clock);
}

#[test]
fn a_start_with_no_time_or_no_key_asks_for_nothing() {
    let mut guest = Told::default();
    let said = answer(&["start", "files", "8767", "4900", "tell"], "", &mut guest).unwrap();
    assert_eq!(said, "not started: no time left");
    guest.no_key = true;
    assert!(answer(&START, "", &mut guest).unwrap().starts_with("not started: "));
    assert!(guest.asked.is_empty());
}

/// The service's answer comes inside the time a start has, however long the service takes.
#[test]
fn a_start_with_no_answer_ends_in_time() {
    let mut guest = Told { answers: [(None, 60_000)].into(), ..Told::default() };
    assert_eq!(answer(&START, "", &mut guest).unwrap(), "not started: the service didn't answer");
    assert_eq!(guest.requests()[1].verb, "stop");
    assert!(guest.clock + guest.asked[1].1 <= Duration::from_secs(25), "{:?}", guest.clock);
}

#[test]
fn a_stop_forgets_the_key_first_and_keeps_to_its_time() {
    let mut guest = Told::new(&[("stopped 1", 300)]);
    assert_eq!(answer(&["stop", "app-windows", "2000", "9000"], "", &mut guest).unwrap(), "");
    assert_eq!(guest.keys, ["forgot app-windows"]);
    assert_eq!(guest.requests()[0].command, "stop app-windows 2000");
    assert_eq!(guest.asked[0].1, Duration::from_secs(9));
    assert_eq!(answer(&["quit"], "", &mut Told::new(&[("quit 2", 1)])).unwrap(), "quit 2");
}

#[test]
fn words_that_are_not_a_request_are_refused_unasked() {
    let cases: [(&[&str], &str); 10] = [
        (&[], ""),
        (&["run"], ""),
        (&["script", "30"], ""),
        (&["script", "30"], r#"C:\a.ps1" -Command "b"#),
        (&["script", "soon"], r"C:\a.ps1"),
        (&["command", "-1"], "'x'"),
        (&["start", "a b", "8766", "25000"], ""),
        (&["start", r"..\x", "8766", "25000"], ""),
        (&["start", "files", "70000", "25000"], ""),
        (&["stop", "files", "0"], ""),
    ];
    for (words, input) in cases {
        let mut guest = Told::default();
        assert_eq!(answer(words, input, &mut guest), None, "{words:?}");
        assert!(guest.asked.is_empty() && guest.keys.is_empty(), "{words:?}");
    }
}
