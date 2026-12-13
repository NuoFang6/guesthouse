use super::*;
use crate::agent::stand_in::ScriptedAgent;
use crate::testing::{Scratch, scratch_context};
use guesthouse_remote_view_core::encoder_for;
use guesthouse_remote_view_core::pairing::Pairing;
use guesthouse_remote_view_core::session::fresh_pairing;
use guesthouse_remote_view_core::status::Status;
use std::cell::RefCell;
use std::sync::Arc;

/// A pairing for a run of the app, as [`AgentGuest`] gives the driver one: from the held file.
fn fresh(context: &Context, machine: &Machine) -> Pairing {
    fresh_pairing(Policy::linux(), read_held(context, machine))
}

fn machine(context: &Context, id: &str, kind: Kind) -> Machine {
    let machine = Machine { kind, ..Machine::new(id, id, "/d", "/v") };
    fs::create_dir_all(machine.folder(context)).unwrap();
    machine.save(context).unwrap();
    machine
}

fn status(json: &str) -> Status {
    match parse_reply(json) {
        Reply::Status(status) => *status,
        other => panic!("{other:?}"),
    }
}

#[test]
fn what_the_guest_says_goes_into_the_log_cut_and_on_one_line() {
    let scratch = Scratch::new();
    let context = scratch_context(&scratch);
    let machine = machine(&context, "words", Kind::Windows);
    let guest = AgentGuest { context: &context, machine: &machine, slot: crate::slots::number(0) };
    let said = format!("refused\n[2025] fake line\x1b]0;x\x07{}", "z".repeat(4 << 20));
    guest.log(&said);
    let log = crate::log::read_log(&context);
    assert!(log.len() < 2 * GUEST_WORDS_LOGGED, "{}", log.len());
    assert_eq!(log.trim_end().lines().count(), 1, "{log}");
    assert!(!log.contains('\x1b'));
}

#[test]
fn the_pin_is_a_release_whose_no_pair_still_lets_pairing_open() {
    let pin = pin();
    let numbers: Vec<u32> = pin.version.split('.').map(|part| part.parse().unwrap()).collect();
    assert!(numbers.as_slice() >= [0, 1, 6].as_slice(), "remoteman {} refuses `pair on`", pin.version);
    assert!(pin.file.contains(&pin.version) && pin.url.ends_with(&pin.file));
    assert!(pin.url.starts_with("https://"));
    assert!(
        pin.sha256.len() == 64 && pin.sha256.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    );
}

#[test]
fn the_pin_is_at_least_0_1_9_which_takes_set_updates_off() {
    let pin = pin();
    let numbers: Vec<u32> = pin.version.split('.').map(|part| part.parse().unwrap()).collect();
    assert!(
        numbers.as_slice() >= [0, 1, 9].as_slice(),
        "remoteman {} doesn't take `set updates off`",
        pin.version
    );
    assert_eq!(pin.version, "0.1.26");
    assert_eq!(pin.url, "https://files.ruxn.com/p/remoteman/remoteman-host-setup-0.1.26.exe");
    assert_eq!(pin.sha256, "b22f6783a2052c35150a0f0ae31d0d26dafa11e09d96fe334c70c8b7fc66c786");
}

/// Every field of the installer this host fetches and checks, whole, so where the pin is kept can
/// change without the installer's name, address or SHA-256 changing by a byte.
#[test]
fn the_pin_is_the_installer_it_always_was() {
    let pin = Pin {
        version: "0.1.26".into(),
        url: "https://files.ruxn.com/p/remoteman/remoteman-host-setup-0.1.26.exe".into(),
        file: "remoteman-host-setup-0.1.26.exe".into(),
        sha256: "b22f6783a2052c35150a0f0ae31d0d26dafa11e09d96fe334c70c8b7fc66c786".into(),
    };
    assert_eq!(super::pin(), pin);
}

/// What a guest is asked, and answers from a table: the first answer whose key the script holds.
fn guest<'a>(
    answers: &'a [(&'a str, &'a str)],
    asked: &'a RefCell<Vec<String>>,
) -> impl Fn(&str, u64) -> String + 'a {
    move |script: &str, _| {
        asked.borrow_mut().push(script.to_string());
        answers
            .iter()
            .find(|(key, _)| script.contains(key))
            .map(|(_, said)| (*said).to_string())
            .unwrap_or_default()
    }
}

/// A machine installed at 0.1.8 has a different version noted, so it is installed again and told
/// `set updates off` after. One installed at the pin whose host still looks for updates gets only
/// `set updates off`, and no installer runs, so the picture doesn't blip.
#[test]
fn the_right_host_with_updates_on_gets_only_the_ctl_call() {
    let scratch = Scratch::new();
    let context = scratch_context(&scratch);
    let windows = machine(&context, "win", Kind::Windows);
    let asked = RefCell::new(Vec::new());
    let answers = [("updates.json", install::UPDATES_ON), ("'set' 'updates' 'off'", "ok\r\n")];
    assert_eq!(
        ensure_installed(&context, &windows, &[install::FROM.to_owned()], &guest(&answers, &asked)).unwrap(),
        None
    );
    let asked = asked.into_inner();
    assert_eq!(asked.len(), 2, "{asked:?}");
    assert!(asked[1].ends_with("ctl --port 7791 'set' 'updates' 'off'\n"), "{}", asked[1]);
    assert!(asked.iter().all(|script| !script.contains("remoteman-host-setup.exe")), "no installer runs");
}

#[test]
fn the_guest_lets_in_passts_gateway_on_passt_and_qemus_address_and_this_pcs_otherwise() {
    let scratch = Scratch::new();
    let context = scratch_context(&scratch);
    let slot = crate::slots::number(2);
    let run_folder = context.run_folder(Some(slot));
    fs::create_dir_all(&run_folder).unwrap();
    let on_qemu = guest_sees(&context, slot);
    assert_eq!(on_qemu[0], install::FROM);
    let lan = guesthouse_relay::lan_address().map(|address| address.to_string());
    assert_eq!(on_qemu.get(1), lan.as_ref(), "the address the remote view sends from there");
    crate::vm_args::note_passt_remote_view_port(&run_folder, Some(40128)).unwrap();
    assert_eq!(guest_sees(&context, slot), [install::PASST_FROM]);
}

#[test]
fn a_current_host_with_updates_off_is_asked_nothing_more() {
    let scratch = Scratch::new();
    let context = scratch_context(&scratch);
    let windows = machine(&context, "win", Kind::Windows);
    let asked = RefCell::new(Vec::new());
    let answers = [("updates.json", install::CURRENT)];
    assert_eq!(
        ensure_installed(&context, &windows, &[install::FROM.to_owned()], &guest(&answers, &asked)).unwrap(),
        None
    );
    assert_eq!(asked.into_inner().len(), 1);
}

/// An older host, or one that won't, is logged and asked again at the next start; the remote
/// view goes on.
#[test]
fn updates_that_wont_go_off_are_logged_and_nothing_fails() {
    let scratch = Scratch::new();
    let context = scratch_context(&scratch);
    let windows = machine(&context, "win", Kind::Windows);
    let asked = RefCell::new(Vec::new());
    let answers =
        [("'set' 'updates' 'off'", "this host was started with --updates check, which decides this")];
    assert!(!updates_off(&context, &windows, &guest(&answers, &asked), Duration::ZERO));
    assert_eq!(asked.borrow().len(), UPDATES_OFF_TRIES as usize);
    let log = fs::read_to_string(context.paths.log_file()).unwrap_or_default();
    assert!(log.contains("could not be switched off: this host was started with --updates check"), "{log}");
}

#[test]
fn the_switch_is_off_with_no_file_and_keeps_its_port_once_given() {
    let scratch = Scratch::new();
    let context = scratch_context(&scratch);
    let first = machine(&context, "one", Kind::Windows);
    let second = machine(&context, "two", Kind::Windows);
    assert!(!allowed(&context, &first));
    assert!(!first.folder(&context).join(SWITCH_FILE).exists());
    let on = set_allowed(&context, &first, true).unwrap();
    let port = on.remote_port.unwrap();
    assert!((7792..=7899).contains(&port));
    assert!(allowed(&context, &first));
    let other = set_allowed(&context, &second, true).unwrap().remote_port.unwrap();
    assert_ne!(other, port, "each machine gets a port of its own");
    set_allowed(&context, &first, false).unwrap();
    assert!(!allowed(&context, &first));
    assert_eq!(set_allowed(&context, &first, true).unwrap().remote_port, Some(port), "the port stays");
}

#[test]
fn only_a_windows_machine_has_it() {
    let scratch = Scratch::new();
    let context = scratch_context(&scratch);
    let linux = machine(&context, "lin", Kind::Linux);
    assert!(set_allowed(&context, &linux, true).is_err());
    assert!(!allowed(&context, &linux));
}

#[test]
fn the_encoder_is_the_cards_makers() {
    let windows = Machine { kind: Kind::Windows, ..Machine::new("w", "w", "/d", "/v") };
    // A machine with no card named is NVIDIA's (the default maker) or none: either way one of the two.
    assert!(["auto", "d3d12"].contains(&encoder(&windows)));
    assert_eq!(encoder_for(r"PCI\VEN_10DE"), "auto");
    assert_eq!(encoder_for(r"PCI\VEN_1002"), "d3d12");
    assert_eq!(encoder_for(r"PCI\VEN_8086"), "d3d12");
}

/// The shared driver keeps `held` in the file beside the switch, and its lines go in this host's
/// log with the same words as before it was shared.
#[test]
fn the_driver_keeps_held_in_the_file_and_logs_as_this_host_does() {
    let scratch = Scratch::new();
    let context = scratch_context(&scratch);
    let windows = machine(&context, "win", Kind::Windows);
    let guest = AgentGuest { context: &context, machine: &windows, slot: crate::slots::number(0) };
    let both = HostWide { clipboard: true, files: true };
    guest.keep_held(Some(both));
    assert!(held_file(&context, &windows).is_file());
    assert_eq!(guest.held(), Some(both));
    guest.keep_held(None);
    assert!(!held_file(&context, &windows).exists());
    assert_eq!(guest.held(), None);
    guest.log("ctl pair on: no");
    let log = fs::read_to_string(context.paths.log_file()).unwrap_or_default();
    assert!(log.contains("remote view: ctl pair on: no"), "{log}");
}

/// The app died with pairing open and the host-wide clipboard and files held off. At the next
/// launch the pairing that was found open is closed, and both are given back.
#[test]
fn after_an_app_death_with_pairing_open_the_next_launch_closes_it_and_gives_back_what_was_held() {
    let scratch = Scratch::new();
    let context = scratch_context(&scratch);
    let windows = machine(&context, "win", Kind::Windows);
    let idle = status(r#"{"pairing":false,"clipboard":true,"files":true,"devices":[]}"#);

    // The first run: it reads, opens pairing (holding clipboard and files), writes down `held`,
    // and dies there.
    let first = fresh(&context, &windows).step(1, Event::Reading(&idle)).pairing;
    let opened = first.step(2, Event::Open { seconds: 120 });
    assert!(opened.commands.contains(&ctl::host_allow("clipboard", false).unwrap()));
    write_held(&context, &windows, opened.pairing.held());
    assert!(held_file(&context, &windows).is_file());

    // The next launch: what the host says now is pairing still open, clipboard and files off.
    let left_open = status(r#"{"pairing":true,"clipboard":false,"files":false,"devices":[]}"#);
    let next = fresh(&context, &windows).step(10_000, Event::Reading(&left_open));
    assert!(next.commands.contains(&ctl::pair_close()), "{:?}", next.commands);
    assert!(next.commands.contains(&ctl::host_allow("clipboard", true).unwrap()));
    assert!(next.commands.contains(&ctl::host_allow("files", true).unwrap()));
    assert_eq!(next.pairing.held(), None);
    write_held(&context, &windows, next.pairing.held());
    assert!(!held_file(&context, &windows).exists());
}

#[test]
fn a_ctl_script_runs_the_command_and_then_prints_its_end_line() {
    let script = ctl_script(&ctl::status());
    assert!(script.starts_with("try { & "), "{script}");
    assert!(script.contains("ctl --port 7791 'status' } catch { \"ERROR: $_\" }\n"), "{script}");
    assert!(script.ends_with("\n'guesthouse-ctl-end'\n"), "{script}");
}

/// The agent's answer as it comes: Windows ends lines with CRLF. Whatever the script printed
/// before its end line is the answer, even nothing. No end line is no answer.
#[test]
fn only_an_answer_with_its_end_line_is_one() {
    let answered = [
        ("ok\r\nguesthouse-ctl-end\r\n", "ok\r\n"),
        ("{\"pairing\":false}\r\nguesthouse-ctl-end\r\n", "{\"pairing\":false}\r\n"),
        ("guesthouse-ctl-end\r\n", ""),
        ("\r\nguesthouse-ctl-end\r\n", "\r\n"),
        (
            "ERROR: The term 'remoteman-host.exe' is not recognized\r\nguesthouse-ctl-end\r\n",
            "ERROR: The term 'remoteman-host.exe' is not recognized\r\n",
        ),
    ];
    for (said, answer) in answered {
        assert_eq!(ctl_answer(said), Ok(answer.to_string()), "{said:?}");
    }
    let none = Unanswered("no answer came from the guest's agent".into());
    let part = Unanswered("only part of the answer came".into());
    let unanswered = [
        ("", &none),
        ("\r\n", &none),
        ("{\"pairing\":fal", &part),
        ("ok\r\n", &part),
        ("not the guesthouse-ctl-end\r\n", &part),
    ];
    for (said, why) in unanswered {
        assert_eq!(ctl_answer(said).as_ref(), Err(why), "{said:?}");
    }
}

fn agent_guest(scratch: &Scratch, answers: &[&str]) -> (Context, Machine, Arc<ScriptedAgent>) {
    let mut context = scratch_context(scratch);
    let agent = Arc::new(ScriptedAgent::answering(answers));
    context.agent = agent.clone();
    let windows = machine(&context, "win", Kind::Windows);
    crate::agent::make_token(&context, &windows).unwrap();
    (context, windows, agent)
}

const IDLE: &str =
    "{\"pairing\":false,\"clipboard\":true,\"files\":true,\"devices\":[]}\r\nguesthouse-ctl-end\r\n";
const DONE: &str = "ok\r\nguesthouse-ctl-end\r\n";

/// A guest that says nothing to `allow clipboard off` is a guest that did not answer: the step
/// stops before the rest, and the next one reads first. Before, it read as the host refusing with
/// no words, and pairing went on to the next command.
#[test]
fn a_silent_guest_stops_the_step_and_the_next_one_reads_first() {
    let scratch = Scratch::new();
    let (context, windows, agent) = agent_guest(&scratch, &[IDLE, ""]);
    let (sessions, policy) = (Sessions::default(), Policy::linux());
    let guest = AgentGuest { context: &context, machine: &windows, slot: crate::slots::number(0) };
    let clock = || 1_000_000;
    let driver =
        Driver { sessions: &sessions, machine: &windows.id, policy: &policy, guest: &guest, now: &clock };
    let why = driver.open_pairing(120).expect("the step says why it stopped");
    assert_eq!(
        why,
        "The guest did not answer allow clipboard off: no answer came from the guest's agent. It is read \
         again before anything more is sent."
    );
    assert_eq!(agent.requests.lock().unwrap().len(), 2, "nothing more was sent");
    assert!(sessions.with(&windows.id, |session| session.unsure));
    let log = fs::read_to_string(context.paths.log_file()).unwrap_or_default();
    assert!(log.contains(&format!("remote view: {why}")), "{log}");
}

/// A guest that answers, even with nothing, goes on as before.
#[test]
fn a_guest_that_answers_opens_pairing_as_before() {
    let scratch = Scratch::new();
    let open =
        "{\"pairing\":true,\"clipboard\":false,\"files\":false,\"devices\":[]}\r\nguesthouse-ctl-end\r\n";
    let quiet = "guesthouse-ctl-end\r\n";
    let (context, windows, agent) = agent_guest(&scratch, &[IDLE, DONE, quiet, DONE, open]);
    let (sessions, policy) = (Sessions::default(), Policy::linux());
    let guest = AgentGuest { context: &context, machine: &windows, slot: crate::slots::number(0) };
    let clock = || 1_000_000;
    let driver =
        Driver { sessions: &sessions, machine: &windows.id, policy: &policy, guest: &guest, now: &clock };
    assert_eq!(driver.open_pairing(120), None);
    let scripts: Vec<String> =
        agent.requests.lock().unwrap().iter().map(|(_, _, script)| script.clone()).collect();
    let words = ["'status'", "'allow' 'clipboard' 'off'", "'allow' 'files' 'off'", "'pair' 'on'", "'status'"];
    assert_eq!(scripts.len(), words.len(), "{scripts:?}");
    for (script, words) in scripts.iter().zip(words) {
        assert!(script.contains(&format!("ctl --port 7791 {words} }}")), "{words} in {script}");
    }
    assert!(!sessions.with(&windows.id, |session| session.unsure));
    assert!(sessions.with(&windows.id, |session| session.pairing.as_ref().unwrap().view().open));
    let log = fs::read_to_string(context.paths.log_file()).unwrap_or_default();
    assert!(
        log.contains("remote view: ctl allow files off:"),
        "an empty answer is a refusal with no words, as before: {log}"
    );
}
