//! A Linux guest's card: its files disk was made with room for that card's driver, so it can be without the card and
//! have it back, on Guesthouse's own VMM too, but can't have another.

use super::own_vmm::pc;
use super::*;

const NVIDIA: &str = "NVIDIA GeForce RTX 5090";

/// A Linux machine `ubuntu` made with `card`, on a PC where the own VMM can run machines.
fn linux(name: &str, card: Card) -> Setup {
    let iso = std::env::temp_dir().join(format!("gh-requests-{name}-{}.iso", std::process::id()));
    fs::write(&iso, b"ubuntu").unwrap();
    let setup = setup(name, Pretend { linux_installer: Some(iso.clone()), ..pc(HyperV::On) });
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
    assert!(change(&setup, another(), hyper_v).unwrap_err().contains("only to None and back"));
    assert_eq!(change(&setup, Card::None, hyper_v), Ok(()));
    assert_eq!(started(&setup).0, GpuChoice::None);
    // Its disk still was made for the first one, also once the service has started again.
    let store = setup.service.machines().store.clone();
    assert_eq!(store.load()[0].1.made_for_card(), &Card::Default);
    assert!(change(&setup, another(), hyper_v).unwrap_err().contains("only to None and back"));
    assert_eq!(change(&setup, Card::Named(NVIDIA.into()), hyper_v), Ok(()), "the default card by its name");
    assert_eq!(started(&setup).0, GpuChoice::Matching(NVIDIA.into()));
}

#[test]
fn one_that_was_made_without_a_card_cannot_be_given_one() {
    let setup = linux("linux-no-card", Card::None);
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
