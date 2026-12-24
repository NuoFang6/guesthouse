//! The service's way to a distribution's servers: the curl Windows has, in System32, as the app's
//! update download uses it, with `guesthouse_download_core::windows_host`'s words. A download's
//! curl runs in a job that ends it with the service, so none goes on writing its file after the
//! service has stopped.

use crate::fetch::Net;
use guesthouse_download_core::windows_host as rules;
use guesthouse_hcs::process::start_apart;
use std::io::{self, Read};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::thread;
use std::time::Duration;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// How often a download's file is looked at while curl runs.
const LOOK: Duration = Duration::from_millis(250);

/// curl, as Windows has it.
pub struct Curl;

fn curl() -> Command {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let mut command = Command::new(PathBuf::from(root).join(r"System32\curl.exe"));
    command.stdin(Stdio::null()).creation_flags(CREATE_NO_WINDOW);
    command
}

/// Runs `command` to its end, and gives what it said.
fn output(command: &mut Command) -> io::Result<Output> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    start_apart(|| command.spawn()).and_then(Child::wait_with_output)
}

fn said(errors: &[u8]) -> String {
    let text = String::from_utf8_lossy(errors).trim().to_owned();
    if text.is_empty() { "curl gave no reason".to_owned() } else { text }
}

impl Net for Curl {
    fn small(&self, url: &str) -> Result<Vec<u8>, String> {
        let output = output(curl().args(rules::small_words(url))).map_err(rules::not_started)?;
        if output.status.success() { Ok(output.stdout) } else { Err(said(&output.stderr)) }
    }

    fn size(&self, url: &str) -> Option<u64> {
        let output = output(curl().args(rules::head_words(url))).ok()?;
        output.status.success().then(|| rules::content_length(&output.stdout)).flatten()
    }

    fn download(&self, url: &str, part: &Path, seen: &mut dyn FnMut()) -> Result<(), String> {
        let mut command = curl();
        command.args(rules::download_words(url, part)).stdout(Stdio::null()).stderr(Stdio::piped());
        let mut child = start_apart(|| command.spawn()).map_err(rules::not_started)?;
        end_with_the_service(&child);
        // What curl says is a line or two, read on a thread of its own so it never waits on it.
        let errors = child.stderr.take();
        let reading = thread::spawn(move || {
            let mut text = Vec::new();
            if let Some(mut pipe) = errors {
                let _ = pipe.read_to_end(&mut text);
            }
            text
        });
        let ended = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Ok(status),
                Ok(None) => {}
                Err(error) => break Err(error.to_string()),
            }
            seen();
            thread::sleep(LOOK);
        };
        if ended.is_err() {
            let _ = child.kill();
        }
        seen();
        let errors = reading.join().unwrap_or_default();
        match ended {
            Ok(status) if status.success() => Ok(()),
            Ok(_) => Err(said(&errors)),
            Err(error) => Err(error),
        }
    }
}

/// Puts `child` in a job that ends it when the service ends, however it ends. The job is made once
/// and closed only by Windows as the service goes.
fn end_with_the_service(child: &std::process::Child) {
    use std::sync::OnceLock;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
    };
    static JOB: OnceLock<usize> = OnceLock::new();
    let job = *JOB.get_or_init(|| {
        // SAFETY: a job with no name and the default security; its handle is this process's, kept
        // for as long as the process runs.
        let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if job.is_null() {
            return 0;
        }
        // SAFETY: an all-zero limit block is valid, and only the flag is set in it.
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: the job is open, and the block is the type and size the class names.
        unsafe {
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
        }
        job as usize
    });
    if job != 0 {
        // SAFETY: the job's handle is open for the life of the process, and the child's is held by
        // `child` for the length of the call. If it fails, curl's own stall limit still ends it.
        unsafe {
            AssignProcessToJobObject(job as _, child.as_raw_handle());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use guesthouse_control::Distro;

    /// Debian's list as it is today, from Debian's server, checked with the pinned key.
    #[test]
    #[ignore = "reaches cdimage.debian.org"]
    fn debian_s_real_list_names_a_netinst_disc() {
        let wanted = crate::fetch::wanted(Distro::Debian, &Curl).unwrap();
        assert!(wanted.name.starts_with("debian-13.") && wanted.name.ends_with("-amd64-netinst.iso"));
        assert!(Curl.size(&wanted.url).is_some_and(|size| size > 100 << 20));
    }

    /// Debian's disc, downloaded whole into a folder of the test's own and checked, then found there
    /// again with nothing downloaded. Set GH_FETCH_CACHE to keep it somewhere else.
    #[test]
    #[ignore = "downloads Debian's disc, about 800 MB"]
    fn debian_s_disc_is_downloaded_checked_and_kept() {
        let cache = std::env::var_os("GH_FETCH_CACHE")
            .map_or_else(|| std::env::temp_dir().join("gh-fetch-real"), PathBuf::from);
        let sink = guesthouse_host_windows::events::Kept::default();
        let free = |folder: &Path| super::super::folder::free_space(folder);
        let file = crate::fetch::fetch(Distro::Debian, &cache, &Curl, &sink, &free).unwrap();
        let again = guesthouse_host_windows::events::Kept::default();
        assert_eq!(crate::fetch::fetch(Distro::Debian, &cache, &Curl, &again, &free).unwrap(), file);
        for event in sink.0.lock().unwrap().iter().chain(again.0.lock().unwrap().iter()) {
            println!("{event:?}");
        }
    }
}
