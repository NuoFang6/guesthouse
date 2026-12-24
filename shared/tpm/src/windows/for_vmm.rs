// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A TPM for a VMM that can't start one, as it runs in a container and starts no programs. Whoever starts the VMM
//! starts the TPM before it, see [`super::start`], and has the VMM inherit its side.
//!
//! That is the pipes and nothing of the state: neither its file nor where it is. A VMM that was taken over can
//! ask the TPM all that its guest can, and end it. It can also reset it at any time and measure a good boot anew, and
//! so get what the TPM gives out only after one. But it can't read the keys in it or put back an old state.

use std::io::{self, PipeReader, PipeWriter};
use std::os::windows::io::{AsHandle, AsRawHandle, OwnedHandle};
use std::time::{Duration, Instant};

use guesthouse_jail::windows::{Jailed, name_handles, take_named};
use windows_sys::Win32::Foundation::WAIT_TIMEOUT;
use windows_sys::Win32::System::Threading::{
    PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
};

use super::start::{Started, with_rights};

/// How long the TPM may take to end once its VMM has gone. It gives the last command two seconds.
const PATIENCE: Duration = Duration::from_secs(5);

/// What whoever started a TPM keeps of it. The TPM ends by itself when the VMM has gone, and in any case when this
/// is dropped, or when this process ends.
#[derive(Debug)]
pub struct BesideVmm(Jailed);

impl BesideVmm {
    pub fn has_ended(&self) -> bool {
        !matches!(self.0.try_wait(), Ok(None))
    }

    pub fn kill(&self) -> io::Result<()> {
        self.0.kill()
    }
}

impl Drop for BesideVmm {
    /// Returns when the TPM has let go of its file, so that the machine can start again. To be dropped after the
    /// VMM's end, as the TPM waits for that.
    fn drop(&mut self) {
        let since = Instant::now();
        while !self.has_ended() {
            if since.elapsed() > PATIENCE {
                // It fails for one that has just ended by itself.
                let _ = self.0.kill();
                let _ = self.0.wait();
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// The VMM's side of a TPM: handles of this process. No other process may keep a copy, as the TPM runs for as long
/// as somebody has the pipe for its requests.
#[derive(Debug)]
pub struct TpmHandles {
    pub requests: PipeWriter,
    pub replies: PipeReader,
    /// For [`crate::log::pass_on`].
    pub log: PipeReader,
    pub process: TpmsProcess,
}

/// The TPM's process for the VMM, which may wait for its end and bring it about.
#[derive(Debug)]
pub struct TpmsProcess(OwnedHandle);

impl TpmsProcess {
    pub fn has_ended(&self) -> bool {
        // SAFETY: no memory is passed, and the handle is open.
        unsafe { WaitForSingleObject(self.0.as_raw_handle(), 0) != WAIT_TIMEOUT }
    }

    pub fn kill(&self) {
        // SAFETY: as above. It fails for one that has just ended by itself.
        unsafe { TerminateProcess(self.0.as_raw_handle(), 1) };
    }
}

impl Started {
    /// For a VMM that is still to be started.
    pub fn for_vmm(self) -> io::Result<(BesideVmm, TpmHandles)> {
        let Self { process, requests, replies, log } = self;
        let its_end = with_rights(process.as_handle(), PROCESS_SYNCHRONIZE | PROCESS_TERMINATE)?;
        Ok((BesideVmm(process), TpmHandles { requests, replies, log, process: TpmsProcess(its_end) }))
    }
}

/// As an option of the VMM has them, in the order of [`TpmHandles`].
const NAMES: [&str; 4] = ["requests", "replies", "log", "process"];

impl TpmHandles {
    /// The handles that the VMM has to inherit, and what its option says of them.
    pub fn into_parts(self) -> (Vec<OwnedHandle>, String) {
        let Self { requests, replies, log, process } = self;
        let handles = [requests.into(), replies.into(), log.into(), process.0];
        let option = name_handles(NAMES, &handles);
        (handles.into(), option)
    }

    /// Takes the handles that `option` names, and has no child of this process inherit them.
    ///
    /// # Safety
    /// They have to be this process's for nothing but this, and may be taken only once.
    pub unsafe fn from_option(option: &str) -> io::Result<Self> {
        // SAFETY: as the caller says.
        let [requests, replies, log, process] = unsafe { take_named("TPM", NAMES, option) }?;
        Ok(Self {
            requests: requests.into(),
            replies: replies.into(),
            log: log.into(),
            process: TpmsProcess(process),
        })
    }
}
