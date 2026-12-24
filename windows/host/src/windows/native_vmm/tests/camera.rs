//! The camera's helper, which gives made-up pictures here: this PC's camera stays off.

use super::super::camera::{Films, Log, tell, that_may_film, windows_folder};
use super::super::sound::{HeardBy, Listener, Room};
use super::*;
use guesthouse_hcs::host::{gives_few_rights, has_few_rights};
use guesthouse_hcs::signed_in::of_this_process;
use kosm_bus_host::camera::{IS_OFF, IS_ON, LONGEST_PACKET, Picture, ask, made_up};
use kosm_bus_host::packet_pipe::PacketPipe;

const SOON: Duration = Duration::from_secs(20);

#[test]
fn a_machine_has_the_cameras_helper_only_if_it_may_run_and_says_so() {
    let helper = || Some(PathBuf::from(CAMERA_HELPER));
    let owner = HeardBy::Owner("S-1-5-21-1-2-3-1001".into());
    // The service has more rights than the user whom it starts the helper as.
    for (as_whom, has_few_rights) in [(&HeardBy::This, true), (&owner, false)] {
        let (may, said) = that_may_film(helper(), as_whom, has_few_rights, &windows_folder());
        assert_eq!(may, helper().map(|helper| (helper, as_whom.clone())));
        assert!(matches!(said, Some(Event::Note(said)) if said.contains("this PC's camera")));
    }
    for (as_whom, has_few_rights) in
        [(HeardBy::This, false), (HeardBy::Nobody, false), (HeardBy::Nobody, true)]
    {
        let refused = that_may_film(helper(), &as_whom, has_few_rights, &windows_folder());
        assert!(matches!(refused, (None, Some(Event::Problem(_)))), "{as_whom:?}");
    }
    // One whose camera isn't turned on.
    assert_eq!(that_may_film(None, &owner, false, &windows_folder()), (None, None));
    assert_eq!(that_may_film(None, &HeardBy::Nobody, false, Path::new("nowhere")), (None, None));
}

/// It's known before the guest starts, so nobody finds out only when a program in it wants to film.
#[test]
fn a_windows_without_media_features_starts_no_helper_and_the_log_says_why() {
    let windows = Folder::new("no-media");
    fs::create_dir(windows.path("System32")).unwrap();
    let film = || that_may_film(Some(CAMERA_HELPER.into()), &HeardBy::This, true, &windows.0);
    for library in ["mf.dll", "mfplat.dll", "mfreadwrite.dll"] {
        let (None, Some(Event::Problem(said))) = film() else { panic!("without {library}") };
        assert!(said.contains("Media Feature Pack"), "{said}");
        fs::write(windows.path("System32").join(library), "").unwrap();
    }
    assert!(film().0.is_some());
}

/// A helper is ended when its user goes, also while the camera is on, and the machine's log has the end of it.
#[test]
fn the_log_says_that_the_camera_is_off_whatever_ended_the_helper() {
    let said = |lines: &[&str]| {
        let kept = Arc::new(Kept::default());
        let log = Mutex::new(Log::new(Arc::<Kept>::clone(&kept)));
        let lines: Vec<String> =
            lines.iter().map(|line| format!("guesthouse-camera-helper: {line}\n")).collect();
        tell(lines.concat().as_bytes(), &log);
        let said = kept.0.lock().unwrap().clone();
        said.iter().filter(|event| matches!(event, Event::Note(line) if line.ends_with(IS_OFF))).count()
    };
    assert_eq!(said(&[]), 0);
    assert_eq!(said(&["no picture"]), 0);
    assert_eq!(said(&[IS_ON]), 1);
    assert_eq!(said(&[IS_ON, IS_OFF]), 1);
    assert_eq!(said(&[IS_ON, "it stopped", IS_OFF, IS_ON]), 2);
}

/// However often a guest turns it on and off, the log has a few of them and the last word on it is true.
#[test]
fn a_guest_that_films_again_and_again_does_not_fill_the_log() {
    let kept = Arc::new(Kept::default());
    let mut log = Log::new(Arc::<Kept>::clone(&kept));
    let start = Instant::now();
    let said = || kept.0.lock().unwrap().clone();
    let times = |what: &str| said().iter().filter(|event| **event == Event::Note(what.into())).count();
    for second in 0..29 {
        for what in [IS_ON, IS_OFF] {
            log.take(what, start + Duration::from_secs(second));
        }
    }
    // The last that it says of the camera is that it's on, and one sentence is on why.
    assert_eq!((times(IS_ON), times(IS_OFF), said().len()), (21, 20, 42));
    log.helper_has_ended();
    assert_eq!(said().last(), Some(&Event::Note(IS_OFF.into())));
    log.take(IS_ON, start + Duration::from_secs(29));
    assert_eq!(said().last(), Some(&Event::Note(IS_ON.into())), "it went on");
    // There is room for one more by now, and only for one.
    log.take(IS_OFF, start + Duration::from_secs(31));
    assert_eq!(said().last(), Some(&Event::Note(IS_OFF.into())));
    log.take("no picture", start + Duration::from_secs(32));
    assert_eq!(times("no picture"), 0);
    // After a while there is for as many as before.
    for _ in 0..30 {
        log.take("no picture", start + Duration::from_secs(3600));
    }
    assert_eq!(times("no picture"), 20);
}

/// The real program, started with a token as the service does it. It's this test's own user's, as Windows gives
/// another's to nobody but a service.
#[test]
fn the_real_helper_runs_as_the_user_of_the_token_and_the_next_one_goes_on() {
    let Some(program) = built(CAMERA_HELPER) else {
        skipped("guesthouse-camera-helper isn't built");
        return;
    };
    let kept = Arc::new(Kept::default());
    let sink: Arc<dyn Sink> = Arc::<Kept>::clone(&kept);
    let name = format!(r"\\.\pipe\guesthouse-test-camera-{}", serial::pipe_tag().unwrap());
    let pipe = PacketPipe::serve(name.as_ref()).unwrap();
    let vmm = PacketPipe::connect(name.as_ref()).unwrap();
    assert!(pipe.accept(SOON).unwrap());
    let mut films = Films::new(program, HeardBy::This, &sink);
    films.words = vec!["--made-up", "1"];
    let own = of_this_process().unwrap();
    assert_eq!(gives_few_rights(&own.token), has_few_rights());
    if !has_few_rights() {
        let own = Listener { logon: own.logon, token: Some(Arc::new(own.token)) };
        assert!(films.play(&own, &pipe).err().unwrap().contains("administrator"));
        return;
    }
    let own = Listener { logon: own.logon, token: Some(Arc::new(own.token)) };
    for of_use in 1..=2 {
        let helper = films.play(&own, &pipe).unwrap();
        let (started, mut picture, mut packet) = (Instant::now(), Picture::new(of_use), [0; LONGEST_PACKET]);
        let whole = loop {
            assert!(started.elapsed() < SOON, "{:?}, {:?}", helper.ended(), kept.0.lock().unwrap());
            vmm.send(&ask(of_use)).unwrap();
            let size = vmm.receive(&mut packet, Some(Duration::from_millis(50))).unwrap();
            if let Some(whole) = size.and_then(|size| picture.take(&packet[..size])) {
                break whole;
            }
        };
        let number = u32::from_le_bytes(whole[..4].try_into().unwrap());
        assert!(whole == made_up(number), "a picture was changed on its way");
        // Ended while its camera is on. The VMM has its pipe all the same.
        drop(helper);
    }
    // The last one ends with the VMM, before the service does it.
    let helper = films.play(&own, &pipe).unwrap();
    vmm.send(&ask(3)).unwrap();
    drop(vmm);
    let started = Instant::now();
    while helper.ended().unwrap().is_none() {
        assert!(started.elapsed() < SOON, "it goes on without the VMM");
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(helper.ended().unwrap(), Some(0));
    let said = format!("{:?}", kept.0.lock().unwrap());
    assert!(!said.contains("no job"), "{said}");
}
