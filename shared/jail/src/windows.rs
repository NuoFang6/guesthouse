//! The jail on a Windows host, for a program of ours that reads what a guest sends. Windows has no
//! Landlock or seccomp, and a process that runs can take only part of this from itself, see
//! [`from_inside`], so the parent starts it jailed, with the same three promises as on Linux:
//!
//! - Files and network, as Landlock holds them: the program runs in a less privileged AppContainer
//!   with no capability that opens anything of the system's or the user's. It may open only what's
//!   granted to that container by name, which is the program's own file, or to every restricted
//!   package, which is the system's DLLs; what's granted to all application packages, most of
//!   Program Files and the registry among them, it may not. It has no network at all, loopback
//!   included.
//! - System calls, as seccomp holds them: it can make no win32k calls, so the window manager's half
//!   of the kernel is out of reach, and it can't make code at run time, load DLLs from a share or a
//!   low-integrity file, take extension DLLs into itself, or use a handle that isn't valid.
//! - No new privileges: it can start no process, by policy and by its job, and it stops when the
//!   job's last handle closes, so it can't outlive the program that started it.
//!
//! No other jailed program can open it either, one in the same container included (`own_access.rs`).
//!
//! Its standard input, output and error are the handles the parent gives, and nothing else is
//! inherited, the parent's environment included. That's how the guest's bytes get in and the checked
//! text gets out.
//!
//! A program that runs a guest gets a little more, see [`machine`], and one that helps it a little less, see
//! [`helper`]. The one that plays its sound runs as whoever hears it, see [`sound`]. One that serves a user's own files
//! is in no container, see [`users_files`]. One that uses the graphics card for a guest can make win32k calls, see
//! [`gpu_program`].

use access::Line;
use std::ffi::{OsStr, OsString};
use std::io;
use std::mem::{ManuallyDrop, size_of, zeroed};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::slice;
use std::sync::Arc;
use std::thread;
use std::time::Duration;
use windows_sys::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, HANDLE, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation,
    WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::Isolation::{
    CreateAppContainerProfile, DeriveAppContainerSidFromAppContainerName,
};
use windows_sys::Win32::Security::{
    FreeSid, GetLengthSid, GetTokenInformation, PSID, SECURITY_CAPABILITIES, TOKEN_ACCESS_MASK,
    TOKEN_INFORMATION_CLASS,
};
use windows_sys::Win32::Storage::FileSystem::{FILE_GENERIC_EXECUTE, FILE_GENERIC_READ, FILE_GENERIC_WRITE};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
    JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOB_OBJECT_LIMIT_PROCESS_MEMORY, JOBOBJECT_BASIC_UI_RESTRICTIONS, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectBasicUIRestrictions, JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessAsUserW, CreateProcessW, DETACHED_PROCESS,
    DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess, GetExitCodeProcess,
    GetProcessId, GetProcessMitigationPolicy, INFINITE, InitializeProcThreadAttributeList,
    LPPROC_THREAD_ATTRIBUTE_LIST, OpenProcessToken, PROC_THREAD_ATTRIBUTE_ALL_APPLICATION_PACKAGES_POLICY,
    PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
    PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY, PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES,
    PROCESS_INFORMATION, ResumeThread, STARTF_USESTDHANDLES, STARTUPINFOEXW, TerminateProcess,
    UpdateProcThreadAttribute, WaitForSingleObject,
};

mod access;
mod applied;
mod desktop;
mod environment;
pub mod from_inside;
mod gpu_copier;
mod gpu_program;
mod handed_down;
mod helper;
mod machine;
mod named;
mod network;
mod own_access;
pub mod registry;
mod sound;
mod unjailed;
mod user32;
mod users_files;

pub use applied::{Applied, applied};
pub use handed_down::{HandedDown, start_apart};
pub use named::{name_handles, take_named};
use own_access::OwnAccess;
pub use sound::ToPlay;
pub use unjailed::start_unjailed;
pub use users_files::{User, make_files_with, token_for_files};

/// Process mitigations, by the bits Windows' SDK gives them in the first word of
/// `PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY`. Each policy has four bits, and 1 in them is "always on".
mod mitigation {
    /// Using a handle that isn't valid stops the process, rather than failing the call.
    pub const STRICT_HANDLE_CHECKS: u64 = 1 << 24;
    /// No calls into win32k, the window manager and graphics half of the kernel.
    pub const NO_WIN32K_CALLS: u64 = 1 << 28;
    /// No DLLs pushed in from outside: AppInit DLLs, window hooks, IMEs and the like.
    pub const NO_EXTENSION_POINTS: u64 = 1 << 32;
    /// No pages made executable after load, so no code can be written and run.
    pub const NO_DYNAMIC_CODE: u64 = 1 << 36;
    /// No DLLs but those that Microsoft signed. Not for all, as a program may come with some of its own.
    pub const ONLY_MICROSOFTS_IMAGES: u64 = 1 << 44;
    /// No fonts but the system's.
    pub const SYSTEM_FONTS_ONLY: u64 = 1 << 48;
    /// No DLLs from a network share.
    pub const NO_REMOTE_IMAGES: u64 = 1 << 52;
    /// No DLLs from a file labelled low integrity, as anything a sandboxed program wrote would be.
    pub const NO_LOW_LABEL_IMAGES: u64 = 1 << 56;

    pub const ALL: u64 = STRICT_HANDLE_CHECKS
        | NO_WIN32K_CALLS
        | NO_EXTENSION_POINTS
        | NO_DYNAMIC_CODE
        | SYSTEM_FONTS_ONLY
        | NO_REMOTE_IMAGES
        | NO_LOW_LABEL_IMAGES;
}

/// Every one of a job's desktop limits: no clipboard either way, no display settings, no exiting
/// Windows, no global atoms, no handles to other processes' windows, no desktop switching and no
/// system settings. As in Windows' SDK.
const JOB_OBJECT_UILIMIT_ALL: u32 = 0x1FF;
/// The child-process policy that lets a process start none, as in Windows' SDK.
const PROCESS_CREATION_CHILD_PROCESS_RESTRICTED: u32 = 1;
/// The policy that leaves a container out of what's granted to all application packages, which
/// makes it a less privileged one, as in Windows' SDK.
const PROCESS_CREATION_ALL_APPLICATION_PACKAGES_OPT_OUT: u32 = 1;
/// The most attributes a jailed start sets: its container, its handles, its mitigations, its
/// child-process policy and its all-packages policy.
const ATTRIBUTES: u32 = 5;
/// The most a jailed program may hold in memory, unless the caller says otherwise. What it does is
/// read lines, so this is generous.
const DEFAULT_MEMORY_LIMIT: usize = 64 << 20;

/// A jail for one kind of program, or for one machine's, named by its AppContainer.
#[derive(Debug, Clone)]
pub struct Jail {
    profile: String,
    memory_limit: usize,
    runs: Runs,
    /// The files that it is let at, each with what it may do there.
    files: Vec<LetAt>,
    variables: Vec<(OsString, OsString)>,
    /// Whom the program runs as, if that isn't this process's own user.
    user: Option<Arc<OwnedHandle>>,
}

/// One that a jail's program is let at.
#[derive(Debug, Clone)]
struct LetAt {
    path: PathBuf,
    access: u32,
    /// Whether no other jail's program is let at it from then on.
    alone: bool,
}

/// What the program in the jail is there for, and so how it is started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Runs {
    /// To read what a guest sends.
    Reader,
    /// To have the graphics card copy a guest's screen, see [`gpu_copier`].
    GpuCopier,
    /// To run a guest, see [`machine`].
    Machine,
    /// To be a guest's network, see [`network`].
    Network,
    /// The same where the guest may reach this PC, which no container may.
    NetworkWithThisPc,
    /// To do one thing for a machine, see [`helper`].
    Helper,
    /// To play a machine's sound, see [`sound`].
    Sound,
    /// To serve a user's own files, see [`users_files`].
    UsersFiles,
    /// To start those of the next kind, so many at a time.
    GpuStarter { most: u32 },
    /// To use the graphics card for one program of a guest, see [`gpu_program`].
    GpuProgram,
}

/// The standard handles a jailed program gets. Each is moved in and closed in the parent once the
/// program has its own copy.
#[derive(Debug, Default)]
pub struct Handles {
    pub stdin: Option<OwnedHandle>,
    pub stdout: Option<OwnedHandle>,
    pub stderr: Option<OwnedHandle>,
}

impl Handles {
    /// Without those that have nothing behind them, which Windows lets no program inherit.
    fn that_are_open(self) -> Self {
        let Self { stdin, stdout, stderr } = self;
        Self { stdin: open(stdin), stdout: open(stdout), stderr: open(stderr) }
    }
}

/// This program's own error output, for one that is to write there too. A program without a console, such as a service,
/// may have none. The standard library has an empty handle for it then, and gives an empty copy of that, not an error.
pub fn own_stderr() -> Option<OwnedHandle> {
    open(io::stderr().as_handle().try_clone_to_owned().ok())
}

fn open(handle: Option<OwnedHandle>) -> Option<OwnedHandle> {
    handle.filter(|handle| ![null_mut(), INVALID_HANDLE_VALUE].contains(&handle.as_raw_handle()))
}

/// A program running in a jail. Dropping it stops the program: that closes its job, or ends it where it isn't in one
/// from here.
#[derive(Debug)]
pub struct Jailed {
    process: OwnedHandle,
    job: Option<OwnedHandle>,
}

impl Drop for Jailed {
    fn drop(&mut self) {
        if self.job.is_none() {
            // One that has ended already refuses it.
            let _ = self.kill();
        }
    }
}

/// Takes away what any single container may do with the file `path`, for a program that has it to itself and runs
/// in none. The lines of those that it was let to before say so for as long as the file is there.
pub fn close_to_containers(path: &Path) -> io::Result<()> {
    access::set(path, Line::OfNone).map_err(|error| about(path, &error))
}

impl Jail {
    /// `profile` names the AppContainer, which Windows keeps for the user between runs. It should
    /// be the same for every start of the same program, and different for different programs.
    pub fn new(profile: &str) -> Self {
        Jail {
            profile: profile.to_owned(),
            memory_limit: DEFAULT_MEMORY_LIMIT,
            runs: Runs::Reader,
            files: Vec::new(),
            variables: Vec::new(),
            user: None,
        }
    }

    /// The most that the program may allocate for itself. Sections don't count, and no job of Windows' holds a
    /// program back there: whoever gets into it can take as much memory that way as the PC has to give.
    pub fn memory_limit(mut self, bytes: usize) -> Self {
        self.memory_limit = bytes;
        self
    }

    /// Lets the program read the file `path`, and do nothing else with it, whatever it was let do before. A
    /// link isn't followed, and a file that has another name by a hard link is refused. So is one on a network
    /// share, which the program couldn't open.
    pub fn reads(self, path: &Path) -> Self {
        self.may(path, FILE_GENERIC_READ, false)
    }

    /// Lets the program read and change the file `path`, but not delete it. As with [`Jail::reads`], this is
    /// all it may do there from then on.
    pub fn changes(self, path: &Path) -> Self {
        self.may(path, FILE_GENERIC_READ | FILE_GENERIC_WRITE, false)
    }

    /// The same for a file that is this program's alone: no other single container is let at it any more, such as
    /// that of the same machine under an ID that it had before.
    pub fn changes_alone(self, path: &Path) -> Self {
        self.may(path, FILE_GENERIC_READ | FILE_GENERIC_WRITE, true)
    }

    fn may(mut self, path: &Path, access: u32, alone: bool) -> Self {
        self.files.push(LetAt { path: path.to_owned(), access, alone });
        self
    }

    /// Lets the program at its files now, by the rights of the thread that asks, and leaves nothing of that to
    /// [`Jail::spawn`].
    ///
    /// This is for a service that starts a program for a user. It may change more files than the user may, so
    /// it has to do this as the user, by `ImpersonateNamedPipeClient` or its like. Then the user can't have it
    /// open a file to a guest that they couldn't open to it themselves.
    pub fn let_in(mut self) -> io::Result<Self> {
        self.let_at_files(&self.container()?)?;
        self.files.clear();
        Ok(self)
    }

    /// Takes away what this jail's program may do with the file `path`. The access list says so for as long as
    /// the file is there, so this is to be called for a disk that is taken out of its machine, and for each
    /// file that a machine shared with others once it is deleted. A program that has it open keeps it open.
    pub fn take_back(&self, path: &Path) -> io::Result<()> {
        access::set(path, Line::Of(self.container()?.bytes(), None)).map_err(|error| about(path, &error))
    }

    fn let_at_files(&self, container: &Container) -> io::Result<()> {
        let sid = container.bytes();
        self.files.iter().try_for_each(|&LetAt { ref path, access, alone }| {
            let line = if alone { Line::OnlyOf(sid, access) } else { Line::Of(sid, Some(access)) };
            access::set(path, line).map_err(|error| about(path, &error))
        })
    }

    /// The jail's container, which has a profile only if it isn't one for a single machine.
    fn container(&self) -> io::Result<Container> {
        match self.runs {
            Runs::Reader => Container::open(&self.profile),
            _ => self.container_by_name(),
        }
    }

    /// The same without a profile.
    fn container_by_name(&self) -> io::Result<Container> {
        match self.runs {
            Runs::GpuProgram | Runs::GpuCopier => gpu_program::below_own(&self.profile),
            _ => Container::derive(&self.profile),
        }
    }

    /// Puts the variable `name` in the program's environment, which has next to nothing of its starter's in it.
    /// Whoever gets into the program can read it.
    pub fn variable(mut self, name: &str, value: impl Into<OsString>) -> Self {
        self.variables.push((name.into(), value.into()));
        self
    }

    /// Starts `program` with `arguments` in the jail.
    pub fn spawn(&self, program: &Path, arguments: &[&OsStr], handles: Handles) -> io::Result<Jailed> {
        self.spawn_with(program, arguments, handles, Vec::new())
    }

    /// The same for a program that gets more handles than the standard ones. Each keeps its number, by which the
    /// arguments may name it.
    pub fn spawn_with(
        &self,
        program: &Path,
        arguments: &[&OsStr],
        handles: Handles,
        more: Vec<OwnedHandle>,
    ) -> io::Result<Jailed> {
        self.start(None, program, arguments, handles, more)
    }

    /// `user` is the token that the program runs with, for a jail that is a user's.
    fn start(
        &self,
        user: Option<OwnedHandle>,
        program: &Path,
        arguments: &[&OsStr],
        handles: Handles,
        more: Vec<OwnedHandle>,
    ) -> io::Result<Jailed> {
        let own_access = match self.runs {
            Runs::UsersFiles => OwnAccess::for_another(&own_access::own_user()?)?,
            Runs::GpuProgram | Runs::GpuCopier => OwnAccess::naming(&machine::text(self.container()?.sid)?)?,
            _ => self.own_access()?,
        };
        self.start_with(own_access, user, program, arguments, handles, more)
    }

    /// The same with `own_access` for whoever may open the program.
    fn start_with(
        &self,
        own_access: OwnAccess,
        user: Option<OwnedHandle>,
        program: &Path,
        arguments: &[&OsStr],
        handles: Handles,
        more: Vec<OwnedHandle>,
    ) -> io::Result<Jailed> {
        let container = self.container()?;
        self.let_at_files(&container)?;
        let mut desktop = None;
        // The program of a machine is one for all of them, installed where Windows lets every container run
        // it. A line for each in its access list would only make that longer.
        let token = match self.runs {
            Runs::Reader => {
                let run = FILE_GENERIC_READ | FILE_GENERIC_EXECUTE;
                access::set_for_program(program, Line::Of(container.bytes(), Some(run)))
                    .map_err(|error| about(program, &error))?;
                None
            }
            Runs::Machine => Some(machine::token(&container, &machine::CAPABILITIES, &[&own_access])?),
            Runs::Network => Some(machine::token(&container, &network::CAPABILITIES, &[&own_access])?),
            Runs::NetworkWithThisPc => Some(network::token_with_this_pc()?),
            Runs::Helper => Some(machine::token(&container, &[], &[&own_access])?),
            Runs::UsersFiles => {
                let nobody = || io::Error::new(io::ErrorKind::InvalidInput, "this jail is for a user");
                Some(user.ok_or_else(nobody)?)
            }
            Runs::Sound => Some(self.sounds_token(&container, &sound::CAPABILITIES, &own_access)?),
            Runs::GpuStarter { .. } => {
                gpu_program::let_run(program).map_err(|error| about(program, &error))?;
                let (token, made) = gpu_program::for_starter(&container, &own_access)?;
                desktop = Some(made);
                Some(token)
            }
            Runs::GpuProgram | Runs::GpuCopier => Some(gpu_program::for_program(&container)?),
        };
        let others = if let Runs::GpuStarter { most } = self.runs { most } else { 0 };
        // Windows has the processes of a job in the job's own session. One that is started into another session puts
        // itself in a job there (`from_inside::limit_itself`).
        let job = match self.runs {
            Runs::Sound => None,
            _ => Some(job(self.memory_limit, 1 + others, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE)?),
        };

        let (mut more, mut variables) = (more, self.variables.clone());
        if self.runs == Runs::GpuCopier {
            let token = gpu_copier::token_with_registry(&container)?;
            variables.push((registry::VARIABLE.into(), token.as_raw_handle().addr().to_string().into()));
            more.push(token);
        }
        let handles = handles.that_are_open();
        let standard = [&handles.stdin, &handles.stdout, &handles.stderr];
        let handed = HandedDown::new(standard.into_iter().flatten().chain(&more).map(AsHandle::as_handle))?;

        let mut capability = own_access.capability();
        let mut capabilities = SECURITY_CAPABILITIES {
            AppContainerSid: container.sid,
            Capabilities: &raw mut capability,
            CapabilityCount: 1,
            Reserved: 0,
        };
        let mitigations: u64 = match self.runs {
            // Windows passes this ban on to every program that one starts, whatever is asked for then.
            Runs::GpuStarter { .. } | Runs::GpuProgram | Runs::GpuCopier => {
                mitigation::ALL & !mitigation::NO_WIN32K_CALLS
            }
            // Windows' libraries for sound don't load without them.
            Runs::Sound => mitigation::ALL & !mitigation::NO_WIN32K_CALLS,
            // This one needs none but Windows' own.
            Runs::UsersFiles => mitigation::ALL | mitigation::ONLY_MICROSOFTS_IMAGES,
            _ => mitigation::ALL,
        };
        let child_policy: u32 = PROCESS_CREATION_CHILD_PROCESS_RESTRICTED;
        let packages_policy: u32 = PROCESS_CREATION_ALL_APPLICATION_PACKAGES_OPT_OUT;
        let attributes = AttributeList::new(ATTRIBUTES)?;
        // A token that's in the container already brings this with it.
        if token.is_none() {
            attributes.set(
                PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES,
                &raw mut capabilities,
                size_of::<SECURITY_CAPABILITIES>(),
            )?;
        }
        attributes.set(
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
            handed.list().as_ptr(),
            size_of_val(handed.list()),
        )?;
        attributes.set(PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY, &raw const mitigations, size_of::<u64>())?;
        if others == 0 {
            attributes.set(
                PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY,
                &raw const child_policy,
                size_of::<u32>(),
            )?;
        }
        attributes.set(
            PROC_THREAD_ATTRIBUTE_ALL_APPLICATION_PACKAGES_POLICY,
            &raw const packages_policy,
            size_of::<u32>(),
        )?;

        // SAFETY: an all-zero STARTUPINFOEXW is valid, and the fields used are set below.
        let mut startup: STARTUPINFOEXW = unsafe { zeroed() };
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        startup.StartupInfo.hStdInput = raw(&handles.stdin);
        startup.StartupInfo.hStdOutput = raw(&handles.stdout);
        startup.StartupInfo.hStdError = raw(&handles.stderr);
        startup.lpAttributeList = attributes.list;
        // Another user's is in another session, which this process has no desktop of. Where none is named, the program
        // gets its starter's.
        let mut users_desktop = wide(OsStr::new(sound::DESKTOP))?;
        startup.StartupInfo.lpDesktop = match &desktop {
            Some(desktop) => desktop.name(),
            None if self.user.is_some() => users_desktop.as_mut_ptr(),
            None => null_mut(),
        };

        let application = wide(program.as_os_str())?;
        let mut command_line = wide(&command_line(program.as_os_str(), arguments))?;
        let environment = environment::block(&variables, self.runs == Runs::Reader)?;
        // SAFETY: an all-zero PROCESS_INFORMATION is valid for the call to fill.
        let mut started: PROCESS_INFORMATION = unsafe { zeroed() };
        // Suspended, so it's in its job before it runs a single instruction of its own. No console:
        // its standard handles are all it talks through.
        let flags =
            EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT | DETACHED_PROCESS | CREATE_SUSPENDED;
        let access = own_access.attributes();
        // SAFETY: both strings and the environment end as they should and outlive the call, as does the access
        // list, the command line is writable as the call needs, the startup information and its attribute list
        // are filled above, and the token, where there is one, is open.
        check(unsafe {
            let (application, line) = (application.as_ptr(), command_line.as_mut_ptr());
            let startup = &raw const startup.StartupInfo;
            let environment = environment.as_ptr().cast();
            match &token {
                None => CreateProcessW(
                    application,
                    line,
                    &access,
                    &access,
                    1,
                    flags,
                    environment,
                    null(),
                    startup,
                    &mut started,
                ),
                Some(token) => CreateProcessAsUserW(
                    token.as_raw_handle(),
                    application,
                    line,
                    &access,
                    &access,
                    1,
                    flags,
                    environment,
                    null(),
                    startup,
                    &mut started,
                ),
            }
        })?;
        drop(handed);
        // SAFETY: CreateProcessW gave both handles to this process, to own.
        let (process, thread) = unsafe {
            (OwnedHandle::from_raw_handle(started.hProcess), OwnedHandle::from_raw_handle(started.hThread))
        };
        if let Some(job) = &job {
            // SAFETY: both handles are open.
            if unsafe { AssignProcessToJobObject(job.as_raw_handle(), process.as_raw_handle()) } == 0 {
                let error = io::Error::last_os_error();
                // SAFETY: the process is ours and never ran.
                unsafe { TerminateProcess(process.as_raw_handle(), 1) };
                return Err(error);
            }
        }
        // Should anything fail from here on, this ends it.
        let jailed = Jailed { process, job };
        own_access.set_for_what_it_makes(&jailed.process)?;
        if let Some(desktop) = &desktop {
            desktop.stays_with(&jailed.process)?;
        }
        // SAFETY: the thread is open, and suspended once, by CREATE_SUSPENDED.
        if unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX {
            return Err(io::Error::last_os_error());
        }
        drop((handles, more));
        Ok(jailed)
    }
}

/// For putting handles into it, and for a copy that can do less.
impl AsHandle for Jailed {
    fn as_handle(&self) -> BorrowedHandle<'_> {
        self.process.as_handle()
    }
}

impl Jailed {
    /// Its process and its job, for one who hands it on. It runs until the last handle to the job is closed. One that
    /// is in no job from here is ended, and there is nothing to hand on.
    pub fn into_parts(mut self) -> Option<(OwnedHandle, OwnedHandle)> {
        let job = self.job.take()?;
        let this = ManuallyDrop::new(self);
        // SAFETY: nothing uses or drops `this` after that, so the handle has one owner. No other field is left in it.
        let process = unsafe { std::ptr::read(&this.process) };
        Some((process, job))
    }

    /// Waits for the program to end, and gives its exit code.
    pub fn wait(&self) -> io::Result<u32> {
        self.wait_for(INFINITE)?.ok_or_else(|| io::Error::from(io::ErrorKind::TimedOut))
    }

    /// Its exit code, if it has ended.
    pub fn try_wait(&self) -> io::Result<Option<u32>> {
        self.wait_for(0)
    }

    /// Its process id, which nothing else has while this is held.
    pub fn id(&self) -> u32 {
        // SAFETY: the process handle is open.
        unsafe { GetProcessId(self.process.as_raw_handle()) }
    }

    fn wait_for(&self, milliseconds: u32) -> io::Result<Option<u32>> {
        // SAFETY: the process handle is open.
        match unsafe { WaitForSingleObject(self.process.as_raw_handle(), milliseconds) } {
            WAIT_OBJECT_0 => {}
            WAIT_TIMEOUT => return Ok(None),
            _ => return Err(io::Error::last_os_error()),
        }
        let mut code = 0;
        // SAFETY: as above, and `code` is a place for the exit code.
        check(unsafe { GetExitCodeProcess(self.process.as_raw_handle(), &mut code) })?;
        Ok(Some(code))
    }

    pub fn kill(&self) -> io::Result<()> {
        // SAFETY: the process handle is open.
        check(unsafe { TerminateProcess(self.process.as_raw_handle(), 1) })
    }
}

fn first_flag(policy: i32) -> bool {
    let mut flags: u32 = 0;
    // SAFETY: each of these policies is one 32-bit word of flags, and the buffer is that word.
    let read = unsafe {
        GetProcessMitigationPolicy(GetCurrentProcess(), policy, (&raw mut flags).cast(), size_of::<u32>())
    };
    read != 0 && flags & 1 != 0
}

fn own_token(access: TOKEN_ACCESS_MASK) -> io::Result<OwnedHandle> {
    // SAFETY: the pseudo-handle for this process needs no closing.
    token_of(unsafe { GetCurrentProcess() }, access)
}

fn token_of(process: HANDLE, access: TOKEN_ACCESS_MASK) -> io::Result<OwnedHandle> {
    let mut token: HANDLE = null_mut();
    // SAFETY: Windows checks the process's handle, and `token` is a place for one.
    check(unsafe { OpenProcessToken(process, access, &mut token) })?;
    // SAFETY: OpenProcessToken gave the handle to this process, to own.
    Ok(unsafe { OwnedHandle::from_raw_handle(token) })
}

/// What Windows says of the token. In words, so that each of its structures is aligned in them.
fn token_information(token: &OwnedHandle, class: TOKEN_INFORMATION_CLASS) -> io::Result<Vec<u64>> {
    let mut size = 0;
    // SAFETY: asking only for the size, with no buffer. It fails, as it should, saying how much.
    unsafe { GetTokenInformation(token.as_raw_handle(), class, null_mut(), 0, &mut size) };
    let mut buffer = vec![0u64; (size as usize).div_ceil(size_of::<u64>())];
    // SAFETY: the buffer is at least `size` bytes.
    check(unsafe {
        GetTokenInformation(token.as_raw_handle(), class, buffer.as_mut_ptr().cast(), size, &mut size)
    })?;
    Ok(buffer)
}

/// An AppContainer's SID, freed when dropped.
struct Container {
    sid: PSID,
}

/// Between tries to make a container's profile, in milliseconds.
const PROFILE_PAUSES: [u64; 4] = [10, 40, 160, 640];

impl Container {
    /// The container `profile`, made for this user the first time it's asked for. Of two programs that ask at
    /// once Windows fails one, with one error or another, even when it's there already.
    fn open(profile: &str) -> io::Result<Self> {
        for pause in PROFILE_PAUSES {
            if let Ok(container) = Self::open_once(profile) {
                return Ok(container);
            }
            thread::sleep(Duration::from_millis(pause));
        }
        Self::open_once(profile)
    }

    fn open_once(profile: &str) -> io::Result<Self> {
        let name = wide(OsStr::new(profile))?;
        let mut sid: PSID = null_mut();
        // SAFETY: the strings end in a zero and outlive the call, no capabilities are given, and
        // `sid` is a place for the container's SID.
        let made = unsafe {
            CreateAppContainerProfile(name.as_ptr(), name.as_ptr(), name.as_ptr(), null(), 0, &mut sid)
        };
        if made == hresult_from_win32(ERROR_ALREADY_EXISTS) {
            return Self::derive(profile);
        }
        check_hresult(made)?;
        Ok(Container { sid })
    }

    /// The container `name`, without a profile of it. Its SID is made from the name alone.
    fn derive(name: &str) -> io::Result<Self> {
        let name = wide(OsStr::new(name))?;
        let mut sid: PSID = null_mut();
        // SAFETY: the name ends in a zero and outlives the call, and `sid` is a place for the SID.
        check_hresult(unsafe { DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &mut sid) })?;
        Ok(Container { sid })
    }

    fn bytes(&self) -> &[u8] {
        // SAFETY: the SID is valid for as long as the container is there, and as long as Windows says.
        unsafe { slice::from_raw_parts(self.sid.cast(), GetLengthSid(self.sid) as usize) }
    }
}

impl Drop for Container {
    fn drop(&mut self) {
        // SAFETY: the SID came from CreateAppContainerProfile, its derivation or AllocateAndInitializeSid, all of
        // which say to free it with FreeSid.
        unsafe { FreeSid(self.sid) };
    }
}

/// A job that has room for so many processes. One that is alone in it is kept from what others have on its desktop: no
/// clipboard, no other windows, no display settings. Where there may be more, each has a job of its own in this one for
/// that, as Windows takes such limits only in the innermost. Which desktop it is on is settled in `desktop.rs`. With
/// `KILL_ON_JOB_CLOSE` as `more` it stops its processes when its last handle closes.
fn job(memory_limit: usize, processes: u32, more: JOB_OBJECT_LIMIT) -> io::Result<OwnedHandle> {
    // SAFETY: no security attributes and no name.
    let handle = unsafe { CreateJobObjectW(null(), null()) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: CreateJobObjectW gave the handle to this process, to own.
    let job = unsafe { OwnedHandle::from_raw_handle(handle) };
    // SAFETY: an all-zero limit block is valid, and the fields used are set below.
    let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
    limits.BasicLimitInformation.LimitFlags = more
        | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
        | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION
        | JOB_OBJECT_LIMIT_PROCESS_MEMORY;
    limits.BasicLimitInformation.ActiveProcessLimit = processes;
    limits.ProcessMemoryLimit = memory_limit;
    // SAFETY: the job is open, and the block is the type and size the class names.
    check(unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    })?;
    if processes > 1 {
        return Ok(job);
    }
    let desktop = JOBOBJECT_BASIC_UI_RESTRICTIONS { UIRestrictionsClass: JOB_OBJECT_UILIMIT_ALL };
    // SAFETY: as above.
    check(unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectBasicUIRestrictions,
            (&raw const desktop).cast(),
            size_of::<JOBOBJECT_BASIC_UI_RESTRICTIONS>() as u32,
        )
    })?;
    Ok(job)
}

/// A process's attribute list, deleted when dropped. What's set in it must outlive the start.
struct AttributeList {
    list: LPPROC_THREAD_ATTRIBUTE_LIST,
    _buffer: Vec<u64>,
}

impl AttributeList {
    fn new(count: u32) -> io::Result<Self> {
        let mut size = 0;
        // SAFETY: asking only for the size, with no list. It fails, as it should, saying how much.
        unsafe { InitializeProcThreadAttributeList(null_mut(), count, 0, &mut size) };
        let mut buffer = vec![0u64; size.div_ceil(size_of::<u64>())];
        let list = buffer.as_mut_ptr().cast();
        // SAFETY: the buffer is at least `size` bytes, and aligned for the list.
        check(unsafe { InitializeProcThreadAttributeList(list, count, 0, &mut size) })?;
        Ok(AttributeList { list, _buffer: buffer })
    }

    fn set<T>(&self, attribute: u32, value: *const T, size: usize) -> io::Result<()> {
        // SAFETY: the list is initialised, and the value is `size` bytes that the caller keeps
        // alive until the process has started.
        check(unsafe {
            UpdateProcThreadAttribute(
                self.list,
                0,
                attribute as usize,
                value.cast(),
                size,
                null_mut(),
                null(),
            )
        })
    }
}

impl Drop for AttributeList {
    fn drop(&mut self) {
        // SAFETY: the list was initialised, and its buffer is still alive.
        unsafe { DeleteProcThreadAttributeList(self.list) };
    }
}

fn raw(handle: &Option<OwnedHandle>) -> HANDLE {
    handle.as_ref().map_or(null_mut(), |handle| handle.as_raw_handle())
}

/// `text` with the zero at its end that Windows wants. What comes after another one would be lost without a
/// word: the end of a name, or a program's last arguments.
fn wide(text: &OsStr) -> io::Result<Vec<u16>> {
    let mut wide: Vec<u16> = text.encode_wide().collect();
    if wide.contains(&0) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("there is a zero in {text:?}")));
    }
    wide.push(0);
    Ok(wide)
}

/// A command line as Windows' C runtime splits it back into the same arguments.
fn command_line(program: &OsStr, arguments: &[&OsStr]) -> std::ffi::OsString {
    let mut line = std::ffi::OsString::new();
    for (index, argument) in std::iter::once(program).chain(arguments.iter().copied()).enumerate() {
        if index > 0 {
            line.push(" ");
        }
        line.push(quoted(&argument.to_string_lossy()));
    }
    line
}

fn quoted(argument: &str) -> String {
    if !argument.is_empty() && !argument.contains([' ', '\t', '"']) {
        return argument.to_owned();
    }
    let mut out = String::from("\"");
    let mut backslashes = 0;
    for character in argument.chars() {
        match character {
            '\\' => backslashes += 1,
            '"' => {
                out.push_str(&"\\".repeat(backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            _ => {
                out.push_str(&"\\".repeat(backslashes));
                out.push(character);
                backslashes = 0;
            }
        }
    }
    out.push_str(&"\\".repeat(backslashes * 2));
    out.push('"');
    out
}

/// Win32's own fold of an error code into an HRESULT.
fn hresult_from_win32(error: u32) -> i32 {
    ((error & 0xFFFF) | (7 << 16) | 0x8000_0000) as i32
}

/// `error`, with the file that it is about.
fn about(path: &Path, error: &io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("{}: {error}", path.display()))
}

fn check(succeeded: i32) -> io::Result<()> {
    if succeeded != 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

fn check_hresult(code: i32) -> io::Result<()> {
    if code >= 0 { Ok(()) } else { Err(io::Error::other(format!("error {:#010x}", code as u32))) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_survive_the_command_line() {
        let line =
            command_line(OsStr::new(r"C:\a b\x.exe"), &[OsStr::new("plain"), OsStr::new(r#"say "hi""#)]);
        assert_eq!(line, r#""C:\a b\x.exe" plain "say \"hi\"""#);
        assert_eq!(quoted(r"C:\path with space\"), r#""C:\path with space\\""#);
        assert_eq!(quoted(""), r#""""#);
    }

    #[test]
    fn a_zero_ends_no_name_and_no_command_line_early() {
        let program = std::env::current_exe().unwrap();
        let nowhere = std::fs::File::options().write(true).open("NUL").unwrap();
        let handles = Handles { stdout: Some(nowhere.into()), ..Handles::default() };
        let refused = [
            // Not by a start, which would make a profile of the name if this ever let it through.
            Container::derive("guesthouse.jail-test\0.other").map(drop),
            Jail::for_machine(1, 1 << 20).spawn(&program, &[OsStr::new("--list\0")], handles).map(drop),
        ];
        for result in refused {
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidInput);
        }
    }

    #[test]
    fn every_mitigation_has_its_own_bit() {
        let bits = [
            mitigation::STRICT_HANDLE_CHECKS,
            mitigation::NO_WIN32K_CALLS,
            mitigation::NO_EXTENSION_POINTS,
            mitigation::NO_DYNAMIC_CODE,
            mitigation::SYSTEM_FONTS_ONLY,
            mitigation::NO_REMOTE_IMAGES,
            mitigation::NO_LOW_LABEL_IMAGES,
        ];
        assert_eq!(bits.iter().fold(0, |all, bit| all | bit), mitigation::ALL);
        assert_eq!(bits.iter().map(|bit| bit.count_ones()).sum::<u32>(), bits.len() as u32);
    }
}
