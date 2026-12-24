//! A copy of a machine beside its original, both running for real.

use super::*;

#[test]
fn a_copy_runs_beside_the_original_on_the_own_vmm_with_an_address_ports_and_a_disk_of_its_own() {
    let Some(parts) = vmm_and_kernel() else { return };
    let (setup, running) = on_the_own_vmm("native-copy", parts);
    let service = &setup.service;
    let (name, copys) = (own_name("copy"), own_name("copy") + "-copy");
    let names = [name.as_str(), copys.as_str()];
    let [name, copys] = names;
    let (disk, [ssh, web]) = made(&setup, name);
    let _ends = names.map(|name| Ends(Arc::clone(&running), vm_id(name)));
    let open = |name: &str| Viewer::open(name, &running.reach(&vm_id(name)).unwrap());

    // The original has red on its disk, below a snapshot.
    start_and_run(service, name);
    let mut viewer = open(name);
    viewer.sees(BLUE);
    viewer.turns(TYPE_RED, RED);
    drop(viewer);
    stop(service, name);
    snapshots::take(&disk, "red", 1, &RealDisks).unwrap();

    assert_eq!(
        ask(service, Request::Duplicate { name: name.into(), copy: None, folder: None }),
        [Answer::Ok]
    );
    wait_for("it was never duplicated", || {
        let said = log(service, name);
        assert_eq!(network::problems(service, name), [""; 0]);
        said.contains(&Event::Note(format!("Duplicated it as {copys}."))).then_some(())
    });
    let copys_disk = service.machines().store.disk(copys);
    let [parent] = &snapshots::chain(&copys_disk).unwrap()[..] else { panic!("one snapshot") };
    assert!(parent.starts_with(copys_disk.parent().unwrap()), "{}", parent.display());
    assert_ne!(service.machines().lock()[copys].settings.forwards[0].host_port, web);

    // The service here takes every port for free. Another program may have got the copy's by now, so it's given
    // ones that are.
    let [copys_ssh, copys_web] = free_ports();
    {
        let mut machines = service.machines().lock();
        let settings = &mut machines.get_mut(copys).unwrap().settings;
        settings.ssh_port = Some(copys_ssh);
        settings.forwards[0].host_port = copys_web;
    }
    for name in names {
        start_and_run(service, name);
        assert_eq!(network::problems(service, name), [""; 0]);
    }
    let (mut original, mut copy) = (open(name), open(copys));
    original.sees(RED);
    copy.sees(RED);
    for name in names {
        wait_for("the guest never listened", || {
            log(service, name).contains(&Event::Guest(guest::LISTENS.into())).then_some(())
        });
    }
    let answers = [&disk, &copys_disk].map(|disk| answer(disk));
    assert_ne!(answers[0], answers[1], "one address for both");
    for (ports, answer) in [[ssh, web], [copys_ssh, copys_web]].into_iter().zip(&answers) {
        for port in ports {
            assert_eq!(hears(port, LIMIT).as_ref(), Some(answer));
        }
    }
    // What one writes is on its own disk.
    copy.turns(TYPE_GREEN, GREEN);
    let seen = original.look().unwrap();
    assert!(seen.is_none_or(|seen| seen == RED), "{seen:?}");
    drop((original, copy));
    for name in names {
        stop(service, name);
    }

    // It goes on without the original.
    assert_eq!(ask(service, Request::Delete { name: name.into() }), [Answer::Ok]);
    start_and_run(service, copys);
    open(copys).sees(GREEN);
    stop(service, copys);
    assert_eq!(network::problems(service, copys), [""; 0]);
}
