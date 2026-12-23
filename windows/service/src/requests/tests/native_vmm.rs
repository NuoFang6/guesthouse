use super::*;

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
