//! The service's whole stop with a guest that ignores its power button, on the real VMM and by the times that this
//! PC's shutdown has. It draws nothing: the machine has no card, its guest no screen, and nobody looks. Nothing leaves
//! this PC.

use super::native_vmm_live::build::{WAITING, initrd, waits};
use super::native_vmm_live::needs::{for_every_container, vmm_and_kernel};
use super::native_vmm_live::{free_ports, own_name};
use super::network::{log, problems};
use super::*;
use crate::requests::stop_all::{GRACE, HURRY_AFTER, LAST_WRITES, Stops, UNMAKE_WAIT};
use guesthouse_host_windows::native_vmm::Start;
use guesthouse_host_windows::record::Record;
use guesthouse_host_windows::windows::native_vmm::{self, Parts, Running};

/// A guest that finds none of Hyper-V's devices can't be asked by the shutdown service.
const NO_SERVICE: &str = " initcall_blacklist=hv_acpi_init";

/// Ends the machine when the test fails too.
struct Ends(Arc<Running>, String);

impl Drop for Ends {
    fn drop(&mut self) {
        self.0.end(&self.1);
    }
}

#[test]
#[ignore = "it takes a minute, as the service's stop does"]
fn a_guest_that_does_not_go_is_asked_hurried_and_ended_in_time() {
    let Some((ended, whole)) = stops("stop-live", NO_SERVICE, false) else { return };
    assert!(ended.is_none() && is_told_to_end(whole), "{ended:?}, {whole:?}");
}

#[test]
#[ignore = "it takes a minute, as the service's stop does"]
fn a_paused_guest_goes_on_and_is_asked_hurried_and_ended_in_time() {
    let Some((ended, whole)) = stops("stop-paused-live", NO_SERVICE, true) else { return };
    assert!(ended.is_none() && is_told_to_end(whole), "{ended:?}, {whole:?}");
}

#[test]
#[ignore = "it takes most of a minute, as the service's stop does"]
fn a_guest_that_ignores_its_button_goes_when_hyper_vs_service_asks_it() {
    let Some((ended, whole)) = stops("goes-live", "", false) else { return };
    assert!(ended.is_none() && is_around(whole, HURRY_AFTER), "{ended:?}, {whole:?}");
}

/// Whether the VMM was told to end once the guest's time was over and did so by itself.
fn is_told_to_end(whole: Duration) -> bool {
    whole >= GRACE && whole < GRACE + LAST_WRITES
}

fn is_around(at: Duration, plan: Duration) -> bool {
    at >= plan && at < plan + Duration::from_secs(2)
}

/// When the service ended the machine, if it had to, and how long all of its stop took.
fn stops(test: &str, append: &str, paused: bool) -> Option<(Option<Duration>, Duration)> {
    let (vmm, kernel) = vmm_and_kernel()?;
    let files = std::env::temp_dir().join(format!("gh-requests-{test}-{}", std::process::id()));
    let start = Start::Kernel {
        kernel: files.join("kernel"),
        initrd: files.join("initrd"),
        append: format!("console=ttyS0 panic=-1 quiet{append}"),
    };
    let parts = Parts {
        vmm,
        sound_helper: None,
        camera_helper: None,
        tpm: files.join("none"),
        folders: files.join("none"),
        switch: None,
        start: Some(start),
    };
    let running = Arc::new(Running::with(parts));
    let name = &own_name(test);
    let id = vm_id(name);
    let _ends = Ends(Arc::clone(&running), id.clone());
    let boots: Box<Boots> = {
        let running = Arc::clone(&running);
        Box::new(move |settings, sink, stop, ctl| {
            let settings = BootSettings { jail: false, ..settings.clone() };
            native_vmm::boot(&settings, &HeldShares::default(), sink, stop, ctl, &running)
        })
    };
    let pauses: Box<Pauses> = {
        let running = Arc::clone(&running);
        Box::new(move |id, on, sink| running.pause(id, on, sink))
    };
    let work = Pretend {
        native_vmm: NativeVmm { available: true, reason: None },
        linux_installer: Some(files.join("image.iso")),
        boots: Some(boots),
        pauses: Some(pauses),
        ..Pretend::default()
    };
    let setup = setup(test, work);
    assert_eq!(setup.root, files);
    fs::copy(kernel, files.join("kernel")).unwrap();
    // It does nothing at the press of its power button.
    fs::write(files.join("initrd"), initrd(waits())).unwrap();
    for installed in ["kernel", "initrd"] {
        for_every_container(&files.join(installed));
    }

    let service = &setup.service;
    let machine = NewMachine { card: Card::None, ..new_machine(&setup, name) };
    assert_eq!(ask(service, Request::Create { machine }).last(), Some(&Answer::Done { reason: None }));
    let settings =
        MachineSettings { network: false, vmm_backend: VmmBackend::Native, ..hardware(2048, Card::None) };
    assert_eq!(ask(service, Request::Change { name: name.clone(), settings }), [Answer::Ok]);
    // Not the one that every first machine gets: another service's test may run on this PC too.
    let [ssh, _] = free_ports();
    service.machines().lock().get_mut(name.as_str()).unwrap().settings.ssh_port = Some(ssh);
    // What a set-up machine has, in place of what the pretended setup made.
    let disk = service.machines().store.disk(name);
    fs::remove_file(&disk).unwrap();
    guesthouse_hcs::disk::create_vhdx(&disk, 1 << 30).unwrap();
    Record { guest: Guest::Linux, installed: true, ..Record::default() }.save(&disk).unwrap();

    assert_eq!(ask(service, Request::Start { name: name.clone() }), [Answer::Ok]);
    let waited = Instant::now();
    while !log(service, name).contains(&Event::Guest(WAITING.trim_end().into())) {
        assert!(waited.elapsed() < Duration::from_secs(120), "{:?}", log(service, name));
        thread::sleep(Duration::from_millis(20));
    }
    // What the service ends as it starts is no part of this.
    service.work.ended.lock().unwrap().clear();

    if paused {
        assert_eq!(ask(service, Request::Pause { name: name.clone() }), [Answer::Ok]);
        assert_eq!(status(service)[0].state, State::Paused);
    }
    let started = Instant::now();
    let stopping = {
        let service = Arc::clone(service);
        thread::spawn(move || service.stop_all(GRACE, Stops::WithThisPc))
    };
    // The pretended work only writes down what it's told to do with a machine, so it's done here.
    let (mut hurried, mut ended) = (None, None);
    while !stopping.is_finished() {
        assert!(started.elapsed() < GRACE + UNMAKE_WAIT * 2, "{:?}", log(service, name));
        if hurried.is_none() && !service.work.hurried.lock().unwrap().is_empty() {
            hurried = Some(started.elapsed());
            running.hurry(&id);
        }
        if ended.is_none() && !service.work.ended.lock().unwrap().is_empty() {
            ended = Some(started.elapsed());
            running.end(&id).unwrap().unwrap();
        }
        thread::sleep(Duration::from_millis(20));
    }
    stopping.join().unwrap();
    let whole = started.elapsed();
    println!("hurried after {hurried:?}, ended after {ended:?}, all of it {whole:?}");

    let said = log(service, name);
    assert!(hurried.is_some_and(|hurried| is_around(hurried, HURRY_AFTER)), "{said:?}");
    assert!(service.machines().lock()[name.as_str()].idle() && running.reach(&id).is_none(), "{said:?}");
    let told = |words: &str| {
        said.iter().filter(|event| matches!(event, Event::Note(text) if text.contains(words))).count()
    };
    assert_eq!((told("Asking the guest to shut down"), told("no more time")), (1, 1), "{said:?}");
    assert_eq!(problems(service, name), [""; 0], "{said:?}");
    Some((ended, whole))
}
