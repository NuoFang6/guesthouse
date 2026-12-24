// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! TCG's reference TPM, and what it stands on here.
//!
//! The C code keeps all it knows in globals, so there is one TPM in a process, and one thread that runs it. It
//! calls back for everything it can't do itself: [`platform`] has the time, random numbers and what kind of TPM
//! this is, [`nv`] what it remembers, and [`openssl`] the little that OpenSSL's arithmetic needs around it.
//!
//! A panic in one of those ends the process, as it can't go through C. So does a failed check in the C code's
//! own runtime. The machine's TPM is then gone until the machine is started again, and nothing worse.

mod nv;
mod openssl;
mod platform;

use std::io;
use std::sync::atomic::AtomicBool;
use std::sync::{Mutex, MutexGuard};

use guesthouse_tpm::state::{Found, StateFile};
use guesthouse_tpm::wire::{self, LEAST, MOST};

use crate::serve::Tpm;

unsafe extern "C" {
    /// A new TPM, with seeds of its own. 0 if that worked.
    fn TPM_Manufacture(first_time: i32) -> i32;
    /// What a TPM does when the power comes on or its reset line is pulled.
    fn _TPM_Init();
    fn ExecuteCommand(request_size: u32, request: *mut u8, response_size: *mut u32, response: *mut *mut u8);
}

/// There is one TPM in the process, and this is taken while somebody has it.
static TAKEN: Mutex<()> = Mutex::new(());

/// The TPM. Its commands come one after the other, as they need `&mut`.
pub struct Engine {
    _taken: MutexGuard<'static, ()>,
}

/// While this is set, the command that runs ends early with `TPM_RC_CANCELED`, if it looks. Not all do.
pub fn cancel() -> &'static AtomicBool {
    platform::cancel()
}

impl Engine {
    /// Switches the TPM on with the state from its file. An empty one makes a new TPM, with an identity that
    /// nobody had before, and has that on the disk when this returns.
    pub fn start(file: StateFile, found: Found) -> io::Result<Self> {
        let taken = TAKEN.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let new = found.state.is_empty();
        nv::open(file, found)?;
        platform::power_on();
        if new {
            nv::hold();
            // SAFETY: no other command runs, as `taken` is held.
            let made = unsafe { TPM_Manufacture(1) };
            if made != 0 || platform::failed() {
                return Err(io::Error::other(format!("a new TPM couldn't be made ({made})")));
            }
            nv::finish()?;
        }
        let mut engine = Self { _taken: taken };
        engine.reset();
        if platform::failed() {
            return Err(io::Error::other("the TPM doesn't start with the state in its file"));
        }
        Ok(engine)
    }
}

impl Tpm for Engine {
    /// The machine was reset. What the TPM remembers is what was last on the disk, also if a save failed.
    fn reset(&mut self) {
        nv::back_to_saved();
        platform::power_on();
        // SAFETY: no other command runs, as this has the engine to itself.
        unsafe { _TPM_Init() };
    }

    /// Runs a command that came while the guest had `locality`, and returns its answer. What the command
    /// changed is on the disk by then.
    fn run(&mut self, locality: u8, command: &[u8]) -> Vec<u8> {
        if !(LEAST..=MOST).contains(&command.len()) || nv::failed() {
            return wire::FAILURE.to_vec();
        }
        platform::set_locality(locality);
        let mut request = command.to_vec();
        let mut answer = vec![0; MOST];
        let mut size = MOST as u32;
        let mut at = answer.as_mut_ptr();
        // SAFETY: the request is as long as it is said to be, and the answer has the room it is said to have.
        // No other command runs, as this has the engine to itself.
        unsafe { ExecuteCommand(request.len() as u32, request.as_mut_ptr(), &mut size, &mut at) };
        let size = size as usize;
        if nv::failed() || !(LEAST..=MOST).contains(&size) {
            return wire::FAILURE.to_vec();
        }
        if at != answer.as_mut_ptr() {
            // SAFETY: a TPM that has failed points at an answer of its own, which has `size` bytes and which only
            // the next command changes.
            return unsafe { std::slice::from_raw_parts(at, size) }.to_vec();
        }
        answer.truncate(size);
        answer
    }

    fn saved(&self) -> bool {
        !nv::failed()
    }
}

#[cfg(test)]
mod tests;
