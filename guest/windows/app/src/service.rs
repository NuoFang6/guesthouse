//! The Windows service that runs the agent as SYSTEM: agent-service.cs in Rust. It runs Guesthouse's
//! own program beside it, `guesthouse-guest.exe agent`, and its own copy of the program as the agent
//! where that isn't there or keeps failing. guest-tools.ps1 installs it as a copy of this program
//! named for its bytes, `guesthouse-agent-<hash>.exe "DATA"`, so a new program goes through the same
//! hand-over a new C# service did (handover.ps1).
//!
//! The agent runs only while the VM's virtio-serial controller is there ([`crate::controller`]). On a
//! PC, as when the same Windows starts from its drive without the VM, there's no such device: the
//! service then runs no agent and keeps no pipes, so nothing listens, and it only looks for the device
//! again every few seconds. A controller whose driver isn't in yet still counts, and the agent then
//! serves the network, which is how the app sends that driver.
//!
//! The agent ends itself, between requests, when its file has changed, and is started again at once.
//! One that ends any other way is started again after a wait that grows while it keeps ending. The
//! agent is in a job of its own, which ends it when the service goes, so no agent is left holding the
//! port; what the agent starts leaves the job and runs on.
//!
//! It also keeps, while the controller is there, the pipes the agent reaches the users' sessions by
//! ([`crate::broker`]), and tells the broker when a session comes to Windows' console.

use crate::broker::windows::Broker;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};
use windows_sys::Win32::Foundation::{CloseHandle, ERROR_CALL_NOT_IMPLEMENTED, HANDLE, NO_ERROR};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows_sys::Win32::System::RemoteDesktop::WTSSESSION_NOTIFICATION;
use windows_sys::Win32::System::Services::{
    RegisterServiceCtrlHandlerExW, SERVICE_ACCEPT_SESSIONCHANGE, SERVICE_ACCEPT_SHUTDOWN,
    SERVICE_ACCEPT_STOP, SERVICE_CONTROL_INTERROGATE, SERVICE_CONTROL_SESSIONCHANGE,
    SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP, SERVICE_RUNNING, SERVICE_START_PENDING, SERVICE_STATUS,
    SERVICE_STATUS_CURRENT_STATE, SERVICE_STATUS_HANDLE, SERVICE_STOP_PENDING, SERVICE_STOPPED,
    SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS, SetServiceStatus, StartServiceCtrlDispatcherW,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, INFINITE, OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{WTS_CONSOLE_CONNECT, WTS_CONSOLE_DISCONNECT};

/// The service's name, as guest-tools.ps1 installs it.
pub const NAME: &str = "GuesthouseAgent";
/// How often the service looks for the controller, and at a stopped agent.
const LOOK: Duration = Duration::from_secs(3);
/// An agent that ran this long before it ended has its wait start again from the shortest.
const STEADY: Duration = Duration::from_secs(60);
const MOST_WAIT: Duration = Duration::from_secs(60);
const STOP_WAIT: Duration = Duration::from_secs(5);
/// A program that ends this many times running, without a steady run between, gives way to the
/// service's own copy, which runs already as the service: a guest whose program file is damaged, or
/// taken away by a virus scanner, keeps an agent the host can mend it with.
const PROGRAM_TRIES: u32 = 3;

/// What wakes the service's loop before its next look.
enum Wake {
    Stop,
    Ended,
}

/// What the service's handler, which Windows calls on a thread of its own, reaches.
struct Shared {
    wake: Mutex<Sender<Wake>>,
    broker: Broker,
    status: OnceLock<usize>,
}

static SHARED: OnceLock<Shared> = OnceLock::new();
static FOLDERS: OnceLock<(PathBuf, PathBuf)> = OnceLock::new();
static WAKES: Mutex<Option<Receiver<Wake>>> = Mutex::new(None);

/// Runs as the service: the command line names the folder its log goes in, and the agent is beside
/// this program. Off the service manager it says so and ends.
pub fn run(args: &[String]) -> i32 {
    let Some(program) = std::env::current_exe().ok().and_then(|exe| exe.parent().map(Path::to_path_buf))
    else {
        return 1;
    };
    let data = args.first().map_or_else(|| program.clone(), PathBuf::from);
    let _ = FOLDERS.set((program, data));
    let mut name: Vec<u16> = NAME.encode_utf16().chain(Some(0)).collect();
    let table = [
        SERVICE_TABLE_ENTRYW { lpServiceName: name.as_mut_ptr(), lpServiceProc: Some(service_main) },
        SERVICE_TABLE_ENTRYW { lpServiceName: std::ptr::null_mut(), lpServiceProc: None },
    ];
    // SAFETY: the table ends with an empty entry, and its name outlives the call, which returns once
    // the service has stopped.
    if unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) } == 0 {
        eprintln!("this runs as the {NAME} service: {}", std::io::Error::last_os_error());
        return 1;
    }
    0
}

/// Windows' call once the service starts, on a thread of its own, which is the service's loop.
unsafe extern "system" fn service_main(_count: u32, _args: *mut windows_sys::core::PWSTR) {
    let Some((program, data)) = FOLDERS.get() else { return };
    let log_file = data.join("agent-service.log");
    let log: Arc<dyn Fn(&str) + Send + Sync> = {
        let file = log_file.clone();
        Arc::new(move |line: &str| {
            crate::broker::append_log(&file, &format!("{} {line}", crate::stamp::now()))
        })
    };
    let (wake, wakes) = channel();
    let shared = SHARED.get_or_init(|| Shared {
        wake: Mutex::new(wake),
        broker: Broker::new(program.clone(), data.clone(), log.clone()),
        status: OnceLock::new(),
    });
    *WAKES.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(wakes);
    let name: Vec<u16> = NAME.encode_utf16().chain(Some(0)).collect();
    // SAFETY: the name ends with a nul; the handler takes no context.
    let status = unsafe { RegisterServiceCtrlHandlerExW(name.as_ptr(), Some(handler), std::ptr::null()) };
    if status.is_null() {
        return;
    }
    let _ = shared.status.set(status as usize);
    report(SERVICE_START_PENDING, 0);
    let Some(wakes) = WAKES.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() else { return };
    report(SERVICE_RUNNING, SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN | SERVICE_ACCEPT_SESSIONCHANGE);
    let mut service = Service::new(program, log, shared);
    service.run(&wakes);
    shared.broker.stop();
    report(SERVICE_STOPPED, 0);
}

/// Windows' word to the service: stop, shutdown, and a session that came to or left the console,
/// which has the console's work done there, once until it leaves (the broker).
unsafe extern "system" fn handler(
    control: u32,
    event: u32,
    data: *mut std::ffi::c_void,
    _context: *mut std::ffi::c_void,
) -> u32 {
    let Some(shared) = SHARED.get() else { return ERROR_CALL_NOT_IMPLEMENTED };
    match control {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            report(SERVICE_STOP_PENDING, 0);
            let _ = shared.wake.lock().unwrap_or_else(std::sync::PoisonError::into_inner).send(Wake::Stop);
            NO_ERROR
        }
        SERVICE_CONTROL_SESSIONCHANGE => {
            if !data.is_null() {
                // SAFETY: for a session change Windows passes a WTSSESSION_NOTIFICATION.
                let session = unsafe { (*data.cast::<WTSSESSION_NOTIFICATION>()).dwSessionId };
                if event == WTS_CONSOLE_CONNECT {
                    shared.broker.console_connected(session);
                } else if event == WTS_CONSOLE_DISCONNECT {
                    shared.broker.console_disconnected(session);
                }
            }
            NO_ERROR
        }
        SERVICE_CONTROL_INTERROGATE => NO_ERROR,
        _ => ERROR_CALL_NOT_IMPLEMENTED,
    }
}

/// Tells Windows where the service is.
fn report(state: SERVICE_STATUS_CURRENT_STATE, accepts: u32) {
    let Some(status) = SHARED.get().and_then(|shared| shared.status.get()) else { return };
    let pending = state == SERVICE_START_PENDING || state == SERVICE_STOP_PENDING;
    let report = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: accepts,
        dwWin32ExitCode: NO_ERROR,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: u32::from(pending),
        dwWaitHint: if pending { (STOP_WAIT.as_millis() * 3) as u32 } else { 0 },
    };
    // SAFETY: the handle is the one Windows gave for this service.
    unsafe { SetServiceStatus(*status as SERVICE_STATUS_HANDLE, &report) };
}

/// The agent the service runs, and what it knows of the ones before.
struct Service<'a> {
    /// This program, which is the service, as the agent when the other one doesn't run.
    own_program: Option<PathBuf>,
    agent_program: PathBuf,
    folder: PathBuf,
    log: Arc<dyn Fn(&str) + Send + Sync>,
    shared: &'a Shared,
    job: Job,
    child: Option<Child>,
    child_is_program: bool,
    program_failures: u32,
    /// The program's file when it gave way, so a new one the host sends is tried again.
    failed_program: Option<Option<SystemTime>>,
}

impl<'a> Service<'a> {
    fn new(program: &Path, log: Arc<dyn Fn(&str) + Send + Sync>, shared: &'a Shared) -> Self {
        Service {
            own_program: std::env::current_exe().ok(),
            agent_program: program.join(crate::PROGRAM),
            folder: program.to_path_buf(),
            log,
            shared,
            job: Job::new(),
            child: None,
            child_is_program: false,
            program_failures: 0,
            failed_program: None,
        }
    }

    fn run(&mut self, wakes: &Receiver<Wake>) {
        let mut failures = 0u32;
        let mut not_before = Instant::now();
        let mut started = Instant::now();
        let mut known = None;
        (self.log)("service started");
        loop {
            let ended = self.child.as_mut().and_then(|child| child.try_wait().ok().flatten());
            if let Some(status) = ended {
                // An exit code Windows gives as unsigned, as a crash's is, reads as the C# read it.
                let code = status.code().unwrap_or(-1);
                let ran = started.elapsed();
                self.child = None;
                if self.child_is_program {
                    self.program_failures =
                        if code == 0 || ran > STEADY { 0 } else { self.program_failures + 1 };
                }
                if code == 0 {
                    failures = 0;
                    not_before = Instant::now();
                    (self.log)("the agent ended for its new file");
                } else {
                    failures = if ran > STEADY { 1 } else { failures + 1 };
                    let wait = MOST_WAIT.min(Duration::from_millis(1000 << failures.min(6)));
                    not_before = Instant::now() + wait;
                    (self.log)(&format!("the agent ended with {code}; again in {} s", wait.as_secs()));
                }
            }
            let here = crate::controller::here();
            if here.is_some() && here != known {
                (self.log)(if here == Some(true) {
                    "the serial controller is here"
                } else {
                    "no serial controller: no agent"
                });
                known = here;
            }
            match here {
                Some(true) => self.shared.broker.start(),
                Some(false) => self.shared.broker.stop(),
                None => {}
            }
            if here == Some(false) && self.child.is_some() {
                self.stop_agent();
            } else if here == Some(true) && self.child.is_none() && Instant::now() >= not_before {
                started = Instant::now();
                self.start_agent();
                // A program that can't start at all is tried again at once, until it gives way to
                // the service's own.
                if self.child.is_none() && self.child_is_program {
                    self.program_failures += 1;
                } else if self.child.is_none() {
                    failures += 1;
                    not_before = Instant::now() + MOST_WAIT;
                }
            }
            match wakes.recv_timeout(LOOK) {
                Ok(Wake::Stop) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(Wake::Ended) | Err(RecvTimeoutError::Timeout) => {}
            }
        }
        self.stop_agent();
        (self.log)("service stopped");
    }

    fn start_agent(&mut self) {
        // Either ends itself when the program's file changes, or comes back, so a new one is tried.
        let written = std::fs::metadata(&self.agent_program).ok().map(|file| file.modified().ok());
        if self.program_failures >= PROGRAM_TRIES && self.failed_program.is_none() {
            self.failed_program = Some(written.flatten());
        }
        if self.program_failures >= PROGRAM_TRIES && self.failed_program != Some(written.flatten()) {
            self.program_failures = 0;
            self.failed_program = None;
        }
        self.child_is_program = written.is_some() && self.program_failures < PROGRAM_TRIES;
        let program = match &self.own_program {
            Some(own) if !self.child_is_program => own,
            _ => &self.agent_program,
        };
        let mut command = Command::new(program);
        command.args(["agent", "--restart-on-change"]);
        command.current_dir(&self.folder).creation_flags(CREATE_NO_WINDOW);
        match command.spawn() {
            Ok(child) => {
                self.job.assign(&child);
                watch(&child, &self.shared.wake);
                (self.log)(&format!(
                    "{} started, process {}",
                    if self.child_is_program { "agent program" } else { "agent, the service's own copy," },
                    child.id()
                ));
                self.child = Some(child);
            }
            Err(why) => (self.log)(&format!("the agent could not start: {why}")),
        }
    }

    fn stop_agent(&mut self) {
        let Some(mut child) = self.child.take() else { return };
        if matches!(child.try_wait(), Ok(None)) {
            if let Err(why) = child.kill() {
                (self.log)(&format!("the agent could not be stopped: {why}"));
                return;
            }
            let until = Instant::now() + STOP_WAIT;
            while matches!(child.try_wait(), Ok(None)) && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        (self.log)("agent stopped");
    }
}

/// Wakes the service's loop the moment the agent ends, by a handle of its own to the process.
fn watch(child: &Child, wake: &Mutex<Sender<Wake>>) {
    // SAFETY: a plain open of a process by its id, for waiting on it only.
    let process = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, child.id()) };
    if process.is_null() {
        return;
    }
    let process = process as usize;
    let wake = wake.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    std::thread::spawn(move || {
        // SAFETY: the handle is this thread's own, closed here once the wait is over.
        unsafe {
            WaitForSingleObject(process as HANDLE, INFINITE);
            CloseHandle(process as HANDLE);
        }
        let _ = wake.send(Wake::Ended);
    });
}

/// A job that ends its process when the service's handle to it closes, as when the service ends,
/// and that what the process starts leaves.
struct Job(HANDLE);

impl Job {
    fn new() -> Self {
        // SAFETY: an unnamed job with the default security; its limits are set before anything is in it.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if !job.is_null() {
                let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                limits.BasicLimitInformation.LimitFlags =
                    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK;
                SetInformationJobObject(
                    job,
                    JobObjectExtendedLimitInformation,
                    (&raw const limits).cast(),
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                );
            }
            Job(job)
        }
    }

    fn assign(&self, child: &Child) {
        if !self.0.is_null() {
            // SAFETY: both handles are open: the job's for the service's life, the child's while it is held.
            unsafe { AssignProcessToJobObject(self.0, child.as_raw_handle() as HANDLE) };
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the job's handle, closed once; that ends what is still in it.
            unsafe { CloseHandle(self.0) };
        }
    }
}
