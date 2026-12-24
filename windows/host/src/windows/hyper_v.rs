//! `dism.exe` from System32, for the features of Windows that are turned on here. What it's run with and how what it
//! says is read are [`crate::hyper_v`]'s.

use crate::hyper_v::{self, Dism, Enabled, Kept, Ran, Read as FeatureRead, Reading, WindowsFeature};
use guesthouse_hcs::host;
use guesthouse_hcs::process::start_apart;
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::thread;
use std::time::{Duration, Instant};

/// Run with no window, as the service has none to show it in.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// How long a read of the feature has before it's stopped, as servicing that's busy can hold it.
/// Turning it on is never stopped, as stopping DISM part way through could leave Windows' servicing
/// half done.
const READ_LIMIT: Duration = Duration::from_secs(120);
/// How much of the end of what DISM has printed is handed on each time, enough for its progress line.
const TAIL: usize = 200;
/// How long it's waited for between looks.
const POLL: Duration = Duration::from_millis(100);
/// The most of its answer that's kept.
const OUTPUT_LIMIT: usize = 4 * 1024 * 1024;

/// Whether one of the features is being turned on. It's one mark for them all, as DISM is one program and is busy for
/// each of them then.
static TURNING: AtomicBool = AtomicBool::new(false);

/// Holds [`TURNING`] until it's dropped, whatever ends the turning on.
struct Turning;

impl Turning {
    fn begin() -> Self {
        TURNING.store(true, Ordering::SeqCst);
        Self
    }
}

impl Drop for Turning {
    fn drop(&mut self) {
        TURNING.store(false, Ordering::SeqCst);
    }
}

fn system_root() -> PathBuf {
    std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from)
}

/// One of the features, with the last read of it, which is made beside a status and never in it, as DISM takes seconds.
pub struct KeptFeature {
    which: WindowsFeature,
    kept: Arc<Mutex<Kept>>,
}

impl KeptFeature {
    pub fn new(which: WindowsFeature) -> Self {
        Self { which, kept: Arc::default() }
    }

    /// The last read, if there is one yet. One that's due is begun, on a thread of its own.
    fn read(&self) -> Option<FeatureRead> {
        let turning = TURNING.load(Ordering::SeqCst);
        let (read, begin) =
            self.kept.lock().unwrap_or_else(PoisonError::into_inner).take(Instant::now(), turning);
        if begin {
            let (kept, which) = (Arc::clone(&self.kept), self.which);
            thread::spawn(move || {
                let read = hyper_v::read(&System32Dism, which);
                kept.lock().unwrap_or_else(PoisonError::into_inner).put(Instant::now(), read);
            });
        }
        read
    }

    /// What is known of it on this PC while it doesn't work.
    pub fn reading(&self) -> Reading {
        Reading {
            service: false,
            feature: self.read(),
            hypervisor: host::hypervisor_present(),
            firmware: Some(host::virtualization_in_firmware()),
        }
    }

    /// Turns it on, as [`hyper_v::enable`] does. The service has one turned on at a time.
    pub fn enable(&self, progress: &mut dyn FnMut(u8)) -> Enabled {
        let _turning = Turning::begin();
        let enabled = hyper_v::enable(&System32Dism, self.which, progress);
        // What it is now, for the next status.
        let read = hyper_v::read(&System32Dism, self.which);
        self.kept.lock().unwrap_or_else(PoisonError::into_inner).put(Instant::now(), read);
        enabled
    }
}

/// `%SystemRoot%\System32\dism.exe`, run by its full path, with its arguments as they are and no
/// shell between.
pub struct System32Dism;

impl Dism for System32Dism {
    fn run(&self, args: &[String], seen: &mut dyn FnMut(&str)) -> Result<Ran, String> {
        let reading = !args.iter().any(|arg| arg.eq_ignore_ascii_case("/Enable-Feature"));
        let mut command = Command::new(system_root().join("System32").join("dism.exe"));
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW);
        let mut child =
            start_apart(|| command.spawn()).map_err(|error| format!("dism.exe couldn't start: {error}"))?;
        // What it prints comes to this thread piece by piece, so its progress is passed on as it goes.
        let (pieces, inbox) = mpsc::channel::<Vec<u8>>();
        let stdout = child.stdout.take();
        let reader = thread::spawn(move || {
            let Some(mut stdout) = stdout else { return };
            let mut buffer = [0u8; 512];
            while let Ok(read) = stdout.read(&mut buffer) {
                if read == 0 || pieces.send(buffer[..read].to_vec()).is_err() {
                    return;
                }
            }
        });
        let mut output = Vec::new();
        let until = Instant::now() + READ_LIMIT;
        let status = loop {
            loop {
                match inbox.recv_timeout(POLL) {
                    Ok(piece) => {
                        if output.len() < OUTPUT_LIMIT {
                            output.extend_from_slice(&piece);
                        }
                        let tail = &output[output.len().saturating_sub(TAIL)..];
                        seen(&String::from_utf8_lossy(tail));
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => break,
                    // It has closed its output, and is ending.
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        thread::sleep(POLL);
                        break;
                    }
                }
            }
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if reading && Instant::now() >= until => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!(
                        "DISM didn't say how the feature stands in {} s, so it was stopped.",
                        READ_LIMIT.as_secs()
                    ));
                }
                Ok(None) => {}
                Err(error) => return Err(format!("dism.exe couldn't be waited for: {error}")),
            }
        };
        let _ = reader.join();
        while let Ok(piece) = inbox.try_recv() {
            if output.len() < OUTPUT_LIMIT {
                output.extend_from_slice(&piece);
            }
        }
        let code = status.code().ok_or("dism.exe ended without an exit code.")?;
        Ok(Ran { code, output: String::from_utf8_lossy(&output).into_owned() })
    }

    fn log(&self) -> String {
        system_root().join(r"Logs\DISM\dism.log").display().to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// No DISM runs here: none is begun while the mark is held, and it's let go of only after the last look.
    #[test]
    fn no_read_of_either_feature_begins_while_one_is_turned_on() {
        let features = [WindowsFeature::HyperV, WindowsFeature::HypervisorPlatform].map(KeptFeature::new);
        let turning = Turning::begin();
        for feature in &features {
            assert_eq!(feature.read(), None);
        }
        drop(turning);
        assert!(!TURNING.load(Ordering::SeqCst));
        for feature in &features {
            // The first read is still to be begun, so none was.
            let mut kept = feature.kept.lock().unwrap();
            assert_eq!(kept.take(Instant::now(), false), (None, true), "{:?}", feature.which);
        }
    }
}
