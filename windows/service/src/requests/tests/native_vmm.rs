use super::network::{log, net, problems, start_and_run, stop, wait_net};
use super::places::refused_with;
use super::remote_view::{info, refused, share, windows_machine};
use super::*;
use guesthouse_control::Forward;
use guesthouse_host_windows::firmware_state::{of_hyper_v, variables};
use guesthouse_host_windows::native_vmm::tpm_state;
use guesthouse_remote_view_core::share::ShareState;

fn native() -> MachineSettings {
    MachineSettings { vmm_backend: VmmBackend::Native, ..hardware(8192, Card::Default) }
}

fn has_it() -> Pretend {
    Pretend { native_vmm: NativeVmm { available: true, reason: None }, ..Pretend::default() }
}

fn status_of_it(service: &Arc<Service<Pretend>>) -> NativeVmm {
    match ask(service, Request::Status).pop() {
        Some(Answer::Status { native_vmm, .. }) => native_vmm,
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_machine_is_on_hyper_v_until_the_other_is_chosen_and_boots_on_what_it_has() {
    let setup = setup("native", has_it());
    let service = &setup.service;
    assert!(status_of_it(service).available);
    ask(service, Request::Create { machine: new_machine(&setup, "win") });
    let run = || {
        assert_eq!(ask(service, Request::Start { name: "win".into() }), [Answer::Ok]);
        wait_for(service, "win", State::Running);
        ask(service, Request::Stop { name: "win".into() });
        wait_for(service, "win", State::Off);
        service.work.booted.lock().unwrap().last().unwrap().clone()
    };
    assert_eq!(status(service)[0].vmm_backend, VmmBackend::HyperV);
    let before = run();
    assert_eq!(before.vmm_backend, VmmBackend::HyperV);

    assert_eq!(change(service, native()), [Answer::Ok]);
    assert_eq!(status(service)[0].vmm_backend, VmmBackend::Native);
    assert_eq!(service.machines().store.load()[0].1.vmm_backend, VmmBackend::Native, "kept on disk");
    assert_eq!(run(), BootSettings { vmm_backend: VmmBackend::Native, ..before.clone() });

    assert_eq!(change(service, hardware(8192, Card::Default)), [Answer::Ok]);
    assert_eq!(run(), before, "and back");
}

#[test]
fn a_pc_that_cannot_run_the_vmm_does_not_have_it_turned_on() {
    let reason = "the feature is off".to_owned();
    let without = NativeVmm { available: false, reason: Some(reason.clone()) };
    let setup = setup("native-not", Pretend { native_vmm: without.clone(), ..Pretend::default() });
    let service = &setup.service;
    assert_eq!(status_of_it(service), without);
    ask(service, Request::Create { machine: new_machine(&setup, "win") });
    assert_eq!(change(service, native()), [Answer::Refused { reason }]);
    assert_eq!(status(service)[0].vmm_backend, VmmBackend::HyperV);

    // One that has it from when the PC could still takes other changes, and lets it go.
    service.machines().lock().get_mut("win").unwrap().settings.vmm_backend = VmmBackend::Native;
    assert_eq!(change(service, MachineSettings { memory_mb: 4096, ..native() }), [Answer::Ok]);
    assert_eq!(change(service, hardware(4096, Card::Default)), [Answer::Ok]);
    assert_eq!(status(service)[0].vmm_backend, VmmBackend::HyperV);
}

/// The other would start it with an empty TPM and without its firmware's settings.
#[test]
fn a_machine_that_hyper_v_has_run_is_not_put_on_the_own_vmm() {
    let setup = setup("native-held", has_it());
    let service = &setup.service;
    windows_machine(&setup, "win");
    let disk = service.machines().store.disk("win");
    // As a start on Hyper-V leaves it.
    fs::write(of_hyper_v(&disk), "Hyper-V's").unwrap();
    let reason = refused_with(&change(service, native())).to_owned();
    assert!(reason.contains("only Hyper-V reads") && reason.contains("it stays on Hyper-V"), "{reason}");
    assert_eq!(status(service)[0].vmm_backend, VmmBackend::HyperV);
    assert_eq!(service.machines().store.load()[0].1.vmm_backend, VmmBackend::HyperV);
    // Everything else about it can change.
    assert_eq!(change(service, hardware(4096, Card::Default)), [Answer::Ok]);

    // One that is on it from before is told so by its start, and can be taken off.
    service.machines().lock().get_mut("win").unwrap().settings.vmm_backend = VmmBackend::Native;
    assert_eq!(change(service, native()), [Answer::Ok]);
    assert_eq!(change(service, hardware(8192, Card::Default)), [Answer::Ok]);
    assert_eq!(problems(service, "win"), [""; 0]);
}

/// Taking it off is allowed, as a PC may not be able to run the own VMM any more. What that means is said at once.
#[test]
fn a_machine_taken_off_the_own_vmm_is_told_that_hyper_v_will_not_start_it() {
    let setup = setup("native-off", has_it());
    let service = &setup.service;
    windows_machine(&setup, "win");
    assert_eq!(change(service, native()), [Answer::Ok]);
    // Before it has run there, nothing speaks against it.
    assert_eq!(change(service, hardware(8192, Card::Default)), [Answer::Ok]);
    assert_eq!(problems(service, "win"), [""; 0]);
    assert_eq!(change(service, native()), [Answer::Ok]);

    let disk = service.machines().store.disk("win");
    fs::write(variables(&disk), "variables").unwrap();
    fs::write(tpm_state(&disk), "keys").unwrap();
    assert_eq!(change(service, hardware(8192, Card::Default)), [Answer::Ok]);
    let told = problems(service, "win");
    assert!(told.len() == 1 && told[0].contains("Windows would find an empty TPM"), "{told:?}");
    assert!(told[0].contains("Turn on Native Backend"), "{told:?}");
    // And back again, as nothing has run it since.
    assert_eq!(change(service, native()), [Answer::Ok]);
    assert_eq!(problems(service, "win").len(), 1);
}

#[test]
fn its_vmm_makes_its_forwards_and_windows_is_told_of_none() {
    let setup = setup("native-forwards", has_it());
    let service = &setup.service;
    ask(service, Request::Create { machine: new_machine(&setup, "win") });
    let web = Forward { host_port: 8080, guest_port: 80 };
    let forwards = vec![web, Forward { host_port: 8081, guest_port: 81 }];
    let both = forwards.clone();
    let on_native = MachineSettings { forwards: forwards.clone(), ..native() };
    assert_eq!(change(service, on_native.clone()), [Answer::Ok]);
    start_and_run(service, "win");
    // Long enough for Windows to have been asked, as the guest has said its address by now.
    thread::sleep(Duration::from_millis(400));
    assert_eq!(net(service).calls, [""; 0]);
    // The start says which of them it makes, once it has made sure that nothing else stops it.
    assert_eq!(problems(service, "win"), [""; 0]);
    let told = |event: &Event| matches!(event, Event::Note(said) if said.contains("leads to"));
    assert!(!log(service, "win").iter().any(told));
    stop(service, "win");

    // It makes none where there is no network, or where the guest has an address of its own on one.
    assert_eq!(change(service, MachineSettings { network: false, ..on_native }), [Answer::Ok]);
    start_and_run(service, "win");
    stop(service, "win");
    // Windows makes Hyper-V's, so that boot is told of none.
    let on_hyper_v = MachineSettings { forwards, ..hardware(8192, Card::Default) };
    assert_eq!(change(service, on_hyper_v), [Answer::Ok]);
    start_and_run(service, "win");
    wait_net(service, |net| net.proxies.len() == 2);
    stop(service, "win");
    let booted = service.work.booted.lock().unwrap();
    assert_eq!(booted.iter().map(|boot| boot.forwards.clone()).collect::<Vec<_>>(), [both, vec![], vec![]]);
}

/// It shows the picture itself, so a setup that stops to ask something can be seen and answered.
#[test]
fn windows_can_be_watched_while_it_sets_itself_up_on_the_own_vmm() {
    let setup = setup("native-setup", has_it());
    let service = &setup.service;
    ask(service, Request::Create { machine: new_machine(&setup, "win") });
    ask(service, Request::SetAllowMcp { name: "win".into(), on: true });
    let name = || "win".to_owned();
    let screens = || {
        start_and_run(service, "win");
        let requests = [
            Request::View { name: name() },
            Request::McpScreen { name: name() },
            Request::CapturePreview { name: name() },
        ];
        let answers = requests.map(|request| ask(service, request).remove(0));
        stop(service, "win");
        answers.map(|answer| !matches!(answer, Answer::Refused { .. }))
    };
    assert_eq!(screens(), [false; 3], "on Hyper-V it has no card yet");
    assert_eq!(change(service, native()), [Answer::Ok]);
    assert_eq!(screens(), [true; 3]);
    assert!(!status(service)[0].set_up);
}

#[test]
fn remote_desktop_goes_by_a_forward_on_the_own_vmm() {
    let net = FakeNet::with(|net| net.busy = vec![13390]);
    let setup = setup("native-desktop", Pretend { net, ..has_it() });
    let service = &setup.service;
    ask(service, Request::Create { machine: new_machine(&setup, "win") });
    let desktop_of = |settings: MachineSettings| {
        assert_eq!(change(service, settings), [Answer::Ok]);
        start_and_run(service, "win");
        service.machines().tell("win", Event::Report("address: 10.0.2.15".into()));
        let answer = ask(service, Request::RemoteDesktop { name: "win".into() });
        stop(service, "win");
        answer
    };
    let desktop = |forwards: Vec<Forward>| desktop_of(MachineSettings { forwards, ..native() });
    let web = Forward { host_port: 8080, guest_port: 80 };
    let without = desktop(vec![web]);
    let without = refused_with(&without);
    assert!(without.contains("needs a port forward to 3389"), "{without}");
    let to_it = |host_port| Forward { host_port, guest_port: 3389 };
    let there = [Answer::RemoteDesktop { address: "127.0.0.1".into(), port: 13389 }];
    assert_eq!(desktop(vec![web, to_it(13389)]), there);
    // Only by one that the VMM has, which left out the port that something else is using.
    let left_out = desktop(vec![to_it(13390)]);
    let left_out = refused_with(&left_out);
    assert!(left_out.starts_with("This PC's port 13390 isn't forwarded to win now."), "{left_out}");
    assert_eq!(desktop(vec![to_it(13390), to_it(13389)]), there);
    let no_network = MachineSettings { network: false, forwards: vec![to_it(13389)], ..native() };
    let no_network = desktop_of(no_network);
    assert!(refused_with(&no_network).contains("has no network"), "{no_network:?}");
}

/// What passes other devices on to a guest looks for it on Hyper-V's network, where this one isn't.
#[test]
fn other_devices_do_not_view_a_machine_on_the_own_vmm() {
    let setup = setup("native-view", has_it());
    let service = &setup.service;
    windows_machine(&setup, "win");
    assert_eq!(change(service, native()), [Answer::Ok]);
    let reason = refused(share(service, "win", Some(true)));
    assert!(reason.contains("Native Backend"), "{reason}");
    assert_eq!(change(service, hardware(8192, Card::Default)), [Answer::Ok]);
    assert_eq!(info(share(service, "win", Some(true))).state, ShareState::Starting, "on, once it runs");

    // It can be on from before, and then the machine's start is told, and it can still be turned off.
    assert_eq!(change(service, native()), [Answer::Ok]);
    start_and_run(service, "win");
    assert!(service.work.booted.lock().unwrap().last().unwrap().remote_view);
    stop(service, "win");
    share(service, "win", Some(false));
    start_and_run(service, "win");
    assert!(!service.work.booted.lock().unwrap().last().unwrap().remote_view);
    stop(service, "win");
}
