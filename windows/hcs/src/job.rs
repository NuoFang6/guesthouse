//! A job: processes that end when this one does, however that ends, or at once when asked.

use crate::error::{Error, Result};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::process::Child;
use std::ptr::null;
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
    TerminateJobObject,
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

    /// Puts `child` in the job, and with it whatever it starts from then on.
    pub fn take(&self, child: &Child) -> Result<()> {
        // SAFETY: both handles are open for the length of the call.
        let taken = unsafe { AssignProcessToJobObject(self.0.as_raw_handle(), child.as_raw_handle()) };
        if taken == 0 { Err(Error::last("Putting a process in a job")) } else { Ok(()) }
    }

    /// Ends what is in the job, with no word to it.
    pub fn end(&self) -> Result<()> {
        // SAFETY: the job is open, and was made with every right to it.
        let ended = unsafe { TerminateJobObject(self.0.as_raw_handle(), ENDED) };
        if ended == 0 { Err(Error::last("Ending a job")) } else { Ok(()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

    /// A process that would go on for a minute.
    fn waiting() -> Child {
        let mut ping = Command::new("ping.exe");
        ping.args(["-n", "60", "127.0.0.1"]).creation_flags(CREATE_NO_WINDOW);
        ping.stdin(Stdio::null()).stdout(Stdio::null()).spawn().unwrap()
    }

    fn ends_soon(child: &mut Child) -> bool {
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(10) {
            if child.try_wait().unwrap().is_some() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        child.kill().unwrap();
        false
    }

    #[test]
    fn a_process_ends_when_its_job_is_ended_or_let_go() {
        let job = Job::new().unwrap();
        let mut child = waiting();
        job.take(&child).unwrap();
        assert!(child.try_wait().unwrap().is_none());
        job.end().unwrap();
        assert!(ends_soon(&mut child));

        let mut child = waiting();
        job.take(&child).unwrap();
        drop(job);
        assert!(ends_soon(&mut child));
    }
}
