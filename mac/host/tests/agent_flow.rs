// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! The agent starting, watching and stopping machines, with `fake_qemu` standing in for QEMU and
//! `fake_pvg_host` for the graphics process.
#![cfg(target_os = "macos")]

mod support;

use guesthouse_core::agent::{Agent, Config};
use guesthouse_core::protocol::{MachineState, Response};
use guesthouse_core::server::{self, Connection};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

const FAKE_QEMU: &str = env!("CARGO_BIN_EXE_fake_qemu");
const WAIT: Duration = Duration::from_secs(15);

/// A support folder for one test, with a machines folder in it, removed afterwards.
struct Support(PathBuf);

impl Drop for Support {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Support {
    fn new() -> Support {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "gha-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(path.join("Machines")).unwrap();
        Support(path)
    }

    /// A startable machine whose disk is called `{id}-{quirk}.img`.
    fn machine(&self, id: &str, quirk: &str) {
        let folder = self.0.join("Machines").join(id);
        fs::create_dir_all(&folder).unwrap();
        for file in ["code.fd", "vars.fd", &format!("{id}-{quirk}.img")] {
            fs::write(folder.join(file), b"").unwrap();
        }
        let json = format!(
            r#"{{"name": "{id}", "kind": "windows", "cores": 2, "memory_mb": 512,
                "disk": "{id}-{quirk}.img", "firmware_code": "code.fd", "firmware_vars": "vars.fd"}}"#
        );
        fs::write(folder.join("machine.json"), json).unwrap();
    }

    fn config(&self, qemu: Option<&str>) -> Config {
        Config {
            machines: self.0.join("Machines"),
            qemu: qemu.map(PathBuf::from),
            rmhost: None,
            pvg_host: Some(support::graphics_process(&self.0)),
            share: None,
            vdec: None,
            install: Default::default(),
            signed: false,
            shutdown_timeout: Duration::from_millis(2500),
            second_press_after: Duration::from_millis(1000),
            start_timeout: Duration::from_secs(10),
        }
    }

    fn agent(&self) -> Agent {
        Agent::new(self.config(Some(FAKE_QEMU)))
    }

    fn run_folder(&self, id: &str) -> PathBuf {
        self.0.join("Run").join(id)
    }
}

fn request(agent: &Agent, text: &str) -> Response {
    serde_json::from_str(&agent.handle(text)).unwrap()
}

fn op(agent: &Agent, op: &str, machine: &str) -> Response {
    request(agent, &format!(r#"{{"v":1,"id":1,"op":"{op}","machine":"{machine}"}}"#))
}

fn states_of(agent: &Agent) -> Vec<MachineState> {
    request(agent, r#"{"v":1,"id":1,"op":"list"}"#).machines.unwrap()
}

fn state_of(agent: &Agent, id: &str) -> MachineState {
    states_of(agent).into_iter().find(|state| state.machine == id).unwrap()
}

/// Reads events until `machine` reaches `state`, and returns the states it went through.
fn expect(events: &Receiver<String>, machine: &str, state: &str) -> Vec<String> {
    let deadline = Instant::now() + WAIT;
    let mut seen = Vec::new();
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        let Ok(line) = events.recv_timeout(left) else {
            break;
        };
        let event: serde_json::Value = serde_json::from_str(&line).unwrap();
        if event["event"] != "state" || event["machine"] != machine {
            continue;
        }
        let name = event["state"].as_str().unwrap().to_string();
        seen.push(name.clone());
        if name == state {
            return seen;
        }
    }
    panic!("{machine} never reached {state}; saw {seen:?}");
}

fn listen(agent: &Agent) -> (Receiver<String>, guesthouse_core::agent::Subscription) {
    let (sender, receiver) = mpsc::channel();
    let subscription = agent.subscribe(sender);
    (receiver, subscription)
}

fn args_of(support: &Support, id: &str) -> Vec<String> {
    let file = support.run_folder(id).join("fake-qemu.args");
    fs::read_to_string(file).unwrap().lines().map(String::from).collect()
}

#[test]
fn webdav_serves_parallel_connections_restarts_and_stops_with_qemu() {
    use guesthouse_core::{process, store};
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;

    fn request(mut stream: UnixStream, method: &str, key: &str) -> String {
        stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        write!(stream, "{method} /{key}/file HTTP/1.1\r\nConnection: close\r\nContent-Length: 0\r\n\r\n")
            .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        response
    }

    let support = Support::new();
    support.machine("win", "plain");
    let folder = tempfile::tempdir_in("/tmp").unwrap();
    fs::write(folder.path().join("file"), b"guest contents").unwrap();
    let mut config = support.config(Some(FAKE_QEMU));
    config.share = Some(env!("CARGO_BIN_EXE_guesthouse-share").into());
    config.vdec = Some("/usr/bin/true".into());
    store::set_shared_folder(&config.machines, "win", folder.path().to_str(), true).unwrap();
    let key = guesthouse_core::share::existing_share_key(&config.machines.join("win")).unwrap();
    let agent = Agent::new(config);
    let (events, _keep) = listen(&agent);
    assert!(op(&agent, "start", "win").ok);
    expect(&events, "win", "running");
    let dir = support.run_folder("win");
    let pid = dir.join("share.pid");
    let socket = dir.join("share.sock");
    let first = process::read_file(&pid).unwrap();
    assert!(args_of(&support, "win").iter().any(|a| a.contains("-unix-connect:share.sock")));
    let report = |letter: char| {
        let mut stream = UnixStream::connect(&socket).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        write!(
            stream,
            "GHDRIVE /{key}/ HTTP/1.1\r\nConnection: close\r\nContent-Length: 3\r\n\r\n1:{letter}"
        )
        .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        assert!(response.starts_with("HTTP/1.1 204"));
        assert_eq!(guesthouse_core::share::connected_drive(&support.0.join("Machines"), "win"), Some(letter));
    };
    report('S');

    // Keep an idle connection open. A different client can finish first.
    let idle = UnixStream::connect(&socket).unwrap();
    let get = |key| request(UnixStream::connect(&socket).unwrap(), "GET", key);
    assert!(get(&key).ends_with("guest contents"));
    assert!(get("wrong").starts_with("HTTP/1.1 404"));
    assert!(request(idle, "DELETE", &key).starts_with("HTTP/1.1 403"));
    assert_eq!(process::read_file(&pid).unwrap(), first);

    assert!(process::terminate(&first));
    let deadline = Instant::now() + WAIT;
    let second = loop {
        if let Some(next) = process::read_file(&pid)
            && next != first
            && socket.exists()
        {
            break next;
        }
        assert!(Instant::now() < deadline, "server did not restart");
        thread::sleep(Duration::from_millis(20));
    };
    assert!(get(&key).ends_with("guest contents"));
    report('T');
    assert!(op(&agent, "force_off", "win").ok);
    expect(&events, "win", "off");
    assert!(!socket.exists() && !pid.exists());
    let deadline = Instant::now() + WAIT;
    while process::is_running(&second) {
        assert!(Instant::now() < deadline, "server outlived QEMU");
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn start_run_and_shut_down() {
    let support = Support::new();
    support.machine("win", "plain");
    let agent = support.agent();
    let (events, _keep) = listen(&agent);
    assert_eq!(state_of(&agent, "win").state, "off");

    assert!(op(&agent, "start", "win").ok);
    assert_eq!(expect(&events, "win", "running"), ["starting", "running"]);
    assert_eq!(state_of(&agent, "win").state, "running");

    // QEMU was given the sockets in the run folder, and the graphics process the frame name.
    let args = args_of(&support, "win");
    let run = support.run_folder("win");
    assert!(args.contains(&format!("unix:{},server,nowait", run.join("qmp.sock").display())));
    assert!(args.contains(&format!("unix:{},server,nowait", run.join("input.sock").display())));
    let device = format!("pvg-fwd,id=pvg,socket={},kosm-only=on", run.join("host.sock").display());
    assert!(args.contains(&device), "{args:?}");
    let host_args = fs::read_to_string(run.join("fake-pvg-host.args")).unwrap();
    assert!(host_args.contains("--frames\nguesthouse.win\n"), "{host_args}");
    // A Windows machine gets the clipboard, guest-agent, and vdec ports in the run folder, last on the line.
    let clipboard =
        format!("socket,id=clipboard,path={},server=on,wait=off", run.join("clip.sock").display());
    assert!(args.contains(&clipboard));
    assert!(args.iter().any(|a| a.starts_with("virtserialport,chardev=clipboard,")));
    let agent_chardev =
        format!("socket,id=guestagent,path={},server=on,wait=off", run.join("agent.sock").display());
    assert!(args.contains(&agent_chardev));
    assert!(args.iter().any(|a| a.starts_with("virtserialport,chardev=guestagent,")));
    let vdec_chardev = format!("socket,id=vdec,path={},server=on,wait=off", run.join("vdec.sock").display());
    assert!(args.contains(&vdec_chardev));
    assert!(args.last().unwrap().starts_with("virtserialport,chardev=vdec,"));
    assert!(run.join("machine.pid").exists());

    assert!(op(&agent, "shutdown", "win").ok);
    assert_eq!(expect(&events, "win", "off"), ["stopping", "off"]);
    assert!(!run.join("machine.pid").exists());
}

#[test]
fn starting_twice_and_shutting_down_a_stopped_machine_are_refused() {
    let support = Support::new();
    support.machine("win", "plain");
    let agent = support.agent();
    let (events, _keep) = listen(&agent);
    let refused = op(&agent, "shutdown", "win");
    assert!(!refused.ok);
    assert_eq!(refused.error.unwrap(), "the machine is not running");
    assert!(op(&agent, "start", "win").ok);
    assert!(!op(&agent, "start", "win").ok);
    expect(&events, "win", "running");
    assert!(!op(&agent, "start", "win").ok);
    assert!(!op(&agent, "start", "nobody").ok);
    assert!(op(&agent, "force_off", "win").ok);
    expect(&events, "win", "off");
}

#[test]
fn a_start_that_fails_says_why_from_the_first_line() {
    let support = Support::new();
    support.machine("bad", "failstart");
    let agent = support.agent();
    let (events, _keep) = listen(&agent);
    assert!(op(&agent, "start", "bad").ok);
    assert_eq!(expect(&events, "bad", "failed"), ["starting", "failed"]);
    let state = state_of(&agent, "bad");
    assert_eq!(state.reason.unwrap(), "fake-qemu: could not open the disk image: Operation not permitted");
    // A failed machine can be started again.
    assert!(op(&agent, "start", "bad").ok);
    expect(&events, "bad", "failed");
}

#[test]
fn no_qemu_or_a_wrong_path_is_a_failure_with_a_reason() {
    let support = Support::new();
    support.machine("win", "plain");
    let agent = Agent::new(support.config(None));
    let answer = op(&agent, "start", "win");
    assert!(!answer.ok);
    assert!(answer.error.unwrap().contains("Settings"));
    assert_eq!(state_of(&agent, "win").state, "failed");
    let wrong = request(&agent, r#"{"v":1,"id":2,"op":"start","machine":"win","qemu":"/nowhere/qemu"}"#);
    assert_eq!(wrong.error.unwrap(), "QEMU is not at /nowhere/qemu");
    // A machine whose files are gone is reported before anything runs.
    fs::remove_file(support.0.join("Machines/win/code.fd")).unwrap();
    let missing = op(&agent, "start", "win");
    assert!(missing.error.unwrap().contains("firmware code"));
}

#[test]
fn a_machine_without_firmware_files_cannot_be_started() {
    let support = Support::new();
    let folder = support.0.join("Machines/hand");
    fs::create_dir_all(&folder).unwrap();
    fs::write(
        folder.join("machine.json"),
        r#"{"name":"Hand","kind":"windows","cores":1,"memory_mb":1,"disk":"/d"}"#,
    )
    .unwrap();
    let agent = support.agent();
    let answer = op(&agent, "start", "hand");
    assert!(answer.error.unwrap().contains("cannot be started"));
    assert_eq!(state_of(&agent, "hand").state, "off");
}

#[test]
fn a_guest_that_ignores_the_power_button_stalls_and_force_off_ends_it() {
    let support = Support::new();
    support.machine("slow", "stubborn");
    let agent = support.agent();
    let (events, _keep) = listen(&agent);
    assert!(op(&agent, "start", "slow").ok);
    expect(&events, "slow", "running");
    assert!(op(&agent, "shutdown", "slow").ok);
    expect(&events, "slow", "stopping");
    // After the timeout the shared state for a stalled shutdown is announced.
    expect(&events, "slow", "stopping_stalled");
    assert!(op(&agent, "force_off", "slow").ok);
    expect(&events, "slow", "off");
}

/// How many times the fake QEMU of machine `id` was asked to power down.
fn presses(support: &Support, id: &str) -> usize {
    let file = support.run_folder(id).join("fake-qemu.presses");
    fs::read_to_string(file).map(|text| text.lines().count()).unwrap_or(0)
}

#[test]
fn a_guest_that_stops_on_the_first_press_gets_no_second_one() {
    let support = Support::new();
    support.machine("prompt", "plain");
    let agent = support.agent();
    let (events, _keep) = listen(&agent);
    assert!(op(&agent, "start", "prompt").ok);
    expect(&events, "prompt", "running");
    assert!(op(&agent, "shutdown", "prompt").ok);
    expect(&events, "prompt", "stopping");
    expect(&events, "prompt", "off");
    assert_eq!(presses(&support, "prompt"), 1);
}

#[test]
fn the_installer_disc_reads_and_the_boot_key_go_over_the_machines_control_socket() {
    // What a Windows install asks of the machine while its disc's prompt stands, on the socket
    // it asks on, with the agent's own use of that socket going on around it.
    use guesthouse_core::control;
    let support = Support::new();
    support.machine("disc", "plain");
    let agent = support.agent();
    let (events, _keep) = listen(&agent);
    assert!(op(&agent, "start", "disc").ok);
    expect(&events, "disc", "running");
    let socket = support.run_folder("disc").join("qmp.sock");
    let before = control::disc_bytes_read(&socket).unwrap().unwrap();
    assert!(before < 64 << 20, "only the boot loader read: {before}");
    control::send_key(&socket, "spc").unwrap();
    let after = control::disc_bytes_read(&socket).unwrap().unwrap();
    assert!(after >= 64 << 20, "Windows PE read once the key answered: {after}");
    let keys = fs::read_to_string(support.run_folder("disc").join("fake-qemu.keys")).unwrap();
    assert_eq!(keys.lines().collect::<Vec<_>>(), ["send-key"]);
    assert!(op(&agent, "force_off", "disc").ok);
    expect(&events, "disc", "off");
}

#[test]
fn a_guest_that_ignores_the_first_press_is_pressed_once_more_and_never_stalls() {
    let support = Support::new();
    support.machine("asleep", "wakesfirst");
    let agent = support.agent();
    let (events, _keep) = listen(&agent);
    assert!(op(&agent, "start", "asleep").ok);
    expect(&events, "asleep", "running");
    assert!(op(&agent, "shutdown", "asleep").ok);
    expect(&events, "asleep", "stopping");
    // The next state announced is off: a stalled one would be announced first.
    expect(&events, "asleep", "off");
    assert_eq!(presses(&support, "asleep"), 2);
}

#[test]
fn force_off_falls_back_to_sigterm_when_quit_is_ignored() {
    let support = Support::new();
    support.machine("deaf", "deaf");
    let agent = support.agent();
    let (events, _keep) = listen(&agent);
    assert!(op(&agent, "start", "deaf").ok);
    expect(&events, "deaf", "running");
    assert!(op(&agent, "force_off", "deaf").ok);
    expect(&events, "deaf", "off");
}

#[test]
fn a_machine_that_exits_by_itself_is_stopped_and_a_crash_is_failed() {
    let support = Support::new();
    support.machine("self", "selfexit");
    support.machine("boom", "crash");
    let agent = support.agent();
    let (events, _keep) = listen(&agent);
    assert!(op(&agent, "start", "self").ok);
    assert_eq!(expect(&events, "self", "off"), ["starting", "running", "off"]);
    assert!(op(&agent, "start", "boom").ok);
    assert_eq!(expect(&events, "boom", "failed"), ["starting", "running", "failed"]);
    let boom = state_of(&agent, "boom");
    assert_eq!(boom.reason.unwrap(), "QEMU exited with status 3");
    assert_eq!(boom.failure.as_deref(), Some("run"));
}

/// Sends `signal` to the QEMU of machine `id`.
fn signal_qemu(support: &Support, id: &str, signal: i32) {
    let pid = guesthouse_core::process::read_file(&support.run_folder(id).join("machine.pid")).unwrap();
    // SAFETY: kill has no memory effects; the pid is the stand-in's, read just above.
    assert_eq!(unsafe { libc::kill(pid.pid, signal) }, 0);
}

#[test]
fn a_qemu_killed_in_the_middle_of_a_run_is_failed_as_unexpected_with_the_signal_and_its_log() {
    let support = Support::new();
    support.machine("win", "plain");
    let agent = support.agent();
    let (events, _keep) = listen(&agent);
    assert!(op(&agent, "start", "win").ok);
    expect(&events, "win", "running");
    signal_qemu(&support, "win", libc::SIGKILL);
    assert_eq!(expect(&events, "win", "failed"), ["failed"]);
    let state = state_of(&agent, "win");
    assert_eq!(state.failure.as_deref(), Some("run"));
    assert!(
        state.reason.as_deref().unwrap().starts_with("QEMU was ended by signal 9 (SIGKILL)"),
        "{state:?}"
    );
    let log = support.run_folder("win").join("qemu.log");
    assert_eq!(state.log.as_deref(), Some(log.to_str().unwrap()));
    // A start that fails says so as a start.
    support.machine("bad", "failstart");
    assert!(op(&agent, "start", "bad").ok);
    expect(&events, "bad", "failed");
    assert_eq!(state_of(&agent, "bad").failure.as_deref(), Some("start"));
}

#[test]
fn a_found_qemu_that_is_killed_is_failed_not_stopped() {
    let support = Support::new();
    support.machine("win", "plain");
    let first = support.agent();
    let (events, _keep) = listen(&first);
    assert!(op(&first, "start", "win").ok);
    expect(&events, "win", "running");
    assert!(support.run_folder("win").join("qemu.pid").is_file());

    // Another agent over the same folders, as after the first one died, finds it.
    let second = support.agent();
    let (found, _keep_found) = listen(&second);
    signal_qemu(&support, "win", libc::SIGKILL);
    expect(&found, "win", "failed");
    let state = state_of(&second, "win");
    assert_eq!(state.failure.as_deref(), Some("run"));
    assert!(state.reason.as_deref().unwrap().contains("crashes or is killed"), "{state:?}");
}

#[test]
fn a_found_qemu_whose_guest_powers_off_by_itself_is_stopped() {
    let support = Support::new();
    support.machine("win", "plain");
    let first = support.agent();
    let (events, _keep) = listen(&first);
    assert!(op(&first, "start", "win").ok);
    expect(&events, "win", "running");

    let second = support.agent();
    let (found, _keep_found) = listen(&second);
    // The guest powers off from inside: no one asked the agent.
    let socket = support.run_folder("win").join("qmp.sock");
    guesthouse_core::control::talk(&socket, Some("system_powerdown")).unwrap();
    expect(&found, "win", "off");
    assert_eq!(state_of(&second, "win").failure, None);
}

#[test]
fn a_new_agent_finds_a_running_machine_and_can_stop_it() {
    let support = Support::new();
    support.machine("win", "plain");
    let first = support.agent();
    let (events, _keep) = listen(&first);
    assert!(op(&first, "start", "win").ok);
    expect(&events, "win", "running");

    // Another agent over the same folders, as after the first one died.
    let second = support.agent();
    assert_eq!(state_of(&second, "win").state, "running");
    let (found, _keep_found) = listen(&second);
    assert!(op(&second, "shutdown", "win").ok);
    expect(&found, "win", "off");
}

#[test]
fn a_pid_file_of_something_else_is_not_a_machine() {
    let support = Support::new();
    support.machine("win", "plain");
    let run = support.run_folder("win");
    fs::create_dir_all(&run).unwrap();
    // This very test process's pid with the wrong start time: a recycled pid.
    fs::write(run.join("machine.pid"), format!("{} 1.000000\n", std::process::id())).unwrap();
    let agent = support.agent();
    assert_eq!(state_of(&agent, "win").state, "off");
    assert!(!run.join("machine.pid").exists());
}

#[test]
fn a_signed_agent_runs_the_programs_of_its_bundle_whatever_a_request_names() {
    let support = Support::new();
    support.machine("win", "plain");
    let mut config = support.config(Some("/Bundle.app/Contents/Helpers/qemu-system-aarch64"));
    config.signed = true;
    let agent = Agent::new(config);
    let line = format!(r#"{{"v":1,"id":2,"op":"start","machine":"win","qemu":"{FAKE_QEMU}"}}"#);
    let answer = request(&agent, &line);
    assert_eq!(answer.error.unwrap(), "QEMU is not at /Bundle.app/Contents/Helpers/qemu-system-aarch64");
}

#[test]
fn a_signed_agent_does_not_answer_on_a_socket() {
    let support = Support::new();
    let mut config = support.config(Some(FAKE_QEMU));
    config.signed = true;
    let agent = Agent::new(config);
    let socket = std::ffi::CString::new(support.0.join("agent.sock").to_str().unwrap()).unwrap();
    // SAFETY: the agent outlives the call and the path is a nul-terminated string.
    let ended = unsafe { guesthouse_core::agent_api::guesthouse_agent_serve(&agent, socket.as_ptr()) };
    assert_eq!(ended, -1);
    assert!(!support.0.join("agent.sock").exists());
}

#[test]
fn the_socket_carries_answers_and_events_and_the_agent_leaves_when_idle() {
    let support = Support::new();
    support.machine("win", "plain");
    let agent = support.agent();
    let socket = support.0.join("agent.sock");
    let serving = {
        let (agent, socket) = (agent.clone(), socket.clone());
        thread::spawn(move || server::serve(&agent, &socket))
    };
    let deadline = Instant::now() + WAIT;
    let connection = loop {
        match Connection::open(&socket) {
            Ok(connection) => break connection,
            Err(_) if Instant::now() < deadline => thread::sleep(Duration::from_millis(50)),
            Err(error) => panic!("no socket: {error}"),
        }
    };
    let wait_for = |needle: &str| -> String {
        let deadline = Instant::now() + WAIT;
        while Instant::now() < deadline {
            if let Some(line) = connection.receive(Duration::from_millis(200)).unwrap()
                && line.contains(needle)
            {
                return line;
            }
        }
        panic!("never saw {needle}");
    };
    connection.send(r#"{"v":1,"id":11,"op":"list"}"#).unwrap();
    assert!(wait_for(r#""id":11"#).contains(r#""state":"off""#));
    connection.send(r#"{"v":1,"id":12,"op":"start","machine":"win"}"#).unwrap();
    wait_for(r#""id":12,"ok":true"#);
    wait_for(r#""event":"state","machine":"win","state":"running""#);
    connection.send(r#"{"v":1,"id":13,"op":"shutdown","machine":"win"}"#).unwrap();
    wait_for(r#""state":"off""#);
    drop(connection);

    // A second server on the same socket is refused while the first holds the lock.
    assert!(matches!(server::serve(&agent, &socket), Err(server::ServeError::AlreadyRunning)));
    // With nobody connected and nothing running, the server ends by itself.
    let started = Instant::now();
    serving.join().unwrap().unwrap();
    assert!(started.elapsed() < Duration::from_secs(20));
    assert!(!Path::new(&socket).exists());
}

#[test]
fn a_listing_says_which_build_the_agent_is_once_it_was_told() {
    let support = Support::new();
    let agent = support.agent();
    let listing = || request(&agent, r#"{"v":1,"id":1,"op":"list"}"#);
    assert!(listing().agent.is_none(), "an agent not told its build says none");
    agent.set_build("0.1.2", "42");
    let said = listing().agent.expect("the build is in the listing");
    assert_eq!((said.version.as_str(), said.build.as_str()), ("0.1.2", "42"));
    // It is the program running the test, which is what the agent says it is.
    let own = std::env::current_exe().unwrap().canonicalize().unwrap();
    assert_eq!(said.path, own.to_str().unwrap());
}

/// How many times the fake QEMU of machine `id` was reset over QMP.
fn resets(support: &Support, id: &str) -> usize {
    let file = support.run_folder(id).join("fake-qemu.resets");
    fs::read_to_string(file).map(|text| text.lines().count()).unwrap_or(0)
}

#[test]
fn a_restart_presses_the_power_button_and_starts_the_machine_again_once_it_is_off() {
    let support = Support::new();
    support.machine("win", "plain");
    let agent = support.agent();
    let (events, _keep) = listen(&agent);
    assert!(op(&agent, "start", "win").ok);
    expect(&events, "win", "running");
    let first = fs::read_to_string(support.run_folder("win").join("machine.pid")).unwrap();

    assert!(op(&agent, "restart", "win").ok);
    assert_eq!(expect(&events, "win", "running"), ["stopping", "off", "starting", "running"]);
    // The guest was asked (ACPI), not reset, and a new QEMU runs.
    assert_eq!(presses(&support, "win"), 1);
    assert_eq!(resets(&support, "win"), 0);
    let second = fs::read_to_string(support.run_folder("win").join("machine.pid")).unwrap();
    assert_ne!(first, second);

    // A restart is refused where a shutdown is.
    assert!(op(&agent, "shutdown", "win").ok);
    expect(&events, "win", "off");
    assert!(!op(&agent, "restart", "win").ok);
}

#[test]
fn a_force_off_lets_go_of_a_restart_whose_guest_did_not_go() {
    let support = Support::new();
    support.machine("slow", "stubborn");
    let agent = support.agent();
    let (events, _keep) = listen(&agent);
    assert!(op(&agent, "start", "slow").ok);
    expect(&events, "slow", "running");
    assert!(op(&agent, "restart", "slow").ok);
    expect(&events, "slow", "stopping_stalled");
    assert!(op(&agent, "force_off", "slow").ok);
    expect(&events, "slow", "off");
    // It stays off: the force off was the last word.
    let deadline = Instant::now() + Duration::from_millis(1500);
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        if let Ok(line) = events.recv_timeout(left) {
            assert!(!line.contains("\"starting\""), "started again after a force off: {line}");
        }
    }
    assert_eq!(state_of(&agent, "slow").state, "off");
}

#[test]
fn a_force_restart_resets_a_running_machine_over_qmp_and_it_stays_running() {
    let support = Support::new();
    support.machine("win", "plain");
    let agent = support.agent();
    let (events, _keep) = listen(&agent);
    // Only a running machine is reset.
    let refused = op(&agent, "reset", "win");
    assert!(!refused.ok);
    assert_eq!(refused.error.as_deref(), Some("the machine is not running"));

    assert!(op(&agent, "start", "win").ok);
    expect(&events, "win", "running");
    let pid = fs::read_to_string(support.run_folder("win").join("machine.pid")).unwrap();
    assert!(op(&agent, "reset", "win").ok);
    assert_eq!(resets(&support, "win"), 1);
    assert_eq!(presses(&support, "win"), 0);
    assert_eq!(state_of(&agent, "win").state, "running");
    assert_eq!(fs::read_to_string(support.run_folder("win").join("machine.pid")).unwrap(), pid);
}

#[test]
fn live_disc_changes_only_after_qemu_accepts_it() {
    let support = Support::new();
    support.machine("win", "plain");
    let agent = support.agent();
    let (events, _keep) = listen(&agent);
    let folder = support.0.join("Machines/win");
    let iso = support.0.join("demo, one.iso");
    fs::write(&iso, [0; 2048]).unwrap();
    let insert = serde_json::json!({"v":1, "op":"disc", "machine":"win", "path":iso}).to_string();
    let force = r#"{"v":1,"op":"disc","machine":"win","force":true}"#;
    let settings = || -> serde_json::Value {
        serde_json::from_slice(&fs::read(folder.join("machine.json")).unwrap()).unwrap()
    };
    assert!(!request(&agent, &insert).ok);
    assert!(op(&agent, "start", "win").ok);
    expect(&events, "win", "running");
    let run = support.run_folder("win");
    let other = support.0.join("other.ISO");
    let swap = serde_json::json!({"v":1, "op":"disc", "machine":"win", "path":other}).to_string();
    assert!(!request(&agent, &swap).ok);
    assert!(!run.join("fake-qemu.disc").exists());
    fs::write(&other, [1; 2048]).unwrap();
    assert!(request(&agent, &swap).ok);
    assert_eq!(settings()["disc"], other.to_str().unwrap());
    assert!(request(&agent, &insert).ok);
    assert_eq!(settings()["disc"], iso.to_str().unwrap());
    fs::write(run.join("disc-error"), "").unwrap();
    let failed = op(&agent, "disc", "win");
    assert_eq!(failed.error.as_deref(), Some("Cannot change the disc: tray failed"));
    assert_eq!(settings()["disc"], iso.to_str().unwrap());
    fs::remove_file(run.join("disc-error")).unwrap();
    assert!(!request(&agent, force).ok);
    fs::write(run.join("tray-locked"), "").unwrap();
    let locked = op(&agent, "disc", "win");
    assert!(locked.error.unwrap().contains("locked"));
    assert_eq!(settings()["disc"], iso.to_str().unwrap());
    assert!(request(&agent, force).ok);
    assert!(settings().get("disc").is_none());
    fs::remove_file(run.join("tray-locked")).unwrap();
    assert!(request(&agent, &insert).ok);
    assert!(op(&agent, "disc", "win").ok);
    assert!(settings().get("disc").is_none());
    let lines = fs::read_to_string(run.join("fake-qemu.disc")).unwrap();
    let commands: Vec<serde_json::Value> = lines.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let calls = |name: &str| {
        commands.iter().filter(|c| c["execute"] == name).map(|c| &c["arguments"]).collect::<Vec<_>>()
    };
    let add = calls("device_add");
    assert_eq!(add.len(), 2);
    assert_eq!(add[0]["driver"], "usb-bot");
    assert_eq!(add[1]["driver"], "scsi-cd");
    assert_eq!(calls("qom-set")[0]["value"], true);
    let changes = calls("blockdev-change-medium");
    assert_eq!(changes.len(), 3);
    assert_eq!(changes[0]["filename"], other.to_str().unwrap());
    assert_eq!(changes[1]["filename"], iso.to_str().unwrap());
    assert_eq!(changes[0]["format"], "raw");
    assert_eq!(changes[0]["read-only-mode"], "read-only");
    let ejects = calls("eject");
    assert_eq!(ejects.len(), 3);
    assert_eq!(ejects[0]["force"], false);
    assert_eq!(ejects[1]["force"], true);
    assert_eq!(ejects[2]["force"], false);
    assert!(op(&agent, "force_off", "win").ok);
    expect(&events, "win", "off");
}

#[test]
fn ordinary_eject_waits_for_the_guest_to_open_its_locked_tray() {
    let support = Support::new();
    support.machine("win", "plain");
    let agent = support.agent();
    let (events, _keep) = listen(&agent);
    assert!(op(&agent, "start", "win").ok);
    expect(&events, "win", "running");
    let iso = support.0.join("demo.iso");
    fs::write(&iso, [0; 2048]).unwrap();
    let insert = serde_json::json!({"v":1, "op":"disc", "machine":"win", "path":iso}).to_string();
    assert!(request(&agent, &insert).ok);
    let run = support.run_folder("win");
    fs::write(run.join("tray-locked"), "").unwrap();
    fs::write(run.join("guest-ejects"), "").unwrap();
    fs::write(run.join("fake-qemu.disc"), "").unwrap();
    assert!(op(&agent, "disc", "win").ok);
    let lines = fs::read_to_string(run.join("fake-qemu.disc")).unwrap();
    let calls: Vec<serde_json::Value> = lines.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let names: Vec<_> = calls.iter().map(|c| c["execute"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        ["query-block", "blockdev-open-tray", "query-block", "query-block", "blockdev-remove-medium"]
    );
    assert_eq!(calls[1]["arguments"], serde_json::json!({"id":"disc","force":false}));
    assert_eq!(calls[4]["arguments"], serde_json::json!({"id":"disc"}));
    let settings = fs::read(support.0.join("Machines/win/machine.json")).unwrap();
    assert!(serde_json::from_slice::<serde_json::Value>(&settings).unwrap().get("disc").is_none());
    assert!(op(&agent, "force_off", "win").ok);
    expect(&events, "win", "off");
}

#[test]
fn the_disc_action_leaves_setup_media_alone() {
    let support = Support::new();
    support.machine("win", "plain");
    let file = support.0.join("Machines/win/machine.json");
    let mut settings: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    settings["installer"] = "setup.iso".into();
    fs::write(file.parent().unwrap().join("setup.iso"), [0; 2048]).unwrap();
    let before = settings.to_string();
    fs::write(&file, &before).unwrap();
    assert!(guesthouse_core::store::set_disc(&support.0.join("Machines"), "win", None).is_err());
    let agent = support.agent();
    let (events, _keep) = listen(&agent);
    assert!(op(&agent, "start", "win").ok);
    expect(&events, "win", "running");
    let reply = op(&agent, "disc", "win");
    assert!(reply.error.unwrap().contains("installation"));
    assert!(!support.run_folder("win").join("fake-qemu.disc").exists());
    assert_eq!(fs::read_to_string(file).unwrap(), before);
    assert!(op(&agent, "force_off", "win").ok);
    expect(&events, "win", "off");
}

#[test]
fn large_mtu_probe_uses_the_start_binary_and_respects_the_signed_bundle() {
    let support = Support::new();
    let agent = support.agent();
    let ask = r#"{"v":1,"id":80,"op":"check_user_mtu","qemu":"/missing/qemu"}"#;
    let reply: serde_json::Value = serde_json::from_str(&agent.handle(ask)).unwrap();
    assert_eq!(reply["user_mtu"], false);
    let fallback = r#"{"v":1,"id":81,"op":"check_user_mtu"}"#;
    assert_eq!(request(&agent, fallback).user_mtu, Some(true));
    let mut config = support.config(Some(FAKE_QEMU));
    config.signed = true;
    let signed = Agent::new(config);
    assert_eq!(request(&signed, ask).user_mtu, Some(true));
    let old: Response = serde_json::from_str(r#"{"v":1,"id":5,"ok":true}"#).unwrap();
    assert_eq!(old.user_mtu, None);
    assert!(!old.to_line().contains("user_mtu"));
}
