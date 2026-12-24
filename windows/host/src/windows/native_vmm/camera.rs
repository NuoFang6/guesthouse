//! This PC's camera for a machine on Guesthouse's own VMM whose camera is turned on.
//!
//! The VMM's end of it is a pipe that is served here. What has the camera is a program that runs as the user whose
//! machine it is, in their session. Like the one for the [`sound`](super::sound), it's there only while a program in
//! the guest films and that user is at this PC, and nothing here looks at what the two say to each other.

use super::each_line;
use super::sound::{CAMERA, HeardBy, Kind, Listener, Player, Room};
use crate::events::{Event, Sink};
use guesthouse_hcs::host::gives_few_rights;
use guesthouse_hcs::process::Process;
use guesthouse_hcs::signed_in::at_the_console;
use guesthouse_jail::windows::name_handles;
use kosm_bus_host::camera::{HANDLES, IS_OFF, IS_ON};
use kosm_bus_host::packet_pipe::PacketPipe;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

/// How long the end of a machine waits for the end of what has the camera.
const PATIENCE: Duration = Duration::from_secs(1);
/// What of Windows the helper needs. An N edition has them only with Microsoft's Media Feature Pack.
const LIBRARIES: [&str; 3] = ["mf.dll", "mfplat.dll", "mfreadwrite.dll"];
/// How many lines of the helpers a machine's log takes at once, and how long it is until it takes one more.
const MOST_WORDS: u32 = 20;
const ONE_MORE: Duration = Duration::from_secs(30);
const TOO_OFTEN: &str =
    "The camera goes on and off so often that this log doesn't always say when it went off.";
const TOO_MANY_RIGHTS: &str = "it would run with an administrator's rights";

/// Where Windows is.
pub(super) fn windows_folder() -> PathBuf {
    std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into()).into()
}

/// The camera's helper, for a machine whose camera is turned on, if it may run, and what there is to say of it. It
/// runs only with the rights of a person's own programs, of which another user's are looked at when it's started.
pub(super) fn that_may_film(
    helper: Option<PathBuf>,
    as_whom: &HeardBy,
    has_few_rights: bool,
    windows: &Path,
) -> (Option<(PathBuf, HeardBy)>, Option<Event>) {
    let Some(helper) = helper else { return (None, None) };
    #[allow(clippy::disallowed_methods)] // Windows' own files
    let has_all = LIBRARIES.iter().all(|library| windows.join("System32").join(library).is_file());
    let why = match as_whom {
        _ if !has_all => "this Windows has no media features, which its Media Feature Pack brings",
        HeardBy::This if !has_few_rights => TOO_MANY_RIGHTS,
        HeardBy::Nobody => "it isn't known whose machine this is",
        HeardBy::This | HeardBy::Owner(_) => {
            let what =
                "Its camera is on: a program in the guest that films gets the pictures of this PC's camera.";
            return (Some((helper, as_whom.clone())), Some(Event::Note(what.into())));
        }
    };
    let said = format!("It has no camera, as the program that has this PC's for it can't be started: {why}.");
    (None, Some(Event::Problem(said)))
}

/// What has the camera, and as whom it runs.
pub(super) struct Films {
    program: PathBuf,
    as_whom: HeardBy,
    /// What its command line has besides, which is nothing but in a test.
    pub(super) words: Vec<&'static str>,
    log: Arc<Mutex<Log>>,
}

impl Films {
    pub(super) fn new(program: PathBuf, as_whom: HeardBy, sink: &Arc<dyn Sink>) -> Self {
        Self { program, as_whom, words: Vec::new(), log: Arc::new(Mutex::new(Log::new(Arc::clone(sink)))) }
    }
}

impl Room for Films {
    fn kind(&self) -> &'static Kind {
        &CAMERA
    }

    fn listener(&mut self) -> Result<Option<Listener>, String> {
        self.as_whom.listener(|| at_the_console().map_err(|error| error.to_string()))
    }

    fn play(&mut self, person: &Listener, pipe: &PacketPipe) -> Result<Box<dyn Player>, String> {
        if person.token.as_deref().is_some_and(|token| !gives_few_rights(token)) {
            return Err(TOO_MANY_RIGHTS.into());
        }
        let start = || {
            let pipe = [pipe.for_a_helper()?];
            let named = name_handles(HANDLES, &pipe);
            let line: Vec<&str> =
                ["--handles", &named].into_iter().chain(self.words.iter().copied()).collect();
            let (errors, write) = io::pipe()?;
            let helper =
                Process::start_as(person.token.as_deref(), &self.program, &line, &pipe, write.into())?;
            Ok((helper, errors))
        };
        let (helper, errors) = start()
            .map_err(|error: io::Error| format!("{} didn't start: {error}", self.program.display()))?;
        let log = Arc::clone(&self.log);
        thread::spawn(move || tell(errors, &log));
        Ok(Box::new(Helper(helper)))
    }
}

/// What a machine's log gets of all its helpers. A guest that turns its camera on and off without end doesn't push all
/// else out of it.
pub(super) struct Log {
    sink: Arc<dyn Sink>,
    left: u32,
    /// When there was last one more.
    since: Instant,
    /// Whether the log's last word is that the camera is on.
    says_on: bool,
    has_said_so: bool,
}

impl Log {
    pub(super) fn new(sink: Arc<dyn Sink>) -> Self {
        Self { sink, left: MOST_WORDS, since: Instant::now(), says_on: false, has_said_so: false }
    }

    /// Takes a line of a helper that runs. That the camera went on is never left out. That it went off is, if there is
    /// too much of it, so then the log says for a while longer that it's on.
    pub(super) fn take(&mut self, line: &str, now: Instant) {
        if line.ends_with(IS_ON) {
            if !std::mem::replace(&mut self.says_on, true) {
                self.sink.note(line);
            }
            return;
        }
        let is_off = line.ends_with(IS_OFF);
        if is_off && !self.says_on {
            return;
        }
        let more = now.saturating_duration_since(self.since).as_secs() / ONE_MORE.as_secs();
        if more > 0 {
            self.left = u32::try_from(more).unwrap_or(MOST_WORDS).saturating_add(self.left).min(MOST_WORDS);
            self.since = now;
        }
        if self.left > 0 {
            self.left -= 1;
            self.says_on &= !is_off;
            self.sink.note(line);
        } else if !std::mem::replace(&mut self.has_said_so, true) {
            self.sink.note(TOO_OFTEN);
        }
    }

    /// Takes the end of a helper, with which the camera is off.
    pub(super) fn helper_has_ended(&mut self) {
        if std::mem::take(&mut self.says_on) {
            self.sink.note(IS_OFF);
        }
    }
}

/// Passes on what one helper says. If it's ended while it has the camera it can't say that it's off, so that is said
/// here.
pub(super) fn tell(errors: impl Read, log: &Mutex<Log>) {
    let log = || log.lock().unwrap_or_else(PoisonError::into_inner);
    each_line(errors, |line| log().take(line, Instant::now()));
    log().helper_has_ended();
}

struct Helper(Process);

impl Player for Helper {
    fn ended(&self) -> io::Result<Option<u32>> {
        self.0.try_wait()
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.0.kill();
        // It ends with the VMM too, whose pipe it has.
        let _ = self.0.ended_within(PATIENCE);
    }
}
