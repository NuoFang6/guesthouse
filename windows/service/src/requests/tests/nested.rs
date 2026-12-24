use super::*;

#[test]
fn a_machine_has_no_camera_until_it_is_asked_for_and_its_file_says_nothing_of_it() {
    let setup = setup("camera", Pretend::default());
    let service = &setup.service;
    ask(service, Request::Create { machine: new_machine(&setup, "win") });
    assert!(!status(service)[0].camera);
    let kept = |service: &Arc<Service<Pretend>>| {
        serde_json::to_value(&service.machines().store.load()[0].1).unwrap()["camera"].as_bool()
    };
    assert_eq!(kept(service), None);
    let on = MachineSettings { camera: true, ..hardware(8192, Card::Default) };
    assert_eq!(change(service, on), [Answer::Ok]);
    assert_eq!((status(service)[0].camera, kept(service)), (true, Some(true)));
    assert_eq!(ask(service, Request::Start { name: "win".into() }), [Answer::Ok]);
    wait_for(service, "win", State::Running);
    assert!(service.work.booted.lock().unwrap()[0].camera);
    ask(service, Request::Stop { name: "win".into() });
    wait_for(service, "win", State::Off);
}

#[test]
fn nested_virtualization_is_off_until_asked_for_and_reaches_the_next_boot() {
    let setup = setup("nested", Pretend::default());
    let service = &setup.service;
    ask(service, Request::Create { machine: new_machine(&setup, "win") });
    assert!(!status(service)[0].nested_virtualization);
    let on = MachineSettings { nested_virtualization: true, ..hardware(8192, Card::Default) };
    assert_eq!(change(service, on), [Answer::Ok]);
    assert!(status(service)[0].nested_virtualization);
    assert!(service.machines().store.load()[0].1.nested_virtualization, "kept on disk");
    assert_eq!(ask(service, Request::Start { name: "win".into() }), [Answer::Ok]);
    wait_for(service, "win", State::Running);
    assert!(service.work.booted.lock().unwrap()[0].nested_virtualization);
    ask(service, Request::Stop { name: "win".into() });
    wait_for(service, "win", State::Off);
}
