// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The VMM's side of the process that starts those of the guest's programs, see `guesthouse_gpupv::starter`. This one
//! can start nothing once it has confined itself.

use std::ffi::OsString;
use std::io::{self, ErrorKind, PipeReader, PipeWriter};
use std::os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle, OwnedHandle};
#[cfg(test)]
use std::sync::OnceLock;
use std::sync::mpsc::{Receiver, RecvTimeoutError, SendError, Sender, SyncSender, channel, sync_channel};
use std::sync::{Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

use guesthouse_gpupv::handles::{given_to, moved_from, own, still_has};
use guesthouse_gpupv::starter::{
    Ends, FromStarter, Looked, MetStarter, VmmsStarter, ask_for, ask_for_copier, ask_to_look, launch,
};
use guesthouse_gpupv::{ProgramId, Which, pipe};
use guesthouse_jail::windows::applied;
use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, GetProcessId, TerminateProcess, WaitForSingleObject,
};

use super::brake::LOOK_EVERY;
use super::log::{Log, each_line};
use super::looks::MOST_TURNS;
use crate::os::get_random_bytes;

/// How long it may take to end by itself. It has nothing to do then but to let go of its programs.
const PATIENCE: Duration = Duration::from_secs(2);

/// How long the start of a program may take. A PC that has too much to do needs some seconds.
const ANSWERS_WITHIN: Duration = Duration::from_secs(20);
/// The same for the process that copies the screen. The guest can go on without it, and another start may go better.
/// It's shorter than the time after which the starter counts as gone.
const COPIER_WITHIN: Duration = Duration::from_secs(15);
const _: () =
    assert!(COPIER_WITHIN.as_millis() + PATIENCE.as_millis() < MOST_TURNS as u128 * LOOK_EVERY.as_millis());

enum Ask {
    /// What asks the starter for a process.
    Start(Vec<u8>, SyncSender<io::Result<Started>>),
    Look(SyncSender<Looked>),
}

pub struct Starter {
    /// To the thread that has the pipes. Whoever asks may stop waiting then.
    asks: Mutex<Option<Sender<Ask>>>,
    /// Held while a program starts, so that a look waits for one at most.
    starts: Mutex<()>,
    /// What the last look said.
    looked: Mutex<Looked>,
    process: OwnedHandle,
    /// Its last handle. The starter and all its programs end with this.
    _job: OwnedHandle,
    /// The machine's part in the names of its programs' containers, if it was made here.
    #[cfg(test)]
    pub machine: OnceLock<u128>,
}

impl Starter {
    /// Takes the one that whoever started this process has started for it, or has one started before this process
    /// confines itself.
    pub fn new(which: Which, handed: Option<VmmsStarter>) -> Result<Self, String> {
        let starter = match handed {
            Some(handed) => Self::over(handed),
            None if applied().contained() => {
                return Err("--gpu-card: in a container the VMM can start no other program. Whoever starts it \
                            there starts the one that starts the guest's programs too, and hands it over with \
                            --gpu-starter-handles"
                    .into());
            }
            None => Self::launched(which, &launcher()),
        };
        starter.map_err(|e| format!("start the graphics card's processes: {e}"))
    }

    /// `launcher` makes this program the launcher.
    pub fn launched(which: Which, launcher: &[OsString]) -> io::Result<Self> {
        // Made at random each time, as nothing is kept that is to be found again by it.
        let mut machine = [0; 16];
        get_random_bytes(&mut machine)?;
        let machine = u128::from_ne_bytes(machine);
        let program = std::env::current_exe()?;
        let starter = Self::over(launch(&program, launcher, machine, which)?)?;
        #[cfg(test)]
        let _ = starter.machine.set(machine);
        Ok(starter)
    }

    fn over(starter: VmmsStarter) -> io::Result<Self> {
        let MetStarter { asks, answers, errors, process, job } = starter.once_met()?;
        let log = Log::default();
        thread::Builder::new()
            .name("gpu-starter-log".into())
            .spawn(move || each_line(errors, |line| log.say_of_all(line)))?;
        let (asks_for, asked) = channel();
        thread::Builder::new().name("gpu-starter".into()).spawn(move || pass_on(&asked, asks, answers))?;
        Ok(Self {
            asks: Mutex::new(Some(asks_for)),
            starts: Mutex::default(),
            looked: Mutex::default(),
            process,
            _job: job,
            #[cfg(test)]
            machine: OnceLock::new(),
        })
    }

    /// Starts the program's process, which there must be no other of. While nobody counts the card's resets none starts,
    /// and the error is that it isn't found and says why.
    pub fn start(&self, id: ProgramId) -> io::Result<Started> {
        self.start_by(ask_for(id), ANSWERS_WITHIN)
    }

    /// The same for the process that copies the guest's screen.
    pub fn start_copier(&self) -> io::Result<Started> {
        self.start_by(ask_for_copier(), COPIER_WITHIN)
    }

    fn start_by(&self, question: Vec<u8>, limit: Duration) -> io::Result<Started> {
        let _one = lock(&self.starts);
        // With no room, so that a program that nobody waits for any more is noticed.
        let (to, answer) = sync_channel(0);
        self.ask(Ask::Start(question, to));
        answer.recv_timeout(limit).unwrap_or_else(|e| {
            Err(match e {
                RecvTimeoutError::Timeout => {
                    let why = "the process that starts programs doesn't answer";
                    io::Error::new(ErrorKind::TimedOut, why)
                }
                RecvTimeoutError::Disconnected => {
                    io::Error::other("the process that starts programs is gone")
                }
            })
        })
    }

    /// Asks what the starter has seen of the card. The answer comes in its own time, or never.
    pub fn look(&self) -> Option<Receiver<Looked>> {
        let (to, answer) = sync_channel(1);
        self.ask(Ask::Look(to)).then_some(answer)
    }

    /// Whether anybody hears it.
    fn ask(&self, ask: Ask) -> bool {
        lock(&self.asks).as_ref().is_some_and(|asks| asks.send(ask).is_ok())
    }

    /// Keeps what a look said, for [`Self::memory_of`].
    pub fn saw(&self, looked: Looked) {
        *lock(&self.looked) = looked;
    }

    /// How many bytes for the card the process of this number has. The inner `None` is that Windows doesn't say, and
    /// the outer one that nobody has looked yet.
    pub fn memory_of(&self, process: u32) -> Option<Option<u64>> {
        lock(&self.looked).memory.iter().find(|(number, _)| *number == process).map(|&(_, bytes)| bytes)
    }

    /// Ends it, and all programs at once. The guest may see nothing of their memory any more.
    pub fn end(&self) {
        // SAFETY: the handle is open. It fails if it has just ended by itself.
        unsafe { TerminateProcess(self.process.as_raw_handle().cast(), 0) };
    }

    /// What it ended with, if it has. All programs have ended with it then, or do so now.
    pub fn code(&self) -> Option<u32> {
        ends_within(&self.process, Duration::ZERO).then(|| code(&self.process).unwrap_or(0))
    }

    /// How often Windows had said its count of the card's resets by the last look.
    #[cfg(test)]
    pub fn times(&self) -> u64 {
        lock(&self.looked).times
    }

    #[cfg(test)]
    pub fn process(&self) -> &OwnedHandle {
        &self.process
    }
}

impl Drop for Starter {
    fn drop(&mut self) {
        // Its sign to end.
        *lock(&self.asks) = None;
        ends_within(&self.process, PATIENCE);
    }
}

/// Asks the starter one thing after the other, until it's gone or says what makes no sense: what came after that would
/// be the answer to something else. It ends once nobody can ask any more, as its pipes are closed here then.
fn pass_on(asked: &Receiver<Ask>, mut asks: PipeWriter, mut answers: PipeReader) {
    let mut say = |packet: &[u8]| {
        pipe::send(&mut asks, packet).and_then(|()| FromStarter::read(&mut answers)).ok().flatten()
    };
    for ask in asked {
        match ask {
            Ask::Start(question, to) => {
                let answer = match say(&question) {
                    Some(FromStarter::Started(ends)) => Ok(started(ends)),
                    Some(FromStarter::Refused(why)) => Err(io::Error::other(why)),
                    Some(FromStarter::Uncounted(why)) => Err(io::Error::new(ErrorKind::NotFound, why)),
                    _ => return,
                };
                if let Err(SendError(Ok(started))) = to.send(answer) {
                    // It came too late, and nobody else would end it. The next question may be for the same one, which
                    // can't start before this is gone.
                    started.process.kill();
                    started.process.ends_within(PATIENCE);
                }
            }
            Ask::Look(to) => {
                let Some(FromStarter::Looked(looked)) = say(&ask_to_look()) else { return };
                let _ = to.send(looked);
            }
        }
    }
}

fn started(Ends { process, to, from, errors }: Ends) -> Started {
    // SAFETY: the starter is our own program, and never sees what a guest sends. It made these handles for this
    // process to own, and says their numbers once.
    let own = |handle| unsafe { own(handle) };
    let process = Process(own(process));
    Started { process, to: own(to).into(), from: own(from).into(), errors: own(errors).into() }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// What makes this program the launcher. It has to call [`guesthouse_gpupv::run_as`] with its first argument.
#[cfg(not(test))]
fn launcher() -> Vec<OsString> {
    vec![guesthouse_gpupv::starter::GPU_LAUNCHER.into()]
}

#[cfg(test)]
fn launcher() -> Vec<OsString> {
    super::tests::next_launcher()
}

fn ends_within(process: &OwnedHandle, limit: Duration) -> bool {
    // SAFETY: the handle is open.
    let waited = unsafe { WaitForSingleObject(process.as_raw_handle().cast(), limit.as_millis() as u32) };
    waited == WAIT_OBJECT_0
}

fn code(process: &OwnedHandle) -> io::Result<u32> {
    let mut code = 0;
    // SAFETY: the handle is open, and `code` is a place for the answer.
    let ok = unsafe { GetExitCodeProcess(process.as_raw_handle().cast(), &raw mut code) };
    if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(code) }
}

/// A process that was just started, and our ends of its pipes.
pub struct Started {
    pub process: Process,
    pub to: PipeWriter,
    pub from: PipeReader,
    pub errors: PipeReader,
}

/// A guest program's process, or the one that copies the screen. The handle is good for no more than what is done with it here.
pub struct Process(OwnedHandle);

impl Process {
    /// Windows' number of it.
    pub fn number(&self) -> u32 {
        // SAFETY: the handle is open.
        unsafe { GetProcessId(self.0.as_raw_handle().cast()) }
    }

    pub fn ends_within(&self, limit: Duration) -> bool {
        ends_within(&self.0, limit)
    }

    /// What it ended with. It has to have ended.
    pub fn code(&self) -> io::Result<u32> {
        code(&self.0)
    }

    pub fn kill(&self) {
        // SAFETY: the handle is open. It fails if it has just ended by itself.
        unsafe { TerminateProcess(self.0.as_raw_handle().cast(), 1) };
    }

    /// Puts a handle to the same thing there, for the process to own, and says its number. `rights` are all that it's
    /// good for, or `None` for as much as ours.
    pub fn give(&self, ours: BorrowedHandle<'_>, rights: Option<u32>) -> io::Result<u64> {
        given_to(self.0.as_handle(), ours, rights)
    }

    /// Whether it still has the same thing by the number that [`Self::give`] said.
    pub fn still_has(&self, handle: u64, ours: BorrowedHandle<'_>) -> bool {
        still_has(self.0.as_handle(), handle, ours)
    }

    /// Takes what it has by this number. It has it no more.
    pub fn take(&self, handle: u64) -> io::Result<OwnedHandle> {
        moved_from(self.0.as_handle(), handle)
    }
}

/// For showing its memory to the guest, and for the picture's part.
impl AsHandle for Process {
    fn as_handle(&self) -> BorrowedHandle<'_> {
        self.0.as_handle()
    }
}
