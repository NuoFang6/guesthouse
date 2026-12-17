//! A plugin's program on this PC: started from the plugin's folder in a process group of its own, with
//! its socket and a folder of its own for its files in its environment, its output kept in a log held
//! to a size, and ended with everything it started. The plugin's folder is what the user agreed to, so
//! a program that writes there changes it, and the plugin waits for a new yes. One that stops is started again after a wait that grows, and left off once it has stopped
//! too often in a short while, so a broken plugin can't keep this PC busy.

use super::{MACHINE_VARIABLE, PLUGIN_VARIABLE, SOCKET_VARIABLE, STATE_VARIABLE};
use crate::capped_log::keep;
use crate::context::SLOT_VARIABLE;
use crate::daemon::detached;
use crate::log::clock_text;
use guesthouse_jail::launch::start_time;
use rustix::process::{Pid, Signal, kill_process_group};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// A plugin's log. Past it, the log keeps its start and the newest lines.
pub const LOG_MOST_BYTES: u64 = 1 << 20;
/// What the log of the run before is called, beside it.
const OLD_LOG_SUFFIX: &str = ".old";
/// How long a program has to end by itself once its link has closed, then once asked, before its
/// group is killed.
const LINK_GONE_WAIT: Duration = Duration::from_secs(1);
const TERM_WAIT: Duration = Duration::from_secs(2);
const END_POLL: Duration = Duration::from_millis(20);
/// The waits before a program that stopped starts again: after its first stop in a row, its second,
/// and every one after.
const BACKOFF: [Duration; 3] = [Duration::from_secs(1), Duration::from_secs(5), Duration::from_secs(30)];
/// A program that stops this many times in this long stays off until the machine starts again. One
/// that runs this long before it stops starts its row of waits again.
const STOPS_MOST: usize = 3;
const STOPS_WINDOW: Duration = Duration::from_secs(120);

/// A program that runs.
pub struct Companion {
    child: Child,
    pub pid: u32,
    /// Its start time in the kernel's ticks, as `/proc` has it.
    pub started: Option<u64>,
}

/// What a program is started with.
pub struct Start<'a> {
    pub folder: &'a Path,
    pub program: &'a str,
    pub plugin: &'a str,
    pub machine: &'a str,
    pub socket: &'a Path,
    pub log: &'a Path,
    /// The folder it keeps its own files in, which only this user may open.
    pub state: &'a Path,
}

/// Moves the last run's log aside, so a log holds one run of the machine.
pub fn new_log(log: &Path) {
    let mut old = log.as_os_str().to_owned();
    old.push(OLD_LOG_SUFFIX);
    let _ = fs::rename(log, old);
}

impl Companion {
    pub fn spawn(start: &Start, processes: &Path) -> io::Result<Self> {
        if let Some(folder) = start.log.parent() {
            crate::context::make_private_folder(folder)?;
        }
        crate::context::make_private_folder(start.state)?;
        let mut log = OpenOptions::new().create(true).append(true).open(start.log)?;
        writeln!(log, "[Guesthouse: {} its program starts]", clock_text())?;
        let (reader, writer) = io::pipe()?;
        let path = start.program.split('/').fold(start.folder.to_path_buf(), |path, part| path.join(part));
        let child = detached(&mut Command::new(path))
            .current_dir(start.folder)
            .env(SOCKET_VARIABLE, start.socket)
            .env(PLUGIN_VARIABLE, start.plugin)
            .env(MACHINE_VARIABLE, start.machine)
            .env(STATE_VARIABLE, start.state)
            .env_remove(SLOT_VARIABLE)
            .stdin(Stdio::null())
            .stdout(writer.try_clone()?)
            .stderr(writer)
            .spawn()?;
        let file = start.log.to_path_buf();
        // It ends once the program and whatever it started have closed their output.
        thread::Builder::new()
            .name("plugin log".into())
            .spawn(move || keep(reader, &file, LOG_MOST_BYTES))?;
        let pid = child.id();
        let stat = fs::read_to_string(processes.join(pid.to_string()).join("stat")).ok();
        let started = stat.as_deref().and_then(start_time);
        Ok(Self { child, pid, started })
    }

    /// How it ended, once it has.
    pub fn ended(&mut self) -> Option<ExitStatus> {
        self.child.try_wait().ok().flatten()
    }

    fn group(&self) -> Option<Pid> {
        Pid::from_raw(self.pid as i32)
    }

    /// Kills what it started that still runs in its group, once it has ended by itself. The group's id
    /// isn't given to another while anything of it is left.
    pub fn end_what_is_left(&self) {
        if let Some(group) = self.group() {
            let _ = kill_process_group(group, Signal::KILL);
        }
    }

    /// Ends it, as [`end_all`] does.
    pub fn end(&mut self) {
        end_all(&mut [self]);
    }
}

/// Ends programs whose links have just closed: each has a moment to end by itself, as a plugin's
/// program should once its link closes, then its group is asked to end, then what is left of the group
/// is killed, and each is waited for. They wait together, so ending many takes no longer than one.
pub fn end_all(programs: &mut [&mut Companion]) {
    let wait = |programs: &mut [&mut Companion], time: Duration| {
        let until = Instant::now() + time;
        while programs.iter_mut().any(|program| program.ended().is_none()) && Instant::now() < until {
            thread::sleep(END_POLL);
        }
    };
    wait(programs, LINK_GONE_WAIT);
    for program in programs.iter_mut() {
        if program.ended().is_none()
            && let Some(group) = program.group()
        {
            let _ = kill_process_group(group, Signal::TERM);
        }
    }
    wait(programs, TERM_WAIT);
    for program in programs.iter_mut() {
        // What it started may still run in its group after it has gone.
        if let Some(group) = program.group() {
            let _ = kill_process_group(group, Signal::KILL);
        }
        let _ = program.child.wait();
    }
}

/// How a program that stopped is said: its code, or the signal that ended it.
pub fn how_it_stopped(status: ExitStatus) -> String {
    use std::os::unix::process::ExitStatusExt;
    match (status.code(), status.signal()) {
        (Some(code), _) => format!("its program stopped with code {code}"),
        (None, Some(signal)) => format!("its program was ended by signal {signal}"),
        (None, None) => "its program stopped".to_owned(),
    }
}

/// When a program that keeps stopping starts again.
#[derive(Debug, Default)]
pub struct Restarts {
    in_a_row: usize,
    stops: Vec<Duration>,
}

impl Restarts {
    /// A stop at `now` of a program that had run for `ran`: the wait before it starts again, or `None`
    /// once it has stopped too often.
    pub fn stopped(&mut self, ran: Duration, now: Duration) -> Option<Duration> {
        if ran >= STOPS_WINDOW {
            self.in_a_row = 0;
        }
        self.in_a_row += 1;
        self.stops.retain(|stop| now.saturating_sub(*stop) < STOPS_WINDOW);
        self.stops.push(now);
        (self.stops.len() < STOPS_MOST).then(|| BACKOFF[(self.in_a_row - 1).min(BACKOFF.len() - 1)])
    }

    /// The words for a program left off.
    pub fn given_up() -> String {
        format!(
            "it stopped {STOPS_MOST} times in {} minutes, so it stays off until the machine starts again",
            STOPS_WINDOW.as_secs() / 60
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Scratch;

    #[test]
    fn the_waits_grow_and_three_stops_in_two_minutes_leave_it_off() {
        let secs = Duration::from_secs;
        let mut restarts = Restarts::default();
        assert_eq!(restarts.stopped(secs(1), secs(0)), Some(secs(1)));
        assert_eq!(restarts.stopped(secs(9), secs(10)), Some(secs(5)));
        assert_eq!(restarts.stopped(secs(5), secs(200)), Some(secs(30)), "only one in the last two minutes");
        assert_eq!(restarts.stopped(secs(5), secs(240)), Some(secs(30)));
        assert_eq!(restarts.stopped(secs(5), secs(290)), None);
        let mut long = Restarts::default();
        assert_eq!(long.stopped(secs(1), secs(0)), Some(secs(1)));
        assert_eq!(long.stopped(secs(600), secs(601)), Some(secs(1)), "a long run starts the row again");
    }

    #[test]
    fn a_program_runs_from_its_folder_with_its_socket_and_its_output_in_the_log() {
        let scratch = Scratch::new();
        let folder = scratch.path("echo");
        scratch.program("echo/bin/echo", "#!/bin/sh\necho \"$PWD $GUESTHOUSE_PLUGIN $GUESTHOUSE_MACHINE $GUESTHOUSE_PLUGIN_SOCKET\"\necho \"$GUESTHOUSE_PLUGIN_STATE\"\necho oops >&2\nexit 3\n");
        let log = scratch.path("logs/win/echo.log");
        let socket = scratch.path("echo.sock");
        let state = scratch.path("data/echo");
        let start = Start {
            folder: &folder,
            program: "bin/echo",
            plugin: "echo",
            machine: "win",
            socket: &socket,
            log: &log,
            state: &state,
        };
        let mut companion = Companion::spawn(&start, Path::new("/proc")).unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        let status = loop {
            if let Some(status) = companion.ended() {
                break status;
            }
            assert!(Instant::now() < until, "it never ended");
            thread::sleep(END_POLL);
        };
        assert_eq!(how_it_stopped(status), "its program stopped with code 3");
        let wanted =
            format!("{} echo win {}\n{}\noops\n", folder.display(), socket.display(), state.display());
        let until = Instant::now() + Duration::from_secs(5);
        while !fs::read_to_string(&log).unwrap().ends_with(&wanted) && Instant::now() < until {
            thread::sleep(END_POLL);
        }
        let said = fs::read_to_string(&log).unwrap();
        assert!(said.starts_with("[Guesthouse: ") && said.ends_with(&wanted), "{said}");
        new_log(&log);
        assert!(!log.exists() && scratch.path("logs/win/echo.log.old").exists());
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&state).unwrap().permissions().mode() & 0o777,
            0o700,
            "its own, and only this user's"
        );
    }

    #[test]
    fn ending_ends_what_the_program_started() {
        let scratch = Scratch::new();
        let folder = scratch.path("sleepy");
        let child_pid = scratch.path("child");
        scratch.program(
            "sleepy/run",
            &format!("#!/bin/sh\nsleep 60 &\necho $! > {}\nwait\n", child_pid.display()),
        );
        let log = scratch.path("sleepy.log");
        let socket = scratch.path("sleepy.sock");
        let state = scratch.path("sleepy-data");
        let start = Start {
            folder: &folder,
            program: "run",
            plugin: "sleepy",
            machine: "win",
            socket: &socket,
            log: &log,
            state: &state,
        };
        let mut companion = Companion::spawn(&start, Path::new("/proc")).unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        while fs::read_to_string(&child_pid).map_or(true, |text| text.trim().is_empty())
            && Instant::now() < until
        {
            thread::sleep(END_POLL);
        }
        let sleeper = fs::read_to_string(&child_pid).unwrap().trim().to_owned();
        companion.end();
        let gone = |pid: &str| {
            let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok();
            crate::process_stat::has_ended(stat.as_deref())
        };
        let until = Instant::now() + Duration::from_secs(5);
        while !gone(&sleeper) && Instant::now() < until {
            thread::sleep(END_POLL);
        }
        assert!(gone(&sleeper), "what it started was left running");
    }
}
