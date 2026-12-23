//! A job: processes that end when this one does, however that ends, or at once when asked.

use crate::error::{Error, Result};
use crate::process::Process;
use std::ffi::OsStr;
use std::io;
use std::os::windows::io::{AsHandle, AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::null;
use windows_sys::Win32::System::JobObjects::{
    CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject,
};

/// What its processes' exit code is when they are ended.
const ENDED: u32 = 1;

pub struct Job(OwnedHandle);

impl Job {
    pub fn new() -> Result<Job> {
        // SAFETY: a job with no name and the default security, whose handle no child inherits.
        let job = unsafe { CreateJobObjectW(null(), null()) };
        if job.is_null() {
            return Err(Error::last("Making a job"));
        }
        // SAFETY: a handle Windows just gave us, owned by nothing else.
        let job = Job(unsafe { OwnedHandle::from_raw_handle(job) });
        // SAFETY: an all-zero limit block is valid, and only the flag is set in it.
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: the job is open, and the block is the type and size the class names.
        let set = unsafe {
            SetInformationJobObject(
                job.0.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if set == 0 { Err(Error::last("Setting a job's limits")) } else { Ok(job) }
    }

    /// Starts `program` in the job, and with it whatever it starts. It gets none of this process's handles but
    /// `errors`, which what it writes as its errors goes to.
    pub fn start(
        &self,
        program: &Path,
        arguments: &[impl AsRef<OsStr>],
        errors: OwnedHandle,
    ) -> io::Result<Process> {
        Process::start(program, arguments, self.0.as_handle(), errors)
    }

    /// Ends what is in the job, with no word to it.
    pub fn end(&self) -> Result<()> {
        // SAFETY: the job is open, and was made with every right to it.
        let ended = unsafe { TerminateJobObject(self.0.as_raw_handle(), ENDED) };
        if ended == 0 { Err(Error::last("Ending a job")) } else { Ok(()) }
    }
}
