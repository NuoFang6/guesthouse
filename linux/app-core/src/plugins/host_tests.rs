use super::*;
use crate::clock::stand_in::Ticking;
use crate::plugins::link::Received;
use crate::plugins::state::read_state;
use crate::processes::stand_in::fake_process;
use crate::testing::{Scratch, scratch_context};
use guesthouse_plugins_core::link::{
    Answer, GuesthouseMessage, Level, Request, parse_delivery, parse_guesthouse_packet, plugin_hello_packet,
    status_packet,
};
use guesthouse_plugins_core::{MachinePlugins, folder_sha256};
use std::fs;
use std::sync::Arc;

const QEMU_PID: u32 = 4100;
const EXTERNAL: &str = "api = 1\nid = \"watcher\"\nname = \"Watcher\"\nversion = \"1.0.0\"\nrun = \"external\"\n\
                        capabilities = [\"events\"]\n";
const FAILING: &str = "api = 1\nid = \"failing\"\nname = \"Failing\"\nversion = \"1.0.0\"\nrun = \"bin/run\"\n\
                       capabilities = [\"events\"]\n";

fn context(scratch: &Scratch) -> Context {
    let mut context = scratch_context(scratch);
    context.clock = Arc::new(Ticking::default());
    context
}

/// A Windows machine running in the context's slot, as its QEMU's words in the scratch `/proc` say.
fn running_machine(context: &Context) -> Machine {
    let machine = Machine::new("win", "Win 11", "/d/win.qcow2", "/v");
    fs::create_dir_all(machine.folder(context)).unwrap();
    machine.save(context).unwrap();
    context.make_run_folder(None).unwrap();
    let qemu = context.paths.qemu.display().to_string();
    let monitor = format!("unix:{}/qmp.sock,server=on", context.run_folder(None).display());
    let disk = format!("file={},format=qcow2", machine.disk);
    fake_process(context, QEMU_PID, &[&qemu, "-qmp", &monitor, &disk, "-m", "8G"], &[], "");
    machine
}

/// Adds a plugin to the user's plugins and has the machine agree to it as it is.
fn agreed(context: &Context, machine: &Machine, manifest: &str, program: Option<&str>, scratch: &Scratch) {
    let id = manifest.split("id = \"").nth(1).unwrap().split('"').next().unwrap();
    let folder = context.paths.your_plugins().join(id);
    scratch.write(&format!("download-{id}/plugin.toml"), manifest);
    if let Some(program) = program {
        scratch.program(&format!("download-{id}/bin/run"), program);
    }
    let entry = crate::plugins::install(context, &scratch.path(&format!("download-{id}"))).unwrap();
    let mut record = MachinePlugins::read(&machine.folder(context));
    record.agree(&entry.manifest, &folder_sha256(&folder).unwrap());
    record.write(&machine.folder(context)).unwrap();
}

/// Whether the host closed this connection, as a peer whose packet was never read hears it.
fn closed(plugin: &Connection) -> bool {
    !matches!(plugin.receive_with_fds(true), Ok((Received::Packet(_) | Received::Nothing, _)))
}

fn connect(context: &Context, id: &str) -> Connection {
    Connection::connect(&socket_path(&context.notes_folder(None), id)).unwrap()
}

/// What the host sent next, waiting for it while the host takes turns.
#[track_caller]
fn heard(host: &mut Host, plugin: &Connection) -> GuesthouseMessage {
    for _ in 0..50 {
        host.turn(Duration::from_millis(10));
        if let Received::Packet(packet) = plugin.receive().unwrap() {
            return parse_guesthouse_packet(&packet).unwrap();
        }
    }
    panic!("the host said nothing");
}

#[test]
fn a_program_the_user_starts_says_hello_and_hears_what_it_subscribed_to() {
    let scratch = Scratch::new();
    let context = context(&scratch);
    let machine = running_machine(&context);
    agreed(&context, &machine, EXTERNAL, None, &scratch);
    let mut host = Host::new(&context, machine);
    assert!(host.serves_any());
    assert_eq!(read_state(&context.notes_folder(None)).plugins["watcher"].state, RunState::Waiting);
    // A previous version of this plugin had a guest component.
    fs::write(crate::plugins::key_file(&context.notes_folder(None), "watcher"), "0123abcd\n").unwrap();
    let plugin = connect(&context, "watcher");
    plugin.send(&plugin_hello_packet("watcher"), &[]).unwrap();
    let GuesthouseMessage::Hello(hello) = heard(&mut host, &plugin) else { panic!("no hello") };
    assert_eq!((hello.machine.id.as_str(), hello.machine.os.as_str()), ("win", "windows"));
    assert_eq!(hello.granted, ["events"]);
    assert!(hello.key.is_none(), "a stale key never goes to a plugin without guest-install");
    assert!(read_state(&context.notes_folder(None)).plugins["watcher"].connected);

    let bogus = Request::Subscribe { kinds: vec!["start-finished".into(), "bogus".into()] };
    plugin.send(&bogus.packet(1), &[]).unwrap();
    let GuesthouseMessage::Answer(answer) = heard(&mut host, &plugin) else { panic!("no answer") };
    assert_eq!(
        (answer.id, answer.ok, answer.error.as_str()),
        (1, false, "\"bogus\" is not an event this Guesthouse sends.")
    );
    plugin.send(&Request::WatchScreen.packet(2), &[]).unwrap();
    let GuesthouseMessage::Answer(answer) = heard(&mut host, &plugin) else { panic!("no answer") };
    assert_eq!(answer.error, "The plugin was not granted watch-screen on this machine.");
    plugin.send(b"{\"t\":\"move-vcpus\",\"id\":3,\"to\":\"/etc\"}", &[]).unwrap();
    let GuesthouseMessage::Answer(answer) = heard(&mut host, &plugin) else { panic!("no answer") };
    assert_eq!(answer.id, 3, "a request that can't be read is still answered");
    plugin.send(b"{\"t\":\"teleport\",\"id\":4}", &[]).unwrap();
    let GuesthouseMessage::Answer(answer) = heard(&mut host, &plugin) else { panic!("no answer") };
    assert_eq!(answer.error, "This Guesthouse doesn't know the request \"teleport\".");

    let wanted = Request::Subscribe { kinds: vec!["start-finished".into(), "stopped".into()] };
    plugin.send(&wanted.packet(5), &[]).unwrap();
    let GuesthouseMessage::Answer(answer) = heard(&mut host, &plugin) else { panic!("no answer") };
    assert!(answer.ok && answer.id == 5);
    let GuesthouseMessage::Event(event) = heard(&mut host, &plugin) else { panic!("no event") };
    assert_eq!(event.kind, EventKind::StartFinished, "what holds now comes at once");
    plugin.send(&status_packet(Level::Ok, "Watching"), &[]).unwrap();
    host.turn(Duration::from_millis(10));
    let run = &read_state(&context.notes_folder(None)).plugins["watcher"];
    assert_eq!(run.sentence(), "Running. Watching");

    // The machine goes.
    fs::remove_dir_all(context.processes.join(QEMU_PID.to_string())).unwrap();
    context.clock.sleep(LOOK_EVERY);
    assert!(!host.turn(Duration::ZERO), "the host ends with the machine");
    host.end();
    let Received::Packet(packet) = plugin.receive_with_fds(true).unwrap().0 else { panic!("nothing came") };
    let GuesthouseMessage::Event(event) = parse_guesthouse_packet(&packet).unwrap() else {
        panic!("no event")
    };
    assert_eq!((event.kind, event.reason.as_deref()), (EventKind::Stopped, Some("The machine is off.")));
    assert!(closed(&plugin), "its socket closed");
    assert!(!socket_path(&context.notes_folder(None), "watcher").exists());
    assert_eq!(read_state(&context.notes_folder(None)), HostState::default());
}

/// A plugin linked and subscribed to `stopped`, on a host serving it.
fn told_of_stops<'a>(context: &'a Context, scratch: &Scratch) -> (Host<'a>, Connection) {
    let machine = running_machine(context);
    agreed(context, &machine, EXTERNAL, None, scratch);
    let mut host = Host::new(context, machine);
    let plugin = connect(context, "watcher");
    plugin.send(&plugin_hello_packet("watcher"), &[]).unwrap();
    assert!(matches!(heard(&mut host, &plugin), GuesthouseMessage::Hello(_)));
    plugin.send(&Request::Subscribe { kinds: vec!["stopped".into()] }.packet(1), &[]).unwrap();
    assert!(matches!(heard(&mut host, &plugin), GuesthouseMessage::Answer(_)));
    (host, plugin)
}

/// The reason of the `stopped` the host sent as it ended.
fn stopped_reason(plugin: &Connection) -> Option<String> {
    let Received::Packet(packet) = plugin.receive_with_fds(true).unwrap().0 else { panic!("nothing came") };
    let GuesthouseMessage::Event(event) = parse_guesthouse_packet(&packet).unwrap() else {
        panic!("no event")
    };
    assert_eq!(event.kind, EventKind::Stopped);
    event.reason
}

#[test]
fn a_host_ended_by_a_stop_says_the_machine_stopped_and_one_ended_while_it_runs_says_so() {
    use crate::tasks::{TaskRecord, write_task};
    let scratch = Scratch::new();
    let stopping = context(&scratch);
    let (host, plugin) = told_of_stops(&stopping, &scratch);
    // The stop's task runs, and has just ended QEMU, as it sends the host TERM.
    fake_process(&stopping, 4200, &["guesthouse-task", "stop", "win"], &[], "");
    let record = TaskRecord { action: "stop".into(), machine: "win".into(), pid: 4200, ..Default::default() };
    write_task(&stopping, None, &record).unwrap();
    fs::remove_dir_all(stopping.processes.join(QEMU_PID.to_string())).unwrap();
    host.end();
    assert_eq!(stopped_reason(&plugin).as_deref(), Some("The machine is off."));

    let scratch = Scratch::new();
    let running = context(&scratch);
    let (host, plugin) = told_of_stops(&running, &scratch);
    host.end();
    assert_eq!(stopped_reason(&plugin).as_deref(), Some(ENDED), "its QEMU still runs");
}

#[test]
fn a_setting_set_while_the_machine_runs_reaches_the_plugin_at_once() {
    let scratch = Scratch::new();
    let context = context(&scratch);
    let machine = running_machine(&context);
    let row = "[[setting]]\nkey = \"greeting\"\nlabel = \"Greeting\"\nkind = \"text\"\ndefault = \"hi\"\n";
    agreed(&context, &machine, &asking("greeter", "\"events\"", row), None, &scratch);
    let mut host = Host::new(&context, machine.clone());
    let plugin = connect(&context, "greeter");
    plugin.send(&plugin_hello_packet("greeter"), &[]).unwrap();
    let GuesthouseMessage::Hello(hello) = heard(&mut host, &plugin) else { panic!("no hello") };
    assert_eq!(hello.settings["greeting"], guesthouse_plugins_core::SettingValue::Text("hi".into()));
    crate::plugins::set_setting(&context, &machine, "greeter", "greeting", "hello there").unwrap();
    context.clock.sleep(LOOK_EVERY);
    let GuesthouseMessage::Settings(settings) = heard(&mut host, &plugin) else { panic!("no settings") };
    assert_eq!(settings["greeting"], guesthouse_plugins_core::SettingValue::Text("hello there".into()));
    host.end();
}

#[test]
fn a_connection_that_says_it_is_another_plugin_or_nothing_gets_nothing() {
    let scratch = Scratch::new();
    let context = context(&scratch);
    let machine = running_machine(&context);
    agreed(&context, &machine, EXTERNAL, None, &scratch);
    let mut host = Host::new(&context, machine);
    let other = connect(&context, "watcher");
    other.send(&plugin_hello_packet("someone-else"), &[]).unwrap();
    let silent = connect(&context, "watcher");
    for _ in 0..5 {
        host.turn(Duration::from_millis(10));
    }
    assert!(closed(&other));
    context.clock.sleep(Duration::from_secs(6));
    host.turn(Duration::ZERO);
    assert!(closed(&silent), "it said nothing in time");
    assert!(!read_state(&context.notes_folder(None)).plugins["watcher"].connected);
    host.end();
}

#[test]
fn a_program_that_keeps_stopping_starts_again_after_a_wait_and_only_it_may_connect() {
    let scratch = Scratch::new();
    let context = context(&scratch);
    let machine = running_machine(&context);
    agreed(&context, &machine, FAILING, Some("#!/bin/sh\necho broken\nexit 1\n"), &scratch);
    let mut host = Host::new(&context, machine);
    let stranger = connect(&context, "failing");
    stranger.send(&plugin_hello_packet("failing"), &[]).unwrap();
    let until = std::time::Instant::now() + Duration::from_secs(5);
    while read_state(&context.notes_folder(None)).plugins["failing"].state == RunState::Running {
        assert!(std::time::Instant::now() < until, "it never stopped");
        context.clock.sleep(LOOK_EVERY);
        host.turn(Duration::from_millis(10));
    }
    let run = &read_state(&context.notes_folder(None)).plugins["failing"];
    assert_eq!(run.state, RunState::Restarting);
    assert_eq!(run.reason, "its program stopped with code 1, so it starts again in 1 s.");
    assert!(closed(&stranger), "the test isn't its program");
    let log = fs::read_to_string(log_file(&context, "win", "failing")).unwrap_or_default();
    assert!(log.contains("[Guesthouse: "), "{log}");
    host.end();
}

#[test]
fn a_program_whose_files_changed_is_not_started_again_and_a_replaced_folder_ends_it() {
    let scratch = Scratch::new();
    let context = context(&scratch);
    let machine = running_machine(&context);
    agreed(&context, &machine, FAILING, Some("#!/bin/sh\nexit 1\n"), &scratch);
    let mut host = Host::new(&context, machine.clone());
    let program = context.paths.your_plugins().join("failing/bin/run");
    let until = std::time::Instant::now() + Duration::from_secs(5);
    while read_state(&context.notes_folder(None)).plugins["failing"].state == RunState::Running {
        assert!(std::time::Instant::now() < until, "it never stopped");
        context.clock.sleep(LOOK_EVERY);
        host.turn(Duration::from_millis(10));
    }
    let marker = scratch.path("ran-unseen");
    fs::write(&program, format!("#!/bin/sh\ntouch {}\n", marker.display())).unwrap();
    context.clock.sleep(Duration::from_secs(2));
    host.turn(Duration::ZERO);
    let run = &read_state(&context.notes_folder(None)).plugins["failing"];
    assert_eq!(run.state, RunState::Failed);
    assert_eq!(
        run.reason,
        "Failing has changed since you said yes to it, so it waits for you to say yes again."
    );
    std::thread::sleep(Duration::from_millis(200));
    assert!(!marker.exists(), "the changed program never ran");

    scratch.write("download-failing/notes.txt", "a newer copy");
    crate::plugins::install(&context, &scratch.path("download-failing")).unwrap();
    context.clock.sleep(LOOK_EVERY);
    host.turn(Duration::ZERO);
    assert!(!host.serves_any(), "a folder installed again ends its plugin");
    host.end();
}

#[test]
fn a_program_that_ends_by_itself_leaves_nothing_it_started_running() {
    let scratch = Scratch::new();
    let context = context(&scratch);
    let machine = running_machine(&context);
    let child = scratch.path("child");
    let program = format!("#!/bin/sh\nsleep 60 &\necho $! > {}\nexit 0\n", child.display());
    agreed(&context, &machine, &FAILING.replace("failing", "leaver"), Some(&program), &scratch);
    let mut host = Host::new(&context, machine);
    let until = std::time::Instant::now() + Duration::from_secs(5);
    while read_state(&context.notes_folder(None)).plugins["leaver"].state != RunState::Ended {
        assert!(std::time::Instant::now() < until, "it never ended");
        context.clock.sleep(LOOK_EVERY);
        host.turn(Duration::from_millis(10));
    }
    let sleeper = fs::read_to_string(&child).unwrap().trim().to_owned();
    let gone = || {
        crate::process_stat::has_ended(fs::read_to_string(format!("/proc/{sleeper}/stat")).ok().as_deref())
    };
    let until = std::time::Instant::now() + Duration::from_secs(5);
    while !gone() && std::time::Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(gone(), "what it started was left running");
    host.end();
}

#[test]
fn a_plugin_turned_off_while_the_machine_runs_ends() {
    let scratch = Scratch::new();
    let context = context(&scratch);
    let machine = running_machine(&context);
    agreed(&context, &machine, EXTERNAL, None, &scratch);
    let mut host = Host::new(&context, machine.clone());
    let socket = socket_path(&context.notes_folder(None), "watcher");
    assert!(socket.exists());
    crate::plugins::disable(&context, &machine, "watcher").unwrap();
    context.clock.sleep(LOOK_EVERY);
    host.turn(Duration::ZERO);
    assert!(!socket.exists());
    assert!(!host.serves_any());
    host.end();
}

const PORTS: &str = "api = 1\nid = \"porter\"\nname = \"Porter\"\nversion = \"1.0.0\"\nrun = \"external\"\n\
                     capabilities = [\"guest-port\"]\n[[guest_port]]\nname = \"control\"\nkind = \"serial\"\n\
                     [[guest_port]]\nname = \"bulk\"\nkind = \"tcp\"\nguest = 43241\n";

/// The next answer, with the descriptors that came beside it.
fn answered(host: &mut Host, plugin: &Connection) -> (Answer, Vec<std::os::fd::OwnedFd>) {
    for _ in 0..50 {
        host.turn(Duration::from_millis(10));
        if let (Received::Packet(packet), fds) = plugin.receive_with_fds(false).unwrap() {
            let (GuesthouseMessage::Answer(answer), fds) = parse_delivery(&packet, fds).unwrap() else {
                panic!("not an answer")
            };
            return (answer, fds);
        }
    }
    panic!("the host said nothing");
}

#[test]
fn a_guest_port_is_the_port_qemu_picked_or_the_connection_to_its_socket() {
    use std::io::{Read, Write};
    let scratch = Scratch::new();
    let context = context(&scratch);
    let machine = Machine::new("vm", "vm", "/d/vm.qcow2", "/v");
    machine.save(&context).unwrap();
    agreed(&context, &machine, PORTS, None, &scratch);
    let qemu = crate::testing::act_as_qemu(&context, &machine, None, &[(43241, 40999)]);
    let planned = crate::plugins::planned_ports(&context, &machine);
    crate::plugins::keep_started_ports(&context.notes_folder(None), &planned).unwrap();
    let mut host = Host::new(&context, machine);
    let plugin = connect(&context, "porter");
    plugin.send(&plugin_hello_packet("porter"), &[]).unwrap();
    assert!(matches!(heard(&mut host, &plugin), GuesthouseMessage::Hello(_)));

    plugin.send(&Request::GuestPort { name: "nope".into() }.packet(1), &[]).unwrap();
    let (answer, _) = answered(&mut host, &plugin);
    assert_eq!(answer.error, "The plugin declares no guest port called \"nope\".");
    plugin.send(&Request::GuestPort { name: "bulk".into() }.packet(2), &[]).unwrap();
    let (answer, fds) = answered(&mut host, &plugin);
    assert_eq!((answer.ok, answer.port, fds.len()), (true, Some(40999), 0));

    plugin.send(&Request::GuestPort { name: "control".into() }.packet(3), &[]).unwrap();
    let (answer, _) = answered(&mut host, &plugin);
    assert!(answer.error.contains("from its next start"), "{}", answer.error);
    let control = planned.iter().find(|planned| planned.port.name == "control").unwrap();
    qemu.add_chardev(&control.chardev());
    let socket = context.run_folder(None).join(control.socket_file());
    let listener = std::os::unix::net::UnixListener::bind(socket).unwrap();
    plugin.send(&Request::GuestPort { name: "control".into() }.packet(4), &[]).unwrap();
    let (answer, mut fds) = answered(&mut host, &plugin);
    assert_eq!((answer.ok, answer.resources, fds.len()), (true, 1, 1));
    let mut port = std::os::unix::net::UnixStream::from(fds.remove(0));
    port.write_all(b"hello guest").unwrap();
    drop(port);
    let mut heard_there = String::new();
    listener.accept().unwrap().0.read_to_string(&mut heard_there).unwrap();
    assert_eq!(heard_there, "hello guest");
    for asked in 5..=super::requests::MOST_ASKS as u64 {
        plugin.send(&Request::GuestPort { name: "bulk".into() }.packet(asked), &[]).unwrap();
        let (answer, _) = answered(&mut host, &plugin);
        assert!(answer.ok, "{}", answer.error);
    }
    plugin.send(&Request::GuestPort { name: "bulk".into() }.packet(99), &[]).unwrap();
    let (answer, _) = answered(&mut host, &plugin);
    assert!(answer.error.contains("in the last minute"), "a guest port counts too: {}", answer.error);
    host.end();
}

#[test]
fn a_guest_port_turned_on_while_the_machine_runs_waits_for_its_next_start() {
    let scratch = Scratch::new();
    let context = context(&scratch);
    let machine = Machine::new("vm", "vm", "/d/vm.qcow2", "/v");
    machine.save(&context).unwrap();
    let tcp = "[[guest_port]]\nname = \"bulk\"\nkind = \"tcp\"\nguest = 43241\n";
    agreed(&context, &machine, &asking("bravo", "\"guest-port\"", tcp), None, &scratch);
    let _qemu = crate::testing::act_as_qemu(&context, &machine, None, &[(43241, 40999)]);
    let planned = crate::plugins::planned_ports(&context, &machine);
    crate::plugins::keep_started_ports(&context.notes_folder(None), &planned).unwrap();
    let mut host = Host::new(&context, machine.clone());
    // Turned on while it runs, and first by id, so a plan made now would give it bravo's port.
    agreed(&context, &machine, &asking("alpha", "\"guest-port\"", tcp), None, &scratch);
    context.clock.sleep(LOOK_EVERY);
    host.turn(Duration::ZERO);
    let alpha = linked(&mut host, &context, "alpha");
    let bravo = linked(&mut host, &context, "bravo");
    alpha.send(&Request::GuestPort { name: "bulk".into() }.packet(1), &[]).unwrap();
    let (answer, _) = answered(&mut host, &alpha);
    assert_eq!(answer.error, "TCP port 43241 in the guest is the plugin bravo's on this machine.");
    bravo.send(&Request::GuestPort { name: "bulk".into() }.packet(1), &[]).unwrap();
    let (answer, _) = answered(&mut host, &bravo);
    assert_eq!((answer.ok, answer.port), (true, Some(40999)), "{}", answer.error);
    host.end();
}

/// A plugin the user starts, granted these capabilities, with these lines after them.
fn asking(id: &str, capabilities: &str, more: &str) -> String {
    format!(
        "api = 1\nid = \"{id}\"\nname = \"{id}\"\nversion = \"1.0.0\"\nrun = \"external\"\n\
         capabilities = [{capabilities}]\n{more}"
    )
}

/// Gives the host turns until it has seen a link end. A program another test starts at that moment has
/// a copy of the plugin's socket until it runs, and the link lasts as long. The host refuses a second
/// one until then.
#[track_caller]
fn ended(host: &mut Host, seen: impl Fn() -> bool) {
    for _ in 0..500 {
        host.turn(Duration::from_millis(10));
        if seen() {
            return;
        }
    }
    panic!("the host didn't see the link end");
}

/// The plugin's link, once it said hello and heard the host's.
fn linked(host: &mut Host, context: &Context, id: &str) -> Connection {
    let plugin = connect(context, id);
    plugin.send(&plugin_hello_packet(id), &[]).unwrap();
    assert!(matches!(heard(host, &plugin), GuesthouseMessage::Hello(_)));
    plugin
}

#[test]
fn one_plugin_at_a_time_watches_the_screen_on_a_machine_that_serves_it_a_mirror() {
    use crate::plugins::link::Listener;
    let scratch = Scratch::new();
    let context = context(&scratch);
    let machine = running_machine(&context);
    assert!(!crate::plugins::wants_mirror(&context, &machine));
    agreed(&context, &machine, &asking("first", "\"watch-screen\"", ""), None, &scratch);
    agreed(&context, &machine, &asking("second", "\"watch-screen\"", ""), None, &scratch);
    assert!(crate::plugins::wants_mirror(&context, &machine), "the next start serves a mirror");
    let mut host = Host::new(&context, machine);
    let first = linked(&mut host, &context, "first");
    let second = linked(&mut host, &context, "second");

    first.send(&Request::WatchScreen.packet(1), &[]).unwrap();
    let (answer, _) = answered(&mut host, &first);
    assert_eq!(answer.error, "The machine serves its mirror from its next start.");
    let daemon = Listener::bind(&context.run_folder(None).join("mirror.sock")).unwrap();
    first.send(&Request::WatchScreen.packet(2), &[]).unwrap();
    let (answer, mut fds) = answered(&mut host, &first);
    assert_eq!((answer.ok, answer.resources, fds.len()), (true, 1, 1));
    let mirror = std::os::unix::net::UnixDatagram::from(fds.remove(0));
    mirror.send(b"GHFR").unwrap();
    let (_, there) = daemon.accept().unwrap().expect("the host connected to the mirror");
    assert!(matches!(there.receive().unwrap(), Received::Packet(bytes) if bytes == b"GHFR"));

    // The daemon can close a host-memory mirror when a GPU viewer arrives. Only the
    // current holder can request a new frame socket until it releases its plugin link.
    drop(there);
    drop(mirror);
    second.send(&Request::WatchScreen.packet(3), &[]).unwrap();
    let (answer, _) = answered(&mut host, &second);
    assert_eq!(answer.error, "first watches the screen, and one plugin watches it at a time.");
    first.send(&Request::WatchScreen.packet(4), &[]).unwrap();
    let (answer, mut fds) = answered(&mut host, &first);
    assert_eq!((answer.ok, answer.resources, fds.len()), (true, 1, 1));
    let retry = std::os::unix::net::UnixDatagram::from(fds.remove(0));
    retry.send(b"retry").unwrap();
    let (_, replacement) = daemon.accept().unwrap().expect("the holder reconnected");
    assert!(matches!(replacement.receive().unwrap(), Received::Packet(bytes) if bytes == b"retry"));

    drop(first);
    ended(&mut host, || !read_state(&context.notes_folder(None)).plugins["first"].connected);
    second.send(&Request::WatchScreen.packet(5), &[]).unwrap();
    let (answer, fds) = answered(&mut host, &second);
    assert_eq!((answer.ok, fds.len()), (true, 1), "the first let go with its link");
    host.end();
}

#[test]
fn a_plugin_moves_the_vcpus_as_pin_does_a_few_times_a_minute() {
    let scratch = Scratch::new();
    let context = context(&scratch);
    let machine = running_machine(&context);
    agreed(&context, &machine, &asking("mover", "\"move-vcpus\"", ""), None, &scratch);
    let mut host = Host::new(&context, machine);
    let plugin = linked(&mut host, &context, "mover");
    plugin.send(&Request::MoveVcpus { to: "9000-9001".into() }.packet(1), &[]).unwrap();
    let (answer, _) = answered(&mut host, &plugin);
    assert_eq!(answer.error, "\"9000-9001\" is not CPUs this PC could have.");
    for asked in 2..=super::requests::MOST_ASKS as u64 {
        plugin.send(&Request::MoveVcpus { to: "all".into() }.packet(asked), &[]).unwrap();
        let (answer, _) = answered(&mut host, &plugin);
        // The test machine has no live QEMU.
        assert!(answer.error.starts_with("The vCPUs of Win 11 were not moved: "), "{}", answer.error);
    }
    plugin.send(&Request::MoveVcpus { to: "all".into() }.packet(99), &[]).unwrap();
    let (answer, _) = answered(&mut host, &plugin);
    assert!(answer.error.contains("in the last minute"), "{}", answer.error);
    context.clock.sleep(Duration::from_secs(60));
    plugin.send(&Request::MoveVcpus { to: "all".into() }.packet(100), &[]).unwrap();
    let (answer, _) = answered(&mut host, &plugin);
    assert!(!answer.error.contains("last minute"), "a minute on, it may ask again");
    host.end();
}

#[test]
fn a_plugin_gives_the_machine_only_the_usb_devices_its_list_matches() {
    use crate::monitor::stand_in::RecordingMonitor;
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;
    let scratch = Scratch::new();
    let mut context = context(&scratch);
    let monitor = Arc::new(RecordingMonitor::answering(Some(json!({"return": {}}))));
    context.monitor = monitor.clone();
    context.usb_devices = scratch.path("usb");
    context.usb_nodes = scratch.path("nodes");
    for (name, bus, address, vendor, product, title, interface) in [
        ("2-2", 2, 9, "abcd", "0001", "Gadget", "ff"),
        ("1-2", 1, 3, "046d", "c54d", "Receiver", "03"),
        ("1-3", 1, 4, "1234", "5678", "Other", "ff"),
    ] {
        let fields = [
            ("busnum", bus.to_string()),
            ("devnum", address.to_string()),
            ("idVendor", vendor.to_owned()),
            ("idProduct", product.to_owned()),
            ("product", title.to_owned()),
            ("bDeviceClass", "00".to_owned()),
        ];
        for (field, value) in fields {
            scratch.write(&format!("usb/{name}/{field}"), format!("{value}\n"));
        }
        scratch.write(&format!("usb/{name}:1.0/bInterfaceClass"), format!("{interface}\n"));
        scratch.write(&format!("usb/{name}:1.0/bInterfaceProtocol"), "01\n");
        let node = scratch.write(&format!("nodes/{bus:03}/{address:03}"), "");
        fs::set_permissions(&node, fs::Permissions::from_mode(0o666)).unwrap();
    }
    let machine = running_machine(&context);
    let list = "[[usb_devices]]\nmatch = \"abcd:0001\"\n[[usb_devices]]\nmatch = \"046d:*\"\n";
    agreed(&context, &machine, &asking("pads", "\"usb-devices\"", list), None, &scratch);
    let mut host = Host::new(&context, machine);
    let plugin = linked(&mut host, &context, "pads");

    plugin.send(&Request::UsbList.packet(1), &[]).unwrap();
    let (answer, _) = answered(&mut host, &plugin);
    let ids: Vec<(String, bool)> =
        answer.devices.unwrap().into_iter().map(|device| (device.id, device.attached)).collect();
    assert_eq!(ids, [("usb-1-3".to_owned(), false), ("usb-2-9".to_owned(), false)]);
    let mut ask = |request: Request, asked: u64| {
        plugin.send(&request.packet(asked), &[]).unwrap();
        answered(&mut host, &plugin).0
    };
    let answer = ask(Request::UsbAttach { device: "usb-1-4".into() }, 2);
    assert_eq!(answer.error, "Other (1234:5678) is not on the plugin's list of USB devices.");
    let answer = ask(Request::UsbAttach { device: "usb-1-3".into() }, 3);
    assert!(answer.error.starts_with("This PC is using Receiver: keyboard."), "{}", answer.error);
    let answer = ask(Request::UsbAttach { device: "usb-9-9".into() }, 4);
    assert_eq!(answer.error, "No USB device \"usb-9-9\" is plugged in.");
    assert!(monitor.asked().iter().all(|command| command.name == "qom-list"), "QEMU was asked nothing");
    let answer = ask(Request::UsbAttach { device: "usb-2-9".into() }, 5);
    assert!(answer.ok, "{}", answer.error);
    assert!(monitor.asked().iter().any(|command| command.name == "device_add"));
    monitor.set_answer(Some(json!({"return": [{"name": "usb-2-9", "type": "child<usb-host>"}]})));
    let answer = ask(Request::UsbDetach { device: "usb-2-9".into() }, 6);
    assert!(answer.ok, "{}", answer.error);
    let last = monitor.asked().pop().unwrap();
    assert_eq!((last.name.as_str(), &last.arguments), ("device_del", &json!({"id": "usb-2-9"})));
    drop(ask);
    host.end();
}

#[test]
fn a_plugin_opens_the_machines_screen_on_the_monitor_it_names() {
    let scratch = Scratch::new();
    let context = context(&scratch);
    let said = scratch.path("said");
    let screen = format!("#!/bin/sh\necho \"$@\" > {}\n", said.display());
    scratch.program(&format!("program/{}", crate::screen::PROGRAM), &screen);
    let machine = running_machine(&context);
    agreed(&context, &machine, &asking("shower", "\"show-screen\"", ""), None, &scratch);
    let mut host = Host::new(&context, machine);
    let plugin = linked(&mut host, &context, "shower");
    let alone = Request::ShowScreen { fullscreen: false, output: Some("DP-1".into()) };
    plugin.send(&alone.packet(1), &[]).unwrap();
    let (answer, _) = answered(&mut host, &plugin);
    assert_eq!(answer.error, "output names the monitor the screen fills, so it comes with fullscreen.");
    let filling = Request::ShowScreen { fullscreen: true, output: Some("DP-1".into()) };
    plugin.send(&filling.packet(2), &[]).unwrap();
    let (answer, _) = answered(&mut host, &plugin);
    assert!(answer.ok, "{}", answer.error);
    let until = std::time::Instant::now() + Duration::from_secs(5);
    while fs::read_to_string(&said).unwrap_or_default().is_empty() {
        assert!(std::time::Instant::now() < until, "the screen never started");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(fs::read_to_string(&said).unwrap(), "win --fullscreen --output DP-1\n");
    host.end();
}

#[test]
fn the_guest_key_is_delivered_to_the_approved_companion() {
    let scratch = Scratch::new();
    let context = context(&scratch);
    let machine = running_machine(&context);
    scratch.write("download-pair/guest/windows/svc.exe", "svc");
    let manifest = r#"
api = 1
id = "pair"
name = "Pair"
version = "1.0.0"
run = "external"
capabilities = ["guest-install"]
[guest.windows]
version = "1.0.0"
service = "svc.exe"
[guest.windows.sha256]
"svc.exe" = "348c658682ae8701d3e9d21f191872491cf15e6acbb1681770b1cb787c1cf7ff"
"#;
    agreed(&context, &machine, manifest, None, &scratch);
    let mut host = Host::new(&context, machine);
    fs::write(crate::plugins::key_file(&context.notes_folder(None), "pair"), "0123abcd\n").unwrap();
    let plugin = connect(&context, "pair");
    plugin.send(&plugin_hello_packet("pair"), &[]).unwrap();
    let GuesthouseMessage::Hello(hello) = heard(&mut host, &plugin) else { panic!("no hello") };
    assert_eq!(hello.granted, ["guest-install"]);
    assert_eq!(hello.key.as_deref(), Some("0123abcd"));
    host.end();
}

/// Turns of a host whose monitor doesn't answer, each of which could have ended a group.
const UNANSWERED_TURNS: usize = 5;

#[test]
fn usb_provider_accepts_only_a_live_ui_pick_and_expires_the_whole_group() {
    use crate::monitor::stand_in::RecordingMonitor;
    use crate::plugins::provider::{CONTROL, Decision, Pick};
    use crate::usb::usb_devices;
    use std::os::unix::fs::symlink;
    let scratch = Scratch::new();
    let mut ctx = context(&scratch);
    let nothing_attached = Some(serde_json::json!({"return":[]}));
    let monitor = Arc::new(RecordingMonitor::answering(nothing_attached.clone()));
    ctx.monitor = monitor.clone();
    ctx.usb_devices = scratch.path("usb");
    ctx.paths.binaries = scratch.path("bin");
    let exe = std::env::current_exe().unwrap();
    fs::create_dir_all(&ctx.paths.binaries).unwrap();
    symlink(&exe, ctx.paths.binary("guesthouse")).unwrap();
    let proc = ctx.processes.join(std::process::id().to_string());
    fs::create_dir_all(&proc).unwrap();
    let machine = running_machine(&ctx);
    for (file, value) in [
        ("busnum", "1"),
        ("devnum", "7"),
        ("idVendor", "1234"),
        ("idProduct", "abcd"),
        ("product", "Private"),
        ("bDeviceClass", "00"),
    ] {
        scratch.write(&format!("usb/1-1/{file}"), value);
    }
    scratch.write("usb/1-1:1.0/bInterfaceClass", "ff");
    agreed(
        &ctx,
        &machine,
        &asking(
            "sensor",
            "\"usb-provider\"",
            "[[usb_profile]]\nid=\"info\"\nname=\"Sensor\"\nslots=[{role=\"info\",match=\"1234:abcd\"}]\n",
        ),
        None,
        &scratch,
    );
    agreed(&ctx, &machine, EXTERNAL, None, &scratch);
    let mut host = Host::new(&ctx, machine.clone());
    let plugin = linked(&mut host, &ctx, "sensor");
    let other = linked(&mut host, &ctx, "watcher");
    let notes = ctx.notes_folder(None);
    let offer = || read_state(&notes).usb["sensor"].clone();
    assert!(!read_state(&notes).usb.contains_key("watcher"));
    assert!(matches!(plugin.receive(), Ok(Received::Nothing)));
    let device = usb_devices(&ctx).pop().unwrap();
    let mut choice = Decision {
        machine: machine.id.clone(),
        plugin: "sensor".into(),
        generation: offer().generation,
        profile: Some("info".into()),
        picks: vec![Pick::from_device(&device, None).unwrap()],
    };
    let submit = |host: &mut Host, choice: &Decision| {
        let ui = Connection::connect(&notes.join(super::super::FOLDER).join(CONTROL)).unwrap();
        ui.send(&serde_json::to_vec(choice).unwrap(), &[]).unwrap();
        host.turn(Duration::ZERO);
        matches!(ui.receive(),Ok(Received::Packet(bytes)) if bytes==b"ok")
    };
    // A peer with this uid but without the app executable cannot share.
    assert!(!submit(&mut host, &choice));
    symlink(&exe, proc.join("exe")).unwrap();
    let mut stale = choice.clone();
    stale.picks[0].instance += 1;
    assert!(!submit(&mut host, &stale));
    assert!(submit(&mut host, &choice));
    assert!(!submit(&mut host, &choice));
    let GuesthouseMessage::UsbGroup(start) = heard(&mut host, &plugin) else { panic!("no group") };
    assert_eq!(start.members[0].vendor, 0x1234);
    assert_eq!(start.members[0].interface_classes, [255]);
    assert!(!String::from_utf8(start.packet()).unwrap().contains("Private"));
    assert!(matches!(other.receive(), Ok(Received::Nothing)));
    let stop = Decision { generation: offer().generation, profile: None, picks: vec![], ..choice.clone() };
    std::thread::scope(|scope| {
        let request = scope.spawn(|| crate::plugins::provider::decide(&ctx, &machine, &stop));
        for _ in 0..100 {
            host.turn(Duration::from_millis(10));
            if request.is_finished() {
                break;
            }
        }
        request.join().unwrap().unwrap();
    });
    let GuesthouseMessage::UsbGroup(stopped) = heard(&mut host, &plugin) else { panic!("no stop") };
    assert!(stopped.members.is_empty());
    assert_eq!(stopped.key, start.key);
    assert!(offer().ended.is_none(), "a stop the user chose needs no reason");
    choice.generation = offer().generation;
    assert!(submit(&mut host, &choice));
    assert_eq!(heard(&mut host, &plugin), GuesthouseMessage::UsbGroup(start));
    // A monitor that doesn't answer keeps the group, and a later look that knows the device is gone
    // ends it, with the reason for the app.
    monitor.set_answer(None);
    ctx.clock.sleep(Duration::from_secs(2));
    let asked = monitor.asked().len();
    for _ in 0..UNANSWERED_TURNS {
        host.turn(Duration::from_millis(10));
    }
    assert!(monitor.asked().len() > asked, "the host looked again");
    assert!(matches!(plugin.receive(), Ok(Received::Nothing)));
    assert_eq!(offer().active.as_deref(), Some("info"));
    fs::rename(scratch.path("usb/1-1"), scratch.path("gone")).unwrap();
    ctx.clock.sleep(Duration::from_secs(2));
    assert_eq!(heard(&mut host, &plugin), GuesthouseMessage::UsbGroup(stopped));
    assert!(offer().active.is_none());
    assert_eq!(offer().ended.as_deref(), Some(crate::usb::Ended::Gone.reason()));
    monitor.set_answer(nothing_attached);
    fs::rename(scratch.path("gone"), scratch.path("usb/1-1")).unwrap();
    choice.generation = offer().generation;
    drop(plugin);
    ended(&mut host, || !read_state(&notes).usb.contains_key("sensor"));
    let _again = linked(&mut host, &ctx, "sensor");
    assert!(!submit(&mut host, &choice));
    assert!(offer().active.is_none());
}

fn memory_request(host: &mut Host, plugin: &Connection, id: u64) -> Answer {
    plugin.send(&Request::MemoryStatus.packet(id), &[]).unwrap();
    let (answer, resources) = answered(host, plugin);
    assert_eq!(answer.id, id);
    assert!(resources.is_empty());
    answer
}

#[test]
fn memory_status_is_granted_per_plugin_and_reads_this_run_in_its_cgroup() {
    use crate::agent::stand_in::ScriptedAgent;
    use crate::host::GIB;
    use guesthouse_plugins_core::link::HostMemory;

    let scratch = Scratch::new();
    let mut context = context(&scratch);
    let agent = Arc::new(ScriptedAgent::answering(&["7340032 1048576\r\n"]));
    context.agent = agent.clone();
    let mut machine = running_machine(&context);
    machine.ram_gib = 4;
    machine.automatic_ram = true;
    machine.save(&context).unwrap();
    crate::agent::make_token(&context, &machine).unwrap();
    scratch.write("proc/self/cgroup", "0::/apps\n");
    scratch.write("groups/apps/memory.max", (16 * GIB).to_string());
    scratch.write("groups/apps/memory.current", (11 * GIB).to_string());
    scratch.write(
        "mountinfo",
        format!("26 25 0:23 / {} rw - cgroup2 cgroup2 rw\n", scratch.path("groups").display()),
    );
    agreed(&context, &machine, EXTERNAL, None, &scratch);
    agreed(&context, &machine, &asking("reader", "\"memory-status\"", ""), None, &scratch);
    let mut host = Host::new(&context, machine);
    let watcher = linked(&mut host, &context, "watcher");
    let plugin = linked(&mut host, &context, "reader");
    let denied = memory_request(&mut host, &watcher, 1);
    assert!(denied.error.contains("not granted memory-status") && denied.memory.is_none());
    assert!(agent.requests.lock().unwrap().is_empty());

    let first = memory_request(&mut host, &plugin, 2).memory.unwrap();
    assert_eq!(
        first.host,
        HostMemory { total_bytes: 16 * GIB, available_bytes: 5 * GIB, boot_bytes: 8 * GIB }
    );
    assert_eq!(first.guest, None);
    host.memory.collect_query();
    let guest = memory_request(&mut host, &plugin, 3).memory.unwrap().guest.unwrap();
    assert_eq!((guest.total_bytes, guest.available_bytes), (7 * GIB, GIB));
    context.clock.sleep(Duration::from_secs(2));
    let next = memory_request(&mut host, &plugin, 4).memory.unwrap();
    assert_eq!(next.guest.unwrap().age_ms, 2000);
    assert_eq!(agent.requests.lock().unwrap().len(), 1);
    assert!(memory_request(&mut host, &watcher, 5).memory.is_none());

    // The same PID can belong to a different run before the next lifecycle check.
    crate::process_stat::stand_in::write_stat(&context, QEMU_PID, 'S', 8888);
    assert!(!memory_request(&mut host, &plugin, 6).ok);
    host.look_again();
    assert!(memory_request(&mut host, &plugin, 7).memory.unwrap().guest.is_none());
    host.memory.collect_query();
    for id in 6..=super::requests::MOST_ASKS as u64 {
        assert!(memory_request(&mut host, &plugin, id + 2).ok);
    }
    assert!(memory_request(&mut host, &plugin, 99).error.contains("in the last minute"));
    assert_eq!(agent.requests.lock().unwrap().len(), 2);
    host.end();
}

#[test]
fn memory_status_requires_host_counts_and_this_machines_running_qemu() {
    let scratch = Scratch::new();
    let context = context(&scratch);
    let machine = running_machine(&context);
    agreed(&context, &machine, &asking("reader", "\"memory-status\"", ""), None, &scratch);
    let mut host = Host::new(&context, machine);
    let plugin = linked(&mut host, &context, "reader");
    fs::write(&context.meminfo, "MemTotal: 4096 kB\nSwapFree: 9000 kB\n").unwrap();
    let missing = memory_request(&mut host, &plugin, 1);
    assert!(!missing.ok && missing.memory.is_none());
    fs::write(&context.meminfo, "MemTotal: 4096 kB\nMemAvailable: 0 kB\nSwapFree: 9000 kB\n").unwrap();
    assert_eq!(memory_request(&mut host, &plugin, 2).memory.unwrap().host.available_bytes, 0);
    let file = context.processes.join(QEMU_PID.to_string()).join("cmdline");
    let words = fs::read_to_string(&file).unwrap();
    for changed in [
        words.replace("8G", "unknown"),
        words.replace("win.qcow2", "other.qcow2"),
        words.replace("qmp.sock", "other.sock"),
    ] {
        fs::write(&file, changed).unwrap();
        let answer = memory_request(&mut host, &plugin, 3);
        assert!(!answer.ok && answer.memory.is_none());
    }
    host.end();
}

#[test]
fn windows_can_report_more_than_boot_on_a_machine_with_a_hot_add_range() {
    use crate::agent::stand_in::ScriptedAgent;
    use crate::host::GIB;
    let scratch = Scratch::new();
    let mut context = context(&scratch);
    context.agent = Arc::new(ScriptedAgent::answering(&["6989124 2899072\r\n"]));
    let machine = running_machine(&context);
    let cmd = context.processes.join(QEMU_PID.to_string()).join("cmdline");
    let words = fs::read_to_string(&cmd).unwrap().replace("8G", "6G,slots=24,maxmem=14G");
    fs::write(&cmd, &words).unwrap();
    crate::agent::make_token(&context, &machine).unwrap();
    agreed(&context, &machine, &asking("reader", "\"memory-status\"", ""), None, &scratch);
    let mut host = Host::new(&context, machine);
    let plugin = linked(&mut host, &context, "reader");
    assert!(memory_request(&mut host, &plugin, 1).memory.unwrap().guest.is_none());
    host.memory.collect_query();
    let reading = memory_request(&mut host, &plugin, 2).memory.unwrap();
    assert_eq!(reading.host.boot_bytes, 6 * GIB);
    assert_eq!(reading.guest.expect("valid hot-add reading").total_bytes, 6989124 * 1024);
    // A missing, invalid or smaller limit must still reject the same cached reading.
    for option in ["6G", "6G,maxmem=invalid", "6G,maxmem=6G"] {
        fs::write(&cmd, words.replace("6G,slots=24,maxmem=14G", option)).unwrap();
        assert!(memory_request(&mut host, &plugin, 3).memory.unwrap().guest.is_none());
    }
    host.end();
}
