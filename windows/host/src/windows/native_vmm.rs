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
use guesthouse_hcs::{host, named_pipe, serial, whp};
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
/// What plays a guest's sound, beside it too.
const SOUND_HELPER: &str = "guesthouse-kosm-helper.exe";
/// How it ends when the guest restarts and has to be started again for that.
const RESTARTS: i32 = 75;
/// What it puts before all it says.
const PREFIX: &str = "guesthouse-vmm: ";
/// `CREATE_NO_WINDOW`, as whoever starts it may have no console to share.
const NO_WINDOW: u32 = 0x0800_0000;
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
    line: Vec<OsString>,
    launch: Launch,
    /// Its pipes as others open them.
    pipes: Pipes,
    /// How long the VMM's control pipe may take to answer once it has started.
    patience: Duration,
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
    let tag = serial::pipe_tag().map_err(|error| error.to_string())?;
    let launch = Launch {
        start: parts.start.clone(),
        // The VMM has the rights this process has, as nothing takes any from it yet.
        has_few_rights: !host::is_elevated(),
        console_log: settings.disk.with_extension("console.log"),
        pipes: Pipes::new(PIPES, &settings.name, &tag),
    };
    let pipes = launch.pipes.clone();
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
        launch,
        pipes,
        patience: PIPE_PATIENCE,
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
    // Before the VMM, which finds its pipe or has no sound card. It goes when this one's VMM has.
    let sound = ready.sound_helper.as_ref().and_then(|program| {
        let started = SoundHelper::start(program, ready, vmm, sink);
        started.inspect_err(|error| sink.problem(format!("It has no sound this time: {error}."))).ok()
    });
    let mut child = start(ready, vmm, sound.is_some())?;
    let words = words(&mut child, sink);
    *vmm.reach() = Some(Reach { pipes: ready.pipes.clone(), process: child.id() });
    let over = Arc::new(AtomicBool::new(false));
    let guest = {
        let (sink, ctl, jail) = (Arc::clone(sink), ctl.clone(), ready.jail);
        let console = Following { file: console, over: Arc::clone(&over) };
        thread::spawn(move || read_guest(console, jail, sink.as_ref(), &ctl))
    };
    let control = NativeControl::new(&ready.pipes.control, child.id());
    let watched = watch(&mut child, vmm, &control, sink.as_ref(), stop, ready.patience);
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

/// Starts the VMM's process, in the job. All that keeps it from the rest of this PC belongs here.
fn start(ready: &Ready, vmm: &Vmm, has_sound: bool) -> Result<Child, String> {
    let mut command = Command::new(&ready.program);
    command.args(&ready.line).creation_flags(NO_WINDOW);
    if has_sound {
        command.args(ready.launch.pipes.sound_words());
    }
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
    Ok(child)
}

/// Waits for the VMM's end, and stops it when that's asked for. How it ended, and whether it was asked.
fn watch(
    child: &mut Child,
    vmm: &Vmm,
    control: &NativeControl,
    sink: &dyn Sink,
    stop: &AtomicBool,
    patience: Duration,
) -> Result<(ExitStatus, bool), String> {
    let started = Instant::now();
    let (mut up, mut asked) = (false, false);
    loop {
        if let Some(status) = child.try_wait().map_err(|error| error.to_string())? {
            return Ok((status, asked));
        }
        if !up && !asked {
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
            if let Err(error) = control.powerdown() {
                sink.problem(format!("The guest couldn't be asked to shut down: {error}"));
            }
        }
    }
}

/// Asks the VMM to end, which lets it finish what it's writing, and ends it if it doesn't.
fn stop_at_once(child: &mut Child, vmm: &Vmm, control: &NativeControl) -> Result<(), String> {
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
struct SoundHelper(Child);

impl SoundHelper {
    fn start(program: &Path, ready: &Ready, vmm: &Vmm, sink: &Arc<dyn Sink>) -> Result<Self, String> {
        let pipes = &ready.pipes;
        let mut command = Command::new(program);
        command.args(pipes.sound_helper_line(&ready.name)).creation_flags(NO_WINDOW);
        command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
        let child =
            command.spawn().map_err(|error| format!("{} didn't start: {error}", program.display()))?;
        let mut helper = Self(child);
        vmm.job.take(&helper.0).map_err(|error| error.to_string())?;
        if let Some(errors) = helper.0.stderr.take() {
            let sink = Arc::clone(sink);
            thread::spawn(move || each_line(errors, |line| sink.note(line)));
        }
        let started = Instant::now();
        while !named_pipe::has_place(&pipes.sound) {
            if let Some(status) = helper.0.try_wait().map_err(|error| error.to_string())? {
                return Err(format!("{} ended ({status})", program.display()));
            }
            if started.elapsed() > SOUND_PATIENCE {
                return Err(format!("{} wasn't ready in time", program.display()));
            }
            thread::sleep(SOUND_POLL);
        }
        Ok(helper)
    }
}

impl Drop for SoundHelper {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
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
