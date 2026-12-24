//! A machine's shared folders, and its disk's size, as changes and starts check them.

use super::owners::{AN_ADMINISTRATOR, ask_as};
use super::*;

#[test]
fn a_share_the_user_may_not_open_is_refused_on_a_change_but_an_unchanged_one_isnt_checked() {
    let setup = setup("change-share", Pretend::default());
    let service = &setup.service;
    let folder = setup.root.join("shared");
    fs::create_dir_all(&folder).unwrap();
    let share = vec![Share { folder, read_only: false }];
    let machine = NewMachine { shares: share.clone(), ..new_machine(&setup, "win") };
    ask(service, Request::Create { machine });
    let asked_by_another = |hardware: MachineSettings| {
        let (answers, received) = channel();
        let request = Request::Change { name: "win".into(), settings: hardware };
        service.answer(request, &mut Window { answers, readable: false, gone: false });
        received.try_iter().collect::<Vec<_>>()
    };
    let mut other = share.clone();
    other.push(Share { folder: setup.root.clone(), read_only: false });
    assert!(matches!(
        asked_by_another(MachineSettings { shares: other, ..hardware(8192, Card::Default) }).as_slice(),
        [Answer::Refused { .. }]
    ));
    let kept = MachineSettings { shares: share.clone(), network: false, ..hardware(16384, Card::Default) };
    assert_eq!(asked_by_another(kept), [Answer::Ok]);
    assert_eq!((status(service)[0].memory_mb, status(service)[0].network), (16384, false));
    assert_eq!(asked_by_another(hardware(16384, Card::Default)), [Answer::Ok], "a share can always go");
    assert_eq!(status(service)[0].shares, []);
}

#[test]
fn a_machine_shares_several_folders_and_one_gone_leaves_its_slot_empty() {
    let setup = setup("several-shares", Pretend::default());
    let service = &setup.service;
    let folders: Vec<PathBuf> = ["a", "b", "c"].iter().map(|name| setup.root.join(name)).collect();
    for folder in &folders {
        fs::create_dir_all(folder).unwrap();
    }
    let shares: Vec<Share> =
        folders.iter().map(|folder| Share { folder: folder.clone(), read_only: false }).collect();
    let twice = vec![shares[0].clone(), shares[0].clone()];
    assert!(matches!(
        ask(service, Request::Create { machine: NewMachine { shares: twice, ..new_machine(&setup, "win") } })
            .as_slice(),
        [Answer::Refused { .. }]
    ));
    let machine = NewMachine { shares: shares.clone(), ..new_machine(&setup, "win") };
    assert_eq!(ask(service, Request::Create { machine }).last(), Some(&Answer::Done { reason: None }));
    assert_eq!(status(service)[0].shares, shares);

    fs::remove_dir(&folders[1]).unwrap();
    ask(service, Request::Start { name: "win".into() });
    wait_for(service, "win", State::Running);
    let booted = service.work.booted.lock().unwrap()[0].clone();
    let slots: Vec<(PathBuf, usize)> =
        booted.shares.iter().map(|share| (share.folder.clone(), share.slot)).collect();
    assert_eq!(slots, [(folders[0].clone(), 0), (folders[2].clone(), 2)]);
    ask(service, Request::Stop { name: "win".into() });
    wait_for(service, "win", State::Off);
}

#[test]
fn a_machine_kept_with_one_share_reads_as_a_list_of_it() {
    let setup = setup("kept-share", Pretend::default());
    let store = setup.service.machines.store.clone();
    store.make("win").unwrap();
    let folder = setup.root.join("old");
    let older = serde_json::json!({"memory_mb": 8192, "processors": 4, "card": {"card": "default"},
        "share": {"folder": folder, "read_only": true}});
    let settings: crate::store::Settings = serde_json::from_value(older).unwrap();
    assert_eq!(settings.shares, [Share { folder, read_only: true }]);
    let written = serde_json::to_value(&settings).unwrap();
    assert!(written.get("share").is_none() && written["shares"].is_array());
}

#[test]
fn a_stopped_machines_disk_only_grows() {
    let setup = setup("grow", Pretend::default());
    let service = &setup.service;
    ask(service, Request::Create { machine: new_machine(&setup, "win") });
    let grow = |size_gb| ask(service, Request::Grow { name: "win".into(), size_gb });
    assert!(matches!(grow(64).as_slice(), [Answer::Refused { .. }]), "smaller than its 128 GB");
    assert!(matches!(grow(u64::MAX).as_slice(), [Answer::Refused { .. }]));
    assert_eq!(grow(128), [Answer::Ok]);
    assert!(service.work.grown.lock().unwrap().is_empty(), "the same size asks nothing of the disk");
    assert_eq!(grow(256), [Answer::Ok]);
    assert_eq!(*service.work.grown.lock().unwrap(), [256]);
    assert_eq!(status(service)[0].size_gb, Some(256));
    assert_eq!(service.machines().store.load()[0].1.size_gb, Some(256));

    ask(service, Request::Start { name: "win".into() });
    wait_for(service, "win", State::Running);
    assert!(matches!(grow(512).as_slice(), [Answer::Refused { .. }]), "not while it runs");
    ask(service, Request::Stop { name: "win".into() });
    wait_for(service, "win", State::Off);
}

#[test]
fn a_machine_from_before_its_size_was_kept_has_it_read_from_its_disk() {
    let setup = setup("old-size", Pretend::default());
    let store = setup.service.machines().store.clone();
    store.make("old").unwrap();
    store.save("old", &Settings::basic(8192, 1, Card::Default)).unwrap();
    let again = Service::new(store, Pretend::default());
    assert_eq!(again.machines().lock()["old"].settings.size_gb, Some(200));
    assert_eq!(again.machines().store.load()[0].1.size_gb, Some(200));
}

#[test]
fn a_share_is_checked_again_as_whoever_starts_the_machine() {
    let setup = setup("start-share", Pretend::default());
    let service = &setup.service;
    let folder = setup.root.join("shared");
    fs::create_dir_all(&folder).unwrap();
    let machine =
        NewMachine { shares: vec![Share { folder, read_only: false }], ..new_machine(&setup, "win") };
    ask(service, Request::Create { machine });
    let (answers, received) = channel();
    service
        .answer(Request::Start { name: "win".into() }, &mut Window { answers, readable: false, gone: false });
    assert_eq!(received.try_iter().collect::<Vec<_>>(), [Answer::Ok], "it still starts");
    wait_for(service, "win", State::Running);
    assert_eq!(service.work.booted.lock().unwrap()[0].shares, [], "but shares nothing");
    let (history, _) = service.machines().watch("win").unwrap();
    assert!(
        history.iter().any(|event| matches!(event, Event::Problem(words) if words.contains("doesn't share")))
    );
    ask(service, Request::Stop { name: "win".into() });
    wait_for(service, "win", State::Off);
}

/// Guesthouse's own VMM has the folders opened as whoever starts the machine. On Hyper-V they are the system's to give.
#[test]
fn on_the_own_vmm_only_the_owner_shares_folders() {
    let has_it = platform_stands(HyperV::On).into();
    let setup = setup("owners-shares", Pretend { native_vmm: has_it, ..Pretend::default() });
    let service = &setup.service;
    let folder = setup.root.join("shared");
    fs::create_dir_all(&folder).unwrap();
    let shares = vec![Share { folder, read_only: true }];
    ask(
        service,
        Request::Create { machine: NewMachine { shares: shares.clone(), ..new_machine(&setup, "win") } },
    );
    // What the start shared, and whether it said that it shares nothing.
    let started = |user: &str, administrator| {
        assert_eq!(
            ask_as(service, user, administrator, Request::Start { name: "win".into() }),
            [Answer::Ok],
            "it starts all the same"
        );
        wait_for(service, "win", State::Running);
        let (history, _) = service.machines().watch("win").unwrap();
        ask(service, Request::Stop { name: "win".into() });
        wait_for(service, "win", State::Off);
        let booted = service.work.booted.lock().unwrap().pop().unwrap();
        let told =
            |event: &Event| matches!(event, Event::Problem(words) if words.contains("shares no folders"));
        (booted.shares.len(), history.iter().filter(|event| told(event)).count())
    };
    assert_eq!(started(AN_ADMINISTRATOR, true), (1, 0));
    // That one has no graphics card for a machine.
    let own = MachineSettings { vmm_backend: VmmBackend::Native, shares, ..hardware(8192, Card::None) };
    assert_eq!(ask(service, Request::Change { name: "win".into(), settings: own }), [Answer::Ok]);
    assert_eq!(started(USER, false), (1, 0));
    assert_eq!(started(USER, true), (1, 0), "elevated too");
    let (shares, told) = started(AN_ADMINISTRATOR, true);
    assert_eq!((shares, told > 0), (0, true));
}
