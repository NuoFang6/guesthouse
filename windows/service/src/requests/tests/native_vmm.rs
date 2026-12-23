use super::network::{log, net, problems, start_and_run, stop, wait_net};
use super::*;
use guesthouse_control::Forward;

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

#[test]
fn its_vmm_makes_its_forwards_and_windows_is_told_of_none() {
    let setup = setup("native-forwards", Pretend { busy_ports: Mutex::new(vec![8081]), ..has_it() });
    let service = &setup.service;
    ask(service, Request::Create { machine: new_machine(&setup, "win") });
    let web = Forward { host_port: 8080, guest_port: 80 };
    let forwards = vec![web, Forward { host_port: 8081, guest_port: 81 }];
    let on_native = MachineSettings { forwards: forwards.clone(), ..native() };
    assert_eq!(change(service, on_native.clone()), [Answer::Ok]);
    start_and_run(service, "win");
    // Long enough for Windows to have been asked, as the guest has said its address by now.
    thread::sleep(Duration::from_millis(400));
    assert_eq!(net(service).calls, [""; 0]);
    let [problem] = &problems(service, "win")[..] else { panic!("{:?}", problems(service, "win")) };
    assert!(problem.contains("Port 8081"), "{problem}");
    let told =
        |said: &str| log(service, "win").iter().any(|e| matches!(e, Event::Note(n) if n.contains(said)));
    assert!(told("Port 8080 of this PC leads to port 80 of the guest, for this PC alone"));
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
    assert_eq!(
        booted.iter().map(|boot| boot.forwards.clone()).collect::<Vec<_>>(),
        [vec![web], vec![], vec![]]
    );
}
