//! Work in a user's session, for the scripts the agent runs: `guesthouse-guest.exe in-session VERB`.
//! The agent runs as SYSTEM in a session with no desktop, so what belongs on a desktop is asked of the
//! service on its control pipe, in the lines [`crate::broker`] reads, and the service passes it to that
//! session's helper. session.ps1 calls this for the hosts' scripts, under the names they know.
//!
//! ```text
//! script SECONDS         runs the script whose path is on the input
//! command SECONDS        runs the PowerShell that is on the input
//! user                   the account of the session these go to
//! start NAME PORT MS [tell]   starts a viewer's helper, within MS
//! stop NAME GRACE MS     ends it, after GRACE milliseconds to end by itself, within MS
//! quit                   has every session's helper end, as for a new program
//! ```
//!
//! `script` and `command` answer `ran SESSION CODE`, the account and what was written, or `nobody` or
//! `not` and why, each on a line of its own. The others answer as the host reads it.

use crate::agent::encoded_command;
use crate::broker::{SessionEntry, decode, encode, file_arguments, target};
use std::time::Duration;

#[cfg(windows)]
pub mod windows;

/// The most the service may take before a request reaches its session: starting that session's helper,
/// and letting the console's work there end, with some to spare. A request says how long it may take in
/// all, and the service drops one whose time is up rather than pass it on.
const BEFORE_IT_RUNS: Duration =
    Duration::from_millis((crate::broker::LAUNCH_MS + crate::broker::READY_MS) as u64 + 5000);
/// How much longer than a request's own time its answer is waited for, so the service speaks first.
const SERVICE_SPEAKS: Duration = Duration::from_secs(2);
/// What a start keeps of its time: for the service's answer, and to end a helper that came too late.
const KEPT: Duration = Duration::from_secs(4);
const LEAST_START: Duration = Duration::from_secs(1);
const LEAST_STOP: Duration = Duration::from_secs(1);
/// How long a question that starts nothing may take.
const QUESTION: Duration = Duration::from_secs(15);
/// How long ending what runs may take, past its grace.
const ENDING: Duration = Duration::from_secs(30);
const LOOK: Duration = Duration::from_millis(100);
/// The longest a caller may ask for, so no time overflows the service's numbers.
const LONGEST: Duration = Duration::from_secs(24 * 60 * 60);

/// What a request needs of Windows.
pub trait Guest {
    /// The service's answer to a line, or nothing when none came within the wait.
    fn ask(&mut self, line: &str, wait: Duration) -> Option<String>;
    /// 16 random bytes in lowercase hex.
    fn new_key(&mut self) -> Option<String>;
    /// Keeps a helper's key where only SYSTEM and administrators can read it.
    fn keep_key(&mut self, name: &str, key: &str) -> Result<(), String>;
    fn forget_key(&mut self, name: &str);
    /// The path of the script by this name in Guesthouse's folder, which needn't be there.
    fn script(&self, name: &str) -> String;
    fn listens(&mut self, process: u32, port: u16) -> bool;
    fn runs(&mut self, process: u32) -> bool;
    /// How long this has been going on.
    fn spent(&self) -> Duration;
    fn pause(&mut self, time: Duration);
}

/// How a request for work in a session went.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Went {
    Ran {
        session: i32,
        user: String,
        /// A script's exit code, or the process a start made.
        code: i32,
        output: String,
    },
    Nobody,
    Not {
        why: String,
        /// It went on to the session and no answer came back, so it may have run.
        may_have_run: bool,
    },
}

impl Went {
    fn of(answer: Option<&str>) -> Self {
        let not = |why: &str, may_have_run| Self::Not { why: why.to_owned(), may_have_run };
        let words: Vec<&str> = answer.unwrap_or("").split(' ').collect();
        match words[..] {
            ["ok", session, user, code, output] => {
                match (session.parse(), text(user), code.parse(), text(output)) {
                    (Ok(session), Some(user), Ok(code), Some(output)) => {
                        Self::Ran { session, user, code, output }
                    }
                    _ => not("the service said something else", true),
                }
            }
            ["none"] => Self::Nobody,
            ["late"] => not("its time ran out before it reached the session", false),
            ["unreached", ref why @ ..] => {
                let why = why.first().and_then(|why| text(why)).filter(|why| !why.is_empty());
                let why = why.map_or(String::new(), |why| format!(": {why}"));
                not(&format!("the session's helper wasn't there{why}"), false)
            }
            ["lost"] => not("the session's helper didn't answer", true),
            ["refused"] => not("the service refused it", false),
            [""] => not("the service didn't answer", true),
            _ => not("the service said something else", true),
        }
    }

    /// As session.ps1 reads it.
    fn told(&self) -> String {
        match self {
            Self::Ran { session, user, code, output } => format!("ran {session} {code}\n{user}\n{output}"),
            Self::Nobody => format!("nobody\n{NOBODY}"),
            Self::Not { why, .. } => format!("not\n{why}"),
        }
    }
}

const NOBODY: &str = "nobody is logged in";

fn text(word: &str) -> Option<String> {
    if word == "-" { Some(String::new()) } else { decode(word) }
}

fn milliseconds(time: Duration) -> i32 {
    i32::try_from(time.min(LONGEST).as_millis()).unwrap_or(i32::MAX)
}

/// Runs PowerShell in the session the host means, for up to `time`, by its arguments in Base64.
fn run(guest: &mut impl Guest, arguments: &str, time: Duration) -> String {
    let within = time + BEFORE_IT_RUNS;
    let line = format!("run console {} {arguments} - {}", milliseconds(time), milliseconds(within));
    Went::of(guest.ask(&line, within + SERVICE_SPEAKS).as_deref()).told()
}

/// What is left of the time a start has in all.
fn left(guest: &impl Guest, most: Duration) -> Duration {
    most.saturating_sub(guest.spent())
}

/// The account of the session the service takes `console` for, by its own list and its own choice.
fn user(guest: &mut impl Guest) -> String {
    let answer = guest.ask("sessions", QUESTION).unwrap_or_default();
    let mut console = -1;
    let mut entries = Vec::new();
    for line in answer.strip_prefix("sessions").unwrap_or("").lines() {
        let [id, state, user, at_console, _] = line.split('\t').collect::<Vec<_>>()[..] else { continue };
        let Ok(id) = id.parse() else { continue };
        if at_console == "console" {
            console = id;
        }
        entries.push(SessionEntry { id, state: state.to_owned(), user: user.to_owned() });
    }
    let chosen = target("console", &entries, console);
    entries.into_iter().find(|entry| entry.id == chosen).map_or(String::new(), |entry| entry.user)
}

/// Ends a helper wherever it runs. Its key goes first, so nothing asks one that is going, or whatever
/// takes its port next.
fn stop(guest: &mut impl Guest, name: &str, grace: Duration, most: Duration) {
    guest.forget_key(name);
    let line = format!("stop {name} {}", milliseconds(grace));
    guest.ask(&line, most.min(grace + ENDING));
}

/// Starts a viewer's helper in the session the host means, once the one before has ended
/// (helper-stop.ps1), all within `most`. The key is new, and only the helper, which reads it first, and
/// this know it: it is kept for the agent once the helper listens on its port, and told to the host
/// for a helper the host asks itself. One that doesn't listen in time, or whose start had no answer, is
/// ended, so none runs with a key nobody has.
fn start(guest: &mut impl Guest, name: &str, port: u16, most: Duration, tell: bool) -> String {
    let within = left(guest, most).saturating_sub(KEPT);
    if within < LEAST_START {
        return "not started: no time left".to_owned();
    }
    let Some(key) = guest.new_key() else {
        return "not started: Windows gave no random bytes for its key".to_owned();
    };
    let arguments = file_arguments(&guest.script(name));
    let line = format!("start console {name} {arguments} {} {}", encode(&key), milliseconds(within));
    let went = Went::of(guest.ask(&line, within + SERVICE_SPEAKS).as_deref());
    let (why, may_run) = match went {
        Went::Nobody => return NOBODY.to_owned(),
        Went::Not { why, may_have_run } => (format!("not started: {why}"), may_have_run),
        Went::Ran { code, output, .. } if code <= 0 => (format!("not started: {output}"), false),
        Went::Ran { code, .. } => {
            let process = code.unsigned_abs();
            let mut listens = guest.listens(process, port);
            while !listens && guest.runs(process) && left(guest, most) > KEPT {
                guest.pause(LOOK);
                listens = guest.listens(process, port);
            }
            if listens {
                match guest.keep_key(name, &key) {
                    Ok(()) if tell => return format!("started {key}"),
                    Ok(()) => return "started".to_owned(),
                    Err(why) => (format!("not started: its key was not kept: {why}"), true),
                }
            } else {
                ("not listening".to_owned(), true)
            }
        }
    };
    if may_run {
        let time = left(guest, most).max(LEAST_STOP);
        stop(guest, name, Duration::ZERO, time);
    }
    why
}

/// A helper's name, which is part of a request's line and of a file's name.
fn name_of(word: &str) -> Option<&str> {
    let fine = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'-';
    (!word.is_empty() && word.len() <= 64 && word.bytes().all(fine)).then_some(word)
}

/// Does what the words after `in-session` say, with what was on the input: what to write, or nothing
/// for words that aren't one of these.
pub fn answer(words: &[&str], input: &str, guest: &mut impl Guest) -> Option<String> {
    // Windows PowerShell can write UTF-8's mark on a program's input, and its own line end.
    let input = input.trim_matches('\u{feff}');
    let time = |word: &str, unit: u64| word.parse::<u64>().ok()?.checked_mul(unit).map(Duration::from_millis);
    Some(match *words {
        ["script", seconds] => {
            let file = input.trim();
            if file.is_empty() || file.contains('"') {
                return None;
            }
            run(guest, &file_arguments(file), time(seconds, 1000)?.min(LONGEST))
        }
        ["command", seconds] => {
            let arguments = format!(
                "-NoProfile -NonInteractive -ExecutionPolicy Bypass -EncodedCommand {}",
                encoded_command(input)
            );
            run(guest, &encode(&arguments), time(seconds, 1000)?.min(LONGEST))
        }
        ["user"] => user(guest),
        ["start", name, port, most, ref tell @ ..] if tell.is_empty() || *tell == ["tell"] => {
            start(guest, name_of(name)?, port.parse().ok()?, time(most, 1)?, !tell.is_empty())
        }
        ["stop", name, grace, most] => {
            stop(guest, name_of(name)?, time(grace, 1)?.min(LONGEST), time(most, 1)?);
            String::new()
        }
        ["quit"] => guest.ask("quit", QUESTION).unwrap_or_default(),
        _ => return None,
    })
}

#[cfg(test)]
mod tests;
