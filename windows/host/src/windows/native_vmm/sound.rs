//! The sound of a machine on Guesthouse's own VMM, for as long as one process of that runs.
//!
//! The VMM's end of it is a pipe that is served here, so the guest has its sound card however things stand on this
//! PC. What plays it is a program in a jail of its own, as the user who is to hear the machine and in their session
//! ([`kosm_bus_host::sound_player`]). It's there while the guest plays something, that user is at this PC and there is
//! a speaker. When any of that changes, or it dies, it's ended, and the next one started when it can be. Meanwhile the
//! guest plays to nobody, and the machine never waits for it.
//!
//! Nothing here looks at what the guest plays: only how much of it waits.

use super::each_line;
use crate::events::Sink;
use crate::identity::MachineId;
use guesthouse_hcs::signed_in::{SignedIn, at_the_console, is_the_system};
use guesthouse_jail::windows::Jailed;
use kosm_bus_host::packet_pipe::PacketPipe;
use kosm_bus_host::sound_player::{DefaultSpeaker, End, start};
use std::io::{self, Read};
use std::os::windows::io::OwnedHandle;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// How often it's looked whether the guest plays and the player is there.
const POLL: Duration = Duration::from_millis(20);
/// How often it's looked who is signed in, and which speaker is the default.
const LOOK: Duration = Duration::from_millis(500);
/// What the VMM says to show that it's there. A sound is longer.
const HELLO: usize = 4;
/// The waits before another player is started for one that didn't last: doubled each time, up to the longest.
const FIRST_WAIT: Duration = Duration::from_millis(500);
const LONGEST_WAIT: Duration = Duration::from_secs(10);
/// One that ran for so long did what it's for, so the next needn't wait.
const LASTED: Duration = Duration::from_secs(20);
/// How long the end of a machine waits for the end of its sound, which takes longer only if Windows is stuck.
const PATIENCE: Duration = Duration::from_secs(3);
/// How many lines of one player are told. It has little to say, and reads what a guest sends.
const MOST_WORDS: usize = 20;
/// How many may go wrong before no more is started for this run of the machine, as one that keeps failing isn't
/// started for ever.
const MOST_FAILURES: u32 = 5;
/// How long it takes until one of them doesn't count any more.
const FORGIVEN_AFTER: Duration = Duration::from_secs(10 * 60);

/// Whom a machine is to be heard by.
#[derive(Debug, Clone)]
pub(super) struct Listener {
    /// The one time that they signed in.
    pub(super) logon: u64,
    /// Nothing where this process is theirs.
    pub(super) token: Option<Arc<OwnedHandle>>,
}

/// What is said of a program that does something for a machine as a person, and what the VMM says first to it.
pub(super) struct Kind {
    /// How long that is. Any question or sound comes after it.
    hello: usize,
    is_off: &'static str,
    program: &'static str,
    has_none: &'static str,
}

const SOUND: Kind = Kind {
    hello: HELLO,
    is_off: "The machine isn't heard for now",
    program: "The program that plays the machine's sound",
    has_none: "The machine has no sound",
};

/// The camera's helper is started and ended in the same way, for a guest that films ([`super::camera`]).
pub(super) const CAMERA: Kind = Kind {
    hello: kosm_bus_host::camera::HELLO.len(),
    is_off: "The machine's camera gives no pictures for now",
    program: "The program that has this PC's camera for the machine",
    has_none: "The machine has no camera",
};

/// What there is on this PC for a machine's sound. Tests have another.
pub(super) trait Room {
    fn kind(&self) -> &'static Kind {
        &SOUND
    }
    /// Whoever is to hear it, if they are at this PC now.
    fn listener(&mut self) -> Result<Option<Listener>, String>;
    /// The speaker that it's to be heard on, by its name. That is only to see when it's another one: whether one can
    /// be opened is the player's to say, which is in the listener's own session.
    fn speaker(&mut self) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn play(&mut self, listener: &Listener, pipe: &PacketPipe) -> Result<Box<dyn Player>, String>;
}

/// One that plays. It ends when it's dropped.
pub(super) trait Player {
    /// Its exit code, once it has ended.
    fn ended(&self) -> io::Result<Option<u32>>;
}

impl Player for Jailed {
    fn ended(&self) -> io::Result<Option<u32>> {
        self.try_wait()
    }
}

/// Who hears a machine's sound.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum HeardBy {
    /// The user of this process, which is no service.
    This,
    /// The one with this SID, whenever they're signed in at this PC's console. Nobody else, as the machine is theirs.
    Owner(String),
    /// Nobody, as it isn't known whose the machine is.
    Nobody,
}

impl HeardBy {
    pub(super) fn of(owner: Option<&str>) -> Self {
        Self::for_a(is_the_system().ok(), owner)
    }

    /// `service` is whether this process is the system, if that's known. The system itself never plays anything.
    fn for_a(service: Option<bool>, owner: Option<&str>) -> Self {
        match (service, owner) {
            (Some(false), _) => HeardBy::This,
            (Some(true), Some(owner)) => HeardBy::Owner(owner.to_owned()),
            _ => HeardBy::Nobody,
        }
    }

    /// Whether that is who is at the console.
    pub(super) fn listener(
        &self,
        there: impl FnOnce() -> Result<Option<SignedIn>, String>,
    ) -> Result<Option<Listener>, String> {
        match self {
            HeardBy::This => Ok(Some(Listener { logon: 0, token: None })),
            HeardBy::Nobody => Ok(None),
            HeardBy::Owner(owner) => Ok(there()?
                .filter(|there| there.user == *owner)
                .map(|SignedIn { logon, token, .. }| Listener { logon, token: Some(Arc::new(token)) })),
        }
    }
}

/// What is played by which program, and to whom.
pub(super) struct Plays {
    pub(super) program: PathBuf,
    /// The machine's, whose name the volume mixer shows.
    pub(super) machine: MachineId,
    pub(super) name: String,
    pub(super) heard_by: HeardBy,
    pub(super) sink: Arc<dyn Sink>,
}

/// This PC, with the real player. It stays on the thread that it's made on.
pub(super) struct ThisPc {
    plays: Plays,
    speaker: Option<DefaultSpeaker>,
    /// The last that a player said. The next one may well say the same.
    said: Arc<Mutex<String>>,
}

impl ThisPc {
    pub(super) fn new(plays: Plays) -> Self {
        Self { plays, speaker: None, said: Arc::default() }
    }
}

impl Room for ThisPc {
    fn listener(&mut self) -> Result<Option<Listener>, String> {
        self.plays.heard_by.listener(|| at_the_console().map_err(|error| error.to_string()))
    }

    fn speaker(&mut self) -> Result<Option<String>, String> {
        let speaker = match &mut self.speaker {
            Some(speaker) => speaker,
            none => none.insert(DefaultSpeaker::new().map_err(|error| error.to_string())?),
        };
        speaker.now().map_err(|error| error.to_string())
    }

    fn play(&mut self, listener: &Listener, pipe: &PacketPipe) -> Result<Box<dyn Player>, String> {
        let Plays { program, machine, name, sink, .. } = &self.plays;
        let started = start(program, (machine.0, name), listener.token.clone(), pipe);
        let (player, errors) =
            started.map_err(|error| format!("{} didn't start: {error}", program.display()))?;
        let sink = Arc::clone(sink);
        let said = Arc::clone(&self.said);
        thread::spawn(move || tell_what_is_new(errors, &said, sink.as_ref()));
        Ok(Box::new(player))
    }
}

/// Passes on what a player says, but for what the one before it said last.
fn tell_what_is_new(errors: impl Read, said: &Mutex<String>, sink: &dyn Sink) {
    let mut left = MOST_WORDS;
    each_line(errors, |line| {
        let mut said = said.lock().unwrap_or_else(PoisonError::into_inner);
        if left > 0 && *said != line {
            left -= 1;
            *said = line.to_owned();
            sink.note(line);
        }
    });
}

/// A machine's sound. It ends when this is dropped.
pub(super) struct Sound {
    is_over: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Sound {
    /// Serves the pipe called `pipe`, to a VMM in `container` if it's in one, and plays what comes in `room`.
    pub(super) fn start(
        pipe: &str,
        container: Option<&str>,
        room: impl FnOnce() -> Box<dyn Room> + Send + 'static,
        sink: &Arc<dyn Sink>,
    ) -> Result<Self, String> {
        let container = container.map(str::parse).transpose()?;
        let pipe =
            PacketPipe::serve_for(pipe.as_ref(), container.as_ref()).map_err(|error| error.to_string())?;
        let is_over = Arc::new(AtomicBool::new(false));
        let thread = {
            let (is_over, sink) = (Arc::clone(&is_over), Arc::clone(sink));
            thread::Builder::new().name("sound".into()).spawn(move || {
                // A machine that ends before its VMM came has no use for it.
                if meet(&pipe, &is_over).unwrap_or(false) {
                    Watch::new(pipe, room(), sink).run(&is_over);
                }
            })
        };
        Ok(Self { is_over, thread: Some(thread.map_err(|error| error.to_string())?) })
    }
}

impl Drop for Sound {
    fn drop(&mut self) {
        self.is_over.store(true, Ordering::Release);
        let Some(thread) = self.thread.take() else { return };
        let started = Instant::now();
        while !thread.is_finished() && started.elapsed() < PATIENCE {
            thread::sleep(Duration::from_millis(1));
        }
        if thread.is_finished() {
            let _ = thread.join();
        }
    }
}

/// Waits for the VMM, which says something at once. Whoever leaves without a word only looked for the pipe.
fn meet(pipe: &PacketPipe, is_over: &AtomicBool) -> io::Result<bool> {
    while !is_over.load(Ordering::Acquire) {
        if !pipe.accept(POLL)? {
            continue;
        }
        while !is_over.load(Ordering::Acquire) {
            match pipe.waiting() {
                Ok(0) => thread::sleep(POLL),
                Ok(_) => return Ok(true),
                Err(_) => break,
            }
        }
        pipe.let_go()?;
    }
    Ok(false)
}

/// Why nothing plays it now, each said once until something does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Silent {
    NobodyThere,
    NoSpeaker,
    /// Windows didn't say who is there.
    Unknown,
    Failed,
}

struct Playing {
    player: Box<dyn Player>,
    logon: u64,
    speaker: Option<String>,
    since: Instant,
}

struct Watch {
    pipe: PacketPipe,
    room: Box<dyn Room>,
    sink: Arc<dyn Sink>,
    playing: Option<Playing>,
    /// Who and what was there when it was last looked, and when that was. The first is kept only while the guest plays,
    /// as a token of somebody who has signed out keeps their session from ending for good.
    listener: Option<Listener>,
    logon: Option<u64>,
    /// Whether Windows said who is there.
    is_known: bool,
    speaker: Option<String>,
    looked: Option<Instant>,
    /// Before then no player is started.
    not_before: Option<Instant>,
    wait: Duration,
    failures: u32,
    /// When the last of them was.
    failing_since: Option<Instant>,
    told: Option<Silent>,
}

impl Watch {
    fn new(pipe: PacketPipe, room: Box<dyn Room>, sink: Arc<dyn Sink>) -> Self {
        Self {
            pipe,
            room,
            sink,
            playing: None,
            listener: None,
            logon: None,
            is_known: false,
            speaker: None,
            looked: None,
            not_before: None,
            wait: FIRST_WAIT,
            failures: 0,
            failing_since: None,
            told: None,
        }
    }

    fn run(&mut self, is_over: &AtomicBool) {
        while !is_over.load(Ordering::Acquire) && self.step(Instant::now()) {
            thread::sleep(POLL);
        }
    }

    /// Does what there is to do now. False once the VMM has gone.
    fn step(&mut self, now: Instant) -> bool {
        let Ok(waiting) = self.pipe.waiting() else { return false };
        self.look_after_the_player(now);
        let plays = waiting > self.room.kind().hello;
        // Nobody is asked anything for a guest that plays nothing.
        if (self.playing.is_some() || plays)
            && self.looked.is_none_or(|looked| now.saturating_duration_since(looked) >= LOOK)
        {
            self.looked = Some(now);
            self.look();
        }
        if self.playing.is_none() && plays && !self.starts(now) {
            // What nobody hears now isn't to be heard later either.
            return self.pipe.forget().is_ok();
        }
        if self.playing.is_none() && !plays {
            (self.listener, self.looked) = (None, None);
        }
        true
    }

    /// Finds out who and what is there, and ends a player that is for somebody else or on another speaker.
    fn look(&mut self) {
        let before = (self.logon, self.speaker.clone());
        let listener = self.room.listener();
        self.is_known = listener.is_ok();
        self.listener = listener.unwrap_or_else(|why| {
            self.tell(Silent::Unknown, &format!("Windows doesn't say who is signed in: {why}"));
            None
        });
        // If Windows doesn't say, it's taken to be the one that it was. That is no reason to end a player.
        if let Ok(speaker) = self.room.speaker() {
            self.speaker = speaker;
        }
        self.logon = self.listener.as_ref().map(|listener| listener.logon);
        let now = (self.logon, self.speaker.clone());
        if self
            .playing
            .as_ref()
            .is_some_and(|playing| (Some(playing.logon), &playing.speaker) != (now.0, &now.1))
        {
            self.playing = None;
        }
        if now != before {
            // What was wrong with the others says nothing of these.
            (self.not_before, self.wait) = (None, FIRST_WAIT);
        }
        if now.0 != before.0 {
            self.failures = 0;
        }
    }

    fn look_after_the_player(&mut self, now: Instant) {
        let Some(playing) = &self.playing else { return };
        let ended = match playing.player.ended() {
            Ok(None) => {
                if now.saturating_duration_since(playing.since) >= LASTED {
                    (self.wait, self.told) = (FIRST_WAIT, None);
                }
                return;
            }
            Ok(Some(code)) => End::of(code).ok_or_else(|| format!("it ended with {code:#x}")),
            Err(error) => Err(error.to_string()),
        };
        let logon = playing.logon;
        self.playing = None;
        match ended {
            Ok(End::Silence) => {}
            // The machine hasn't, or its pipe would say so here too.
            Ok(End::Machine | End::NoLongerThere) => self.wait_a_little(now),
            Ok(End::NoSpeaker) => {
                self.tell(Silent::NoSpeaker, "this PC's speaker can't be opened");
                self.wait_a_little(now);
            }
            Err(why) => {
                // Windows ends the programs of a user who signs out. That is no fault of theirs.
                self.look();
                if self.logon == Some(logon) {
                    self.failed(now, &why);
                }
            }
        }
        // The next is started with what is there then.
        self.looked = None;
    }

    /// Starts a player if there may be one now.
    fn starts(&mut self, now: Instant) -> bool {
        if self.failures >= MOST_FAILURES || self.not_before.is_some_and(|then| now < then) {
            return false;
        }
        let Some(listener) = &self.listener else {
            if self.is_known {
                self.tell(Silent::NobodyThere, "the user whose machine it is isn't signed in at this PC");
            }
            return false;
        };
        match self.room.play(listener, &self.pipe) {
            Ok(player) => {
                let (logon, speaker) = (listener.logon, self.speaker.clone());
                self.playing = Some(Playing { player, logon, speaker, since: now });
                true
            }
            Err(why) => {
                self.failed(now, &why);
                false
            }
        }
    }

    fn failed(&mut self, now: Instant, why: &str) {
        let since = self.failing_since.map_or(Duration::ZERO, |since| now.saturating_duration_since(since));
        let forgiven = since.as_secs() / FORGIVEN_AFTER.as_secs();
        self.failures = self.failures.saturating_sub(forgiven.try_into().unwrap_or(u32::MAX)) + 1;
        self.failing_since = Some(now);
        if self.failures == MOST_FAILURES {
            let Kind { program, has_none, .. } = self.room.kind();
            self.sink.problem(format!(
                "{program} failed {MOST_FAILURES} times, the last time as {why}. {has_none} until it's started \
                 again."
            ));
            return;
        }
        self.tell(Silent::Failed, &format!("its program failed: {why}"));
        self.wait_a_little(now);
    }

    fn wait_a_little(&mut self, now: Instant) {
        self.not_before = Some(now + self.wait);
        self.wait = (self.wait * 2).min(LONGEST_WAIT);
    }

    fn tell(&mut self, silent: Silent, why: &str) {
        if self.told != Some(silent) {
            self.told = Some(silent);
            let said = format!("{}: {why}.", self.room.kind().is_off);
            match silent {
                Silent::NobodyThere | Silent::NoSpeaker => self.sink.note(said),
                Silent::Unknown | Silent::Failed => self.sink.problem(said),
            }
        }
    }
}

#[cfg(test)]
mod tests;
