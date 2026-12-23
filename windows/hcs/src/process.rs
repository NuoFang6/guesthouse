//! A program of ours, started in a job from its first instruction on and with only the handles that are
//! meant for it. The standard library's way hands down every handle of this process that may be inherited,
//! whoever made it, so programs that start at the same time get each other's.

use crate::text::wide;
use std::ffi::{OsStr, OsString, c_void};
use std::fs::OpenOptions;
use std::io;
use std::marker::PhantomData;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::time::Duration;
use windows_sys::Win32::Foundation::{
    HANDLE_FLAG_INHERIT, SetHandleInformation, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CreateProcessW, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT,
    GetExitCodeProcess, InitializeProcThreadAttributeList, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
    PROC_THREAD_ATTRIBUTE_JOB_LIST, PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOEXW,
    TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
};

#[cfg(test)]
mod tests;

/// A process's exit code when it's ended from here.
const ENDED: u32 = 1;

/// What a new process gets of this one: the handles listed, and a job to be in. Windows reads the lists as
/// the process starts, so this is kept until then.
pub struct Given<'a> {
    list: Vec<u64>,
    _handles: Vec<RawHandle>,
    _job: Vec<RawHandle>,
    _open: PhantomData<BorrowedHandle<'a>>,
}

impl<'a> Given<'a> {
    /// `handles` are made ones that can be inherited, which a program that the standard library starts
    /// before they are closed gets too. There has to be one at least.
    pub fn new(handles: &[BorrowedHandle<'a>], job: Option<BorrowedHandle<'a>>) -> io::Result<Self> {
        let mut raw: Vec<RawHandle> = handles.iter().map(AsRawHandle::as_raw_handle).collect();
        raw.sort_unstable();
        raw.dedup();
        for &handle in &raw {
            // SAFETY: the handle is open, as it's borrowed.
            check(unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) })?;
        }
        let job: Vec<RawHandle> = job.iter().map(AsRawHandle::as_raw_handle).collect();
        let count = 1 + job.len() as u32;
        let mut size = 0;
        // SAFETY: with no list this only gives the size, and fails as it should.
        unsafe { InitializeProcThreadAttributeList(null_mut(), count, 0, &mut size) };
        let mut list = vec![0u64; size.div_ceil(size_of::<u64>())];
        // SAFETY: the buffer is as large as Windows said, and aligned.
        check(unsafe { InitializeProcThreadAttributeList(list.as_mut_ptr().cast(), count, 0, &mut size) })?;
        let mut given = Self { list, _handles: raw, _job: job, _open: PhantomData };
        for (what, handles) in [
            (PROC_THREAD_ATTRIBUTE_HANDLE_LIST, &given._handles),
            (PROC_THREAD_ATTRIBUTE_JOB_LIST, &given._job),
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
                    size_of_val(handles.as_slice()),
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
        #[allow(clippy::disallowed_methods)] // a device, not a file on a disk
        let nothing = OpenOptions::new().read(true).write(true).open("NUL")?;
        let mut given = Given::new(&[nothing.as_handle(), errors.as_handle()], Some(job))?;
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
        // SAFETY: both texts end in a zero and outlive the call, the line may be written to, as the call
        // needs, and the startup information and the lists it leads to are whole.
        check(unsafe {
            CreateProcessW(
                application.as_ptr(),
                line.as_mut_ptr(),
                null(),
                null(),
                1,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW,
                null(),
                null(),
                &raw const startup.StartupInfo,
                &mut started,
            )
        })?;
        // SAFETY: CreateProcessW gave us both handles, to own.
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
