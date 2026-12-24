//! What Guesthouse's own VMM needs of Windows is turned on as Hyper-V is, against the double's DISM, and a machine is
//! refused there for what it has as soon as that's chosen.

use super::drive::{ask_admin, source};
use super::network::{FakeNet, NetState, net, start_and_run, stop};
use super::places::refused_with;
use super::*;
use guesthouse_host_windows::drive_setup::files::setup_disk;
use guesthouse_host_windows::network::bridging_from;

fn native_vmm(service: &Arc<Service<Pretend>>) -> NativeVmm {
    match ask(service, Request::Status).pop() {
        Some(Answer::Status { native_vmm, .. }) => native_vmm,
        other => panic!("{other:?}"),
    }
}

fn hyper_v(service: &Arc<Service<Pretend>>) -> HyperV {
    match ask(service, Request::Status).pop() {
        Some(Answer::Status { bridging, .. }) => bridging.hyper_v,
        other => panic!("{other:?}"),
    }
}

/// A PC that has all of the VMM, and where Windows' feature stands so. Hyper-V is off.
pub(super) fn pc(platform: HyperV) -> Pretend {
    let off = FakeNet::with(|net: &mut NetState| net.bridging = bridging_from(HyperV::Off, Ok(Vec::new())));
    Pretend { net: off, native_vmm: platform_stands(platform).into(), ..Pretend::default() }
}

fn turn_on(service: &Arc<Service<Pretend>>) -> Vec<Answer> {
    ask(service, Request::EnableHypervisorPlatform)
}

/// How often each of the two was turned on.
fn turned_on(service: &Arc<Service<Pretend>>) -> (usize, usize) {
    let calls = net(service).calls.clone();
    let count = |which: &str| calls.iter().filter(|call| *call == which).count();
    (count("enable_platform"), count("enable_hyper_v"))
}

#[test]
fn windows_feature_is_turned_on_with_its_progress_and_then_waits_for_a_restart() {
    let setup = setup("platform-on", pc(HyperV::Off));
    let service = &setup.service;
    assert_eq!(native_vmm(service), platform_stands(HyperV::Off));
    let note = |text: &str| Answer::Event { event: Event::Note(text.into()) };
    assert_eq!(
        turn_on(service),
        [
            note("Turning on Windows Hypervisor Platform: 30%"),
            note("Turning on Windows Hypervisor Platform: 100%"),
            Answer::Done { reason: None },
        ]
    );
    assert_eq!(native_vmm(service), platform_stands(HyperV::RestartPending));
    assert_eq!(hyper_v(service), HyperV::Off, "that's another one");
    // Asked again, nothing more is run.
    assert_eq!(turn_on(service).last(), Some(&Answer::Done { reason: None }));
    assert_eq!(turned_on(service), (1, 0));
    let logged = service.work.logged.lock().unwrap();
    assert!(
        logged.iter().any(|line| line.contains("Windows Hypervisor Platform is turned on")),
        "{logged:?}"
    );
}

#[test]
fn it_is_not_turned_on_where_that_would_not_help() {
    // The last is a service that runs no machine on it on any PC.
    for (platform, words) in [
        (HyperV::NotInEdition, "edition"),
        (HyperV::NoVirtualization, "firmware"),
        (HyperV::Unsaid, "isn't ready"),
    ] {
        let setup = setup("platform-refused", pc(platform));
        let refused = turn_on(&setup.service);
        assert!(refused_with(&refused).contains(words), "{refused:?}");
        assert_eq!(turned_on(&setup.service), (0, 0));
    }
    // A part of the VMM is missing, which is what is said.
    let missing = NativeVmm { reason: Some("there is no OVMF_CODE.fd".into()), ..NativeVmm::default() };
    let setup = setup("platform-parts", Pretend { native_vmm: missing.into(), ..Pretend::default() });
    assert_eq!(refused_with(&turn_on(&setup.service)), "there is no OVMF_CODE.fd");
    assert_eq!(turned_on(&setup.service), (0, 0));
}

#[test]
fn a_failure_is_said_of_this_one_alone_and_it_can_be_tried_again() {
    let setup = setup("platform-failed", pc(HyperV::Off));
    let service = &setup.service;
    let log = r"C:\Windows\Logs\DISM\dism.log";
    net(service).enable = Some(Enabled::Failed { reason: "No room.".into(), log: log.into() });
    let said = format!("No room. DISM's log is {log}.");
    assert_eq!(turn_on(service).last(), Some(&Answer::Done { reason: Some(said) }));
    let failed = HyperV::Failed { reason: "No room.".into(), log: Some(log.into()) };
    assert_eq!(native_vmm(service), platform_stands(failed));
    assert_eq!(hyper_v(service), HyperV::Off);
    net(service).enable = None;
    assert_eq!(turn_on(service).last(), Some(&Answer::Done { reason: None }));
    assert_eq!(native_vmm(service).platform, HyperV::RestartPending);
}

#[test]
fn it_waits_for_every_machine_and_for_the_other_feature() {
    let setup = setup("platform-machines", pc(HyperV::Off));
    let service = &setup.service;
    ask(service, Request::Create { machine: new_machine(&setup, "win") });
    start_and_run(service, "win");
    let refused = turn_on(service);
    let said = refused_with(&refused);
    assert!(said.starts_with("win is running") && said.contains("Windows Hypervisor Platform is"), "{said}");
    stop(service, "win");
    assert_eq!(turned_on(service), (0, 0));

    net(service).enable_held = true;
    let turning = Arc::clone(service);
    let asked = thread::spawn(move || ask(&turning, Request::EnableHypervisorPlatform));
    let part_way = HyperV::TurningOn { percent: Some(30) };
    for _ in 0..400 {
        if native_vmm(service).platform == part_way {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(native_vmm(service), platform_stands(part_way));
    assert_eq!(hyper_v(service), HyperV::Off);
    for request in [
        Request::EnableHyperV,
        Request::EnableHypervisorPlatform,
        Request::Start { name: "win".into() },
        Request::Create { machine: new_machine(&setup, "third") },
    ] {
        let refused = ask(service, request);
        assert!(
            refused_with(&refused).contains("Windows Hypervisor Platform is being turned on"),
            "{refused:?}"
        );
    }
    net(service).enable_held = false;
    assert_eq!(asked.join().unwrap().last(), Some(&Answer::Done { reason: None }));
    assert_eq!(turned_on(service), (1, 0));
    start_and_run(service, "win");
    stop(service, "win");
}

#[test]
fn a_new_machine_is_made_for_it_if_it_can_run_there() {
    let setup = setup("new-native", pc(HyperV::On));
    let service = &setup.service;
    let make = |machine: NewMachine| ask(service, Request::Create { machine });
    let native = |name| NewMachine { vmm_backend: VmmBackend::Native, ..new_machine(&setup, name) };
    let folder = setup.root.join("shared");
    fs::create_dir_all(&folder).unwrap();
    let share = Share { folder, read_only: true };
    // One that somebody chose a card for, which "Auto" is too.
    for (machine, lacks) in [
        (native("card"), "it has a graphics card. Change that, or have Hyper-V run it."),
        (NewMachine { card: Some(Card::None), processors: 65, ..native("many") }, "more than 64 processors"),
    ] {
        let refused = make(machine);
        assert!(refused_with(&refused).contains(lacks), "{refused:?}");
    }
    assert_eq!(status(service).len(), 0, "nothing is made for one that is refused");
    assert!(service.work.prepared.lock().unwrap().is_empty());

    assert_eq!(
        make(NewMachine { card: Some(Card::None), shares: vec![share], ..native("own") }).last(),
        Some(&Answer::Done { reason: None })
    );
    assert_eq!(status(service)[0].vmm_backend, VmmBackend::Native);
    assert_eq!(service.machines().store.load()[0].1.vmm_backend, VmmBackend::Native, "kept on disk");
    start_and_run(service, "own");
    stop(service, "own");
    let booted = service.work.booted.lock().unwrap();
    let booted = booted.last().unwrap();
    assert_eq!((booted.vmm_backend, booted.shares.len()), (VmmBackend::Native, 1));
}

#[test]
fn a_new_machine_with_a_folder_is_not_made_for_it_on_a_windows_too_old_to_share_one() {
    let setup = setup("new-native-old", Pretend { old_windows: true, ..pc(HyperV::On) });
    let service = &setup.service;
    let folder = setup.root.join("shared");
    fs::create_dir_all(&folder).unwrap();
    let without =
        NewMachine { vmm_backend: VmmBackend::Native, card: Some(Card::None), ..new_machine(&setup, "own") };
    let shares = vec![Share { folder, read_only: true }];
    let with = NewMachine { shares: shares.clone(), ..without.clone() };
    let refused = ask(service, Request::Create { machine: with });
    assert!(refused_with(&refused).contains("which its shared folders need"), "{refused:?}");
    assert_eq!(status(service).len(), 0);
    let made = ask(service, Request::Create { machine: without });
    assert_eq!(made.last(), Some(&Answer::Done { reason: None }));
    // Nor does it get one later.
    let settings = MachineSettings { vmm_backend: VmmBackend::Native, shares, ..hardware(8192, Card::None) };
    let refused = ask(service, Request::Change { name: "own".into(), settings });
    assert!(refused_with(&refused).contains("which its shared folders need"), "{refused:?}");
    assert!(status(service)[0].shares.is_empty());
}

/// Its system is on the partitions already, so either VMM starts it. Only Hyper-V sets it up.
#[test]
fn a_new_machine_from_a_drive_is_made_for_it_and_waits_for_a_setup_on_hyper_v() {
    let setup = setup("new-native-drive", pc(HyperV::On));
    let service = &setup.service;
    let machine = NewMachine {
        vmm_backend: VmmBackend::Native,
        card: Some(Card::None),
        drive: Some(source(&[1, 2])),
        ..new_machine(&setup, "win")
    };
    let made = ask_admin(service, true, Request::Create { machine });
    assert_eq!(made.last(), Some(&Answer::Done { reason: None }));
    assert_eq!(service.machines().store.load()[0].1.vmm_backend, VmmBackend::Native, "kept on disk");

    let to = |vmm_backend| change(service, MachineSettings { vmm_backend, ..hardware(8192, Card::None) });
    assert_eq!(to(VmmBackend::HyperV), [Answer::Ok]);
    // As a setup leaves it for the next start.
    let readied = setup_disk(&service.machines().store.disk("win"));
    fs::write(&readied, "setup").unwrap();
    let refused = to(VmmBackend::Native);
    assert!(refused_with(&refused).contains("which only Hyper-V does"), "{refused:?}");
    fs::remove_file(&readied).unwrap();
    assert_eq!(to(VmmBackend::Native), [Answer::Ok]);
}

#[test]
fn a_new_machine_whose_card_is_left_out_has_none_on_it_and_the_best_on_hyper_v() {
    let setup = setup("new-native-card", pc(HyperV::On));
    let service = &setup.service;
    for (name, vmm_backend, card, gpu) in [
        ("own", VmmBackend::Native, Card::None, GpuChoice::None),
        ("other", VmmBackend::HyperV, Card::Default, GpuChoice::Default),
    ] {
        let machine = NewMachine { vmm_backend, card: None, ..new_machine(&setup, name) };
        let made = ask(service, Request::Create { machine });
        assert_eq!(made.last(), Some(&Answer::Done { reason: None }), "{name}");
        assert_eq!(service.work.prepared.lock().unwrap().last().unwrap().gpu, gpu, "{name}");
        assert_eq!(service.machines().lock()[name].settings.card, card, "{name}");
        start_and_run(service, name);
        stop(service, name);
        assert_eq!(service.work.booted.lock().unwrap().last().unwrap().gpu, gpu, "{name}");
    }
}

#[test]
fn a_new_machine_is_not_made_for_it_on_a_pc_that_cannot_run_it() {
    for platform in [HyperV::Off, HyperV::RestartPending, HyperV::Unsaid] {
        let setup = setup("new-native-not", pc(platform.clone()));
        let machine = NewMachine {
            vmm_backend: VmmBackend::Native,
            card: Some(Card::None),
            ..new_machine(&setup, "win")
        };
        let refused = ask(&setup.service, Request::Create { machine });
        assert_eq!(refused_with(&refused), platform_refusal(&platform).unwrap());
        assert_eq!(status(&setup.service).len(), 0);
    }
}

#[test]
fn what_it_has_nothing_for_is_refused_as_it_is_chosen() {
    let setup = setup("native-lacks", pc(HyperV::On));
    let service = &setup.service;
    ask(service, Request::Create { machine: new_machine(&setup, "win") });
    let native = |card| MachineSettings { vmm_backend: VmmBackend::Native, ..hardware(8192, card) };
    let refused = change(service, native(Card::Default));
    assert!(refused_with(&refused).contains("it has a graphics card"), "{refused:?}");
    let nested = MachineSettings { nested_virtualization: true, ..native(Card::Default) };
    let refused = change(service, nested.clone());
    assert!(refused_with(&refused).contains("a graphics card; it may run virtual machines"), "{refused:?}");
    assert_eq!(status(service)[0].vmm_backend, VmmBackend::HyperV);

    // Both at once: the card goes as the switch goes on.
    assert_eq!(change(service, native(Card::None)), [Answer::Ok]);
    let refused = change(service, MachineSettings { card: Card::None, ..nested.clone() });
    assert!(refused_with(&refused).contains("yet: it may run virtual machines"), "{refused:?}");

    // One that has a card from before still takes other changes, but nothing more that it can't have.
    service.machines().lock().get_mut("win").unwrap().settings.card = Card::Default;
    assert_eq!(change(service, MachineSettings { memory_mb: 4096, ..native(Card::Default) }), [Answer::Ok]);
    let refused = change(service, nested.clone());
    assert!(refused_with(&refused).contains("yet: it may run virtual machines"), "{refused:?}");
    // On Hyper-V it can have all of it.
    assert_eq!(change(service, MachineSettings { vmm_backend: VmmBackend::HyperV, ..nested }), [Answer::Ok]);
}
