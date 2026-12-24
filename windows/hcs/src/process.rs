//! A program of ours, started in a job from its first instruction on and with only the handles that are
//! meant for it. The standard library's way hands down every handle of this process that may be inherited,
//! whoever made it, so programs that start at the same time get each other's.

use crate::text::wide;
use guesthouse_jail::windows::HandedDown;
pub use guesthouse_jail::windows::start_apart;
use std::ffi::{OsStr, OsString, c_void};
use std::fs::OpenOptions;
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::time::Duration;
use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, CreateProcessAsUserW, CreateProcessW,
    DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess,
    InitializeProcThreadAttributeList, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_JOB_LIST,
    PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute,
    WaitForSingleObject,
};

#[cfg(test)]
mod tests;

/// A process's exit code when it's ended from here.
const ENDED: u32 = 1;
/// Where the programs of the user who is signed in are, in each session.
const DESKTOP: &str = r"winsta0\default";

/// What a new process gets of this one: the handles listed, and a job to be in. Windows reads the lists as
/// the process starts, so this is kept until then, and no longer, as no other program starts meanwhile.
pub struct Given<'a> {
    list: Vec<u64>,
    handles: HandedDown<'a>,
    job: Vec<RawHandle>,
}

impl<'a> Given<'a> {
    /// `handles` can be inherited while this is there. A program that the standard library starts then gets them
    /// too, unless it does with [`start_apart`]. There has to be one at least.
    pub fn new(handles: &[BorrowedHandle<'a>], job: Option<BorrowedHandle<'a>>) -> io::Result<Self> {
        let handles = HandedDown::new(handles.iter().copied())?;
        let job: Vec<RawHandle> = job.iter().map(AsRawHandle::as_raw_handle).collect();
        let count = 1 + job.len() as u32;
        let mut size = 0;
        // SAFETY: with no list this only gives the size, and fails as it should.
        unsafe { InitializeProcThreadAttributeList(null_mut(), count, 0, &mut size) };
        let mut list = vec![0u64; size.div_ceil(size_of::<u64>())];
        // SAFETY: the buffer is as large as Windows said, and aligned.
        check(unsafe { InitializeProcThreadAttributeList(list.as_mut_ptr().cast(), count, 0, &mut size) })?;
        let mut given = Self { list, handles, job };
        for (what, handles) in [
            (PROC_THREAD_ATTRIBUTE_HANDLE_LIST, given.handles.list()),
            (PROC_THREAD_ATTRIBUTE_JOB_LIST, &given.job[..]),
        ] {
            if handles.is_empty() {
                continue;
            }
            // SAFETY: the list was made for this many, and the handles stay where they are while it's there.
            check(unsafe {
                UpdateProcThreadAttribute(
                    given.list.as_mut_ptr().cast(),
                    0,
                    what as usize,
                    handles.as_ptr().cast(),
                    size_of_val(handles),
                    null_mut(),
                    null(),
                )
            })?;
        }
        Ok(given)
    }

    /// As `STARTUPINFOEXW` takes it.
    pub fn as_ptr(&mut self) -> *mut c_void {
        self.list.as_mut_ptr().cast()
    }
}

impl Drop for Given<'_> {
    fn drop(&mut self) {
        // SAFETY: `new` made the list, or gave none.
        unsafe { DeleteProcThreadAttributeList(self.as_ptr()) };
    }
}

/// A program that was started. It goes on when this is dropped, until its job ends it.
#[derive(Debug)]
pub struct Process {
    process: OwnedHandle,
    id: u32,
}

impl Process {
    /// Starts `program` in `job`, with no window. It reads nothing, and only what it writes as its errors is
    /// kept, by `errors`.
    pub(crate) fn start(
        program: &Path,
        arguments: &[impl AsRef<OsStr>],
        job: BorrowedHandle,
        errors: OwnedHandle,
    ) -> io::Result<Self> {
        Self::start_with(None, program, arguments, (&[], Some(job)), errors)
    }

    /// The same as `user`, a primary token, in that one's session and with their variables, or as this process's own
    /// user. It gets the handles in `given` too, each with the same number. It gets no job, as
    /// Microsoft's documents have all of a job's processes in one session, so it has to end by itself when there is no
    /// more to do.
    pub fn start_as(
        user: Option<&OwnedHandle>,
        program: &Path,
        arguments: &[impl AsRef<OsStr>],
        given: &[OwnedHandle],
        errors: OwnedHandle,
    ) -> io::Result<Self> {
        Self::start_with(user, program, arguments, (given, None), errors)
    }

    fn start_with(
        user: Option<&OwnedHandle>,
        program: &Path,
        arguments: &[impl AsRef<OsStr>],
        (handles, job): (&[OwnedHandle], Option<BorrowedHandle>),
        errors: OwnedHandle,
    ) -> io::Result<Self> {
        #[allow(clippy::disallowed_methods)] // a device, not a file on a disk
        let nothing = OpenOptions::new().read(true).write(true).open("NUL")?;
        let standard = [nothing.as_handle(), errors.as_handle()];
        let handles: Vec<_> = standard.into_iter().chain(handles.iter().map(AsHandle::as_handle)).collect();
        let mut given = Given::new(&handles, job)?;
        // SAFETY: an all-zero STARTUPINFOEXW is valid, and what is used of it is set below.
        let mut startup: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        startup.StartupInfo.hStdInput = nothing.as_raw_handle();
        startup.StartupInfo.hStdOutput = nothing.as_raw_handle();
        startup.StartupInfo.hStdError = errors.as_raw_handle();
        startup.lpAttributeList = given.as_ptr();
        let application = wide(program);
        let mut line = wide(command_line(program.as_os_str(), arguments));
        // SAFETY: an all-zero PROCESS_INFORMATION is valid for the call to fill.
        let mut started: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
        let variables = user.map(Variables::of).transpose()?;
        let mut desktop = wide(DESKTOP);
        if user.is_some() {
            startup.StartupInfo.lpDesktop = desktop.as_mut_ptr();
        }
        let flags = EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW;
        // SAFETY: the texts end in a zero and outlive the call, the line may be written to, as the call needs, the
        // startup information and the lists it leads to are whole, and the token and its user's variables are held.
        check(unsafe {
            match (user, &variables) {
                (Some(user), Some(variables)) => CreateProcessAsUserW(
                    user.as_raw_handle(),
                    application.as_ptr(),
                    line.as_mut_ptr(),
                    null(),
                    null(),
                    1,
                    flags | CREATE_UNICODE_ENVIRONMENT,
                    variables.0,
                    null(),
                    &raw const startup.StartupInfo,
                    &mut started,
                ),
                _ => CreateProcessW(
                    application.as_ptr(),
                    line.as_mut_ptr(),
                    null(),
                    null(),
                    1,
                    flags,
                    null(),
                    null(),
                    &raw const startup.StartupInfo,
                    &mut started,
                ),
            }
        })?;
        drop(given);
        // SAFETY: Windows gave us both handles, to own.
        let (process, _thread) = unsafe {
            (OwnedHandle::from_raw_handle(started.hProcess), OwnedHandle::from_raw_handle(started.hThread))
        };
        Ok(Self { process, id: started.dwProcessId })
    }

    pub fn id(&self) -> u32 {
        self.id
    }

    /// Its exit code, once it has ended.
    pub fn try_wait(&self) -> io::Result<Option<u32>> {
        self.ended_within(Duration::ZERO)
    }

    /// Its exit code, if it ends in time.
    pub fn ended_within(&self, patience: Duration) -> io::Result<Option<u32>> {
        // One less than what means forever.
        let patience = patience.as_millis().min(u128::from(u32::MAX - 1)) as u32;
        // SAFETY: the process is open.
        match unsafe { WaitForSingleObject(self.process.as_raw_handle(), patience) } {
            WAIT_OBJECT_0 => {}
            WAIT_TIMEOUT => return Ok(None),
            _ => return Err(io::Error::last_os_error()),
        }
        let mut code = 0;
        // SAFETY: as above, with a place for the code.
        check(unsafe { GetExitCodeProcess(self.process.as_raw_handle(), &mut code) })?;
        Ok(Some(code))
    }

    /// Ends it with no word to it. One that has ended already can't be.
    pub fn kill(&self) -> io::Result<()> {
        // SAFETY: the process is open, with every right to it.
        check(unsafe { TerminateProcess(self.process.as_raw_handle(), ENDED) })
    }
}

/// The environment variables of a user, and none of this process's.
struct Variables(*mut c_void);

impl Variables {
    fn of(user: &OwnedHandle) -> io::Result<Self> {
        let mut variables = null_mut();
        // SAFETY: the token is open, and there is a place for the block, which is given back when this is dropped.
        check(unsafe { CreateEnvironmentBlock(&mut variables, user.as_raw_handle(), 0) })?;
        Ok(Self(variables))
    }
}

impl Drop for Variables {
    fn drop(&mut self) {
        // SAFETY: Windows made the block, and nothing uses it any more.
        unsafe { DestroyEnvironmentBlock(self.0) };
    }
}

/// A command line that Windows' C runtime, and Rust's, take apart into the same arguments again.
fn command_line(program: &OsStr, arguments: &[impl AsRef<OsStr>]) -> OsString {
    const QUOTE: u16 = b'"' as u16;
    const BACKSLASH: u16 = b'\\' as u16;
    const SPACE: u16 = b' ' as u16;
    const TAB: u16 = b'\t' as u16;
    let mut line = Vec::new();
    for argument in std::iter::once(program).chain(arguments.iter().map(AsRef::as_ref)) {
        if !line.is_empty() {
            line.push(SPACE);
        }
        let argument: Vec<u16> = argument.encode_wide().collect();
        if !argument.is_empty() && !argument.iter().any(|unit| [QUOTE, SPACE, TAB].contains(unit)) {
            line.extend(argument);
            continue;
        }
        line.push(QUOTE);
        // Backslashes stand for themselves, but for those in front of a quote.
        let mut backslashes = 0;
        for unit in argument {
            if unit == QUOTE {
                line.extend(std::iter::repeat_n(BACKSLASH, backslashes + 1));
            }
            backslashes = if unit == BACKSLASH { backslashes + 1 } else { 0 };
            line.push(unit);
        }
        line.extend(std::iter::repeat_n(BACKSLASH, backslashes));
        line.push(QUOTE);
    }
    OsString::from_wide(&line)
}

fn check(succeeded: i32) -> io::Result<()> {
    if succeeded != 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}
