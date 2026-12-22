//! The broker's Windows side: its pipes ([`pipe`]), where it tells their names ([`rendezvous`]), its
//! links to the helpers ([`link`]), and what it asks Windows of the sessions ([`session`]).

mod link;
mod pipe;
pub(crate) mod rendezvous;
mod session;

use super::{
    CONSOLE_SCRIPT, CONSOLE_WORK_MS, CONTROL_SECURITY, ConsoleTurns, FIRST_LINE_MS, LAUNCH_MS, LineReader,
    MOST_CONTROL, MOST_HELLO, MOST_LINE, MOST_WAITING, MOST_WAITING_FROM_ONE, READY_MS, Request,
    SESSION_SECURITY, SYSTEM_SID, append_log, encode, file_arguments, parse_request, pipe_name,
    sessions_answer, sign_in_helper, target, word,
};
use link::HelperLink;
use pipe::{Admission, Endpoint, Pipe};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Where the broker's lines go: the service's log.
pub type Log = Arc<dyn Fn(&str) + Send + Sync>;

/// A text as Windows takes it: UTF-16, ending with a nul.
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// A text Windows gave, up to its nul.
///
/// # Safety
/// `text` is null or points at UTF-16 that ends with a nul.
unsafe fn from_wide(text: *const u16) -> String {
    if text.is_null() {
        return String::new();
    }
    let mut length = 0;
    // SAFETY: the text ends with a nul, which ends the count.
    while unsafe { *text.add(length) } != 0 {
        length += 1;
    }
    // SAFETY: the text has `length` characters before its nul.
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, length) })
}

fn millis(ms: i32) -> Duration {
    Duration::from_millis(u64::try_from(ms).unwrap_or(0))
}

/// Milliseconds since `clock`, as C#'s `(int)ElapsedMilliseconds`.
fn elapsed_ms(clock: Instant) -> i32 {
    i32::try_from(clock.elapsed().as_millis()).unwrap_or(i32::MAX)
}

#[link(name = "advapi32")]
unsafe extern "system" {
    /// RtlGenRandom: bytes from Windows' own source of random numbers.
    #[link_name = "SystemFunction036"]
    fn rtl_gen_random(buffer: *mut u8, length: u32) -> u8;
}

/// A pipe's name no one can guess, or nothing when Windows gave no random bytes.
fn new_pipe_name() -> Option<String> {
    let mut bytes = [0u8; 16];
    // SAFETY: the buffer holds as many bytes as asked for.
    (unsafe { rtl_gen_random(bytes.as_mut_ptr(), bytes.len() as u32) } != 0).then(|| pipe_name(&bytes))
}

/// The broker, in the agent's service: [`super`] says what it is for.
pub struct Broker {
    inner: Arc<Inner>,
}

struct Inner {
    program: PathBuf,
    data: PathBuf,
    log: Log,
    gate: Mutex<Gate>,
    /// Told when a helper connects, for requests that wait for one.
    gate_changed: Condvar,
    /// The session pipe and the control pipe, while they are there.
    lifecycle: Mutex<Option<(Endpoint, Endpoint)>>,
    /// The console's work runs one at a time.
    console_work: Mutex<()>,
}

#[derive(Default)]
struct Gate {
    helpers: HashMap<i32, Arc<HelperLink>>,
    /// Which session the console's work is due in.
    turns: ConsoleTurns,
    /// When the service last started a helper in a session, so one start is waited for.
    launched: HashMap<i32, Instant>,
    waiting_from: HashMap<i32, i32>,
}

impl Broker {
    pub fn new(program: PathBuf, data: PathBuf, log: Log) -> Broker {
        Broker {
            inner: Arc::new(Inner {
                program,
                data,
                log,
                gate: Mutex::new(Gate::default()),
                gate_changed: Condvar::new(),
                lifecycle: Mutex::new(None),
                console_work: Mutex::new(()),
            }),
        }
    }

    /// Makes both pipes, if they aren't there, under new names, and says where they are.
    pub fn start(&self) {
        let inner = &self.inner;
        let mut ends = inner.lifecycle.lock().unwrap_or_else(PoisonError::into_inner);
        if ends.is_some() {
            return;
        }
        match inner.make_ends() {
            Ok(made) => {
                *ends = Some(made);
                (inner.log)("the sessions' pipes are made");
            }
            Err(why) => (inner.log)(&format!("the sessions' pipes could not be made: {why}")),
        }
    }

    pub fn stop(&self) {
        let inner = &self.inner;
        let mut ends = inner.lifecycle.lock().unwrap_or_else(PoisonError::into_inner);
        let Some((session, control)) = ends.take() else { return };
        rendezvous::withdraw();
        session.stop();
        control.stop();
        {
            let mut gate = inner.gate();
            for link in gate.helpers.values() {
                link.close();
            }
            gate.helpers.clear();
            gate.turns.clear();
            gate.launched.clear();
        }
        (inner.log)("the sessions' pipes are gone");
    }

    /// Windows says a session came to its console, by a switch of user or moved there, as by tscon or
    /// a Remote Desktop session taken up again at the console. The service's own event. A helper
    /// whose link has closed, and which is about to go from the helpers, counts as none.
    pub fn console_connected(&self, session: u32) {
        let session = session as i32;
        let (link, turn) = {
            let mut gate = self.inner.gate();
            let link = gate.helpers.get(&session).filter(|link| !link.closed()).cloned();
            let logon = link.as_ref().map_or(0, |link| link.logon);
            let turn = match &link {
                Some(link) if gate.turns.connected(session, true, logon) => {
                    begin_console_work(&mut gate, link)
                }
                Some(_) => None,
                None => {
                    gate.turns.connected(session, false, logon);
                    None
                }
            };
            (link, turn)
        };
        if let (Some(link), Some(turn)) = (link, turn) {
            self.inner.run_console_work(link, "came to the console", turn);
        }
    }

    /// Windows says a session left the console.
    pub fn console_disconnected(&self, session: u32) {
        self.inner.gate().turns.disconnected(session as i32);
    }
}

/// Under the gate: the turn just given, with the console's work begun in the helper, so requests to
/// its session wait for it; or nothing, with the turn left for the session's next helper, when that
/// helper's link has closed.
fn begin_console_work(gate: &mut Gate, link: &HelperLink) -> Option<u64> {
    let given = gate.turns.given();
    if link.begin_work() {
        return Some(given);
    }
    gate.turns.missed(given);
    None
}

/// Says why a connection can't be served, or whose it is: no line, or no account to be had.
fn identify(pipe: &Pipe, first: Option<&str>) -> Result<String, &'static str> {
    if first.is_none() {
        return Err("it said nothing");
    }
    pipe.client_sid().ok_or("Windows didn't say its account")
}

impl Inner {
    fn gate(&self) -> MutexGuard<'_, Gate> {
        self.gate.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn make_ends(self: &Arc<Self>) -> Result<(Endpoint, Endpoint), String> {
        let os = |error: u32| std::io::Error::from_raw_os_error(error as i32).to_string();
        let name = || new_pipe_name().ok_or_else(|| "Windows gave no random numbers".to_owned());
        let helpers = Arc::clone(self);
        let session = Endpoint::new(
            name()?,
            SESSION_SECURITY,
            MOST_WAITING,
            Arc::new(move |pipe: Pipe, admission: &Admission| helpers.serve_helper(pipe, admission)),
            Arc::clone(&self.log),
        )
        .map_err(os)?;
        let agent = Arc::clone(self);
        let control = name().and_then(|name| {
            Endpoint::new(
                name,
                CONTROL_SECURITY,
                MOST_CONTROL,
                Arc::new(move |pipe: Pipe, admission: &Admission| agent.serve_control(pipe, admission)),
                Arc::clone(&self.log),
            )
            .map_err(os)
        });
        let control = match control {
            Ok(control) => control,
            Err(why) => {
                session.stop();
                return Err(why);
            }
        };
        if let Err(why) = rendezvous::publish(&session.name, &control.name) {
            // Unpublished pipes would only wait for clients that can't find them; the next look makes
            // both anew.
            session.stop();
            control.stop();
            return Err(why);
        }
        Ok((session, control))
    }

    /// A helper: its first line, then whom it is, by Windows' word, and from then on its answers.
    fn serve_helper(self: &Arc<Self>, pipe: Pipe, admission: &Admission) {
        let Some(session) = pipe.client_session() else { return };
        let session = session as i32;
        if !self.count_waiting(session, 1) {
            return;
        }
        let mut reader = LineReader::new(pipe.clone());
        let hello = reader.read_line(Some(millis(FIRST_LINE_MS)), MOST_HELLO);
        let identified = identify(&pipe, hello.as_deref());
        self.count_waiting(session, -1);
        admission.admit();
        let mut logon = 0;
        let mut why = identified.as_ref().err().map(|why| (*why).to_owned());
        if let Ok(sid) = &identified {
            match session::user(session) {
                Some((user, its_logon)) if user.eq_ignore_ascii_case(sid) => logon = its_logon,
                _ => why = Some(format!("its account isn't the one signed in to session {session}")),
            }
        }
        let said = word(hello.as_deref(), 1).to_owned();
        if why.is_none() && (word(hello.as_deref(), 0) != "hello" || (said != "first" && said != "again")) {
            why = Some("it didn't say hello".to_owned());
        }
        let (Some(sid), None) = (identified.ok(), &why) else {
            (self.log)(&format!("a helper was turned away: {}", why.unwrap_or_default()));
            return;
        };
        let link = Arc::new(HelperLink::new(session, sid, logon, pipe));
        let (before, turn) = {
            let mut gate = self.gate();
            let before = gate.helpers.insert(session, Arc::clone(&link));
            let console = session::console_session();
            let turn = if gate.turns.hello(session, logon, said == "first", console) {
                begin_console_work(&mut gate, &link)
            } else {
                None
            };
            self.gate_changed.notify_all();
            (before, turn)
        };
        if let Some(before) = before {
            before.close();
        }
        (self.log)(&format!("the helper of session {session} connected ({said})"));
        if let Some(turn) = turn {
            self.run_console_work(Arc::clone(&link), "signed in at the console", turn);
        }
        link.pump(reader);
        {
            let mut gate = self.gate();
            if gate.helpers.get(&session).is_some_and(|now| Arc::ptr_eq(now, &link)) {
                gate.helpers.remove(&session);
            }
        }
        (self.log)(&format!("the helper of session {session} went"));
    }

    /// Counts a connection from a session waiting to say who it is, or that it no longer waits.
    /// False when that session has too many waiting already.
    fn count_waiting(&self, session: i32, change: i32) -> bool {
        let mut gate = self.gate();
        let now = gate.waiting_from.get(&session).copied().unwrap_or(0);
        if change > 0 && now >= MOST_WAITING_FROM_ONE {
            return false;
        }
        let now = now + change;
        if now > 0 {
            gate.waiting_from.insert(session, now);
        } else {
            gate.waiting_from.remove(&session);
        }
        true
    }

    /// The console's work in the session at it, which requests to that session wait for. Begun by
    /// [`begin_console_work`], under the gate, so no request slips in before it. When the helper goes
    /// before it answers, the turn goes to the session's next helper, at once if one is there already.
    fn run_console_work(self: &Arc<Self>, link: Arc<HelperLink>, why: &'static str, turn: u64) {
        let script = self.program.join(CONSOLE_SCRIPT);
        if !script.is_file() {
            link.end_work();
            return;
        }
        let inner = Arc::clone(self);
        std::thread::spawn(move || {
            let command = format!("run {CONSOLE_WORK_MS} {} -", file_arguments(&script.to_string_lossy()));
            let reply = {
                let _one = inner.console_work.lock().unwrap_or_else(PoisonError::into_inner);
                link.ask(&command, CONSOLE_WORK_MS + 5000)
            };
            link.end_work();
            let said = match &reply {
                Some(reply) => reply.output.trim().to_owned(),
                None if link.closed() => "its helper went first".to_owned(),
                None => "no answer".to_owned(),
            };
            let line = format!("{} session {}, {why}: {said}", crate::stamp::now(), link.session);
            append_log(&inner.data.join("cap").join("console.log"), &line);
            if reply.is_none() && link.closed() {
                inner.give_lost_turn(&link, why, turn);
            }
        });
    }

    fn give_lost_turn(self: &Arc<Self>, lost: &Arc<HelperLink>, why: &'static str, turn: u64) {
        let next = {
            let mut gate = self.gate();
            gate.turns.missed(turn);
            match gate.helpers.get(&lost.session).cloned() {
                Some(now)
                    if !Arc::ptr_eq(&now, lost)
                        && !now.closed()
                        && gate.turns.hello(now.session, now.logon, false, session::console_session()) =>
                {
                    begin_console_work(&mut gate, &now).map(|next| (now, next))
                }
                _ => None,
            }
        };
        if let Some((now, next)) = next {
            self.run_console_work(now, why, next);
        }
    }

    /// The agent: one request, its answer, and the connection ends.
    fn serve_control(self: &Arc<Self>, pipe: Pipe, admission: &Admission) {
        let line = LineReader::new(pipe.clone()).read_line(Some(millis(FIRST_LINE_MS)), MOST_LINE);
        let why = match identify(&pipe, line.as_deref()) {
            Ok(sid) if sid != SYSTEM_SID => Some("it isn't SYSTEM"),
            Ok(_) => None,
            Err(why) => Some(why),
        };
        if let Some(why) = why {
            (self.log)(&format!("a request was turned away: {why}"));
            admission.admit();
            return;
        }
        let answer = format!("{}\n", self.answer(line.as_deref().unwrap_or("")));
        if pipe.write_all(answer.as_bytes(), millis(FIRST_LINE_MS)) {
            pipe.drain();
        }
        admission.admit();
    }

    /// For a run or a start: "ok SESSION ACCOUNT CODE OUTPUT"; "none" when nobody is signed in to the
    /// session meant; "unreached WHY" when its helper couldn't be started or didn't connect; "late"
    /// when the request's time ran out before it went on, so nothing was done; "lost" when it went on
    /// and no answer came. "refused" for a request this doesn't take.
    fn answer(&self, line: &str) -> String {
        let Some(request) = parse_request(line) else { return "refused".to_owned() };
        match request.verb.as_str() {
            "sessions" => return self.sessions(),
            "quit" => return format!("quit {}", self.everyone("quit", 5000)),
            "stop" => {
                return format!(
                    "stopped {}",
                    self.everyone(&request.command, request.wait.wrapping_add(5000))
                );
            }
            _ => {}
        }
        let clock = Instant::now();
        let session = target(&request.target, &session::list(), session::console_session());
        if session < 0 {
            return "none".to_owned();
        }
        match self.helper_of(session, request.within, clock) {
            Ok(link) => relay(&link, &request, clock),
            Err(trouble) => trouble,
        }
    }

    /// Sends every helper the same command, and says how many answered.
    fn everyone(&self, command: &str, wait_ms: i32) -> usize {
        let all: Vec<Arc<HelperLink>> = self.gate().helpers.values().cloned().collect();
        all.iter().filter(|link| link.ask(command, wait_ms).is_some()).count()
    }

    /// The session's helper, which the service starts as the session's user if it has none, and
    /// waits for, up to 15 seconds from its start and only while the request's time lasts. When none
    /// comes, the answer that says why: "late" when the request's time ran out, or "unreached" and
    /// the reason when the helper couldn't be started or didn't connect.
    fn helper_of(&self, session: i32, within: i32, clock: Instant) -> Result<Arc<HelperLink>, String> {
        let launch = millis(LAUNCH_MS);
        let (start, at) = {
            let mut gate = self.gate();
            if let Some(link) = gate.helpers.get(&session) {
                return Ok(Arc::clone(link));
            }
            match gate.launched.get(&session).copied().filter(|at| at.elapsed() < launch) {
                Some(at) => (false, at),
                None => {
                    let at = Instant::now();
                    gate.launched.insert(session, at);
                    (true, at)
                }
            }
        };
        if start {
            if let Err(why) = self.launch(session) {
                self.gate().launched.remove(&session);
                (self.log)(&format!("no helper could be started in session {session}: {why}"));
                return Err(format!(
                    "unreached {}",
                    encode(&format!("its helper couldn't be started: {why}"))
                ));
            }
            (self.log)(&format!("started a helper in session {session}"));
        }
        let mut gate = self.gate();
        loop {
            if let Some(link) = gate.helpers.get(&session) {
                return Ok(Arc::clone(link));
            }
            let for_launch = i64::from(LAUNCH_MS) - at.elapsed().as_millis() as i64;
            let for_request = i64::from(within) - clock.elapsed().as_millis() as i64;
            if for_request <= 0 {
                return Err("late".to_owned());
            }
            if for_launch <= 0 {
                return Err(format!("unreached {}", encode("its helper didn't connect")));
            }
            let wait = Duration::from_millis(for_launch.min(for_request) as u64);
            gate = self.gate_changed.wait_timeout(gate, wait).unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    /// Starts the helper Windows starts at sign-in, which the Run value names, in the session.
    fn launch(&self, session: i32) -> Result<(), String> {
        let command = rendezvous::run_value().ok_or("no helper at sign-in")?;
        let helper = sign_in_helper(&command, &self.program.to_string_lossy())?;
        if !std::path::Path::new(&helper.program).is_file() {
            return Err("the helper at sign-in isn't Guesthouse's".to_owned());
        }
        session::launch(session, &helper.program, &helper.command_line)
    }

    /// One line a session that has someone in it ([`sessions_answer`]).
    fn sessions(&self) -> String {
        let console = session::console_session();
        sessions_answer(&session::list(), console, |id| self.gate().helpers.contains_key(&id))
    }
}

/// Passes the request on once the console's work in the session, if any, has ended, and only while
/// the agent still waits for it: what it no longer waits for, as a start of a helper whose key it
/// would never keep, isn't done.
fn relay(link: &HelperLink, request: &Request, clock: Instant) -> String {
    link.ready.wait(millis(READY_MS.min(request.within - elapsed_ms(clock)).max(0)));
    let left = request.within - elapsed_ms(clock);
    if left <= 0 {
        return "late".to_owned();
    }
    let Some(reply) = link.ask(&request.command, request.wait.wrapping_add(5000).min(left)) else {
        return "lost".to_owned();
    };
    format!(
        "ok {} {} {} {}",
        link.session,
        encode(&session::account_name(&link.sid)),
        reply.code,
        encode(&reply.output)
    )
}
