//! Runs a machine on Guesthouse's own VMM: starts `guesthouse-vmm`, which has this one machine and ends
//! with it, and the helper that plays its sound, follows what they and the guest say, and ends them. They are
//! in a job that ends them with this process, however that goes, so a machine never runs on with nothing
//! watching it.
//!
//! The command line, and what is refused before anything starts, is `crate::native_vmm`'s.

use super::boot::{end_earlier, relay};
use crate::events::{Sink, State};
use crate::guest_ctl::{GuestCtl, read_lines};
use crate::machine::Guest;
use crate::native_vmm::{Launch, PIPES, Pipes, Start, command_line};
use crate::printable::{LINE_LIMIT, printable};
use crate::record::Record;
use crate::settings::BootSettings;
use guesthouse_control::NativeVmm;
use guesthouse_hcs::control::VmmControl;
use guesthouse_hcs::job::Job;
use guesthouse_hcs::native_control::NativeControl;
use guesthouse_hcs::network::mac_from;
use guesthouse_hcs::process::Process;
use guesthouse_hcs::{host, named_pipe, serial, whp};
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{BufRead, BufReader, PipeReader, Read, Seek, SeekFrom};
use std::os::windows::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(test)]
mod tests;

/// The VMM, beside this program.
const VMM: &str = "guesthouse-vmm.exe";
/// What plays a guest's sound, beside it too.
const SOUND_HELPER: &str = "guesthouse-kosm-helper.exe";
/// How it ends when the guest restarts and has to be started again for that.
const RESTARTS: u32 = 75;
/// What it puts before all it says.
const PREFIX: &str = "guesthouse-vmm: ";
/// How often the VMM, and the file with the guest's console, are looked at.
const POLL: Duration = Duration::from_millis(200);
/// How long its control pipe may take to answer once it has started, for which it makes the whole machine.
const PIPE_PATIENCE: Duration = Duration::from_secs(20);
/// How long it may take to end by itself when it's to stop at once.
const QUIT_PATIENCE: Duration = Duration::from_secs(5);
/// How long the sound helper may take to be there for the VMM, which looks for it once.
const SOUND_PATIENCE: Duration = Duration::from_secs(5);
const SOUND_POLL: Duration = Duration::from_millis(10);
/// How long the last it said may take to be read once it has ended.
const WORDS_PATIENCE: Duration = Duration::from_secs(2);
/// How long to wait before it's started again for a guest that restarts.
const RESTART_PAUSE: Duration = Duration::from_secs(1);
/// A guest that restarts sooner than this after its start has hardly come up.
const QUICK_RESTART: Duration = Duration::from_secs(30);
/// How many such restarts in a row there may be.
const MOST_QUICK_RESTARTS: u32 = 5;

/// Whether this PC can run a machine on it: the program is here, and Windows has what it runs on.
pub fn available() -> NativeVmm {
    let reason = Parts::installed().and_then(|parts| parts.has_vmm()).and_then(|()| whp::available()).err();
    NativeVmm { available: reason.is_none(), reason }
}

/// What machines are run with.
#[derive(Debug, Clone)]
pub struct Parts {
    pub vmm: PathBuf,
    /// Without one the guests have no sound card.
    pub sound_helper: Option<PathBuf>,
    pub start: Option<Start>,
}

impl Parts {
    /// Those beside this program. There is no firmware yet, on which `command_line` refuses each machine.
    fn installed() -> Result<Self, String> {
        let program = std::env::current_exe().map_err(|error| error.to_string())?;
        let sound_helper = Some(program.with_file_name(SOUND_HELPER));
        Ok(Self { vmm: program.with_file_name(VMM), sound_helper, start: None })
    }

    #[allow(clippy::disallowed_methods)] // the host's own program
    fn has_vmm(&self) -> Result<(), String> {
        if self.vmm.is_file() {
            Ok(())
        } else {
            Err(format!("Guesthouse's own VMM isn't installed: there is no {}.", self.vmm.display()))
        }
    }
}

/// Where a machine that runs is seen and asked. A guest that restarts can have a new one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reach {
    pub pipes: Pipes,
    /// The VMM's process, by its ID: whoever opens a pipe makes sure that it's this one's.
    pub process: u32,
}

/// The machines it runs now, so that one can be ended and seen by others than the thread that watches it.
#[derive(Default)]
pub struct Running {
    machines: Mutex<HashMap<String, Arc<Vmm>>>,
    /// Nothing for those that are installed.
    parts: Option<Parts>,
}

impl Running {
    /// With parts from elsewhere, for a test.
    pub fn with(parts: Parts) -> Self {
        Self { parts: Some(parts), ..Self::default() }
    }

    /// Where the machine called `name` is seen and asked, if it runs here now.
    pub fn reach(&self, name: &str) -> Option<Reach> {
        self.all().get(name).and_then(|vmm| vmm.reach().clone())
    }

    /// Ends the machine called `name` at once, or says that none of that name runs here.
    pub fn end(&self, name: &str) -> Option<Result<(), String>> {
        let found = self.all().get(name).cloned();
        found.map(|vmm| vmm.end())
    }

    fn all(&self) -> MutexGuard<'_, HashMap<String, Arc<Vmm>>> {
        self.machines.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn begin(&self, name: &str) -> Result<Listed<'_>, String> {
        let job = Job::new().map_err(|error| error.to_string())?;
        let vmm = Arc::new(Vmm { job, ended: AtomicBool::new(false), reach: Mutex::default() });
        self.all().insert(name.to_owned(), Arc::clone(&vmm));
        Ok(Listed { running: self, name: name.to_owned(), vmm })
    }
}

struct Vmm {
    job: Job,
    /// Whether it was ended from here, so how it went is no fault of its own.
    ended: AtomicBool,
    /// Nothing while no process of it runs.
    reach: Mutex<Option<Reach>>,
}

impl Vmm {
    fn reach(&self) -> MutexGuard<'_, Option<Reach>> {
        self.reach.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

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
    let ran = ready(settings, running).and_then(|ready| {
        // One left on Hyper-V would still have the disk open.
        end_earlier(&settings.name, sink.as_ref());
        if let Some(said) = &ready.ssh {
            sink.note(said);
        }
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
    sound_helper: Option<PathBuf>,
    /// All of the VMM's command line but its pipes.
    line: Vec<OsString>,
    console_log: PathBuf,
    /// How long the VMM's control pipe may take to answer once it has started.
    patience: Duration,
    restart_pause: Duration,
    /// How its SSH is reached, in words.
    ssh: Option<String>,
    /// Whether what the guest writes is read in the jail.
    jail: bool,
}

fn ready(settings: &BootSettings, running: &Running) -> Result<Ready, String> {
    // A snapshot cut short by a crash is finished or undone first, as for Hyper-V.
    crate::snapshots::repair(&settings.disk)?;
    let mut record = Record::load(&settings.disk)?;
    let is_new_to_the_network = settings.network && record.mac.is_none();
    if is_new_to_the_network {
        record.mac = Some(mac_from(&host::new_guid().map_err(|error| error.to_string())?));
    }
    let parts = running.parts.clone().map_or_else(Parts::installed, Ok)?;
    let launch = Launch {
        start: parts.start.clone(),
        // The VMM has the rights this process has, as nothing takes any from it yet.
        has_few_rights: host::has_few_rights(),
        console_log: settings.disk.with_extension("console.log"),
    };
    let line = command_line(settings, &record, &launch)?;
    parts.has_vmm()?;
    if is_new_to_the_network {
        record.save(&settings.disk)?;
    }
    let ssh = settings.ssh_port.filter(|_| record.guest == Guest::Linux).map(|port| {
        if settings.network {
            format!("SSH to it: {}, once the guest is up.", guesthouse_control::ssh_line(port, "USER"))
        } else {
            "There is no SSH to it, as Guesthouse's own VMM has that only for a machine with a network."
                .into()
        }
    });
    Ok(Ready {
        name: settings.name.clone(),
        program: parts.vmm,
        sound_helper: parts.sound_helper,
        line,
        console_log: launch.console_log,
        patience: PIPE_PATIENCE,
        restart_pause: RESTART_PAUSE,
        ssh,
        jail: settings.jail,
    })
}

fn run(
    ready: &Ready,
    sink: &Arc<dyn Sink>,
    stop: &AtomicBool,
    ctl: &GuestCtl,
    running: &Running,
) -> Result<(), String> {
    let listed = running.begin(&ready.name)?;
    let (vmm, mut restarts) = (&listed.vmm, Restarts::default());
    // A stop asked for while no VMM runs has nothing to stop but the next one's start.
    while !vmm.was_ended() && !stop.swap(false, Ordering::SeqCst) {
        let started = Instant::now();
        if !once(ready, vmm, sink, stop, ctl)? {
            return Ok(());
        }
        restarts.again_after(started.elapsed())?;
        sink.note("The guest restarts.");
        let paused = Instant::now();
        while paused.elapsed() < ready.restart_pause && !vmm.was_ended() && !stop.load(Ordering::SeqCst) {
            thread::sleep(POLL.min(ready.restart_pause));
        }
    }
    sink.note("The machine stopped.");
    Ok(())
}

/// The restarts of a guest that hardly came up in between. One that does nothing else would keep this PC
/// busy forever.
#[derive(Default)]
struct Restarts {
    quick: u32,
}

impl Restarts {
    /// Counts one after the guest ran for `ran`, or says that it was one too many.
    fn again_after(&mut self, ran: Duration) -> Result<(), String> {
        self.quick = if ran < QUICK_RESTART { self.quick + 1 } else { 0 };
        if self.quick <= MOST_QUICK_RESTARTS {
            return Ok(());
        }
        Err(format!(
            "The guest restarted {} times in a row, each time within {} seconds, so it isn't started again.",
            self.quick,
            QUICK_RESTART.as_secs()
        ))
    }
}

/// One process of the VMM, from its start to its end. True if the guest restarts in another one.
fn once(
    ready: &Ready,
    vmm: &Vmm,
    sink: &Arc<dyn Sink>,
    stop: &AtomicBool,
    ctl: &GuestCtl,
) -> Result<bool, String> {
    let console = &ready.console_log;
    let console = empty(console).map_err(|error| format!("{}: {error}", console.display()))?;
    let tag = serial::pipe_tag().map_err(|error| error.to_string())?;
    let pipes = Pipes::new(PIPES, &ready.name, &tag);
    // Before the VMM, which finds its pipe or has no sound card. It goes when this one's VMM has.
    let sound = ready.sound_helper.as_ref().and_then(|program| {
        let started = SoundHelper::start(program, &ready.name, &pipes, vmm, sink);
        started.inspect_err(|error| sink.problem(format!("It has no sound this time: {error}."))).ok()
    });
    let (child, errors) = start(ready, &pipes, vmm, sound.is_some())?;
    let words = words(errors, sink);
    let control = NativeControl::new(&pipes.control, child.id());
    *vmm.reach() = Some(Reach { pipes, process: child.id() });
    let over = Arc::new(AtomicBool::new(false));
    let guest = {
        let (sink, ctl, jail) = (Arc::clone(sink), ctl.clone(), ready.jail);
        let console = Following { file: console, over: Arc::clone(&over) };
        thread::spawn(move || read_guest(console, jail, sink.as_ref(), &ctl))
    };
    let watched = watch(&child, vmm, &control, sink.as_ref(), stop, ready.patience);
    *vmm.reach() = None;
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
    // In Windows' words.
    let shown = ExitStatus::from_raw(status);
    match status {
        0 => {
            sink.note("The machine stopped.");
            Ok(false)
        }
        // One that was asked to stop isn't started again.
        RESTARTS if asked => {
            sink.note("The machine stopped.");
            Ok(false)
        }
        RESTARTS => Ok(true),
        _ if said.is_empty() => Err(format!("Guesthouse's own VMM failed ({shown}), and said nothing.")),
        _ => Err(format!("Guesthouse's own VMM failed ({shown}). The last it said: {said}")),
    }
}

/// Starts the VMM's process, with what comes of its errors. All that keeps it from the rest of this PC belongs
/// here.
fn start(ready: &Ready, pipes: &Pipes, vmm: &Vmm, has_sound: bool) -> Result<(Process, PipeReader), String> {
    let sound = has_sound.then(|| pipes.sound_words());
    let of_pipes = pipes.words().into_iter().chain(sound.into_iter().flatten()).map(OsStr::new);
    let line: Vec<&OsStr> = ready.line.iter().map(OsString::as_os_str).chain(of_pipes).collect();
    let started = start_in(vmm, &ready.program, &line)?;
    // Ended before it was in the job.
    if vmm.was_ended() {
        let _ = vmm.end();
    }
    Ok(started)
}

fn start_in(vmm: &Vmm, program: &Path, line: &[impl AsRef<OsStr>]) -> Result<(Process, PipeReader), String> {
    let (errors, write) = std::io::pipe().map_err(|error| error.to_string())?;
    let started = vmm.job.start(program, line, write.into());
    let process = started.map_err(|error| format!("{} didn't start: {error}", program.display()))?;
    Ok((process, errors))
}

/// Waits for the VMM's end, and stops it when that's asked for. How it ended, and whether it was asked.
fn watch(
    child: &Process,
    vmm: &Vmm,
    control: &dyn VmmControl,
    sink: &dyn Sink,
    stop: &AtomicBool,
    patience: Duration,
) -> Result<(u32, bool), String> {
    let started = Instant::now();
    // `asked` is what is wanted of the guest, and `told` whether the VMM has taken it.
    let (mut up, mut asked, mut told, mut failed) = (false, false, false, false);
    loop {
        if let Some(status) = child.try_wait().map_err(|error| error.to_string())? {
            return Ok((status, asked));
        }
        if !up {
            up = match control.is_running() {
                Ok(_) => true,
                Err(_) if started.elapsed() < patience => false,
                Err(error) => {
                    sink.problem(format!("The VMM doesn't answer on its control pipe: {error}"));
                    true
                }
            };
            if up {
                sink.state(State::Running);
                if asked {
                    sink.state(State::Stopping);
                }
            }
        }
        if stop.swap(false, Ordering::SeqCst) {
            if asked {
                sink.note("Stopping it now.");
                stop_at_once(child, vmm, control)?;
                continue;
            }
            asked = true;
            if up {
                sink.state(State::Stopping);
                sink.note("Asking the guest to shut down. Asking again stops it at once.");
            } else {
                sink.note(
                    "The guest is asked to shut down once it has started. Asking again stops it at once.",
                );
            }
        }
        if up && asked && !told {
            match control.powerdown() {
                Ok(()) => told = true,
                // Tried again until the VMM takes it, and said once.
                Err(error) if !failed => {
                    failed = true;
                    sink.problem(format!("The guest couldn't be asked to shut down yet: {error}"));
                }
                Err(_) => {}
            }
        }
        thread::sleep(POLL);
    }
}

/// Asks the VMM to end, which lets it finish what it's writing, and ends it if it doesn't.
fn stop_at_once(child: &Process, vmm: &Vmm, control: &dyn VmmControl) -> Result<(), String> {
    if control.quit().is_ok() {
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

/// What plays the sound of one VMM, and ends with it.
struct SoundHelper(Process);

impl SoundHelper {
    fn start(
        program: &Path,
        name: &str,
        pipes: &Pipes,
        vmm: &Vmm,
        sink: &Arc<dyn Sink>,
    ) -> Result<Self, String> {
        let (process, errors) = start_in(vmm, program, &pipes.sound_helper_line(name))?;
        let helper = Self(process);
        let sink = Arc::clone(sink);
        thread::spawn(move || each_line(errors, |line| sink.note(line)));
        helper.wait_for_place(&pipes.sound).map_err(|error| format!("{} {error}", program.display()))?;
        Ok(helper)
    }

    /// Waits until it serves `pipe`.
    fn wait_for_place(&self, pipe: &str) -> Result<(), String> {
        let started = Instant::now();
        while !named_pipe::has_place(pipe) {
            if let Some(code) = self.0.try_wait().map_err(|error| error.to_string())? {
                return Err(format!("ended ({})", ExitStatus::from_raw(code)));
            }
            if started.elapsed() > SOUND_PATIENCE {
                return Err("wasn't ready in time".into());
            }
            thread::sleep(SOUND_POLL);
        }
        Ok(())
    }
}

impl Drop for SoundHelper {
    fn drop(&mut self) {
        let _ = self.0.kill();
        // What is ended is gone soon, and its job ends it with the machine if not.
        let _ = self.0.ended_within(SOUND_PATIENCE);
    }
}

/// Notes each line the VMM says. The last one comes back at its end, as why it failed if it did.
fn words(errors: PipeReader, sink: &Arc<dyn Sink>) -> Receiver<String> {
    let (send, last) = channel();
    let sink = Arc::clone(sink);
    thread::spawn(move || {
        let mut said = String::new();
        each_line(errors, |line| {
            sink.note(line);
            if let Some(line) = line.strip_prefix(PREFIX) {
                said = line.to_owned();
            }
        });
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
