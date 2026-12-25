//! The process that starts those of the guest's programs. A VMM in its sandbox can start nothing any more, so this one
//! is started before that, see [`launch`].
//!
//! It takes no more than a program's number, or that there is to be a process that copies the guest's screen
//! ([`crate::copier`]). What that one is, how it's jailed and that it's the only one is settled here. The starter sees
//! nothing that a guest sends. Its jail is its own, as it has to start processes.
//!
//! What the VMM gets of a program is its pipes, and its process with the rights that it needs to show the guest that
//! one's memory.
//!
//! It also looks how often Windows had to reset the card, and how much of its memory each program has. That takes
//! win32k calls, which the VMM can't make either. When it's time to end the programs, the VMM does so: it takes their
//! memory out of the guest first, which nobody else can. If it doesn't, the starter ends them a little later.

mod launch;
mod watch;
mod words;

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::windows::io::{AsHandle, AsRawHandle, OwnedHandle};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

use guesthouse_jail::windows::{Handles, Jail, Jailed};
use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
use windows_sys::Win32::System::Threading::{
    GetProcessId, INFINITE, PROCESS_DUP_HANDLE, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    PROCESS_TERMINATE, PROCESS_VM_OPERATION, PROCESS_VM_READ, PROCESS_VM_WRITE, WaitForSingleObject,
};

use crate::counts::{Card, WindowsCounts};
use crate::handles::{self, GivenTo};
use crate::resets::TooMany;
use crate::{ProgramId, Which, pipe};
pub use launch::{
    GPU_LAUNCHER, MetStarter, StarterHandles, ToMeet, VmmsStarter, launch, run as run_launcher, start,
};
use watch::{LOOK_EVERY, NotNow, Watch};
use words::ToStarter;
pub use words::{Ends, FromStarter, Looked};

/// The first argument of the VMM where it is to be this process and nothing else.
pub const GPU_STARTER: &str = "gpu-starter";
/// The first thing that it says, see [`crate::process::wait_for_hello`].
const HELLO: &[u8] = b"guesthouse-gpu-starter: here\n";
/// Programs of a guest that may have a process at a time.
pub const MOST_PROGRAMS: u32 = 256;
/// With the one that copies the screen. Its job has no room for more.
const MOST_PROCESSES: u32 = MOST_PROGRAMS + 1;
/// What each of them may have in memory of its own. The driver keeps part of a program's graphics memory on its
/// account, so this is more than a game takes. It only stops one that has gone wild.
const MOST_MEMORY: usize = 24 << 30;
/// The same for the one that copies the screen, which has a few pictures at a time and the card's driver.
const MOST_COPIERS_MEMORY: usize = 4 << 30;
/// For how long the guest's programs may go on without Windows' count of the card's resets. The VMM ends them then.
pub const UNCOUNTED: Duration = Duration::from_secs(10);
/// What the VMM has left to take the programs' memory out of the guest, before the starter ends them itself.
pub const LAST_WORD: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 5 });

/// What the VMM may do with a program's process: wait for its end or bring that about, show the guest its memory,
/// put handles there or take them, and ask what it has of the PC.
const FOR_VMM: u32 = PROCESS_SYNCHRONIZE
    | PROCESS_TERMINATE
    | PROCESS_QUERY_LIMITED_INFORMATION
    | PROCESS_VM_READ
    | PROCESS_VM_WRITE
    | PROCESS_VM_OPERATION
    | PROCESS_DUP_HANDLE;
/// The same with the one that copies the screen. Nobody is shown its memory, so the VMM asks for no right to that.
const FOR_VMM_OF_COPIER: u32 =
    PROCESS_SYNCHRONIZE | PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_DUP_HANDLE;

/// Asks for the program `id` to be started. The next packet from the starter is the answer.
pub fn ask_for(id: ProgramId) -> Vec<u8> {
    ToStarter::Start(id).encode()
}

/// The same for the process that copies the guest's screen. There is one at a time.
pub fn ask_for_copier() -> Vec<u8> {
    ToStarter::StartCopy.encode()
}

/// Asks what the starter has seen of the card, see [`Looked`]. It answers at once, whatever Windows is at.
pub fn ask_to_look() -> Vec<u8> {
    ToStarter::Look.encode()
}

/// What makes this program one of those that the starter starts.
pub struct Arguments {
    /// It has to call [`crate::process::run`] then.
    pub program: Vec<OsString>,
    /// And here [`crate::copier::run`].
    pub copier: Vec<OsString>,
}

/// Is the starter until the VMM closes the pipe. All that it starts ends with this process, as nobody else has their
/// jobs.
pub fn run(arguments: Arguments) -> io::Result<()> {
    run_with(arguments, |which| Box::new(WindowsCounts::new(which)))
}

/// The same with another card to count on, for tests.
pub fn run_with(arguments: Arguments, card: impl FnOnce(Which) -> Box<dyn Card>) -> io::Result<()> {
    let own = |handle: io::Result<OwnedHandle>| handle.map(File::from);
    let input = own(io::stdin().as_handle().try_clone_to_owned());
    let output = own(io::stdout().as_handle().try_clone_to_owned());
    let programs = std::env::current_exe().map(|path| Programs { path, arguments });
    let served = input.and_then(|input| serve(input, output?, programs?, card));
    served.inspect_err(|error| eprintln!("the process that starts programs: {error}"))
}

fn serve(
    mut input: impl Read,
    mut output: impl Write,
    programs: Programs,
    card: impl FnOnce(Which) -> Box<dyn Card>,
) -> io::Result<()> {
    output.write_all(HELLO)?;
    let Some(ToStarter::Meet { vmm, which }) = ToStarter::read(&mut input)? else {
        return Err(io::Error::other("it wasn't told whom to start programs for"));
    };
    // SAFETY: whoever started this process put the handle here for this, and says its number once.
    let vmm = unsafe { handles::own(vmm) };
    end_with(vmm.try_clone()?)?;
    pipe::send(&mut output, &FromStarter::Ready.encode())?;
    let mut starter = Starter::new(vmm, programs, Watch::new(card(which)));
    let mut watched = false;
    while let Some(ask) = ToStarter::read(&mut input)? {
        let answer = match ask {
            ToStarter::Meet { .. } => return Err(io::Error::other("it knows its VMM already")),
            ToStarter::Look => FromStarter::Looked(starter.watch.looked()),
            ToStarter::Start(_) | ToStarter::StartCopy => {
                if !std::mem::replace(&mut watched, true) {
                    starter.look_after_all()?;
                }
                let what = if let ToStarter::Start(id) = ask { What::Program(id) } else { What::Copier };
                starter.start(what).unwrap_or_else(|e| FromStarter::Refused(e.to_string()))
            }
        };
        pipe::send(&mut output, &answer.encode())?;
    }
    Ok(())
}

/// Ends this process, and all programs with it, once the VMM's has ended. It waits for the process itself, and not only
/// for its pipe.
fn end_with(vmm: OwnedHandle) -> io::Result<()> {
    let wait = move || {
        // SAFETY: the handle is open for as long as this waits.
        if unsafe { WaitForSingleObject(vmm.as_raw_handle(), INFINITE) } == WAIT_OBJECT_0 {
            std::process::exit(0);
        }
        eprintln!("Windows doesn't say when the VMM ends: {}", io::Error::last_os_error());
    };
    thread::Builder::new().name("vmm".into()).spawn(wait).map(drop)
}

/// Ends this process, and all programs with it: Windows had to reset the card too often.
fn end_for(too_many: TooMany) -> ! {
    std::process::exit(too_many.code() as i32)
}

/// What it starts.
struct Programs {
    path: PathBuf,
    arguments: Arguments,
}

/// Whom a process is for. There is one for each at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum What {
    Program(ProgramId),
    Copier,
}

impl fmt::Display for What {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Program(id) => write!(f, "program {:#x}", id.0),
            Self::Copier => f.write_str("the process that copies the screen"),
        }
    }
}

struct Starter {
    /// Good for putting handles there, and for seeing its end.
    vmm: OwnedHandle,
    programs: Programs,
    running: Arc<Running>,
    watch: Arc<Watch>,
}

#[derive(Default)]
struct Running(Mutex<BTreeMap<What, Jailed>>);

impl Running {
    fn all(&self) -> MutexGuard<'_, BTreeMap<What, Jailed>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Has it looked how much of the card's memory each has.
    fn weigh(&self, watch: &Watch) {
        // The next count of resets doesn't wait for a program that is about to start.
        let Ok(all) = self.0.try_lock() else { return };
        // SAFETY: the handle is open.
        let number = |jailed: &Jailed| unsafe { GetProcessId(jailed.as_handle().as_raw_handle()) };
        watch.weigh(all.values().map(|jailed| (number(jailed), jailed.as_handle())));
    }

    fn end_all(&self) {
        for (what, jailed) in &*self.all() {
            if let Err(e) = jailed.kill() {
                eprintln!("{what} can't be ended: {e}");
            }
        }
    }
}

impl Starter {
    fn new(vmm: OwnedHandle, programs: Programs, watch: Watch) -> Self {
        Self { vmm, programs, running: Arc::default(), watch: Arc::new(watch) }
    }

    /// Asks Windows for its counts from now on. If it says none of the card's resets for a while all programs are ended,
    /// but the next ones may start once it does.
    fn look_after_all(&self) -> io::Result<()> {
        let (running, watch) = (Arc::clone(&self.running), Arc::clone(&self.watch));
        let look = move || {
            loop {
                if let Some(too_many) = watch.count() {
                    // The VMM hears of it meanwhile, and nothing starts any more.
                    thread::sleep(LAST_WORD);
                    end_for(too_many);
                }
                if watch.is_too_late() {
                    eprintln!("all programs are ended, as nobody counts the graphics card's resets");
                    running.end_all();
                }
                running.weigh(&watch);
                thread::sleep(LOOK_EVERY);
            }
        };
        thread::Builder::new().name("resets".into()).spawn(look).map(drop)
    }

    /// Doesn't work yet with an NVIDIA card.
    ///
    /// The process that copies the screen gives the card work too, so it doesn't start either while nobody counts the
    /// resets, and ends with the programs.
    fn start(&mut self, what: What) -> io::Result<FromStarter> {
        // Before the lock, which would keep the next count from coming.
        match self.watch.may_start() {
            Ok(()) => {}
            Err(NotNow::Uncounted(why)) => return Ok(FromStarter::Uncounted(why)),
            Err(NotNow::TooMany) => {
                return Err(io::Error::other("the graphics card had to be reset too often"));
            }
        }
        let mut running = self.running.all();
        running.retain(|_, jailed| matches!(jailed.try_wait(), Ok(None)));
        // Each container is for one process.
        if running.contains_key(&what) {
            return Err(io::Error::other("it runs already"));
        }
        let (input, to) = io::pipe()?;
        let (from, output) = io::pipe()?;
        let (errors, its_errors) = io::pipe()?;
        let handles = Handles {
            stdin: Some(input.into()),
            stdout: Some(output.into()),
            stderr: Some(its_errors.into()),
        };
        let Programs { path, arguments } = &self.programs;
        let (arguments, jail, rights) = match what {
            What::Program(id) => {
                (&arguments.program, Jail::for_gpu_program(id.0).memory_limit(MOST_MEMORY), FOR_VMM)
            }
            What::Copier => {
                let jail = Jail::for_gpu_copier().memory_limit(MOST_COPIERS_MEMORY);
                (&arguments.copier, jail, FOR_VMM_OF_COPIER)
            }
        };
        let arguments: Vec<&OsStr> = arguments.iter().map(OsString::as_os_str).collect();
        let jailed = jail.spawn(path, &arguments, handles)?;
        let mut there = GivenTo::new(self.vmm.as_handle());
        let ends = Ends {
            process: there.give(jailed.as_handle(), Some(rights))?,
            to: there.give(to.as_handle(), None)?,
            from: there.give(from.as_handle(), None)?,
            errors: there.give(errors.as_handle(), None)?,
        };
        there.stay();
        running.insert(what, jailed);
        Ok(FromStarter::Started(ends))
    }
}

#[cfg(test)]
mod tests;
