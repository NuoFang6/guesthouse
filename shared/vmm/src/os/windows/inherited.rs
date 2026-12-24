// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What whoever started this process had it inherit, and named by number on its command line.

use std::io;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicBool, Ordering};

use guesthouse_folders::windows::{Ends, take_ends};
use guesthouse_tpm::windows::TpmHandles;
use kosm_bus_host::net::NetHelperHandles;

use crate::devices::ramfb::FrameMemory;

/// This process's side of its net helper, by what `--net-helper-handles` says. That works once, as a number
/// may be another handle's when the one it named is closed.
pub fn net_helper_handles(option: &str) -> io::Result<NetHelperHandles> {
    static TAKEN: AtomicBool = AtomicBool::new(false);
    if TAKEN.swap(true, Ordering::Relaxed) {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, "this process has its net helper already"));
    }
    // SAFETY: whoever started this process gave it these handles for this and nothing else, and says so on
    // its command line. They weren't taken before.
    unsafe { NetHelperHandles::from_option(option) }
}

/// This process's side of its guest's TPM, by what `--tpm-handles` says. That works once too.
pub fn tpm_handles(option: &str) -> io::Result<TpmHandles> {
    static TAKEN: AtomicBool = AtomicBool::new(false);
    if TAKEN.swap(true, Ordering::Relaxed) {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, "this process has its TPM already"));
    }
    // SAFETY: as above.
    unsafe { TpmHandles::from_option(option) }
}

/// The pipes to the program that serves the guest's shared folders, by what `--share-handles` says. That works once
/// too.
pub fn share_handles(option: &str) -> io::Result<Vec<Ends>> {
    static TAKEN: AtomicBool = AtomicBool::new(false);
    if TAKEN.swap(true, Ordering::Relaxed) {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, "this process has its folders already"));
    }
    // SAFETY: as above.
    unsafe { take_ends(option) }
}

/// The pipes to the program that calls the guest, by what `--call-handles` says. That works once too.
pub fn call_handles(option: &str) -> io::Result<Vec<Ends>> {
    static TAKEN: AtomicBool = AtomicBool::new(false);
    if TAKEN.swap(true, Ordering::Relaxed) {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, "this process has its caller already"));
    }
    // SAFETY: as above.
    unsafe { take_ends(option) }
}

/// The memory for the guest's pictures, by the number that `--frame-memory` gives. That works once too.
pub fn frame_memory(number: usize) -> io::Result<FrameMemory> {
    static TAKEN: AtomicBool = AtomicBool::new(false);
    if TAKEN.swap(true, Ordering::Relaxed) {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, "this process has its memory already"));
    }
    if number == 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "0 is no handle"));
    }
    // SAFETY: as above, for this handle.
    let section = unsafe { OwnedHandle::from_raw_handle(number as _) };
    FrameMemory::map(&section)
}
