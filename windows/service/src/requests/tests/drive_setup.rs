//! A drive machine's system checked and set up: administrators only, never while it runs, the
//! changes listed before they're made, and the setup readied only for a system that can take it.

use super::drive::{ask_admin, from_drive, refused, renumbered, source};
use super::*;
use guesthouse_control::{DriveSource, Support};
use guesthouse_host_windows::drive_setup::check::{EspTree, Found, Fs, FsFacts, PartFacts, classify};

/// What the Pretend work finds on any partitions: the owner's Arch, with systemd-boot and ext4.
pub(super) fn owners_arch(source: &DriveSource) -> Found {
    let mut esp = EspTree::default();
    esp.add("loader/loader.conf", Some("default arch.conf\n".into()));
    for file in ["EFI/systemd/systemd-bootx64.efi", "vmlinuz-linux", "initramfs-linux.img"] {
        esp.add(file, None);
    }
    esp.add(
        "loader/entries/arch.conf",
        Some("title Arch Linux\nlinux /vmlinuz-linux\ninitrd /initramfs-linux.img\noptions root=UUID=0a-1 rw\n".into()),
    );
    let part = |number: u32| PartFacts {
        number,
        kind: if number == 1 { "EFI system" } else { "Linux root" }.into(),
        part_uuid: format!("p{number}"),
        fs: Some(if number == 1 {
            FsFacts { kind: Fs::Vfat, uuid: "ABCD-1234".into() }
        } else {
            FsFacts { kind: Fs::Ext("ext4"), uuid: "0a-1".into() }
        }),
    };
    let parts: Vec<PartFacts> = source.partitions.iter().map(|number| part(*number)).collect();
    classify(Some(&esp), &parts)
}

#[test]
fn a_drives_system_is_checked_only_for_an_administrator_and_said_in_a_line() {
    let setup = setup("drive-check", Pretend::default());
    let arch = source(&[1, 2]);
    let asked = ask_admin(&setup.service, false, Request::DriveCheck { source: arch.clone() });
    assert!(refused(&asked).contains("administrator"));
    match ask_admin(&setup.service, true, Request::DriveCheck { source: arch }).as_slice() {
        [Answer::DriveCheck { check }] => {
            assert_eq!(check.line(), "Arch Linux, systemd-boot, ext4: Guesthouse can set it up");
        }
        other => panic!("{other:?}"),
    }
    // A partition Windows has mounted isn't looked at.
    let mounted = source(&[3]);
    assert!(
        refused(&ask_admin(&setup.service, true, Request::DriveCheck { source: mounted }))
            .contains("mounted")
    );
}

#[test]
fn the_setups_changes_are_listed_then_readied_for_the_next_start() {
    let setup = setup("drive-setup", Pretend::default());
    let made = ask_admin(&setup.service, true, from_drive(&setup, "arch", &[1, 2]));
    assert!(matches!(made.as_slice(), [Answer::Done { reason: None }]), "{made:?}");
    let ask = |remove| Request::DriveSetupPlan { name: "arch".into(), remove };
    assert!(refused(&ask_admin(&setup.service, false, ask(false))).contains("administrator"));
    let plan = match ask_admin(&setup.service, true, ask(false)).as_slice() {
        [Answer::DriveSetupPlan { plan }] => plan.clone(),
        other => panic!("{other:?}"),
    };
    assert_eq!(plan.check.support, Support::Supported);
    assert!(plan.boot_changes[0].starts_with("The EFI partition isn't changed"), "{:?}", plan.boot_changes);
    assert!(plan.system_changes.iter().any(|line| line.contains("/etc/mkinitcpio.conf.d/guesthouse.conf")));
    // With no copy of the setup's list, the removal says what it does in general.
    match ask_admin(&setup.service, true, ask(true)).as_slice() {
        [Answer::DriveSetupPlan { plan }] => {
            assert!(plan.system_changes[0].contains("/var/lib/guesthouse/manifest"))
        }
        other => panic!("{other:?}"),
    }
    let armed = ask_admin(&setup.service, true, Request::DriveSetup { name: "arch".into(), remove: false });
    assert!(matches!(armed.as_slice(), [Answer::Done { reason: None }]), "{armed:?}");
    let readied = [(source(&[1, 2]), false, GpuChoice::Default)];
    assert_eq!(*setup.service.work.drive_setups.lock().unwrap(), readied);
}

/// It can have the card back without another setup, so the driver goes in all the same.
#[test]
fn a_setup_brings_the_driver_of_a_card_that_is_taken_away() {
    let setup = setup("drive-setup-card", Pretend::default());
    ask_admin(&setup.service, true, from_drive(&setup, "arch", &[1, 2]));
    let to = |card| Request::Change { name: "arch".into(), settings: hardware(2048, card) };
    assert_eq!(ask_admin(&setup.service, true, to(Card::None)), [Answer::Ok]);
    let ready = Request::DriveSetup { name: "arch".into(), remove: false };
    assert_eq!(ask_admin(&setup.service, true, ready), [Answer::Done { reason: None }]);
    let readied = [(source(&[1, 2]), false, GpuChoice::Default)];
    assert_eq!(*setup.service.work.drive_setups.lock().unwrap(), readied);
    assert_eq!(ask_admin(&setup.service, true, to(Card::Default)), [Answer::Ok]);
}

/// Looking for a card that isn't there would fail both.
#[test]
fn a_setup_without_the_card_that_is_taken_away_and_every_removal_look_for_none() {
    let gone = setup("drive-setup-card-gone", Pretend { has_no_card: true, ..Pretend::default() });
    let here = setup("drive-removal-card-here", Pretend::default());
    for (setup, card, remove) in
        [(&gone, Card::None, false), (&gone, Card::Default, true), (&here, Card::Default, true)]
    {
        let service = &setup.service;
        ask_admin(service, true, from_drive(setup, "arch", &[1, 2]));
        service.machines.lock().get_mut("arch").unwrap().settings.give_card(card);
        let ready = Request::DriveSetup { name: "arch".into(), remove };
        assert_eq!(ask_admin(service, true, ready), [Answer::Done { reason: None }]);
        let readied = service.work.drive_setups.lock().unwrap().pop().unwrap();
        assert_eq!(readied, (source(&[1, 2]), remove, GpuChoice::None));
    }
}

#[test]
fn a_machine_with_a_disk_of_its_own_or_one_running_isnt_set_up() {
    let setup = setup("drive-setup-refused", Pretend::default());
    ask_admin(&setup.service, true, from_drive(&setup, "arch", &[1, 2]));
    setup.service.machines.lock().get_mut("arch").unwrap().state = State::Running;
    let asked = ask_admin(&setup.service, true, Request::DriveSetup { name: "arch".into(), remove: false });
    assert!(refused(&asked).contains("has to be off"), "{asked:?}");
    let asked = ask_admin(&setup.service, true, Request::DriveCheck { source: source(&[2]) });
    assert!(refused(&asked).contains("running from those partitions"), "{asked:?}");
    assert!(setup.service.work.drive_setups.lock().unwrap().is_empty());
}

/// What was read is one drive's, so nothing is readied from it for another.
#[test]
fn a_drive_confirmed_while_the_setup_reads_the_one_before_stops_the_setup() {
    let setup = setup("drive-setup-between", Pretend::default());
    ask_admin(&setup.service, true, from_drive(&setup, "arch", &[1, 2]));
    let service = Arc::clone(&setup.service);
    let other = renumbered().iter().find(|drive| drive.number == 1).unwrap().source(&[1, 2]).unwrap();
    let confirmed = Request::ConfirmDrive { name: "arch".into(), source: other };
    let again = confirmed.clone();
    *setup.service.work.during_check.lock().unwrap() = Some(Box::new(move || {
        *service.work.drives_now.lock().unwrap() = Some(renumbered());
        assert_eq!(ask_admin(&service, true, confirmed), [Answer::Done { reason: None }]);
    }));
    let ready =
        || ask_admin(&setup.service, true, Request::DriveSetup { name: "arch".into(), remove: false });
    let said = refused(&ready()).to_owned();
    assert!(said.starts_with("arch's drive was changed meanwhile."), "{said}");
    assert!(setup.service.work.drive_setups.lock().unwrap().is_empty());
    // The machine isn't left busy, and the same drive confirmed once more meanwhile is no other one.
    let service = Arc::clone(&setup.service);
    *setup.service.work.during_check.lock().unwrap() = Some(Box::new(move || {
        assert_eq!(ask_admin(&service, true, again), [Answer::Done { reason: None }]);
    }));
    assert_eq!(ready(), [Answer::Done { reason: None }]);
    assert_eq!(setup.service.work.drive_setups.lock().unwrap().len(), 1);
}

/// Its card can be out of the PC by then, and looking for it would stop the removal.
#[test]
fn a_removal_asks_for_no_card_and_a_setup_for_the_machines() {
    let setup = setup("drive-removal-card", Pretend::default());
    ask_admin(&setup.service, true, from_drive(&setup, "arch", &[1, 2]));
    setup.service.machines.lock().get_mut("arch").unwrap().settings.card = Card::Named("Taken out".into());
    for (remove, card) in [(false, GpuChoice::Matching("Taken out".into())), (true, GpuChoice::None)] {
        let ready = Request::DriveSetup { name: "arch".into(), remove };
        assert_eq!(ask_admin(&setup.service, true, ready), [Answer::Done { reason: None }]);
        let readied = setup.service.work.drive_setups.lock().unwrap().pop();
        assert_eq!(readied, Some((source(&[1, 2]), remove, card)));
    }
}
