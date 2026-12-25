//! The way to the starter. Its programs need a desktop that isn't the user's, and to make one takes win32k calls. A VMM
//! that had ever made one could not give them up any more. So it starts itself once more to do this for it, which
//! ends before the guest runs.
//!
//! In a container the VMM can start nothing. Whoever starts it there [`start`]s the starter too, has the VMM inherit its
//! side of it ([`StarterHandles::for_vmm`]), and has the two [`meet`](ToMeet::meet) once the VMM runs.

use std::ffi::{OsStr, OsString};
use std::io::{self, PipeReader, PipeWriter, Read, Write};
use std::os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use guesthouse_jail::windows::{Handles, Jail, name_handles, start_apart, take_named};
use windows_sys::Win32::System::SystemServices::JOB_OBJECT_QUERY;
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, PROCESS_DUP_HANDLE, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    PROCESS_TERMINATE, TerminateProcess,
};

use super::words::{FromLauncher, FromStarter, Launch, Numbers, ToStarter};
use super::{HELLO, MOST_MEMORY, MOST_PROCESSES};
use crate::Which;
use crate::handles::{self, GivenTo, given_to, this_process, with_rights};
use crate::pipe;
use crate::process::wait_for_hello;

/// The first argument of the VMM where it is to start the starter and nothing else.
pub const GPU_LAUNCHER: &str = "gpu-launcher";
/// The first thing that it says.
const LAUNCHER_HELLO: &[u8] = b"guesthouse-gpu-launcher: here\n";
/// How long the VMM waits for the launcher, and then for the starter to hear whom it starts programs for.
const PATIENCE: Duration = Duration::from_secs(30);
/// What the starter may do with the VMM's process: put handles there, and wait for its end.
const FOR_STARTER: u32 = PROCESS_DUP_HANDLE | PROCESS_SYNCHRONIZE;

/// A starter that waits to be told for whom it is, as whoever started it has it. It ends when this is dropped.
#[derive(Debug)]
pub struct StarterHandles {
    asks: PipeWriter,
    answers: PipeReader,
    errors: PipeReader,
    process: OwnedHandle,
    job: OwnedHandle,
}

/// Starts `program` with `arguments`, which have to make it [`super::run`]. `machine` is a number that no other machine
/// on this PC has while this one runs.
pub fn start(program: &Path, arguments: &[&OsStr], machine: u128) -> io::Result<StarterHandles> {
    start_with_room(program, arguments, machine, MOST_PROCESSES)
}

pub(super) fn start_with_room(
    program: &Path,
    arguments: &[&OsStr],
    machine: u128,
    most: u32,
) -> io::Result<StarterHandles> {
    let (input, asks) = io::pipe()?;
    let (mut answers, output) = io::pipe()?;
    let (errors, its_errors) = io::pipe()?;
    let handles =
        Handles { stdin: Some(input.into()), stdout: Some(output.into()), stderr: Some(its_errors.into()) };
    let jail = Jail::for_gpu_starter(machine, most).memory_limit(MOST_MEMORY);
    let started = jail.spawn(program, arguments, handles)?;
    // Windows' own word for it, before anybody relies on it.
    let is_in = started.container()?;
    if is_in.is_none() || is_in != Some(jail.sid()?) {
        let _ = started.kill();
        return Err(io::Error::other("it isn't in its container, so it was ended"));
    }
    let (process, job) = started.into_parts().ok_or_else(|| io::Error::other("the starter has no job"))?;
    wait_for_hello(&mut answers, HELLO)?;
    Ok(StarterHandles { asks, answers, errors, process, job })
}

impl StarterHandles {
    /// The VMM's side of it, and what is left to do here once the VMM runs.
    pub fn for_vmm(self) -> io::Result<(ToMeet, VmmsStarter)> {
        let Self { asks, answers, errors, process, job } = self;
        let its_end = PROCESS_SYNCHRONIZE | PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION;
        let vmms = VmmsStarter {
            answers,
            errors,
            process: with_rights(process.as_handle(), its_end)?,
            job: with_rights(job.as_handle(), JOB_OBJECT_QUERY)?,
            asks: asks.try_clone()?,
        };
        Ok((ToMeet { asks, process, have_met: false }, vmms))
    }
}

/// The part of whoever started a starter, until its VMM runs. Without a word to it the starter ends when this is
/// dropped.
#[derive(Debug)]
pub struct ToMeet {
    asks: PipeWriter,
    process: OwnedHandle,
    have_met: bool,
}

impl ToMeet {
    /// Tells the starter for whom it starts programs from now on, and which card they use. It may put handles into
    /// that process then. After this it's the VMM's alone, and ends with it.
    pub fn meet(mut self, vmm: BorrowedHandle<'_>, which: Which) -> io::Result<()> {
        let vmm = given_to(self.process.as_handle(), vmm, Some(FOR_STARTER))?;
        pipe::send(&mut self.asks, &ToStarter::Meet { vmm, which }.encode())?;
        self.have_met = true;
        Ok(())
    }
}

impl Drop for ToMeet {
    fn drop(&mut self) {
        if !self.have_met {
            end(&self.process);
        }
    }
}

/// It fails for one that has just ended by itself.
fn end(process: &OwnedHandle) {
    // SAFETY: the handle is open.
    unsafe { TerminateProcess(process.as_raw_handle(), 1) };
}

/// The VMM's side of a starter that may not have met it yet. No other process may keep a copy once the VMM has it: the
/// starter runs for as long as somebody has the pipe for what it's asked, and no longer than somebody has its job.
#[derive(Debug)]
pub struct VmmsStarter {
    asks: PipeWriter,
    answers: PipeReader,
    errors: PipeReader,
    process: OwnedHandle,
    job: OwnedHandle,
}

/// As an option of the VMM has them, in the order of [`VmmsStarter`].
const NAMES: [&str; 5] = ["asks", "answers", "errors", "process", "job"];

impl VmmsStarter {
    /// The handles that the VMM has to inherit, and what its option says of them.
    pub fn into_parts(self) -> (Vec<OwnedHandle>, String) {
        let Self { asks, answers, errors, process, job } = self;
        let handles = [asks.into(), answers.into(), errors.into(), process, job];
        let option = name_handles(NAMES, &handles);
        (handles.into(), option)
    }

    /// Takes the handles that `option` names, and has no child of this process inherit them.
    ///
    /// # Safety
    /// They have to be this process's for nothing but this, and may be taken only once.
    pub unsafe fn from_option(option: &str) -> io::Result<Self> {
        // SAFETY: as the caller says.
        let handles = unsafe { take_named("process that starts programs", NAMES, option) }?;
        Ok(Self::from_handles(handles))
    }

    fn from_handles([asks, answers, errors, process, job]: [OwnedHandle; 5]) -> Self {
        Self { asks: asks.into(), answers: answers.into(), errors: errors.into(), process, job }
    }

    /// Puts all of it into the VMM.
    fn given_to(&self, vmm: BorrowedHandle<'_>) -> io::Result<Numbers> {
        let mut there = GivenTo::new(vmm);
        let numbers = Numbers {
            asks: there.give(self.asks.as_handle(), None)?,
            answers: there.give(self.answers.as_handle(), None)?,
            errors: there.give(self.errors.as_handle(), None)?,
            process: there.give(self.process.as_handle(), None)?,
            job: there.give(self.job.as_handle(), None)?,
        };
        there.stay();
        Ok(numbers)
    }

    #[cfg(test)]
    pub(super) fn process(&self) -> &OwnedHandle {
        &self.process
    }

    /// Waits until the two have met. Before that the VMM may ask for nothing.
    pub fn once_met(self) -> io::Result<MetStarter> {
        self.once_met_within(PATIENCE)
    }

    pub(super) fn once_met_within(self, limit: Duration) -> io::Result<MetStarter> {
        let Self { asks, mut answers, errors, process, job } = self;
        let (tell, has_heard) = mpsc::channel();
        let reads = &mut answers;
        let answer = thread::scope(|scope| {
            // Nothing calls off a read that waits, but the end of who would write.
            let reader =
                thread::Builder::new().name("gpu-starter".into()).spawn_scoped(scope, move || {
                    let answer = FromStarter::read(reads);
                    let _ = tell.send(());
                    answer
                })?;
            let in_time = has_heard.recv_timeout(limit).is_ok();
            if !in_time {
                end(&process);
            }
            let answer = reader.join().map_err(|_| io::Error::other("reading its answer panicked"))?;
            if in_time {
                answer
            } else {
                Err(io::Error::other("nobody has told it whom to start programs for"))
            }
        });
        match answer? {
            Some(FromStarter::Ready) => Ok(MetStarter { asks, answers, errors, process, job }),
            _ => Err(io::Error::other("the process that starts programs ended at once")),
        }
    }
}

/// The VMM's side of a starter that knows it, and that it may ask.
#[derive(Debug)]
pub struct MetStarter {
    pub asks: PipeWriter,
    pub answers: PipeReader,
    /// What it has to say for the log, in lines.
    pub errors: PipeReader,
    /// To wait for its end, or to bring it about.
    pub process: OwnedHandle,
    /// Once this is closed, the starter and all programs that it started end.
    pub job: OwnedHandle,
}

/// Has `program` start the starter for this process, by `arguments` that make it [`run`], and waits until it's there.
pub fn launch(
    program: &Path,
    arguments: &[OsString],
    machine: u128,
    which: Which,
) -> io::Result<VmmsStarter> {
    launch_within(PATIENCE, program, arguments, machine, which)
}

pub(super) fn launch_within(
    limit: Duration,
    program: &Path,
    arguments: &[OsString],
    machine: u128,
    which: Which,
) -> io::Result<VmmsStarter> {
    let mut launcher = Command::new(program);
    launcher.args(arguments).stdin(Stdio::piped()).stdout(Stdio::piped()).creation_flags(CREATE_NO_WINDOW);
    let mut launcher = start_apart(|| launcher.spawn())?;
    let (to, from) = (launcher.stdin.take(), launcher.stdout.take());
    let (mut to, mut from) = to.zip(from).expect("both are pipes");
    let its_process = launcher.as_handle().try_clone_to_owned()?;
    let mut ask = move || {
        wait_for_hello(&mut from, LAUNCHER_HELLO)?;
        let vmm = given_to(its_process.as_handle(), this_process(), Some(FOR_STARTER))?;
        pipe::send(&mut to, &Launch { vmm, machine, which }.encode())?;
        FromLauncher::read(&mut from)
    };
    let (tell, has_heard) = mpsc::channel();
    // Ends with the launcher at the latest, as its pipes do.
    let asks = thread::Builder::new().name("gpu-launcher".into()).spawn(move || _ = tell.send(ask()));
    let answer = asks.and_then(|_| {
        has_heard
            .recv_timeout(limit)
            .unwrap_or_else(|_| Err(io::Error::other("it takes too long to start another process")))
    });
    if answer.is_err() {
        // It may still wait for something. If it has just ended, this fails.
        let _ = launcher.kill();
    }
    let status = launcher.wait()?;
    let Numbers { asks, answers, errors, process, job } = match answer? {
        Some(FromLauncher::Launched(numbers)) => numbers,
        Some(FromLauncher::Refused(why)) => return Err(io::Error::other(why)),
        None => return Err(io::Error::other(format!("nothing was started, and that ended with {status}"))),
    };
    // SAFETY: the launcher is our own program, and no guest has said anything yet. It made these for this process to
    // own, and says their numbers once.
    let own = |handle| unsafe { handles::own(handle) };
    Ok(VmmsStarter::from_handles([asks, answers, errors, process, job].map(own)))
}

/// Starts this program with `arguments`, which have to make it [`super::run`], and hands it to whoever started this
/// one.
pub fn run(arguments: &[OsString]) -> io::Result<()> {
    serve(io::stdin().lock(), io::stdout().lock(), arguments)
}

fn serve(mut input: impl Read, mut output: impl Write, arguments: &[OsString]) -> io::Result<()> {
    output.write_all(LAUNCHER_HELLO)?;
    output.flush()?;
    let Some(Launch { vmm, machine, which }) = Launch::read(&mut input)? else { return Ok(()) };
    // SAFETY: the VMM put it here for this process to own, and says its number once.
    let vmm = unsafe { handles::own(vmm) };
    let started = std::env::current_exe().and_then(|program| {
        let arguments: Vec<&OsStr> = arguments.iter().map(OsString::as_os_str).collect();
        let (to_meet, vmms) = start(&program, &arguments, machine)?.for_vmm()?;
        to_meet.meet(vmm.as_handle(), which)?;
        vmms.given_to(vmm.as_handle())
    });
    let answer = started.map_or_else(|e| FromLauncher::Refused(e.to_string()), FromLauncher::Launched);
    pipe::send(&mut output, &answer.encode())
}
