//! A Linux guest's card: its files disk was made with room for one card's driver, so it can be without that card and
//! have it back, on Guesthouse's own VMM too, but can't have another. Made without one, it has room for the PC's default.

use super::own_vmm::pc;
use super::*;

const NVIDIA: &str = "NVIDIA GeForce RTX 5090";

/// A Linux machine `ubuntu` made with `card`, on a PC where the own VMM can run machines.
fn linux(name: &str, card: Card) -> Setup {
    linux_on(name, card, pc(HyperV::On))
}

fn linux_on(name: &str, card: Card, pc: Pretend) -> Setup {
    let iso = std::env::temp_dir().join(format!("gh-requests-{name}-{}.iso", std::process::id()));
    fs::write(&iso, b"ubuntu").unwrap();
    let setup = setup(name, Pretend { linux_installer: Some(iso.clone()), ..pc });
    let machine = NewMachine { card: Some(card), ..new_machine(&setup, "ubuntu") };
    assert_eq!(ask(&setup.service, Request::Create { machine }).last(), Some(&Answer::Done { reason: None }));
    let _ = fs::remove_file(iso);
    setup
}

fn change(setup: &Setup, card: Card, vmm_backend: VmmBackend) -> Result<(), String> {
    let settings = MachineSettings { vmm_backend, ..hardware(8192, card) };
    let answers = ask(&setup.service, Request::Change { name: "ubuntu".into(), settings });
    match answers.as_slice() {
        [Answer::Ok] => Ok(()),
        [Answer::Refused { reason }] => Err(reason.clone()),
        other => panic!("{other:?}"),
    }
}

/// The card and the VMM that its next start gives it.
fn started(setup: &Setup) -> (GpuChoice, VmmBackend) {
    let service = &setup.service;
    ask(service, Request::Start { name: "ubuntu".into() });
    wait_for(service, "ubuntu", State::Running);
    ask(service, Request::Stop { name: "ubuntu".into() });
    wait_for(service, "ubuntu", State::Off);
    let booted = service.work.booted.lock().unwrap();
    let last = booted.last().unwrap();
    (last.gpu.clone(), last.vmm_backend)
}

#[test]
fn it_can_go_without_its_card_and_have_it_back_but_no_other() {
    let setup = linux("linux-card", Card::Default);
    let hyper_v = VmmBackend::HyperV;
    let another = || Card::Named("Radeon Graphics".into());
    assert!(change(&setup, another(), hyper_v).unwrap_err().contains("can only be Auto or None"));
    assert_eq!(change(&setup, Card::None, hyper_v), Ok(()));
    assert_eq!(started(&setup).0, GpuChoice::None);
    // Its disk still was made for the first one, also once the service has started again.
    let store = setup.service.machines().store.clone();
    assert_eq!(store.load()[0].1.made_for_card(), &Card::Default);
    assert!(change(&setup, another(), hyper_v).unwrap_err().contains("can only be Auto or None"));
    assert_eq!(change(&setup, Card::Named(NVIDIA.into()), hyper_v), Ok(()), "the default card by its name");
    assert_eq!(started(&setup).0, GpuChoice::Matching(NVIDIA.into()));
}

#[test]
fn one_that_was_made_without_a_card_can_be_given_the_default_one_later() {
    for (wanted, given) in [
        (Card::Default, GpuChoice::Default),
        (Card::Named(NVIDIA.into()), GpuChoice::Matching(NVIDIA.into())),
    ] {
        let setup = linux("linux-room", Card::None);
        let prepared = setup.service.work.prepared.lock().unwrap().last().unwrap().clone();
        assert_eq!(
            (prepared.gpu, prepared.room_for),
            (GpuChoice::None, Some(GpuChoice::Matching(NVIDIA.into())))
        );
        let store = setup.service.machines().store.clone();
        assert_eq!(store.load()[0].1.had_card, Some(Card::Named(NVIDIA.into())), "kept on disk");
        assert_eq!(started(&setup).0, GpuChoice::None);
        let another = change(&setup, Card::Named("Radeon Graphics".into()), VmmBackend::HyperV);
        assert!(another.unwrap_err().contains(&format!("can only be {NVIDIA} or None")));
        assert_eq!(change(&setup, wanted, VmmBackend::HyperV), Ok(()));
        assert_eq!(started(&setup).0, given);
    }
}

#[test]
fn one_that_was_made_without_a_card_on_a_pc_with_none_cannot_be_given_one() {
    let setup = linux_on("linux-no-card", Card::None, Pretend { has_no_card: true, ..pc(HyperV::On) });
    assert_eq!(setup.service.work.prepared.lock().unwrap().last().unwrap().room_for, None);
    let refused = change(&setup, Card::Default, VmmBackend::HyperV).unwrap_err();
    assert!(refused.contains("was made without a card"), "{refused}");
    assert_eq!(change(&setup, Card::None, VmmBackend::HyperV), Ok(()));
}

#[test]
fn it_can_be_put_on_the_own_vmm_once_it_goes_without_its_card() {
    let setup = linux("linux-card-own", Card::Default);
    let refused = change(&setup, Card::Default, VmmBackend::Native).unwrap_err();
    assert!(refused.contains("it has a graphics card. Change that"), "{refused}");
    assert_eq!(change(&setup, Card::None, VmmBackend::Native), Ok(()));
    assert_eq!(started(&setup), (GpuChoice::None, VmmBackend::Native));
    assert_eq!(change(&setup, Card::Default, VmmBackend::HyperV), Ok(()), "and back, with its card");
    assert_eq!(started(&setup), (GpuChoice::Default, VmmBackend::HyperV));
}
