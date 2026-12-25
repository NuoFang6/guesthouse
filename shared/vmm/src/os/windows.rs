// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Windows implementations of the host primitives in [`super`].
//!
//! Where Unix polls descriptors, Windows waits on event objects. Every event here is a manual-reset
//! one: like a pipe with a byte in it, it stays ready until somebody drains it.

use std::fs::File;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    DUPLICATE_SAME_ACCESS, DuplicateHandle, ERROR_ACCESS_DENIED, ERROR_INVALID_FUNCTION, ERROR_NOT_LOCKED,
    ERROR_NOT_SUPPORTED, FILETIME, HANDLE, INVALID_HANDLE_VALUE, WAIT_FAILED, WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_SPARSE_FILE, FileTimeToLocalFileTime,
    GetFileInformationByHandle,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{FILE_ZERO_DATA_INFORMATION, FSCTL_SET_SPARSE, FSCTL_SET_ZERO_DATA};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, DiscardVirtualMemory, MEM_ADDRESS_REQUIREMENTS, MEM_EXTENDED_PARAMETER,
    MEM_EXTENDED_PARAMETER_0, MEM_EXTENDED_PARAMETER_1, MEM_RELEASE, MEM_REPLACE_PLACEHOLDER, MEM_RESERVE,
    MEM_RESERVE_PLACEHOLDER, MEM_RESET, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile3,
    MemExtendedParameterAddressRequirements, PAGE_NOACCESS, PAGE_READWRITE, UnmapViewOfFile, VirtualAlloc,
    VirtualAlloc2, VirtualFree, VirtualUnlock,
};
use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows_sys::Win32::System::SystemInformation::{
    GetSystemInfo, GetSystemTimeAsFileTime, GlobalMemoryStatusEx, MEMORYSTATUSEX, SYSTEM_INFO,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, GetCurrentThread, GetThreadTimes, INFINITE, ResetEvent, SetEvent,
    SetThreadInformation, THREAD_POWER_THROTTLING_CURRENT_VERSION, THREAD_POWER_THROTTLING_EXECUTION_SPEED,
    THREAD_POWER_THROTTLING_STATE, ThreadPowerThrottling, WaitForMultipleObjects, WaitForSingleObject,
};

use super::{PollEvent, RawObject, SUPERPAGE_ALIGN};

mod client;
mod console;
mod inherited;
mod left_behind;
mod pipe;
mod remove;
pub mod security;
mod signature;
#[cfg(test)]
mod tests;

pub use client::ClientProcess;
pub use console::on_console_end;
pub use guesthouse_tpm::windows::create_secret;
pub use inherited::{
    call_handles, frame_memory, gpu_starter_handles, net_helper_handles, pipe_end, share_handles, tpm_handles,
};
pub use left_behind::{end_if_thread_was_left_behind, leave_thread_behind};
#[cfg(test)]
pub(crate) use pipe::tests as pipe_tests;
pub use pipe::{PipeEnd, serve_pipe, serve_unbuffered_pipe};
pub use remove::{make_removable, remove_opened};
pub use signature::is_signed_by;

/// `WaitForMultipleObjects` takes 64 objects, and the poller's own is one of them.
pub const MAX_POLLED_EVENTS: usize = 63;

const NS_PER_SEC: u128 = 1_000_000_000;
/// `FILETIME` counts in units of 100 ns.
const FILETIME_UNIT_NS: u64 = 100;
const FILETIME_UNITS_PER_SEC: i64 = 10_000_000;

fn new_event() -> io::Result<OwnedHandle> {
    // SAFETY: no attributes and no name. Manual reset, not signaled.
    let raw = unsafe { CreateEventW(core::ptr::null(), 1, 0, core::ptr::null()) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a new handle that nothing else owns.
    Ok(unsafe { OwnedHandle::from_raw_handle(raw.cast()) })
}

fn duplicate(raw: RawObject) -> io::Result<OwnedHandle> {
    let mut copy: HANDLE = core::ptr::null_mut();
    // SAFETY: Windows checks the source handle, and `copy` is a valid place for the new one.
    let ok = unsafe {
        let me = GetCurrentProcess();
        DuplicateHandle(me, raw as HANDLE, me, &raw mut copy, 0, 0, DUPLICATE_SAME_ACCESS)
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a new handle that nothing else owns.
    Ok(unsafe { OwnedHandle::from_raw_handle(copy.cast()) })
}

struct Entry {
    raw: RawObject,
    /// The poller's own handle, so a caller may close theirs while another thread waits.
    event: Arc<OwnedHandle>,
    token: u64,
    readable: bool,
    writable: bool,
}

/// Waits on event objects the way `epoll` waits on descriptors. One thread waits at a time: a second one
/// could take the word of a changed list from the first.
pub(super) struct PollerInner {
    entries: Mutex<Vec<Entry>>,
    /// Set when the list changes, so a wait that is under way takes the new one.
    changed: OwnedHandle,
}

impl PollerInner {
    pub fn new() -> io::Result<Self> {
        Ok(Self { entries: Mutex::new(Vec::new()), changed: new_event()? })
    }

    pub fn register(&self, raw: RawObject, token: u64, readable: bool, writable: bool) -> io::Result<()> {
        let event = Arc::new(duplicate(raw)?);
        let mut entries = self.entries.lock().unwrap();
        if entries.iter().any(|e| e.raw == raw) {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, "the event is registered already"));
        }
        if entries.len() == MAX_POLLED_EVENTS {
            return Err(io::Error::other("one poller can't wait on more than 63 events"));
        }
        entries.push(Entry { raw, event, token, readable, writable });
        self.list_changed()
    }

    /// Takes a new handle too: the event may have been closed since, and its number given to another one.
    pub fn modify(&self, raw: RawObject, token: u64, readable: bool, writable: bool) -> io::Result<()> {
        let event = Arc::new(duplicate(raw)?);
        let mut entries = self.entries.lock().unwrap();
        let entry = entries
            .iter_mut()
            .find(|e| e.raw == raw)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "the event isn't registered"))?;
        *entry = Entry { raw, event, token, readable, writable };
        self.list_changed()
    }

    /// To be called before the event is closed, as Windows may give its number to another one.
    pub fn deregister(&self, raw: RawObject) -> io::Result<()> {
        self.entries.lock().unwrap().retain(|e| e.raw != raw);
        self.list_changed()
    }

    fn list_changed(&self) -> io::Result<()> {
        // SAFETY: our own live event.
        if unsafe { SetEvent(self.changed.as_raw_handle().cast()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn wait(&self, out: &mut [PollEvent], timeout: Option<Duration>) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        let deadline = timeout.and_then(|t| Instant::now().checked_add(t));
        loop {
            // Reset before the list is read: a change after this ends the wait below.
            // SAFETY: our own live event.
            unsafe { ResetEvent(self.changed.as_raw_handle().cast()) };
            let list: Vec<(Arc<OwnedHandle>, u64, bool, bool)> = self
                .entries
                .lock()
                .unwrap()
                .iter()
                .filter(|e| e.readable || e.writable)
                .map(|e| (Arc::clone(&e.event), e.token, e.readable, e.writable))
                .collect();
            let mut handles: Vec<HANDLE> = Vec::with_capacity(list.len() + 1);
            handles.push(self.changed.as_raw_handle().cast());
            handles.extend(list.iter().map(|(event, ..)| event.as_raw_handle() as HANDLE));

            // SAFETY: at most 64 handles, all kept open by `self` and `list`.
            let got = unsafe {
                WaitForMultipleObjects(handles.len() as u32, handles.as_ptr(), 0, wait_ms(deadline))
            };
            if got == WAIT_FAILED {
                return Err(io::Error::last_os_error());
            }

            // The wait names the first ready object only, so look at each of them.
            let mut count = 0;
            for (event, token, readable, writable) in &list {
                if count == out.len() {
                    break;
                }
                // SAFETY: `list` keeps the event open.
                if unsafe { WaitForSingleObject(event.as_raw_handle().cast(), 0) } == WAIT_OBJECT_0 {
                    out[count] = PollEvent {
                        token: *token,
                        readable: *readable,
                        writable: *writable,
                        error_or_hup: false,
                    };
                    count += 1;
                }
            }
            if count > 0 {
                return Ok(count);
            }
            if deadline.is_some_and(|d| Instant::now() >= d) {
                return Ok(0);
            }
        }
    }
}

/// Milliseconds until `deadline`, rounded up so a short wait isn't a busy one.
fn wait_ms(deadline: Option<Instant>) -> u32 {
    let Some(deadline) = deadline else { return INFINITE };
    let left = deadline.saturating_duration_since(Instant::now());
    left.as_nanos().div_ceil(1_000_000).min(u128::from(INFINITE - 1)) as u32
}

/// Coalescing wake-up suitable for registering with [`super::EventPoller`].
pub struct WakePipe {
    event: OwnedHandle,
    notified: AtomicBool,
}

impl WakePipe {
    pub fn new() -> io::Result<Self> {
        Ok(Self { event: new_event()?, notified: AtomicBool::new(false) })
    }

    #[inline]
    pub fn read_raw(&self) -> RawObject {
        self.event.as_raw_handle() as RawObject
    }

    /// Coalesced wake: signals at most once until [`Self::drain`] clears `notified`.
    #[inline]
    pub fn wake(&self) {
        if !self.notified.swap(true, Ordering::AcqRel) {
            self.force_wake();
        }
    }

    /// Unconditional wake (bypasses the coalescing flag, e.g. for shutdown).
    #[inline]
    pub fn force_wake(&self) {
        // SAFETY: our own live event.
        unsafe { SetEvent(self.event.as_raw_handle().cast()) };
    }

    /// Take the signal back and re-arm coalescing.
    #[inline]
    pub fn drain(&self) {
        // SAFETY: our own live event.
        unsafe { ResetEvent(self.event.as_raw_handle().cast()) };
        self.notified.store(false, Ordering::SeqCst);
    }
}

/// An event that the hypervisor signals, or is signaled by, without an exit to us.
pub fn new_notify_event() -> io::Result<OwnedHandle> {
    new_event()
}

pub fn signal_event(raw: RawObject) -> io::Result<()> {
    // SAFETY: no memory is passed, and Windows checks the handle.
    if unsafe { SetEvent(raw as HANDLE) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Whether the event was signaled, and take that back. What it was for is to be looked at after this, so
/// that nothing signaled meanwhile is lost.
pub fn take_event(raw: RawObject) -> bool {
    // SAFETY: no memory is passed, and Windows checks the handle.
    unsafe { WaitForSingleObject(raw as HANDLE, 0) == WAIT_OBJECT_0 && ResetEvent(raw as HANDLE) != 0 }
}

/// How far this computer's clock on the wall is ahead of UTC now, in seconds.
pub fn local_time_offset_secs() -> i64 {
    let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut utc, mut local) = (zero, zero);
    // SAFETY: valid places for both times.
    let ok = unsafe {
        GetSystemTimeAsFileTime(&raw mut utc);
        FileTimeToLocalFileTime(&raw const utc, &raw mut local)
    };
    if ok == 0 {
        return 0;
    }
    (filetime_units(local) as i64 - filetime_units(utc) as i64) / FILETIME_UNITS_PER_SEC
}

fn filetime_units(time: FILETIME) -> u64 {
    (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime)
}

pub(super) fn host_page_size() -> u32 {
    // SAFETY: a plain structure of numbers and pointers, filled in by the call.
    let mut info: SYSTEM_INFO = unsafe { core::mem::zeroed() };
    unsafe { GetSystemInfo(&raw mut info) };
    info.dwPageSize
}

pub(super) fn get_random_bytes(buf: &mut [u8]) -> io::Result<()> {
    for chunk in buf.chunks_mut(u32::MAX as usize) {
        // SAFETY: `chunk` is writable for the length given.
        let status = unsafe {
            BCryptGenRandom(
                core::ptr::null_mut(),
                chunk.as_mut_ptr(),
                chunk.len() as u32,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        };
        if status != 0 {
            return Err(io::Error::other(format!("BCryptGenRandom failed: 0x{status:08x}")));
        }
    }
    Ok(())
}

/// Guest RAM is a section and not `VirtualAlloc` memory, so that the process that holds a guest
/// program's GPU handles can map the same pages.
pub(super) fn create_guest_ram_fd(size: usize) -> io::Result<OwnedHandle> {
    let size = size as u64;
    // SAFETY: backed by the page file, with no attributes and no name.
    let raw = unsafe {
        CreateFileMappingW(
            INVALID_HANDLE_VALUE,
            core::ptr::null(),
            PAGE_READWRITE,
            (size >> 32) as u32,
            size as u32,
            core::ptr::null(),
        )
    };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a new handle that nothing else owns.
    Ok(unsafe { OwnedHandle::from_raw_handle(raw.cast()) })
}

/// Map all `size` bytes of the shared memory object `raw` to read and write, from 2 MiB on at a multiple of
/// that, so the hypervisor can use its larger pages.
///
/// # Safety
/// `raw` must be a section of at least `size` bytes.
pub unsafe fn map_guest_ram(raw: RawObject, size: usize) -> io::Result<NonNull<u8>> {
    // 64 KiB is what Windows gives without being asked.
    let alignment = if size >= SUPERPAGE_ALIGN { SUPERPAGE_ALIGN } else { 64 * 1024 };
    let mut wanted = MEM_ADDRESS_REQUIREMENTS { Alignment: alignment, ..Default::default() };
    let mut parameter = MEM_EXTENDED_PARAMETER {
        Anonymous1: MEM_EXTENDED_PARAMETER_0 { _bitfield: MemExtendedParameterAddressRequirements as u64 },
        Anonymous2: MEM_EXTENDED_PARAMETER_1 { Pointer: (&raw mut wanted).cast() },
    };
    // A view can't be asked to be aligned. The place for one can, and nothing else gets it meanwhile.
    // SAFETY: only an address range is taken, in our own process. The one parameter and what it points to
    // live through the call.
    let place = unsafe {
        VirtualAlloc2(
            core::ptr::null_mut(),
            core::ptr::null(),
            size,
            MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
            PAGE_NOACCESS,
            &raw mut parameter,
            1,
        )
    };
    if place.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the view takes the whole of our own placeholder. Windows checks the handle and the size.
    let view = unsafe {
        MapViewOfFile3(
            raw as HANDLE,
            core::ptr::null_mut(),
            place,
            0,
            size,
            MEM_REPLACE_PLACEHOLDER,
            PAGE_READWRITE,
            core::ptr::null_mut(),
            0,
        )
    };
    NonNull::new(view.Value.cast()).ok_or_else(|| {
        let err = io::Error::last_os_error();
        // SAFETY: the placeholder is still ours, and nothing is in it.
        unsafe { VirtualFree(place, 0, MEM_RELEASE) };
        err
    })
}

/// Whether the PC has RAM left for more than what is needed right now: a sixteenth of all, and half a GiB at least.
pub fn has_ram_to_spare() -> bool {
    const LEAST: u64 = 512 << 20;
    let mut status = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    // SAFETY: a structure of the size said.
    let known = unsafe { GlobalMemoryStatusEx(&raw mut status) } != 0;
    known && status.ullAvailPhys > LEAST.max(status.ullTotalPhys / 16)
}

/// Take back a mapping of [`map_guest_ram`].
///
/// # Safety
/// `ptr` must be that of a mapping that nothing uses any more.
pub unsafe fn unmap_guest_ram(ptr: NonNull<u8>, _size: usize) {
    // SAFETY: as the caller promised.
    unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: ptr.as_ptr().cast() }) };
}

/// Windows has no advice of this kind to take.
///
/// # Safety
/// Nothing is asked for here. Other systems use the range.
pub unsafe fn advise_guest_ram(_ptr: *mut u8, _len: usize) {}

/// Give back what is behind whole pages of a mapping of [`map_guest_ram`]. They can be used again right away. What
/// they hold then is not defined. Windows goes on counting them as promised to this process.
///
/// # Safety
/// `ptr` and `len` must be whole pages of one such mapping. Nobody may count on what is in them.
pub unsafe fn discard_guest_ram(ptr: *mut u8, len: usize) -> io::Result<()> {
    // `DiscardVirtualMemory` does it in one call, but that took 4 to 8 ms for 2 MiB, and this half a millisecond.
    // Until Windows uses a page for something else, the next access may still find in it what was there.
    // SAFETY: as the caller promised. Neither call changes what is mapped where.
    unsafe {
        // What is in the pages needn't be written to the paging file any more.
        if VirtualAlloc(ptr.cast(), len, MEM_RESET, PAGE_READWRITE).is_null() {
            return Err(io::Error::last_os_error());
        }
        // Pages that aren't locked are taken from the process by this, and it says that they weren't.
        if VirtualUnlock(ptr.cast(), len) == 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() != Some(ERROR_NOT_LOCKED as i32) {
                return Err(err);
            }
        }
    }
    Ok(())
}

/// Give back what is behind whole pages of [`super::PrivatePages`]. What they hold after this is not
/// defined.
///
/// # Safety
/// `ptr` and `len` must be whole pages of one such block.
pub unsafe fn advise_anon_reclaim(ptr: *mut u8, len: usize) {
    // SAFETY: as the caller promised. If it fails, the pages stay as they are.
    unsafe { DiscardVirtualMemory(ptr.cast(), len) };
}

/// Windows needs no word before pages that were given back are used again.
///
/// # Safety
/// Nothing is asked for here. Other systems use the range.
pub unsafe fn advise_anon_reuse(_ptr: *mut u8, _len: usize) {}

/// Windows can bypass its cache only for a file that was opened that way.
pub fn configure_disk_nocache(_raw: RawObject, _nocache: bool) {}

/// NTFS can't share blocks between files.
pub fn reflink_file(_src: RawObject, _dst: RawObject) -> io::Result<bool> {
    Ok(false)
}

pub(super) fn sync_file_barrier(file: &File) -> io::Result<()> {
    file.sync_data()
}

pub(super) fn sync_file_full(file: &File) -> io::Result<()> {
    file.sync_all()
}

/// Have a file take space only where something was written.
pub fn set_sparse(file: &File) -> io::Result<()> {
    make_sparse(file.as_raw_handle() as RawObject)
}

fn make_sparse(raw: RawObject) -> io::Result<()> {
    let mut returned = 0u32;
    // SAFETY: this request takes no input and gives no output but the count.
    let ok = unsafe {
        DeviceIoControl(
            raw as HANDLE,
            FSCTL_SET_SPARSE,
            core::ptr::null(),
            0,
            core::ptr::null_mut(),
            0,
            &raw mut returned,
            core::ptr::null_mut(),
        )
    };
    if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// Only a sparse file gives the space back, so the first hole makes it one. Where it can't be, nothing is
/// done, as Windows would write the zeros out.
pub(super) fn punch_hole_file(raw: RawObject, offset: u64, len: u64) -> io::Result<bool> {
    if len == 0 {
        return Ok(false);
    }
    // SAFETY: plain numbers, filled in by the call.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { core::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(raw as HANDLE, &raw mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if info.dwFileAttributes & FILE_ATTRIBUTE_SPARSE_FILE == 0 && make_sparse(raw).is_err() {
        return Ok(false);
    }
    let end = offset
        .checked_add(len)
        .and_then(|end| i64::try_from(end).ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "hole past the end of a file's range"))?;
    let range = FILE_ZERO_DATA_INFORMATION { FileOffset: offset as i64, BeyondFinalZero: end };
    let mut returned = 0u32;
    // SAFETY: `range` is what this request reads, and there is no output but the count.
    let ok = unsafe {
        DeviceIoControl(
            raw as HANDLE,
            FSCTL_SET_ZERO_DATA,
            (&raw const range).cast(),
            size_of::<FILE_ZERO_DATA_INFORMATION>() as u32,
            core::ptr::null_mut(),
            0,
            &raw mut returned,
            core::ptr::null_mut(),
        )
    };
    if ok != 0 {
        return Ok(true);
    }
    let err = io::Error::last_os_error();
    // Some network shares make a file sparse and then know nothing of holes. In a less privileged container
    // Windows refuses this whatever the file lets the VMM do.
    match err.raw_os_error().map(|code| code as u32) {
        Some(ERROR_NOT_SUPPORTED | ERROR_INVALID_FUNCTION | ERROR_ACCESS_DENIED) => Ok(false),
        _ => Err(err),
    }
}

pub(super) fn host_counter_ticks() -> u64 {
    let mut ticks = 0i64;
    // SAFETY: a valid place for the count. The call can't fail on a Windows we run on.
    unsafe { QueryPerformanceCounter(&raw mut ticks) };
    ticks as u64
}

pub(super) fn counter_ticks_to_ns(ticks: u64) -> u64 {
    static PER_SEC: OnceLock<u64> = OnceLock::new();
    let per_sec = *PER_SEC.get_or_init(|| {
        let mut freq = 0i64;
        // SAFETY: a valid place for the frequency.
        unsafe { QueryPerformanceFrequency(&raw mut freq) };
        u64::try_from(freq).ok().filter(|f| *f > 0).unwrap_or(10_000_000)
    });
    u64::try_from(u128::from(ticks) * NS_PER_SEC / u128::from(per_sec)).unwrap_or(u64::MAX)
}

pub(super) fn current_thread_cpu_ns() -> u64 {
    let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut created, mut ended, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: four valid places, and the pseudo handle of this thread.
    let ok = unsafe {
        GetThreadTimes(GetCurrentThread(), &raw mut created, &raw mut ended, &raw mut kernel, &raw mut user)
    };
    if ok == 0 {
        return 0;
    }
    filetime_units(kernel).saturating_add(filetime_units(user)).saturating_mul(FILETIME_UNIT_NS)
}

/// Keep Windows from running a vCPU's thread slowly to save power, as it may for a program in the
/// background.
pub(super) fn apply_vcpu_thread_qos() -> bool {
    let state = THREAD_POWER_THROTTLING_STATE {
        Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: 0,
    };
    // SAFETY: `state` is what this class of information is read from, for this thread only.
    unsafe {
        SetThreadInformation(
            GetCurrentThread(),
            ThreadPowerThrottling,
            (&raw const state).cast(),
            size_of::<THREAD_POWER_THROTTLING_STATE>() as u32,
        ) != 0
    }
}
