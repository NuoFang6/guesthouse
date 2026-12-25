// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What whoever started this process had it inherit, and named by number on its command line.

use std::fs::File;
use std::io;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};

use guesthouse_folders::windows::{Ends, take_ends};
use guesthouse_gpupv::starter::VmmsStarter;
use guesthouse_tpm::windows::TpmHandles;
use kosm_bus_host::net::NetHelperHandles;
use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_PIPE, GetFileType};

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

/// This process's side of what starts its guest's programs for the graphics card, by what `--gpu-starter-handles`
/// says. That works once too.
pub fn gpu_starter_handles(option: &str) -> io::Result<VmmsStarter> {
    static TAKEN: AtomicBool = AtomicBool::new(false);
    if TAKEN.swap(true, Ordering::Relaxed) {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, "this process has them already"));
    }
    // SAFETY: as above.
    unsafe { VmmsStarter::from_option(option) }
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

/// One end of a pipe, by the number that a disk's options give. Each number works once. A file or a drive
/// is refused, so that none is ever taken for one. Windows calls a socket a pipe too.
pub fn pipe_end(number: i32) -> io::Result<File> {
    static TAKEN: Mutex<Vec<i32>> = Mutex::new(Vec::new());
    let raw = usize::try_from(number).ok().filter(|&number| number != 0);
    let raw = raw.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "it is no handle"))?;
    let mut taken = TAKEN.lock().unwrap_or_else(PoisonError::into_inner);
    if taken.contains(&number) {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, "this process has it already"));
    }
    // SAFETY: this only asks, and says so of a number that is no handle.
    if unsafe { GetFileType(raw as _) } != FILE_TYPE_PIPE {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "it is no pipe"));
    }
    taken.push(number);
    // SAFETY: as above, for this handle, which is open.
    Ok(unsafe { File::from_raw_handle(raw as _) })
}
