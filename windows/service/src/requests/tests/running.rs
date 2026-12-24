//! A machine from its start to its end, and who is told of it.

use super::*;

#[test]
fn a_machine_starts_stops_and_only_then_is_deleted() {
    let setup = setup("lifecycle", Pretend::default());
    let service = &setup.service;
    ask(service, Request::Create { machine: new_machine(&setup, "win") });
    assert_eq!(ask(service, Request::Start { name: "win".into() }), [Answer::Ok]);
    wait_for(service, "win", State::Running);
    assert!(matches!(
        ask(service, Request::Start { name: "win".into() }).as_slice(),
        [Answer::Refused { .. }]
    ));
    assert!(matches!(
        ask(service, Request::Delete { name: "win".into() }).as_slice(),
        [Answer::Refused { .. }]
    ));
    assert_eq!(service.work.booted.lock().unwrap()[0].name, "guesthouse-win");
    assert_eq!(service.work.booted.lock().unwrap()[0].console_access, ["S-1-5-21-1-2-3-1001"]);

    assert_eq!(ask(service, Request::Stop { name: "win".into() }), [Answer::Ok]);
    wait_for(service, "win", State::Off);
    assert_eq!(status(service)[0].address.as_deref(), Some("172.29.1.2"));
    assert!(matches!(
        ask(service, Request::Stop { name: "win".into() }).as_slice(),
        [Answer::Refused { .. }]
    ));
    assert_eq!(
        ask(service, Request::Account { name: "win".into() }),
        [Answer::Account { user: "guesthouse".into(), password: "secret".into() }]
    );
    assert_eq!(ask(service, Request::Delete { name: "win".into() }), [Answer::Ok]);
    assert!(status(service).is_empty());
    assert!(!service.machines().store.folder("win").exists());
}

/// The console's pipe is named afresh by each boot, and listed only while the machine runs.
#[test]
fn a_machines_console_is_listed_by_the_name_its_boot_gave_and_only_while_it_runs() {
    let setup = setup("console", Pretend::default());
    let service = &setup.service;
    ask(service, Request::Create { machine: new_machine(&setup, "win") });
    assert_eq!(status(service)[0].console_pipe, None);
    for boot in 1..=2 {
        assert_eq!(ask(service, Request::Start { name: "win".into() }), [Answer::Ok]);
        wait_for(service, "win", State::Running);
        let pipe = format!(r"\\.\pipe\guesthouse-win-{boot}-console");
        assert_eq!(status(service)[0].console_pipe.as_deref(), Some(pipe.as_str()));
        assert_eq!(ask(service, Request::Stop { name: "win".into() }), [Answer::Ok]);
        wait_for(service, "win", State::Off);
        assert_eq!(status(service)[0].console_pipe, None);
    }
}

#[test]
fn a_watcher_gets_what_happened_and_what_happens_until_it_goes() {
    let setup = setup("watch", Pretend::default());
    let service = Arc::clone(&setup.service);
    ask(&service, Request::Create { machine: new_machine(&setup, "win") });
    let (answers, received) = channel();
    let watching = Arc::clone(&service);
    let watcher = thread::spawn(move || {
        watching.answer(
            Request::Watch { name: "win".into() },
            &mut Window { answers, readable: true, gone: false },
        );
    });
    assert_eq!(received.recv().unwrap(), Answer::Event { event: Event::State(State::Installing) });
    ask(&service, Request::Start { name: "win".into() });
    let running = Answer::Event { event: Event::State(State::Running) };
    while received.recv_timeout(Duration::from_secs(2)).unwrap() != running {}
    // The window closes its end: the watch ends with the next event.
    drop(received);
    ask(&service, Request::Stop { name: "win".into() });
    watcher.join().unwrap();
}

#[test]
fn a_linux_guest_is_given_a_copy_of_its_installer() {
    let root = std::env::temp_dir().join(format!("gh-requests-iso-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let iso = root.join("ubuntu.iso");
    fs::write(&iso, b"ubuntu").unwrap();
    let setup = setup("installer", Pretend { linux_installer: Some(iso.clone()), ..Pretend::default() });
    ask(&setup.service, Request::Create { machine: new_machine(&setup, "ubuntu") });
    let store = &setup.service.machines().store;
    let record = Record::load(&store.disk("ubuntu")).unwrap();
    assert_eq!(record.installer.as_deref(), Some(store.installer("ubuntu").as_path()));
    assert_eq!(fs::read(store.installer("ubuntu")).unwrap(), b"ubuntu");
    assert_eq!(status(&setup.service)[0].system, System::Linux);

    // Once it has installed, the copy goes at the next start.
    Record { installed: true, ..record }.save(&store.disk("ubuntu")).unwrap();
    ask(&setup.service, Request::Start { name: "ubuntu".into() });
    assert!(!store.installer("ubuntu").exists());
    ask(&setup.service, Request::Stop { name: "ubuntu".into() });
    wait_for(&setup.service, "ubuntu", State::Off);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn machines_left_running_are_ended_when_the_service_starts_and_stops() {
    let setup = setup("leftover", Pretend::default());
    ask(&setup.service, Request::Create { machine: new_machine(&setup, "win") });
    let again = Service::new(setup.service.machines().store.clone(), Pretend::default());
    assert_eq!(*again.work.ended.lock().unwrap(), ["guesthouse-win"]);

    ask(&again, Request::Start { name: "win".into() });
    wait_for(&again, "win", State::Running);
    again.stop_all(Duration::from_secs(2), Stops::Alone);
    assert!(again.machines().lock()["win"].idle(), "asked to shut down, it did");
}

#[test]
fn a_machine_is_ended_only_while_it_runs_and_has_a_screen_only_once_its_guest_says() {
    let setup = setup("end", Pretend::default());
    let service = &setup.service;
    ask(service, Request::Create { machine: new_machine(&setup, "win") });
    assert!(matches!(ask(service, Request::End { name: "win".into() }).as_slice(), [Answer::Refused { .. }]));
    assert!(matches!(
        ask(service, Request::Screen { name: "win".into() }).as_slice(),
        [Answer::Refused { .. }]
    ));
    ask(service, Request::Start { name: "win".into() });
    wait_for(service, "win", State::Running);
    assert_eq!(ask(service, Request::End { name: "win".into() }), [Answer::Ok]);
    assert_eq!(*service.work.ended.lock().unwrap(), ["guesthouse-win"]);
    ask(service, Request::Stop { name: "win".into() });
    wait_for(service, "win", State::Off);
}
