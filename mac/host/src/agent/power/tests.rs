// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
use super::*;
use crate::agent::pause::tests::config;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::mpsc::{Receiver, Sender};

const WAIT: Duration = Duration::from_secs(5);
const QUIET: Duration = Duration::from_millis(100);

struct Notice(u32, Sender<()>);

impl PowerNotice for Notice {
    fn message(&self) -> u32 {
        self.0
    }

    fn allow(self) {
        self.1.send(()).unwrap();
    }
}

fn notify(agent: &Agent, message: u32, budget: Duration) -> Receiver<()> {
    let (allowed, answer) = mpsc::channel();
    let agent = agent.clone();
    thread::spawn(move || agent.power(Notice(message, allowed), budget));
    answer
}

fn world() -> (tempfile::TempDir, Agent) {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let agent = Agent::with_power_option(config(dir.path().join("Machines")), Some("1"));
    (dir, agent)
}

fn machine(agent: &Agent, id: &str, status: Status, enabled: Option<bool>) -> UnixListener {
    let folder = agent.shared.config.machines.join(id);
    std::fs::create_dir_all(&folder).unwrap();
    let mut settings =
        json!({"name": id, "kind": "linux", "disk": "disk.img", "cores": 2, "memory_mb": 2048});
    if let Some(enabled) = enabled {
        settings["pause_on_sleep"] = json!(enabled);
    }
    std::fs::write(folder.join(store::MACHINE_FILE), settings.to_string()).unwrap();
    let socket = agent.control_socket(id);
    std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
    lock(&agent.shared.slots).entry(id.into()).or_default().status = Some(status);
    UnixListener::bind(socket).unwrap()
}

fn state(agent: &Agent, id: &str) -> Status {
    lock(&agent.shared.slots)[id].status()
}

/// Answer the handshake and status. Let the test hold or release each stop/cont answer.
fn qmp(listener: &UnixListener, sessions: usize) -> Receiver<(String, UnixStream)> {
    let (said, heard) = mpsc::channel();
    let listener = listener.try_clone().unwrap();
    thread::spawn(move || {
        for _ in 0..sessions {
            let (mut stream, _) = listener.accept().unwrap();
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            writeln!(stream, r#"{{"QMP":{{}}}}"#).unwrap();
            for line in &mut lines {
                let request: Value = serde_json::from_str(&line.unwrap()).unwrap();
                match request["execute"].as_str().unwrap() {
                    "qmp_capabilities" => reply(&mut stream),
                    "query-status" => writeln!(stream, r#"{{"return":{{"running":true}}}}"#).unwrap(),
                    name => {
                        said.send((name.to_owned(), stream)).unwrap();
                        break;
                    }
                }
            }
        }
    });
    heard
}

fn reply(stream: &mut UnixStream) {
    writeln!(stream, r#"{{"return":{{}}}}"#).unwrap();
}

fn expect(heard: &Receiver<(String, UnixStream)>, command: &str) -> UnixStream {
    let (name, stream) = heard.recv_timeout(WAIT).unwrap();
    assert_eq!(name, command);
    stream
}

#[test]
fn closing_uses_the_current_setting_once_and_only_wake_releases_sleep_holds() {
    use store::OnClose;
    let (_dir, agent) = world();
    let machines = &agent.shared.config.machines;
    let held = machine(&agent, "held", Status::Running, Some(true));
    let heard = qmp(&held, 2);
    let command = r#"{"v":1,"id":1,"op":"close","machine":"held"}"#;
    assert!(agent.handle(command).contains(r#""ok":true"#));
    assert_eq!(state(&agent, "held"), Status::Running);
    store::set_on_close(machines, "held", OnClose::Pause).unwrap();
    assert!(agent.handle(command).contains(r#""ok":true"#));
    reply(&mut expect(&heard, "stop"));
    agent.close_machine("held", true).unwrap();
    notify(&agent, WILL_SLEEP, WAIT).recv_timeout(WAIT).unwrap();
    agent.power(Simulated(DID_WAKE), WAIT);
    assert_eq!(state(&agent, "held"), Status::Paused);
    agent.resume("held", None).unwrap();
    reply(&mut expect(&heard, "cont"));
    assert_eq!(state(&agent, "held"), Status::Running);
}

#[test]
fn closing_respects_a_manual_pause_and_overrides_the_app_default_per_machine() {
    use store::OnClose;
    let (_dir, agent) = world();
    for (id, status, action, default, stop) in [
        ("manual", Status::Paused, OnClose::Shutdown, true, false),
        ("silent", Status::Unresponsive, OnClose::Shutdown, true, false),
        ("keep", Status::Running, OnClose::Keep, true, false),
        ("global", Status::Running, OnClose::Default, true, true),
        ("window", Status::Running, OnClose::Shutdown, false, true),
    ] {
        let listener = machine(&agent, id, status.clone(), None);
        store::set_on_close(&agent.shared.config.machines, id, action).unwrap();
        agent.close_machine(id, default).unwrap();
        if stop {
            let heard = qmp(&listener, 1);
            reply(&mut expect(&heard, "system_powerdown"));
            assert!(matches!(state(&agent, id), Status::ShuttingDown { .. }));
        } else {
            assert_eq!(state(&agent, id), status);
            untouched(&listener);
        }
    }
}

fn untouched(listener: &UnixListener) {
    listener.set_nonblocking(true).unwrap();
    assert_eq!(listener.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
}

#[test]
fn a_running_machine_picks_up_each_saved_sleep_setting_without_restarting() {
    let (_dir, agent) = world();
    let listener = machine(&agent, "m", Status::Running, None);
    let machines = &agent.shared.config.machines;
    store::set_pause_on_sleep(machines, "m", true).unwrap();
    let heard = qmp(&listener, 2);
    let allowed = notify(&agent, WILL_SLEEP, BUDGET);
    reply(&mut expect(&heard, "stop"));
    allowed.recv_timeout(WAIT).unwrap();
    assert_eq!(state(&agent, "m"), Status::Paused);
    // Disabling it now applies to the next sleep. This hold must still be released.
    store::set_pause_on_sleep(machines, "m", false).unwrap();
    agent.power(Simulated(DID_WAKE), BUDGET);
    reply(&mut expect(&heard, "cont"));
    notify(&agent, WILL_SLEEP, BUDGET).recv_timeout(WAIT).unwrap();
    agent.power(Simulated(DID_WAKE), BUDGET);
    assert_eq!(state(&agent, "m"), Status::Running);
    untouched(&listener);
}

#[test]
fn only_opted_in_running_guests_are_held_and_all_must_answer_before_allow() {
    let (_dir, agent) = world();
    let a = machine(&agent, "a", Status::Running, Some(true));
    let b = machine(&agent, "b", Status::Running, Some(true));
    let absent = machine(&agent, "absent", Status::Running, None);
    let off = machine(&agent, "off", Status::Running, Some(false));
    let paused = machine(&agent, "user", Status::Paused, Some(true));
    let starting = machine(&agent, "starting", Status::Starting, Some(true));
    let (one, two) = (qmp(&a, 2), qmp(&b, 2));
    let allowed = notify(&agent, WILL_SLEEP, BUDGET);
    let mut first = expect(&one, "stop");
    reply(&mut expect(&two, "stop"));
    assert_eq!(allowed.recv_timeout(QUIET), Err(mpsc::RecvTimeoutError::Timeout));
    reply(&mut first);
    allowed.recv_timeout(WAIT).unwrap();
    assert_eq!(state(&agent, "a"), Status::Paused);
    assert_eq!(state(&agent, "b"), Status::Paused);
    assert_eq!(state(&agent, "absent"), Status::Running);
    assert_eq!(state(&agent, "off"), Status::Running);
    agent.power(Simulated(DID_WAKE), BUDGET);
    reply(&mut expect(&one, "cont"));
    reply(&mut expect(&two, "cont"));
    assert_eq!(state(&agent, "a"), Status::Running);
    assert_eq!(state(&agent, "b"), Status::Running);
    assert_eq!(state(&agent, "user"), Status::Paused);
    for listener in [absent, off, paused, starting] {
        untouched(&listener);
    }
}

#[test]
fn silent_stop_has_one_deadline_and_a_late_answer_cannot_strand_the_guest() {
    let (_dir, agent) = world();
    let heard = qmp(&machine(&agent, "m", Status::Running, Some(true)), 2);
    let budget = Duration::from_millis(250);
    let start = Instant::now();
    let allowed = notify(&agent, WILL_SLEEP, budget);
    let mut late = expect(&heard, "stop");
    allowed.recv_timeout(Duration::from_secs(1)).unwrap();
    assert!((budget..Duration::from_secs(1)).contains(&start.elapsed()));
    agent.power(Simulated(DID_WAKE), budget);
    reply(&mut late);
    reply(&mut expect(&heard, "cont"));
    assert_eq!(state(&agent, "m"), Status::Running);
}

#[test]
fn veto_and_immediate_wake_leave_nothing_held() {
    let (_dir, agent) = world();
    let listener = machine(&agent, "m", Status::Running, Some(true));
    notify(&agent, CAN_SLEEP, BUDGET).recv_timeout(WAIT).unwrap();
    agent.power(Simulated(CANCELLED), BUDGET);
    untouched(&listener);
    listener.set_nonblocking(false).unwrap();
    assert_eq!(state(&agent, "m"), Status::Running);
    let heard = qmp(&listener, 2);
    let allowed = notify(&agent, WILL_SLEEP, BUDGET);
    reply(&mut expect(&heard, "stop"));
    allowed.recv_timeout(WAIT).unwrap();
    agent.power(Simulated(DID_WAKE), BUDGET);
    reply(&mut expect(&heard, "cont"));
    assert_eq!(state(&agent, "m"), Status::Running);
}

#[test]
fn a_lost_stop_reply_still_gets_one_continue_on_wake() {
    let (_dir, agent) = world();
    let listener = machine(&agent, "m", Status::Running, Some(true));
    let heard = qmp(&listener, 2);
    let allowed = notify(&agent, WILL_SLEEP, BUDGET);
    drop(expect(&heard, "stop"));
    allowed.recv_timeout(WAIT).unwrap();
    assert_eq!(state(&agent, "m"), Status::Paused);
    agent.power(Simulated(DID_WAKE), BUDGET);
    reply(&mut expect(&heard, "cont"));
    agent.power(Simulated(DID_WAKE), BUDGET);
    assert_eq!(state(&agent, "m"), Status::Running);
    untouched(&listener);
}

#[test]
fn stop_refused_does_not_get_a_continue() {
    let (_dir, agent) = world();
    let listener = machine(&agent, "m", Status::Running, Some(true));
    let heard = qmp(&listener, 1);
    let allowed = notify(&agent, WILL_SLEEP, BUDGET);
    writeln!(expect(&heard, "stop"), r#"{{"error":{{"desc":"no"}}}}"#).unwrap();
    allowed.recv_timeout(WAIT).unwrap();
    assert_eq!(state(&agent, "m"), Status::Running);
    agent.power(Simulated(DID_WAKE), BUDGET);
    assert_eq!(state(&agent, "m"), Status::Running);
    untouched(&listener);
}

#[test]
fn a_new_user_pause_supersedes_the_sleep_ticket() {
    let (_dir, agent) = world();
    let heard = qmp(&machine(&agent, "m", Status::Running, Some(true)), 3);
    let allowed = notify(&agent, WILL_SLEEP, BUDGET);
    reply(&mut expect(&heard, "stop"));
    allowed.recv_timeout(WAIT).unwrap();
    agent.resume("m", None).unwrap();
    reply(&mut expect(&heard, "cont"));
    agent.pause("m").unwrap();
    reply(&mut expect(&heard, "stop"));
    agent.power(Simulated(DID_WAKE), BUDGET);
    assert_eq!(state(&agent, "m"), Status::Paused);
}

#[test]
fn clocks_and_notification_in_either_order_continue_and_check_the_clock_once() {
    for tick_first in [true, false] {
        let (_dir, agent) = world();
        let listener = machine(&agent, "m", Status::Running, Some(true));
        let heard = qmp(&listener, 2);
        let port = crate::guest_channel::socket_path(&agent.shared.config.machines, "m");
        let guest = UnixListener::bind(port).unwrap();
        let allowed = notify(&agent, WILL_SLEEP, BUDGET);
        reply(&mut expect(&heard, "stop"));
        allowed.recv_timeout(WAIT).unwrap();
        let slept = clock::slept_ms() + 90_000;
        agent.wake(!tick_first, slept);
        reply(&mut expect(&heard, "cont"));
        let (seen, hello) = mpsc::channel();
        let helper = guest.try_clone().unwrap();
        thread::spawn(move || {
            let (mut stream, _) = helper.accept().unwrap();
            let request = BufReader::new(stream.try_clone().unwrap()).lines().next().unwrap().unwrap();
            writeln!(stream, r#"{{"ok":false}}"#).unwrap();
            seen.send(request).unwrap();
        });
        assert!(hello.recv_timeout(WAIT).unwrap().contains("hello"));
        thread::sleep(QUIET);
        assert!(lock(&agent.shared.slots)["m"].clock_check.is_none());
        agent.wake(tick_first, slept);
        thread::sleep(QUIET);
        assert_eq!(state(&agent, "m"), Status::Running);
        untouched(&listener);
        untouched(&guest);
    }
}

#[test]
fn debug_power_requires_explicit_opt_in_on_an_unsigned_agent() {
    let (dir, agent) = world();
    let sleep = r#"{"v":1,"op":"debug_power","event":"will_sleep"}"#;
    let wake = r#"{"v":1,"op":"debug_power","event":"did_wake"}"#;
    for (signed, option) in [(false, None), (false, Some("0")), (true, Some("1"))] {
        let mut settings = config(dir.path().join("Machines"));
        settings.signed = signed;
        let denied = Agent::with_power_option(settings, option);
        assert!(denied.handle(sleep).contains("debug_power is disabled"));
        assert!(denied.handle(wake).contains("debug_power is disabled"));
    }
    let heard = qmp(&machine(&agent, "m", Status::Running, Some(true)), 2);
    let peer = agent.clone();
    let request = thread::spawn(move || peer.handle(sleep));
    reply(&mut expect(&heard, "stop"));
    assert!(request.join().unwrap().contains(r#""ok":true"#));
    assert!(agent.handle(wake).contains(r#""ok":true"#));
    reply(&mut expect(&heard, "cont"));
}

#[test]
fn a_snapshot_still_busy_at_the_deadline_cannot_pause_the_machine_later() {
    let (_dir, agent) = world();
    let listener = machine(&agent, "m", Status::Running, Some(true));
    let run_state = agent.run_state("m");
    let busy = lock(&run_state);
    let allowed = notify(&agent, WILL_SLEEP, QUIET);
    allowed.recv_timeout(Duration::from_secs(1)).unwrap();
    agent.power(Simulated(DID_WAKE), BUDGET);
    drop(busy);
    thread::sleep(QUIET);
    assert_eq!(state(&agent, "m"), Status::Running);
    untouched(&listener);
}

#[test]
fn a_qemu_already_stopped_outside_the_agent_is_left_alone() {
    let (_dir, agent) = world();
    let listener = machine(&agent, "m", Status::Running, Some(true));
    let allowed = notify(&agent, WILL_SLEEP, BUDGET);
    let (mut stream, _) = listener.accept().unwrap();
    stream.set_read_timeout(Some(WAIT)).unwrap();
    let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
    writeln!(stream, r#"{{"QMP":{{}}}}"#).unwrap();
    assert!(lines.next().unwrap().unwrap().contains("qmp_capabilities"));
    reply(&mut stream);
    assert!(lines.next().unwrap().unwrap().contains("query-status"));
    writeln!(stream, r#"{{"return":{{"running":false}}}}"#).unwrap();
    allowed.recv_timeout(WAIT).unwrap();
    assert!(lines.next().is_none());
    agent.power(Simulated(DID_WAKE), BUDGET);
    untouched(&listener);
}

#[test]
fn native_vmm_sock_holds_for_sleep_and_continues_on_wake() {
    let (_dir, agent) = world();
    let folder = agent.shared.config.machines.join("lin-native");
    std::fs::create_dir_all(&folder).unwrap();
    let settings = json!({
        "name": "lin-native",
        "kind": "linux",
        "disk": "disk.img",
        "cores": 2,
        "memory_mb": 2048,
        "pause_on_sleep": true,
        "vmm": "guesthouse-vmm"
    });
    std::fs::write(folder.join(store::MACHINE_FILE), settings.to_string()).unwrap();

    let run = store::run_folder(&agent.shared.config.machines, "lin-native");
    std::fs::create_dir_all(&run).unwrap();
    std::fs::write(run.join(crate::vmm::BACKEND_MARKER_FILE), "guesthouse-vmm\n").unwrap();
    let listener = UnixListener::bind(run.join(crate::vmm::NATIVE_CONTROL_SOCKET)).unwrap();
    lock(&agent.shared.slots).entry("lin-native".into()).or_default().status = Some(Status::Running);

    let (said, heard) = mpsc::channel();
    thread::spawn(move || {
        let mut running = true;
        for _ in 0..3 {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap()).read_line(&mut line).unwrap();
            let req: Value = serde_json::from_str(&line).unwrap();
            let op = req["op"].as_str().unwrap().to_owned();
            let reply = match op.as_str() {
                "status" => json!({"ok": true, "running": running}),
                "stop" => {
                    running = false;
                    json!({"ok": true})
                }
                "cont" => {
                    running = true;
                    json!({"ok": true})
                }
                other => json!({"ok": false, "error": other}),
            };
            writeln!(stream, "{reply}").unwrap();
            said.send(op).unwrap();
        }
    });

    let allowed = notify(&agent, WILL_SLEEP, BUDGET);
    assert_eq!(heard.recv_timeout(WAIT).unwrap(), "status");
    assert_eq!(heard.recv_timeout(WAIT).unwrap(), "stop");
    allowed.recv_timeout(WAIT).unwrap();
    assert_eq!(state(&agent, "lin-native"), Status::Paused);

    agent.power(Simulated(DID_WAKE), BUDGET);
    assert_eq!(heard.recv_timeout(WAIT).unwrap(), "cont");
    assert_eq!(state(&agent, "lin-native"), Status::Running);
}
