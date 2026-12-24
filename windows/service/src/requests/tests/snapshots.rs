//! Snapshots: taken of a set-up machine, gone back to, deleted, and kept to the service's rules.

use super::places::wait_for_event;
use super::*;

/// A made machine, set up as its first boot would, with nothing going on.
pub(super) fn set_up(setup: &Setup, name: &str) {
    ask(&setup.service, Request::Create { machine: new_machine(setup, name) });
    let disk = setup.service.machines().store.disk(name);
    Record { installed: true, ..Record::load(&disk).unwrap() }.save(&disk).unwrap();
}

/// Waits for the service to finish what it's doing to a machine in the background.
/// The log has how it went only a moment after.
#[track_caller]
pub(super) fn wait_idle(service: &Arc<Service<Pretend>>, name: &str) {
    let doing = || {
        let busy = service.machines().lock()[name].busy.clone();
        (busy, network::log(service, name))
    };
    wait_until(&format!("{name} having nothing to do"), doing, || service.machines().lock()[name].idle());
}

fn shown_snapshots(service: &Arc<Service<Pretend>>) -> Vec<SnapshotInfo> {
    status(service)[0].snapshots.clone()
}

#[test]
fn a_set_up_machine_has_snapshots_taken_gone_back_to_and_deleted() {
    let setup = setup("snapshots", Pretend::default());
    let service = &setup.service;
    set_up(&setup, "win");
    let snapshot = |label: &str| ask(service, Request::Snapshot { name: "win".into(), label: label.into() });

    assert_eq!(snapshot(" clean "), [Answer::Ok]);
    wait_idle(service, "win");
    let shown = shown_snapshots(service);
    assert_eq!((shown.len(), shown[0].label.as_str(), shown[0].current), (1, "clean", true));
    assert!(
        matches!(
            ask(service, Request::Grow { name: "win".into(), size_gb: 512 }).as_slice(),
            [Answer::Refused { .. }]
        ),
        "a disk with snapshots doesn't grow"
    );

    snapshot("later");
    wait_idle(service, "win");
    let first = shown_snapshots(service)[0].id;
    assert_eq!(ask(service, Request::Revert { name: "win".into(), id: first }), [Answer::Ok]);
    wait_idle(service, "win");
    let shown = shown_snapshots(service);
    assert_eq!(shown.iter().map(|s| s.current).collect::<Vec<_>>(), [true, false]);

    for snapshot in shown {
        assert_eq!(
            ask(service, Request::DeleteSnapshot { name: "win".into(), id: snapshot.id }),
            [Answer::Ok]
        );
        wait_idle(service, "win");
    }
    assert!(shown_snapshots(service).is_empty());
    assert_eq!(
        ask(service, Request::Grow { name: "win".into(), size_gb: 512 }),
        [Answer::Ok],
        "it grows again"
    );
    wait_for_event(service, "win", "Took the snapshot clean.");
}

#[test]
fn snapshots_are_kept_to_the_services_rules() {
    let setup = setup("snapshot-rules", Pretend::default());
    let service = &setup.service;
    ask(service, Request::Create { machine: new_machine(&setup, "new") });
    let refused = |request| matches!(ask(service, request).as_slice(), [Answer::Refused { .. }]);
    assert!(refused(Request::Snapshot { name: "new".into(), label: "x".into() }), "not before it's set up");

    set_up(&setup, "win");
    assert!(refused(Request::Snapshot { name: "win".into(), label: "  ".into() }));
    assert!(refused(Request::Snapshot { name: "win".into(), label: "a\nb".into() }));
    assert!(refused(Request::Snapshot { name: "win".into(), label: "x".repeat(61) }));
    assert!(refused(Request::Revert { name: "win".into(), id: 7 }), "only an ID it has");
    assert!(refused(Request::DeleteSnapshot { name: "win".into(), id: 0 }));

    ask(service, Request::Start { name: "win".into() });
    wait_for(service, "win", State::Running);
    assert!(refused(Request::Snapshot { name: "win".into(), label: "x".into() }), "not while it runs");
    ask(service, Request::Stop { name: "win".into() });
    wait_for(service, "win", State::Off);
}

#[test]
fn a_busy_machine_says_so_and_does_nothing_else_meanwhile() {
    let setup = setup("busy", Pretend::default());
    let service = &setup.service;
    set_up(&setup, "win");
    service.machines().lock().get_mut("win").unwrap().busy = Some("Deleting the snapshot x".into());
    assert_eq!(status(service)[0].working.as_deref(), Some("Deleting the snapshot x"));
    for request in [
        Request::Start { name: "win".into() },
        Request::Delete { name: "win".into() },
        Request::Snapshot { name: "win".into(), label: "y".into() },
    ] {
        match ask(service, request).as_slice() {
            [Answer::Refused { reason }] => assert!(reason.contains("deleting the snapshot x"), "{reason}"),
            other => panic!("{other:?}"),
        }
    }
}
