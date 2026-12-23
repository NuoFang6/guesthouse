//! Runs a machine on Guesthouse's own VMM: starts `guesthouse-vmm`, which has this one machine and ends
//! with it, follows what it and the guest say, and ends it. It is in a job that ends it with this
//! process, however that goes, so a machine never runs on with nothing watching it.
//!
//! The command line, and what is refused before anything starts, is `crate::native_vmm`'s.

use super::boot::{end_earlier, relay};
use crate::events::{Sink, State};
use crate::guest_ctl::{GuestCtl, read_lines};
use crate::native_vmm::{Launch, command_line};
use crate::printable::{LINE_LIMIT, printable};
use crate::record::Record;
use crate::settings::BootSettings;
use guesthouse_control::NativeVmm;
use guesthouse_hcs::control::VmmControl;
use guesthouse_hcs::job::Job;
use guesthouse_hcs::native_control::NativeControl;
use guesthouse_hcs::{serial, whp};
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(test)]
mod tests;

/// The VMM, beside this program.
const VMM: &str = "guesthouse-vmm.exe";
/// How it ends when the guest restarts and has to be started again for that.
const RESTARTS: i32 = 75;
/// What it puts before all it says.
const PREFIX: &str = "guesthouse-vmm: ";
/// `CREATE_NO_WINDOW`, as whoever starts it may have no console to share.
const NO_WINDOW: u32 = 0x0800_0000;
/// How often the VMM, and the file with the guest's console, are looked at.
const POLL: Duration = Duration::from_millis(200);
/// How long its control pipe may take to answer once it has started.
const PIPE_PATIENCE: Duration = Duration::from_secs(20);
/// How long it may take to end by itself when it's to stop at once.
const QUIT_PATIENCE: Duration = Duration::from_secs(5);
/// How long the last it said may take to be read once it has ended.
const WORDS_PATIENCE: Duration = Duration::from_secs(2);

/// Whether this PC can run a machine on it: the program is here, and Windows has what it runs on.
pub fn available() -> NativeVmm {
    let reason = program().and_then(|_| whp::available()).err();
    NativeVmm { available: reason.is_none(), reason }
}

#[allow(clippy::disallowed_methods)] // the host's own program
fn program() -> Result<PathBuf, String> {
    let program = std::env::current_exe().map_err(|error| error.to_string())?.with_file_name(VMM);
    if program.is_file() {
        Ok(program)
    } else {
        Err(format!("Guesthouse's own VMM isn't installed: there is no {}.", program.display()))
    }
}

/// The machines it runs now, so that one can be ended by others than the thread that watches it.
#[derive(Default)]
pub struct Running(Mutex<HashMap<String, Arc<Vmm>>>);

impl Running {
    /// Ends the machine called `name` at once, or says that none of that name runs here.
    pub fn end(&self, name: &str) -> Option<Result<(), String>> {
        let found = self.all().get(name).cloned();
        found.map(|vmm| vmm.end())
    }

    fn all(&self) -> MutexGuard<'_, HashMap<String, Arc<Vmm>>> {
        self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn begin(&self, name: &str) -> Result<Listed<'_>, String> {
        let job = Job::new().map_err(|error| error.to_string())?;
        let vmm = Arc::new(Vmm { job, ended: AtomicBool::new(false) });
        self.all().insert(name.to_owned(), Arc::clone(&vmm));
        Ok(Listed { running: self, name: name.to_owned(), vmm })
    }
}

struct Vmm {
    job: Job,
    /// Whether it was ended from here, so how it went is no fault of its own.
    ended: AtomicBool,
}

impl Vmm {
    fn end(&self) -> Result<(), String> {
        self.ended.store(true, Ordering::SeqCst);
        self.job.end().map_err(|error| error.to_string())
    }

    fn was_ended(&self) -> bool {
        self.ended.load(Ordering::SeqCst)
    }
}

/// A machine in [`Running`] for as long as this is held.
struct Listed<'a> {
    running: &'a Running,
    name: String,
    vmm: Arc<Vmm>,
}

impl Drop for Listed<'_> {
    fn drop(&mut self) {
        self.running.all().remove(&self.name);
    }
}

/// Runs the machine `settings` names until it stops, or until `stop` is set: once to ask the guest to
/// shut down, and again to stop it at once. It says what it does as `boot::boot_with` does.
pub fn boot(
    settings: &BootSettings,
    sink: Arc<dyn Sink>,
    stop: Arc<AtomicBool>,
    ctl: GuestCtl,
    running: &Running,
) -> Result<(), String> {
    sink.state(State::Starting);
    let ran = ready(settings).and_then(|ready| {
        // One left on Hyper-V would still have the disk open.
        end_earlier(&settings.name, sink.as_ref());
        run(&ready, &sink, &stop, &ctl, running)
    });
    ctl.end();
    sink.state(State::Off);
    ran
}

/// All it takes to start the VMM.
struct Ready {
    /// The machine's.
    name: String,
    program: PathBuf,
    line: Vec<OsString>,
    launch: Launch,
    /// Whether what the guest writes is read in the jail.
    jail: bool,
}

fn ready(settings: &BootSettings) -> Result<Ready, String> {
    // A snapshot cut short by a crash is finished or undone first, as for Hyper-V.
    crate::snapshots::repair(&settings.disk)?;
    let record = Record::load(&settings.disk)?;
    // A name of its own for each start, which nobody can have taken before.
    let tag = serial::pipe_tag().map_err(|error| error.to_string())?;
    let launch = Launch {
        // The firmware for a guest isn't there yet, on which `command_line` refuses it.
        start: None,
        console_log: settings.disk.with_extension("console.log"),
        control_pipe: Some(format!(r"\\.\pipe\{}-vmm-{tag}", settings.name)),
    };
    let line = command_line(settings, &record, &launch)?;
    let (name, jail) = (settings.name.clone(), settings.jail);
    Ok(Ready { name, program: program()?, line, launch, jail })
}

fn run(
    ready: &Ready,
    sink: &Arc<dyn Sink>,
    stop: &AtomicBool,
    ctl: &GuestCtl,
    running: &Running,
) -> Result<(), String> {
    let listed = running.begin(&ready.name)?;
    while once(ready, &listed.vmm, sink, stop, ctl)? {
        sink.note("The guest restarts.");
    }
    Ok(())
}

/// One process of the VMM, from its start to its end. True if the guest restarts in another one.
fn once(
    ready: &Ready,
    vmm: &Vmm,
    sink: &Arc<dyn Sink>,
    stop: &AtomicBool,
    ctl: &GuestCtl,
) -> Result<bool, String> {
    let console = &ready.launch.console_log;
    let console = empty(console).map_err(|error| format!("{}: {error}", console.display()))?;
    let mut command = Command::new(&ready.program);
    command.args(&ready.line).creation_flags(NO_WINDOW);
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    let mut child =
        command.spawn().map_err(|error| format!("{} didn't start: {error}", ready.program.display()))?;
    if let Err(error) = vmm.job.take(&child) {
        let _ = child.kill();
        return Err(error.to_string());
    }
    // Ended before it was in the job.
    if vmm.was_ended() {
        let _ = vmm.end();
    }
    let words = words(&mut child, sink);
    let over = Arc::new(AtomicBool::new(false));
    let guest = {
        let (sink, ctl, jail) = (Arc::clone(sink), ctl.clone(), ready.jail);
        let console = Following { file: console, over: Arc::clone(&over) };
        thread::spawn(move || read_guest(console, jail, sink.as_ref(), &ctl))
    };
    let control = ready.launch.control_pipe.as_ref().map(|pipe| NativeControl::new(pipe, child.id()));
    let watched = watch(&mut child, vmm, control.as_ref(), sink.as_ref(), stop);
    if watched.is_err() {
        // Not left to run with nobody watching it.
        let _ = vmm.end();
    }
    over.store(true, Ordering::SeqCst);
    let _ = guest.join();
    let (status, asked) = watched?;
    let said = words.recv_timeout(WORDS_PATIENCE).unwrap_or_default();
    if vmm.was_ended() {
        return Ok(false);
    }
    match status.code() {
        Some(0) => {
            sink.note("The machine stopped.");
            Ok(false)
        }
        // One that was asked to stop isn't started again.
        Some(RESTARTS) => Ok(!asked),
        _ if said.is_empty() => Err(format!("Guesthouse's own VMM failed ({status}), and said nothing.")),
        _ => Err(format!("Guesthouse's own VMM failed ({status}). The last it said: {said}")),
    }
}

/// Waits for the VMM's end, and stops it when that's asked for. How it ended, and whether it was asked.
fn watch(
    child: &mut Child,
    vmm: &Vmm,
    control: Option<&NativeControl>,
    sink: &dyn Sink,
    stop: &AtomicBool,
) -> Result<(ExitStatus, bool), String> {
    let started = Instant::now();
    let (mut up, mut asked) = (false, false);
    loop {
        if let Some(status) = child.try_wait().map_err(|error| error.to_string())? {
            return Ok((status, asked));
        }
        if !up && !asked {
            up = match control.map(NativeControl::is_running) {
                None | Some(Ok(_)) => true,
                Some(Err(_)) if started.elapsed() < PIPE_PATIENCE => false,
                Some(Err(error)) => {
                    sink.problem(format!("The VMM doesn't answer on its control pipe: {error}"));
                    true
                }
            };
            if up {
                sink.state(State::Running);
            }
        }
        if !stop.swap(false, Ordering::SeqCst) {
            thread::sleep(POLL);
        } else if asked {
            sink.note("Stopping it now.");
            stop_at_once(child, vmm, control)?;
        } else {
            asked = true;
            sink.state(State::Stopping);
            sink.note("Asking the guest to shut down. Asking again stops it at once.");
            let answer = control.map_or_else(
                || Err("this VMM has no control pipe".into()),
                |control| control.powerdown().map_err(|error| error.to_string()),
            );
            if let Err(error) = answer {
                sink.problem(format!("The guest couldn't be asked to shut down: {error}"));
            }
        }
    }
}

/// Asks the VMM to end, which lets it finish what it's writing, and ends it if it doesn't.
fn stop_at_once(child: &mut Child, vmm: &Vmm, control: Option<&NativeControl>) -> Result<(), String> {
    if control.is_some_and(|control| control.quit().is_ok()) {
        let started = Instant::now();
        while started.elapsed() < QUIT_PATIENCE {
            if child.try_wait().map_err(|error| error.to_string())?.is_some() {
                return Ok(());
            }
            thread::sleep(POLL);
        }
    }
    vmm.end()
}

/// Notes each line the VMM says. The last one comes back at its end, as why it failed if it did.
fn words(child: &mut Child, sink: &Arc<dyn Sink>) -> Receiver<String> {
    let (send, last) = channel();
    let (errors, sink) = (child.stderr.take(), Arc::clone(sink));
    thread::spawn(move || {
        let mut said = String::new();
        if let Some(errors) = errors {
            each_line(errors, |line| {
                sink.note(line);
                if let Some(line) = line.strip_prefix(PREFIX) {
                    said = line.to_owned();
                }
            });
        }
        let _ = send.send(said);
    });
    last
}

/// Each line made printable, as some of what the VMM says is the guest's doing.
#[allow(clippy::disallowed_methods)] // each read is taken to LINE_LIMIT, and a longer line goes on as the next
fn each_line(source: impl Read, mut then: impl FnMut(&str)) {
    let (mut source, mut line) = (BufReader::new(source), Vec::new());
    while source.by_ref().take(LINE_LIMIT as u64 + 1).read_until(b'\n', &mut line).is_ok_and(|read| read > 0)
    {
        then(&printable(&line));
        line.clear();
    }
}

fn read_guest(console: Following, jail: bool, sink: &dyn Sink, ctl: &GuestCtl) {
    if !jail {
        return read_lines(console, &mut |_: &str| (), sink, ctl);
    }
    match relay(console) {
        Ok((jailed, lines)) => {
            read_lines(lines, &mut |_: &str| (), sink, ctl);
            let _ = jailed.wait();
        }
        Err(error) => sink.problem(format!(
            "What the guest writes on its serial port isn't shown, as its reader couldn't be jailed: {error}"
        )),
    }
}

/// The file at `path` with nothing in it, open to be read. What an earlier run left would be shown as
/// this one's.
#[allow(clippy::disallowed_methods)] // the host's own file beside the machine's disk
fn empty(path: &Path) -> std::io::Result<File> {
    File::create(path)?;
    File::open(path)
}

/// A file another process writes, read as it grows until `over`.
struct Following {
    file: File,
    over: Arc<AtomicBool>,
}

impl Read for Following {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        loop {
            // Asked before the read, so nothing written before the end is missed.
            let over = self.over.load(Ordering::SeqCst);
            let read = self.file.read(buffer)?;
            if read > 0 || over || buffer.is_empty() {
                return Ok(read);
            }
            // The VMM cuts the file short when it's full, and goes on from there.
            let length = self.file.metadata()?.len();
            if length < self.file.stream_position()? {
                self.file.seek(SeekFrom::Start(length))?;
            }
            thread::sleep(POLL);
        }
    }
}
