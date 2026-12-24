//! Duplicating a stopped machine: what the copy has of the original's and what's its own, and that one which
//! fails or is cut short leaves no machine.

use super::places::{drive, history, names, refused_with, wait_for_event, with_snapshots};
use super::remote_view::{PHONE, share, viewer, wait_view, windows_machine};
use super::snapshots::set_up;
use super::*;
use guesthouse_control::Forward;
use guesthouse_host_windows::screen::{fingerprint, state_beside};
use guesthouse_remote_view_core::revoked;
use guesthouse_remote_view_core::share::ShareState;

fn duplicate(name: &str, copy: &str, folder: Option<PathBuf>) -> Request {
    Request::Duplicate { name: name.into(), copy: Some(copy.into()), folder }
}

fn home(setup: &Setup, name: &str) -> PathBuf {
    setup.root.join("machines").join(name)
}

fn again(setup: &Setup) -> Arc<Service<Pretend>> {
    Service::new(Store::new(setup.root.join("machines")), Pretend::default())
}

/// All files under `folder` with their text, by path.
fn texts(folder: &Path) -> Vec<(PathBuf, String)> {
    let mut found = Vec::new();
    for name in names(folder) {
        let path = folder.join(name);
        if path.is_dir() {
            found.extend(texts(&path));
        } else {
            let text = fs::read(&path).unwrap();
            found.push((path, String::from_utf8_lossy(&text).into_owned()));
        }
    }
    found
}

#[test]
fn a_copy_has_the_disks_snapshots_and_firmware_and_a_card_id_and_forwards_of_its_own() {
    let setup = setup("duplicate", Pretend::default());
    let service = &setup.service;
    set_up(&setup, "win");
    let store = &service.machines().store;
    let disk = store.disk("win");
    let id = guesthouse_host_windows::identity::MachineId(5);
    let mut record = Record::load(&disk).unwrap();
    record.identify(&disk, || Ok(id)).unwrap();
    record.save(&disk).unwrap();
    let forward = |host_port, guest_port| Forward { host_port, guest_port };
    {
        let mut entries = service.machines().lock();
        let settings = &mut entries.get_mut("win").unwrap().settings;
        settings.forwards = vec![forward(8080, 80), forward(8081, 81)];
        settings.address = Some("172.29.1.2".into());
        store.save("win", settings).unwrap();
    }
    for label in ["one", "two"] {
        ask(service, Request::Snapshot { name: "win".into(), label: label.into() });
        wait_for_event(service, "win", &format!("Took the snapshot {label}."));
    }
    let old = home(&setup, "win");
    fs::create_dir(old.join("win.screen")).unwrap();
    for file in ["win.vars.fd", "win.tpm", "win.vmgs", "snapshots/1.tpm", "win.screen/key"] {
        fs::write(old.join(file), file).unwrap();
    }
    fs::write(old.join("win.console.log"), "the original's").unwrap();
    fs::write(old.join(revoked::FILE), "a device").unwrap();
    ask(service, Request::SetAllowMcp { name: "win".into(), on: true });
    // One port that something has on every address, and one that something has on the loopback.
    network::net(service).busy.push(8082);
    service.work.busy_ports.lock().unwrap().push(8083);
    let events = |path: &Path| path.file_name().is_some_and(|name| name == "events.log");
    let mut before = texts(&old);
    before.retain(|(path, _)| !events(path));

    assert_eq!(ask(service, duplicate("WIN", "win-2", None)), [Answer::Ok]);
    wait_for_event(service, "win", "Duplicated it as win-2.");
    let mut after = texts(&old);
    after.retain(|(path, _)| !events(path));
    assert_eq!(after, before, "the original is as it was");

    let new = home(&setup, "win-2");
    let mut expected: Vec<String> = names(&old)
        .into_iter()
        .filter(|name| !["mcp.json", "win.console.log", "win.screen", revoked::FILE].contains(&name.as_str()))
        .map(|name| name.strip_prefix("win.").map(|rest| format!("win-2.{rest}")).unwrap_or(name))
        .collect();
    expected.sort();
    assert_eq!(names(&new), expected);
    for (file, was) in [
        ("win-2.vars.fd", "win.vars.fd"),
        ("win-2.tpm", "win.tpm"),
        ("win-2.vmgs", "win.vmgs"),
        ("snapshots/1.tpm", "snapshots/1.tpm"),
    ] {
        assert_eq!(fs::read_to_string(new.join(file)).unwrap(), was);
    }
    let mut secrets = service.work.disks.secrets.lock().unwrap().clone();
    secrets.sort();
    assert_eq!(secrets, ["1.tpm", "win.tpm"], "a TPM's keys are copied so that nobody else may read them");
    // Its disks are made on its own snapshots.
    for file in ["win-2.vhdx", "snapshots/2.vhdx"] {
        let text = fs::read_to_string(new.join(file)).unwrap();
        assert!(text.starts_with(&format!("on {}", new.join("snapshots").display())), "{text}");
    }

    // One card address and one id, in its record and its snapshots', and neither is the original's.
    let disk = store.disk("win-2");
    let record = Record::load(&disk).unwrap();
    assert!(record.installed && record.id(&disk).is_some_and(|own| own != id));
    assert!(record.mac.is_some() && record.mac.as_deref() != Some(network::GUEST_CARD));
    for snapshot in ["snapshots/1.vhdx", "snapshots/2.vhdx"] {
        let kept = Record::load(&new.join(snapshot)).unwrap();
        assert_eq!((kept.id(&disk), kept.mac), (record.id(&disk), record.mac.clone()));
        assert!(kept.copy.is_some() && kept.copy == record.copy, "going back to it says so too");
    }

    let entries = service.machines().lock();
    let (original, copy) = (&entries["win"], &entries["win-2"]);
    assert_eq!(copy.settings.forwards, [forward(8084, 80), forward(8085, 81)]);
    assert_eq!((copy.settings.address.as_deref(), copy.settings.owner.as_deref()), (None, Some(USER)));
    assert_eq!(copy.settings.memory_mb, original.settings.memory_mb);
    assert!(original.allow_mcp && !copy.allow_mcp && copy.idle());
    let settings = copy.settings.clone();
    drop(entries);
    assert_eq!(store.account("win-2").unwrap().1, "secret");
    let told = history(service, "win-2");
    for word in ["copy of win,", "recovery key, that's win's", "8084 to 80", "aren't paired with this one"] {
        let says = |event: &Event| matches!(event, Event::Note(text) if text.contains(word));
        assert!(told.iter().any(says), "{word}: {told:?}");
    }

    // A service that starts afresh has it, and it goes without the original.
    let again = again(&setup);
    assert_eq!(again.machines().lock()["win-2"].settings, settings);
    assert_eq!(ask(&again, Request::Delete { name: "win-2".into() }), [Answer::Ok]);
    assert!(!new.exists() && old.join("win.vhdx").exists());
}

#[test]
fn a_linux_copy_has_an_ssh_port_and_a_number_its_guest_knows_it_by() {
    let linux = ports::linux_setup("duplicate-linux", &[]);
    let service = &linux.service;
    set_up(&linux, "ubuntu");
    ask(service, duplicate("ubuntu", "other", None));
    wait_for_event(service, "ubuntu", "Duplicated it as other.");
    let store = &service.machines().store;
    let entries = service.machines().lock();
    let ports = ["ubuntu", "other"].map(|name| entries[name].settings.ssh_port);
    assert_eq!(ports, [Some(2201), Some(2202)]);
    drop(entries);
    assert_eq!(Record::load(&store.disk("ubuntu")).unwrap().copy, None);
    assert!(Record::load(&store.disk("other")).unwrap().copy.is_some());
    assert!(!store.installer("other").exists(), "it's set up, so nothing needs it");
}

#[test]
fn a_copy_goes_beside_the_original_or_where_its_asked_to() {
    let setup = setup("duplicate-place", Pretend::default());
    let service = &setup.service;
    let drive = drive(&setup);
    with_snapshots(&setup, "win");
    ask(service, Request::Move { name: "win".into(), folder: drive.clone() });
    wait_for_event(service, "win", "Moved its disks to");

    let elsewhere = setup.root.join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    let wanted = [
        ("beside", None, drive.join("beside")),
        ("there", Some(elsewhere.clone()), elsewhere.join("there")),
        ("own", Some(PathBuf::new()), home(&setup, "own")),
    ];
    for (copy, folder, there) in wanted {
        assert_eq!(ask(service, duplicate("win", copy, folder)), [Answer::Ok]);
        wait_for_event(service, "win", &format!("Duplicated it as {copy}."));
        assert_eq!(service.machines().store.place(copy), there);
        assert!(there.join(format!("{copy}.vhdx")).is_file());
        assert!(!home(&setup, copy).join("copying").exists());
    }
    assert_eq!(status(&again(&setup)).len(), 4);
}

#[test]
fn a_copy_that_cant_be_made_is_refused_before_anything_is_copied() {
    let full = setup("duplicate-full", Pretend { free_space: Some(1000), ..Pretend::default() });
    set_up(&full, "win");
    assert!(refused_with(&ask(&full.service, duplicate("win", "two", None))).contains("isn't room"));
    assert_eq!(names(&full.root.join("machines")), ["win"]);

    let setup = setup("duplicate-rules", Pretend::default());
    let service = &setup.service;
    ask(service, Request::Create { machine: new_machine(&setup, "new") });
    assert!(refused_with(&ask(service, duplicate("new", "two", None))).contains("isn't set up yet"));
    set_up(&setup, "win");
    fs::create_dir(home(&setup, "left")).unwrap();
    let refused = |name: &str, copy: &str, folder: Option<PathBuf>| {
        refused_with(&ask(service, duplicate(name, copy, folder))).to_owned()
    };
    assert!(refused("nobody", "two", None).contains("no machine called nobody"));
    for name in ["", "a b", "../two", "nul"] {
        assert!(refused("win", name, None).contains("A machine's name"), "{name}");
    }
    for taken in ["win", "WIN", "new", "left"] {
        assert!(refused("win", taken, None).contains("already"), "{taken}");
    }
    assert!(refused("win", "two", Some("drive".into())).contains("own drives"));
    assert!(refused("win", "two", Some(home(&setup, "win"))).contains("service's own folder"));
    let drive = drive(&setup);
    fs::create_dir(drive.join("two")).unwrap();
    assert!(refused("win", "two", Some(drive)).contains("there already"));

    ask(service, Request::Start { name: "win".into() });
    wait_for(service, "win", State::Running);
    assert!(refused("win", "two", None).contains("Stop it first"));
    ask(service, Request::Stop { name: "win".into() });
    wait_for(service, "win", State::Off);
    assert_eq!(names(&setup.root.join("machines")), ["left", "new", "win"]);
}

#[test]
fn a_copy_isnt_kept_in_a_folder_that_goes_with_a_machine() {
    let setup = setup("duplicate-inside", Pretend::default());
    let service = &setup.service;
    let drive = drive(&setup);
    for name in ["win", "other"] {
        set_up(&setup, name);
        ask(service, Request::Move { name: name.into(), folder: drive.clone() });
        wait_for_event(service, name, "Moved its disks to");
    }
    let before = texts(&drive);
    for folder in [drive.join("win"), drive.join("win").join("snapshots"), drive.join("other")] {
        fs::create_dir_all(&folder).unwrap();
        let answers = ask(service, duplicate("win", "two", Some(folder)));
        assert!(refused_with(&answers).contains("a machine's own folder"), "{answers:?}");
    }
    assert_eq!(texts(&drive), before);
    assert_eq!(names(&setup.root.join("machines")), ["other", "win"]);
}

#[test]
fn without_a_name_a_copy_gets_one_that_nothing_has() {
    let setup = setup("duplicate-name", Pretend::default());
    let service = &setup.service;
    let drive = drive(&setup);
    set_up(&setup, "win");
    ask(service, Request::Move { name: "win".into(), folder: drive.clone() });
    wait_for_event(service, "win", "Moved its disks to");
    // Another user's, which this one isn't shown, and a folder beside the original.
    set_up(&setup, "win-copy");
    service.machines().lock().get_mut("win-copy").unwrap().settings.owner = Some("S-1-5-21-9".into());
    fs::create_dir(drive.join("win-copy-2")).unwrap();
    let request = Request::Duplicate { name: "win".into(), copy: None, folder: None };
    assert_eq!(ask(service, request), [Answer::Ok]);
    wait_for_event(service, "win", "Duplicated it as win-copy-3.");
    assert!(drive.join("win-copy-3").join("win-copy-3.vhdx").is_file());
}

#[test]
fn while_a_machine_is_copied_nothing_else_is_done_to_it_and_nothing_else_is_copied() {
    let setup = setup("duplicate-busy", Pretend::default());
    let service = &setup.service;
    let drive = drive(&setup);
    set_up(&setup, "win");
    set_up(&setup, "other");
    fs::write(home(&setup, "win").join("win.tpm"), "tpm").unwrap();
    let ((begun, has_begun), (go_on, may_go_on)) = (channel(), channel::<()>());
    *service.work.disks.during_copy.lock().unwrap() = Some(Box::new(move || {
        begun.send(()).unwrap();
        may_go_on.recv().map_err(|error| error.to_string())
    }));
    assert_eq!(ask(service, duplicate("win", "two", None)), [Answer::Ok]);
    has_begun.recv_timeout(Duration::from_secs(60)).unwrap();
    assert_eq!(status(service).len(), 2, "the copy isn't one yet");
    for request in [
        Request::Start { name: "win".into() },
        Request::Delete { name: "win".into() },
        Request::Move { name: "win".into(), folder: drive.clone() },
        Request::Snapshot { name: "win".into(), label: "one".into() },
        duplicate("win", "three", None),
    ] {
        let answers = ask(service, request);
        assert!(refused_with(&answers).contains("duplicating it as two"), "{answers:?}");
    }
    assert!(refused_with(&ask(service, duplicate("other", "two", None))).contains("already"));
    for request in
        [duplicate("other", "three", None), Request::Move { name: "other".into(), folder: drive.clone() }]
    {
        assert!(refused_with(&ask(service, request)).contains("one at a time"));
    }
    go_on.send(()).unwrap();
    wait_for_event(service, "win", "Duplicated it as two.");
    assert_eq!(ask(service, duplicate("other", "three", None)), [Answer::Ok]);
    wait_for_event(service, "other", "Duplicated it as three.");
    assert_eq!(names(&setup.root.join("machines")), ["other", "three", "two", "win"]);
}

#[test]
fn two_at_once_dont_get_the_same_name() {
    let setup = setup("duplicate-one-name", Pretend::default());
    set_up(&setup, "win");
    let store = &setup.service.machines().store;
    let begun = thread::scope(|scope| {
        let tries = ["one word", "another"].map(|word| scope.spawn(move || store.begin_copy("two", word)));
        tries.map(|one| one.join().unwrap().is_ok())
    });
    assert_eq!(begun.iter().filter(|begun| **begun).count(), 1);
    store.discard_copy("two").unwrap();
    assert!(!home(&setup, "two").exists());
}

/// The copy's viewer and the devices it's paired with are its own, whatever the original's guest had.
#[test]
fn a_copys_view_opens_once_its_guest_has_a_list_of_its_own() {
    let setup = setup("duplicate-view", Pretend::default());
    let service = &setup.service;
    windows_machine(&setup, "win");
    ask(service, duplicate("win", "two", None));
    wait_for_event(service, "win", "Duplicated it as two.");
    let disk = service.machines().store.disk("two");
    assert!(!state_beside(&disk).exists(), "its first start makes it a viewer's key of its own");
    let client = state_beside(&disk).join("client");
    fs::create_dir_all(&client).unwrap();
    fs::write(client.join("cert.der"), b"the copy's viewer").unwrap();
    // The pretend network has one card, so the copy's is that.
    Record { mac: Some(network::GUEST_CARD.into()), ..Record::load(&disk).unwrap() }.save(&disk).unwrap();

    let devices = |viewer: String| (viewer, "Guesthouse".to_owned(), true, true);
    let phone = (PHONE.to_owned(), "Phone".to_owned(), true, true);
    service.work.remoteman.model.lock().unwrap().devices = vec![devices(viewer()), phone];
    share(service, "two", Some(true));
    network::start_and_run(service, "two");
    let read = || service.sessions.with("two", |session| session.reading.is_some());
    let started = Instant::now();
    while !read() {
        assert!(started.elapsed() < Duration::from_secs(60), "never read");
        thread::sleep(Duration::from_millis(5));
    }
    // Some looks of its keeper's later it still waits.
    thread::sleep(Duration::from_millis(500));
    let view = service.machines().lock()["two"].view.clone();
    assert_eq!(view.state, ShareState::Starting);
    assert!(view.reason.is_some_and(|why| why.contains("a copy")));
    assert!(network::net(service).views.is_empty());

    // remoteman is set up anew in the guest, with the list that the host gave it.
    let own = fingerprint(b"the copy's viewer");
    service.work.remoteman.model.lock().unwrap().devices = vec![devices(own)];
    let started = Instant::now();
    while !service.machines().lock()["two"].removed_told {
        assert!(started.elapsed() < Duration::from_secs(60), "never looked again");
        thread::sleep(Duration::from_millis(5));
    }
    wait_view(service, "two", ShareState::Listening);
    network::stop(service, "two");
}

#[test]
fn a_copy_that_fails_leaves_nothing_and_its_name_is_free_again() {
    let setup = setup("duplicate-fails", Pretend::default());
    let service = &setup.service;
    let drive = drive(&setup);
    with_snapshots(&setup, "win");
    for folder in [None, Some(drive.clone())] {
        service.work.disks.fail_set_parent.store(true, Ordering::SeqCst);
        assert_eq!(ask(service, duplicate("win", "two", folder)), [Answer::Ok]);
        wait_for_event(service, "win", "two wasn't made, and win is as it was.");
        assert_eq!(names(&setup.root.join("machines")), ["win"]);
        assert!(names(&drive).is_empty());
        assert_eq!(status(service).len(), 1);
        // The next one's end is looked for in a log of its own.
        service.machines().lock().get_mut("win").unwrap().clear_history();
    }
    service.work.disks.fail_set_parent.store(false, Ordering::SeqCst);

    // And part of the way through its files, as with a drive that others have filled meanwhile.
    fs::write(home(&setup, "win").join("win.tpm"), "tpm").unwrap();
    for folder in [None, Some(drive.clone())] {
        let full = || Err("There is not enough space on the disk.".to_owned());
        *service.work.disks.during_copy.lock().unwrap() = Some(Box::new(full));
        assert_eq!(ask(service, duplicate("win", "two", folder)), [Answer::Ok]);
        wait_for_event(service, "win", "not enough space on the disk. two wasn't made");
        assert_eq!(names(&setup.root.join("machines")), ["win"]);
        assert!(names(&drive).is_empty());
        service.machines().lock().get_mut("win").unwrap().clear_history();
    }
    ask(service, duplicate("win", "two", None));
    wait_for_event(service, "win", "Duplicated it as two.");
}

/// As a crash or a power cut leaves them at each step.
#[test]
fn a_copy_that_was_cut_short_is_never_a_machine_and_goes_as_the_service_starts() {
    let setup = setup("duplicate-cut", Pretend::default());
    let drive = drive(&setup);
    set_up(&setup, "win");
    let store = Store::new(setup.root.join("machines"));
    let settings = store.load().remove(0).1;
    let begin = |name: &str, place: Option<PathBuf>| {
        store.begin_copy(name, &format!("the word of {name}")).unwrap();
        if let Some(place) = place {
            fs::create_dir_all(&place).unwrap();
            store.locate_copy(name, &place).unwrap();
        }
        fs::write(store.disk(name), b"half").unwrap();
    };
    begin("here", None);
    begin("placed", Some(drive.join("placed")));
    // Its settings weren't whole yet.
    begin("unfinished", None);
    fs::write(home(&setup, "unfinished").join("machine.new.json"), "{").unwrap();
    // Another folder is where its place was, as another drive's at the same letter is.
    begin("swapped", Some(drive.join("swapped")));
    let swapped = drive.join("swapped");
    fs::write(swapped.join("copying"), "the word of another").unwrap();
    // The place was emptied, and the empty folder is left to whoever has it now.
    begin("emptied", Some(drive.join("emptied")));
    for file in ["emptied.vhdx", "copying"] {
        fs::remove_file(drive.join("emptied").join(file)).unwrap();
    }
    // Its place was deleted already, and this one's drive is off.
    begin("half-gone", Some(drive.join("half-gone")));
    fs::remove_dir_all(drive.join("half-gone")).unwrap();
    let (other, away) = (setup.root.join("other"), setup.root.join("away"));
    begin("off", Some(other.join("off")));
    fs::rename(&other, &away).unwrap();
    // This one was finished, but for the file that says it's being made.
    begin("whole", Some(drive.join("whole")));
    store.save("whole", &settings).unwrap();

    let service = again(&setup);
    let listed: Vec<String> = status(&service).into_iter().map(|machine| machine.name).collect();
    assert_eq!(listed, ["whole", "win"]);
    assert_eq!(names(&setup.root.join("machines")), ["off", "swapped", "whole", "win"]);
    assert_eq!(names(&drive), ["emptied", "swapped", "whole"]);
    assert_eq!(names(&swapped), ["copying", "swapped.vhdx"], "it isn't the copy's");
    assert_eq!(names(&drive.join("whole")), ["whole.vhdx"]);
    assert_eq!(names(&home(&setup, "whole")), ["location.json", "machine.json"]);
    let logged = service.work.logged.lock().unwrap().join("\n");
    assert!(
        logged.contains("The copy placed was cut short, and what there was of it is deleted."),
        "{logged}"
    );
    for left in ["off", "swapped"] {
        let said = format!("The copy {left} was cut short, and couldn't be deleted yet");
        assert!(logged.contains(&said), "{logged}");
    }
    drop(service);

    fs::rename(&away, &other).unwrap();
    again(&setup);
    assert_eq!(names(&setup.root.join("machines")), ["swapped", "whole", "win"]);
    assert!(names(&other).is_empty(), "gone once its drive is back");
}
