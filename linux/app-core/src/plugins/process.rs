//! Starting the plugins' program detached, finding it by the pid it noted, and ending it with every
//! program it started, as remote view's are.

use super::state::read_state;
use super::{FOLDER, PID_FILE, PROGRAM};
use crate::Result;
use crate::context::{Context, SLOT_VARIABLE, make_private_folder};
use crate::daemon::detached;
use crate::failure::Failure;
use crate::log::open_for_appending;
use guesthouse_daemon::slot::Slot;
use guesthouse_jail::launch::start_time;
use rustix::process::{Pid, Signal, kill_process, kill_process_group};
use std::ffi::OsStr;
use std::fs;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// How long it has to end after SIGTERM, before it is killed. It ends each plugin's program first,
/// which has a moment of its own to go.
const TERM_SECONDS: u64 = 6;
const KILL_SECONDS: u64 = 5;
const POLL: Duration = Duration::from_millis(50);

/// The programs this process started, kept to be waited for once they have ended.
static CHILDREN: Mutex<Vec<Child>> = Mutex::new(Vec::new());

fn children() -> MutexGuard<'static, Vec<Child>> {
    CHILDREN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Waits for the programs this process started that have ended, so none is left a zombie.
pub fn reap() {
    children().retain_mut(|child| !matches!(child.try_wait(), Ok(Some(_))));
}

/// Starts the program for the machine running in `slot`, detached so that it outlives the caller, and
/// returns at once. Nothing is started when one runs in the slot already.
pub fn start(context: &Context, slot: Slot, machine: &str) -> Result<()> {
    reap();
    if pid(context, Some(slot)).is_some() {
        return Err(Failure::new("The plugins already run for this slot."));
    }
    context.make_run_folder(Some(slot))?;
    let log = open_for_appending(context)?;
    let child = detached(Command::new(context.paths.binary(PROGRAM)).arg(machine))
        .env(SLOT_VARIABLE, slot.number().to_string())
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .spawn()?;
    children().push(child);
    Ok(())
}

/// The running program of a slot, by the pid and start time it noted itself, so that a pid the system
/// has given to something else since is not taken for it, and by its name.
pub fn pid(context: &Context, slot: Option<Slot>) -> Option<u32> {
    let noted = fs::read_to_string(context.notes_folder(slot).join(PID_FILE)).ok()?;
    let (pid, started) = noted.trim().split_once(' ')?;
    let pid: u32 = pid.parse().ok()?;
    let process = context.processes.join(pid.to_string());
    let stat = fs::read_to_string(process.join("stat")).ok()?;
    let same = start_time(&stat).is_some_and(|time| time.to_string() == started);
    let alive = !crate::process_stat::has_ended(Some(&stat));
    (same && alive && is_the_program(&process)).then_some(pid)
}

fn is_the_program(process: &Path) -> bool {
    let words = fs::read(process.join("cmdline")).unwrap_or_default();
    let program = words.split(|byte| *byte == 0).next().unwrap_or_default();
    let name = Path::new(OsStr::new(&*String::from_utf8_lossy(program))).file_name().map(OsStr::to_owned);
    name.is_some_and(|name| name == PROGRAM)
}

/// Ends the slot's program and waits until it has gone, then each plugin's program it noted, in case
/// it was killed before it could end them, and clears what was left. It asks first, and signals only
/// what it found by pid and start time. Nothing running is not an error.
pub fn end(context: &Context, slot: Option<Slot>) {
    for (signal, seconds) in [(Signal::TERM, TERM_SECONDS), (Signal::KILL, KILL_SECONDS)] {
        let Some(found) = pid(context, slot) else { break };
        if let Some(found) = Pid::from_raw(found as i32) {
            let _ = kill_process(found, signal);
        }
        let until = context.clock.now() + Duration::from_secs(seconds);
        while pid(context, slot).is_some() && context.clock.now() < until {
            context.clock.sleep(POLL);
        }
    }
    if pid(context, slot).is_some() {
        return;
    }
    let notes = context.notes_folder(slot);
    for run in read_state(&notes).plugins.values() {
        let Some(program) = run.program else { continue };
        let stat = crate::process_stat::read(context, program.pid);
        let same = stat.as_deref().and_then(start_time) == Some(program.started);
        if same && let Some(group) = Pid::from_raw(program.pid as i32) {
            let _ = kill_process_group(group, Signal::KILL);
        }
    }
    let _ = fs::remove_file(notes.join(PID_FILE));
    let _ = fs::remove_dir_all(notes.join(FOLDER));
}

/// The program's own note of itself: its pid and start time, written once it is up, and the folder of
/// its sockets, which only this user may open. It refuses with an error when the note names a running
/// program, so two cannot serve one slot.
pub fn write_pid_file(notes: &Path, processes: &Path) -> std::io::Result<()> {
    make_private_folder(&notes.join(FOLDER))?;
    let file = notes.join(PID_FILE);
    if let Some((pid, started)) =
        fs::read_to_string(&file).ok().as_deref().and_then(|text| text.trim().split_once(' '))
    {
        let stat = fs::read_to_string(processes.join(pid).join("stat")).ok();
        let running = stat.as_deref().and_then(start_time).is_some_and(|time| time.to_string() == started)
            && !crate::process_stat::has_ended(stat.as_deref());
        if running {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "the plugins already run here",
            ));
        }
    }
    let own = std::process::id();
    let stat = fs::read_to_string(processes.join(own.to_string()).join("stat"))?;
    let started = start_time(&stat).ok_or_else(|| std::io::Error::other("own start time unreadable"))?;
    fs::write(file, format!("{own} {started}\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process_stat::stand_in::write_stat;
    use crate::testing::{Scratch, scratch_context};

    fn fake_program(context: &Context, pid: u32, started: u64, argv0: &str) {
        write_stat(context, pid, 'S', started);
        fs::write(context.processes.join(pid.to_string()).join("cmdline"), format!("{argv0}\0m\0")).unwrap();
    }

    #[test]
    fn the_program_is_its_noted_pid_start_time_and_name() {
        let scratch = Scratch::new();
        let context = scratch_context(&scratch);
        context.make_run_folder(None).unwrap();
        let note = context.notes_folder(None).join(PID_FILE);
        fake_program(&context, 4242, 987, "/usr/libexec/guesthouse/guesthouse-plugin-host");
        fs::write(&note, "4242 987\n").unwrap();
        assert_eq!(pid(&context, None), Some(4242));
        fs::write(&note, "4242 988\n").unwrap();
        assert_eq!(pid(&context, None), None, "it started at another time");
        fake_program(&context, 4242, 987, "/usr/bin/sleep");
        fs::write(&note, "4242 987\n").unwrap();
        assert_eq!(pid(&context, None), None, "another program");
    }

    #[test]
    fn ending_with_nothing_running_clears_what_was_left() {
        let scratch = Scratch::new();
        let context = scratch_context(&scratch);
        let notes = context.notes_folder(None);
        write_pid_file(&notes, Path::new("/proc")).unwrap();
        assert!(write_pid_file(&notes, Path::new("/proc")).is_err(), "this test's process runs");
        fs::write(notes.join(PID_FILE), "999999 1\n").unwrap();
        fs::write(notes.join(FOLDER).join("echo.sock"), "").unwrap();
        end(&context, None);
        assert!(!notes.join(PID_FILE).exists());
        assert!(!notes.join(FOLDER).exists());
    }

    #[test]
    fn it_is_started_with_the_machine_and_the_slot() {
        let scratch = Scratch::new();
        let mut context = scratch_context(&scratch);
        let marker = scratch.path("said");
        let program = scratch
            .program(PROGRAM, &format!("#!/bin/sh\necho \"$@ ${SLOT_VARIABLE}\" > {}\n", marker.display()));
        context.paths.binaries = program.parent().unwrap().to_owned();
        start(&context, crate::slots::number(1), "win11").unwrap();
        // The shell makes the file before it writes to it.
        let said = || fs::read_to_string(&marker).unwrap_or_default();
        let end = std::time::Instant::now() + Duration::from_secs(30);
        while !said().ends_with('\n') && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(said().trim(), "win11 1");
        reap();
    }
}
