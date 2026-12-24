//! A machine's sound with a made-up PC: who is signed in, which speaker there is and what plays are the test's. The
//! clock is too, but where a real player plays silence.

use super::*;
use crate::events::{Event, Kept};
use guesthouse_hcs::serial::pipe_tag;
use std::sync::atomic::AtomicU32;

const OWNER: &str = "S-1-5-21-1-2-3-1001";
const RUNS: u32 = u32::MAX;
/// More than any test takes.
const LIMIT: Duration = Duration::from_secs(60);

/// What one player was started with, and how it ended.
struct Played {
    logon: u64,
    speaker: Option<String>,
    code: Arc<AtomicU32>,
    /// Whether it was ended from here.
    dropped: Arc<AtomicBool>,
}

#[derive(Default)]
struct Pc {
    listener: Option<u64>,
    does_not_say: bool,
    speaker: Option<&'static str>,
    does_not_say_which: bool,
    does_not_start: bool,
    looks: usize,
    players: Vec<Played>,
}

#[derive(Clone, Default)]
struct MadeUp(Arc<Mutex<Pc>>);

impl Room for MadeUp {
    fn listener(&mut self) -> Result<Option<Listener>, String> {
        let mut pc = self.0.lock().unwrap();
        pc.looks += 1;
        if pc.does_not_say {
            return Err("no".into());
        }
        Ok(pc.listener.map(|logon| Listener { logon, token: None }))
    }

    fn speaker(&mut self) -> Result<Option<String>, String> {
        let pc = self.0.lock().unwrap();
        if pc.does_not_say_which { Err("no".into()) } else { Ok(pc.speaker.map(str::to_owned)) }
    }

    fn play(&mut self, listener: &Listener, _: &PacketPipe) -> Result<Box<dyn Player>, String> {
        let mut pc = self.0.lock().unwrap();
        if pc.does_not_start {
            return Err("it isn't there".into());
        }
        let (code, dropped) = (Arc::new(AtomicU32::new(RUNS)), Arc::new(AtomicBool::new(false)));
        let speaker = pc.speaker.map(str::to_owned);
        pc.players.push(Played {
            logon: listener.logon,
            speaker,
            code: Arc::clone(&code),
            dropped: Arc::clone(&dropped),
        });
        Ok(Box::new(Stand { code, dropped }))
    }
}

struct Stand {
    code: Arc<AtomicU32>,
    dropped: Arc<AtomicBool>,
}

impl Player for Stand {
    fn ended(&self) -> io::Result<Option<u32>> {
        let code = self.code.load(Ordering::SeqCst);
        Ok((code != RUNS).then_some(code))
    }
}

impl Drop for Stand {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::SeqCst);
    }
}

fn a_pipe() -> String {
    format!(r"\\.\pipe\guesthouse-test-sound-{}", pipe_tag().unwrap())
}

/// A VMM and what looks after its sound, one step at a time.
struct Setup {
    pc: MadeUp,
    vmm: Option<PacketPipe>,
    watch: Watch,
    kept: Arc<Kept>,
    now: Instant,
}

impl Setup {
    fn new(listener: Option<u64>, speaker: Option<&'static str>) -> Self {
        let pc = MadeUp::default();
        (pc.0.lock().unwrap().listener, pc.0.lock().unwrap().speaker) = (listener, speaker);
        let name = a_pipe();
        let pipe = PacketPipe::serve(name.as_ref()).unwrap();
        let vmm = PacketPipe::connect(name.as_ref()).unwrap();
        assert!(pipe.accept(LIMIT).unwrap());
        assert!(vmm.send(&[0; HELLO]).unwrap());
        let kept = Arc::new(Kept::default());
        let watch = Watch::new(pipe, Box::new(pc.clone()), Arc::<Kept>::clone(&kept));
        Self { pc, vmm: Some(vmm), watch, kept, now: Instant::now() }
    }

    /// Lets the guest play for so long, and says whether the VMM could go on all the time.
    fn plays_for(&mut self, time: Duration) {
        let until = self.now + time;
        while self.now < until {
            assert!(self.vmm.as_ref().unwrap().send(&[1; 1924]).unwrap(), "the VMM had to wait");
            assert!(self.watch.step(self.now));
            // What a player would do.
            if self.watch.playing.is_some() {
                self.watch.pipe.forget().unwrap();
            }
            self.now += Duration::from_millis(100);
        }
    }

    fn change(&self, change: impl FnOnce(&mut Pc)) {
        change(&mut self.pc.0.lock().unwrap());
    }

    /// The last player ends by itself.
    fn ends_with(&self, code: u32) {
        self.change(|pc| pc.players.last().unwrap().code.store(code, Ordering::SeqCst));
    }

    /// Whom each player so far was for, and on which speaker.
    fn players(&self) -> Vec<(u64, Option<String>)> {
        let pc = self.pc.0.lock().unwrap();
        pc.players.iter().map(|played| (played.logon, played.speaker.clone())).collect()
    }

    /// How many players run now.
    fn running(&self) -> usize {
        let pc = self.pc.0.lock().unwrap();
        pc.players.iter().filter(|played| !played.dropped.load(Ordering::SeqCst)).count()
    }

    fn said(&self) -> Vec<Event> {
        self.kept.0.lock().unwrap().clone()
    }
}

const SECOND: Duration = Duration::from_secs(1);

fn on(logon: u64, speaker: &str) -> (u64, Option<String>) {
    (logon, Some(speaker.to_owned()))
}

#[test]
fn a_machine_that_starts_with_nobody_signed_in_is_heard_once_its_user_is() {
    let mut setup = Setup::new(None, Some("one"));
    setup.plays_for(SECOND * 30);
    assert_eq!(setup.players(), []);
    assert!(matches!(&setup.said()[..], [Event::Note(said)] if said.contains("isn't signed in")));
    // And nothing from before is.
    assert_eq!(setup.watch.pipe.waiting().unwrap(), 0);
    setup.change(|pc| pc.listener = Some(7));
    setup.plays_for(SECOND);
    assert_eq!((setup.players(), setup.running()), (vec![on(7, "one")], 1));
}

#[test]
fn whoever_signs_out_hears_it_no_more_and_the_next_time_they_do_again() {
    let mut setup = Setup::new(Some(7), Some("one"));
    setup.plays_for(SECOND);
    setup.change(|pc| pc.listener = None);
    setup.plays_for(SECOND);
    assert_eq!((setup.players().len(), setup.running()), (1, 0), "ended from here");
    setup.change(|pc| pc.listener = Some(8));
    setup.plays_for(SECOND);
    assert_eq!(setup.players(), [on(7, "one"), on(8, "one")]);

    // Windows ended the player first, which is no failure, however often it happens.
    for logon in 9..30 {
        setup.ends_with(0x4001_0004);
        setup.change(|pc| pc.listener = None);
        setup.plays_for(SECOND);
        setup.change(|pc| pc.listener = Some(logon));
        setup.plays_for(SECOND);
        assert_eq!((setup.players().last().unwrap().0, setup.running()), (logon, 1));
    }
    assert!(!setup.said().iter().any(|event| matches!(event, Event::Problem(_))), "{:?}", setup.said());

    // One signs in where another was, without a moment between them.
    setup.change(|pc| pc.listener = Some(40));
    setup.plays_for(SECOND);
    assert_eq!((setup.players().last().unwrap().0, setup.running()), (40, 1));
}

#[test]
fn the_sound_moves_to_the_speaker_that_is_chosen_and_waits_for_one_that_comes() {
    let mut setup = Setup::new(Some(7), Some("one"));
    setup.plays_for(SECOND);
    setup.change(|pc| pc.speaker = Some("two"));
    setup.plays_for(SECOND);
    assert_eq!((setup.players(), setup.running()), (vec![on(7, "one"), on(7, "two")], 1));

    // It's unplugged, and there is no other: the players that are tried find none, and there are few of them.
    setup.change(|pc| pc.speaker = None);
    setup.ends_with(End::NoLongerThere as u32);
    for _ in 0..600 {
        setup.plays_for(Duration::from_millis(100));
        setup.ends_with(End::NoSpeaker as u32);
    }
    // Five while the waits get longer, and then one every ten seconds.
    let tried = setup.players().len() - 2;
    assert!((8..=11).contains(&tried), "{tried}");
    assert!(
        matches!(&setup.said()[..], [Event::Note(said)] if said.contains("speaker")),
        "{:?}",
        setup.said()
    );

    // The next one is used at once, not after the wait.
    setup.change(|pc| pc.speaker = Some("three"));
    setup.plays_for(SECOND);
    assert_eq!((setup.players().last().unwrap(), setup.running()), (&on(7, "three"), 1));
}

/// One wrong answer of Windows' is no other speaker, and one that is chosen meanwhile is found afterwards.
#[test]
fn a_player_goes_on_while_windows_does_not_say_which_speaker_there_is() {
    let mut setup = Setup::new(Some(7), Some("one"));
    setup.plays_for(SECOND);
    for does_not in [true, false] {
        setup.change(|pc| pc.does_not_say_which = does_not);
        setup.plays_for(LOOK * 3);
        assert_eq!((setup.players(), setup.running()), (vec![on(7, "one")], 1));
    }
    setup.change(|pc| (pc.does_not_say_which, pc.speaker) = (true, Some("two")));
    setup.plays_for(LOOK * 3);
    setup.change(|pc| pc.does_not_say_which = false);
    setup.plays_for(LOOK * 3);
    assert_eq!((setup.players(), setup.running()), (vec![on(7, "one"), on(7, "two")], 1));
}

#[test]
fn a_player_that_dies_is_followed_by_a_few_more_and_then_by_none() {
    let mut setup = Setup::new(Some(7), Some("one"));
    setup.plays_for(SECOND);
    setup.ends_with(0xC000_0005);
    setup.plays_for(SECOND * 2);
    assert_eq!((setup.players().len(), setup.running()), (2, 1));
    assert!(matches!(&setup.said()[..], [Event::Problem(said)] if said.contains("0xc0000005")));
    // This one lasts for a while, so another failure is told again, but the first still counts.
    setup.plays_for(LASTED);
    for _ in 0..1200 {
        setup.ends_with(1);
        setup.plays_for(Duration::from_millis(100));
    }
    assert_eq!((setup.players().len(), setup.running()), (MOST_FAILURES as usize, 0));
    assert!(matches!(setup.said().last(), Some(Event::Problem(said)) if said.contains("started again")));
    assert_eq!(setup.said().len(), 3, "{:?}", setup.said());

    // One that fails now and then goes on being started.
    let mut setup = Setup::new(Some(7), Some("one"));
    for _ in 0..2 * MOST_FAILURES {
        setup.plays_for(FORGIVEN_AFTER + SECOND * 15);
        assert_eq!(setup.running(), 1);
        setup.ends_with(1);
    }

    let mut setup = Setup::new(Some(7), Some("one"));
    setup.change(|pc| pc.does_not_start = true);
    setup.plays_for(SECOND * 120);
    assert_eq!(setup.said().len(), 2, "{:?}", setup.said());
}

#[test]
fn a_guest_that_plays_nothing_has_no_player_and_nobody_is_asked() {
    let mut setup = Setup::new(Some(7), Some("one"));
    for _ in 0..100 {
        assert!(setup.watch.step(setup.now));
        setup.now += SECOND;
    }
    assert_eq!((setup.players().len(), setup.pc.0.lock().unwrap().looks), (0, 0));
    setup.plays_for(SECOND);
    setup.ends_with(End::Silence as u32);
    for _ in 0..100 {
        assert!(setup.watch.step(setup.now));
        setup.now += SECOND;
    }
    assert_eq!((setup.players().len(), setup.running()), (1, 0));
    assert!(setup.watch.listener.is_none(), "nobody's rights are kept");
    setup.plays_for(SECOND);
    assert_eq!(setup.players().len(), 2, "without a wait");
    assert_eq!(setup.said(), []);

    // The VMM goes.
    setup.vmm = None;
    assert!(!setup.watch.step(setup.now));
}

#[test]
fn it_is_heard_by_nobody_if_windows_does_not_say_who_is_there() {
    let mut setup = Setup::new(Some(7), Some("one"));
    setup.plays_for(SECOND);
    setup.change(|pc| pc.does_not_say = true);
    setup.plays_for(SECOND * 5);
    assert_eq!((setup.players().len(), setup.running()), (1, 0));
    // Once, and not that nobody is there, which isn't known.
    assert!(matches!(&setup.said()[..], [Event::Problem(said)] if said.contains("who is signed in")));
    setup.change(|pc| pc.does_not_say = false);
    setup.plays_for(SECOND);
    assert_eq!((setup.players().len(), setup.running()), (2, 1));
}

#[test]
fn players_that_say_the_same_are_told_once_and_none_is_told_without_end() {
    let (kept, said) = (Kept::default(), Mutex::default());
    for _ in 0..3 {
        tell_what_is_new("no speaker\n".as_bytes(), &said, &kept);
    }
    assert_eq!(*kept.0.lock().unwrap(), [Event::Note("no speaker".into())]);
    let much: String = (0..1000).map(|line| format!("{line}\n")).collect();
    tell_what_is_new(much.as_bytes(), &said, &kept);
    assert_eq!(kept.0.lock().unwrap().len(), 1 + MOST_WORDS);
}

/// The service is the system, and a machine is nobody's but its owner's.
#[test]
fn only_the_owner_of_a_machine_hears_it_and_never_the_system() {
    assert_eq!(HeardBy::for_a(Some(false), Some(OWNER)), HeardBy::This);
    assert_eq!(HeardBy::for_a(Some(true), Some(OWNER)), HeardBy::Owner(OWNER.into()));
    for (service, owner) in [(Some(true), None), (None, Some(OWNER)), (None, None)] {
        assert_eq!(HeardBy::for_a(service, owner), HeardBy::Nobody);
    }
    assert_eq!(HeardBy::of(Some(OWNER)), HeardBy::This, "a test is no service");

    let token = || OwnedHandle::from(std::fs::File::open(std::env::current_exe().unwrap()).unwrap());
    let there = |user: &str| Ok(Some(SignedIn { user: user.to_owned(), logon: 7, token: token() }));
    let owner = HeardBy::Owner(OWNER.into());
    let heard = owner.listener(|| there(OWNER)).unwrap().unwrap();
    assert!(heard.logon == 7 && heard.token.is_some(), "with their own rights");
    // Another user of this PC, one whose SID only starts as theirs does, and nobody.
    assert!(owner.listener(|| there("S-1-5-21-1-2-3-1002")).unwrap().is_none());
    assert!(owner.listener(|| there("S-1-5-21-1-2-3-10010")).unwrap().is_none());
    assert!(owner.listener(|| Ok(None)).unwrap().is_none());
    assert!(owner.listener(|| Err("no".into())).is_err());
    assert!(HeardBy::Nobody.listener(|| there(OWNER)).unwrap().is_none());
}

#[test]
fn the_vmm_finds_its_pipe_also_after_one_that_only_looked_and_the_end_waits_for_nothing() {
    let sink: Arc<dyn Sink> = Arc::new(Kept::default());
    let pc = MadeUp::default();
    let name = a_pipe();
    let room = pc.clone();
    let sound = Sound::start(&name, None, move || Box::new(room), &sink).unwrap();
    // Leaves without a word.
    drop(PacketPipe::connect(name.as_ref()).unwrap());
    let started = Instant::now();
    let vmm = loop {
        match PacketPipe::connect(name.as_ref()) {
            Ok(vmm) => break vmm,
            Err(error) => assert!(started.elapsed() < LIMIT, "{error}"),
        }
        thread::sleep(POLL);
    };
    vmm.send(&[0; HELLO]).unwrap();
    pc.0.lock().unwrap().listener = Some(7);
    while pc.0.lock().unwrap().players.is_empty() {
        assert!(started.elapsed() < LIMIT);
        vmm.send(&[1; 1924]).unwrap();
        thread::sleep(POLL);
    }
    let started = Instant::now();
    drop(sound);
    assert!(started.elapsed() < PATIENCE);
    assert!(pc.0.lock().unwrap().players.iter().all(|played| played.dropped.load(Ordering::SeqCst)));
    assert!(vmm.send(&[1; 1924]).is_err(), "the pipe is still there");
}

/// The real player with this PC's own speaker, which gets nothing but silence.
#[test]
fn the_real_player_takes_what_a_guest_plays() {
    use crate::windows::native_vmm::SOUND_HELPER;
    use crate::windows::native_vmm::tests::needs::{built, for_every_container, skipped};
    let Some(program) = built(SOUND_HELPER) else {
        skipped("guesthouse-kosm-helper isn't built");
        return;
    };
    if !matches!(DefaultSpeaker::new().and_then(|speaker| speaker.now()), Ok(Some(_))) {
        skipped("this PC has no speaker");
        return;
    }
    for_every_container(&program);
    let kept = Arc::new(Kept::default());
    let sink: Arc<dyn Sink> = Arc::<Kept>::clone(&kept);
    let plays = Plays {
        program,
        machine: MachineId(0x7e57),
        name: "guesthouse-test".into(),
        heard_by: HeardBy::This,
        sink: Arc::clone(&sink),
    };
    let name = a_pipe();
    let pipe = PacketPipe::serve(name.as_ref()).unwrap();
    let vmm = PacketPipe::connect(name.as_ref()).unwrap();
    assert!(pipe.accept(LIMIT).unwrap());
    let mut watch = Watch::new(pipe, Box::new(ThisPc::new(plays)), sink);
    let started = Instant::now();
    // Nothing here takes a packet out of the pipe once there is a player, so it's the player that did.
    let mut taken = 0;
    while taken < 20 {
        assert!(started.elapsed() < LIMIT, "{:?}", kept.0.lock().unwrap());
        vmm.send(&[1, 0, 0, 0, 0, 0, 0, 0]).unwrap();
        assert!(watch.step(Instant::now()));
        thread::sleep(Duration::from_millis(10));
        if watch.playing.is_some() && watch.pipe.waiting().unwrap() == 0 {
            taken += 1;
        }
    }
    assert_eq!(*kept.0.lock().unwrap(), []);
}
