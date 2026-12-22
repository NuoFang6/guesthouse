// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! POSIX-SHM backed guest physical RAM, zero-copy DMA slice resolution, Stage-2 mapping,
//! and macOS Stage-2 memory discard (`MADV_FREE_REUSABLE` + `MADV_FREE`).

use std::ffi::CString;
use std::io;
use std::os::fd::{BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::path::Path;
use std::ptr::NonNull;

use guesthouse_hvf_sys::HvError;

use crate::layout::{HOST_PAGE_SIZE, IPA_LIMIT, RAM_BASE};
use crate::traits::Stage2Mapper;

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use std::sync::Arc;

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use guesthouse_hvf_sys::{MemoryFlags, Vm};

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod resident;

const SHM_CREATE_RETRIES: usize = 8;
/// 2 MiB host virtual address alignment for guest RAM >= 2 MiB so HVF Stage-2 can form
/// superpage mappings and reduce kernel page-table overhead (`PERF-08`).
const SUPERPAGE_ALIGN: usize = 2 * 1024 * 1024;

/// Map `size` bytes of `raw_fd` with `MAP_SHARED`, aligning the host virtual address to
/// [`SUPERPAGE_ALIGN`] (2 MiB) whenever `size >= 2 MiB` via an atomic `PROT_NONE` reservation
/// + `MAP_FIXED` overlay + trim `munmap`, falling back cleanly to regular `mmap(NULL)`.
///
/// # Safety
/// `raw_fd` must be a valid open file descriptor sized to at least `size` bytes, and `size`
/// must be a non-zero multiple of `HOST_PAGE_SIZE`.
unsafe fn mmap_shared_aligned(raw_fd: RawFd, size: usize) -> *mut libc::c_void {
    if size >= SUPERPAGE_ALIGN
        && let Some(reserve_len) = size.checked_add(SUPERPAGE_ALIGN)
    {
        // SAFETY: anonymous `PROT_NONE` reservation of `size + 2 MiB` VA space.
        let reserve = unsafe {
            libc::mmap(
                core::ptr::null_mut(),
                reserve_len,
                libc::PROT_NONE,
                libc::MAP_PRIVATE | libc::MAP_ANON,
                -1,
                0,
            )
        };
        if reserve != libc::MAP_FAILED {
            let base = reserve as usize;
            let aligned = (base + SUPERPAGE_ALIGN - 1) & !(SUPERPAGE_ALIGN - 1);
            let lead = aligned - base;
            let trail_start = aligned + size;
            let trail = (base + reserve_len) - trail_start;

            // SAFETY: `[aligned, aligned + size)` lies strictly inside our `PROT_NONE`
            // reservation; `MAP_FIXED` atomically replaces only that subrange.
            let mapped = unsafe {
                libc::mmap(
                    aligned as *mut libc::c_void,
                    size,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_SHARED | libc::MAP_FIXED,
                    raw_fd,
                    0,
                )
            };
            if mapped != libc::MAP_FAILED {
                // SAFETY: `lead` and `trail` are page-aligned trim subranges outside `mapped`.
                unsafe {
                    if lead > 0 {
                        libc::munmap(reserve, lead);
                    }
                    if trail > 0 {
                        libc::munmap(trail_start as *mut libc::c_void, trail);
                    }
                }
                return mapped;
            }
            // SAFETY: `MAP_FIXED` failed; release the entire `PROT_NONE` reservation.
            unsafe {
                libc::munmap(reserve, reserve_len);
            }
        }
    }

    // SAFETY: fallback regular `MAP_SHARED` mapping when `< 2 MiB` or reservation fails.
    unsafe {
        libc::mmap(
            core::ptr::null_mut(),
            size,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED,
            raw_fd,
            0,
        )
    }
}

fn generate_random_u64() -> io::Result<u64> {
    let mut bytes = [0u8; 8];
    // SAFETY: 8-byte stack buffer is <= 256 bytes as required by `getentropy(2)`.
    if unsafe { libc::getentropy(bytes.as_mut_ptr().cast(), bytes.len()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(u64::from_ne_bytes(bytes))
}

/// Copy `dst.len()` bytes out of concurrently guest-accessible RAM at `src` using volatile
/// word/byte loads to prevent compiler double-fetch and data-race tearing.
///
/// # Safety
/// `src` must be valid for reads of `dst.len()` bytes and must not overlap `dst`.
pub(crate) unsafe fn volatile_copy_from_guest(mut src: *const u8, dst: &mut [u8]) {
    let mut dst_ptr = dst.as_mut_ptr();
    let mut rem = dst.len();
    while rem > 0 && !(src as usize).is_multiple_of(8) {
        // SAFETY: `rem > 0`; both pointers are valid for 1 byte.
        unsafe {
            *dst_ptr = core::ptr::read_volatile(src);
            src = src.add(1);
            dst_ptr = dst_ptr.add(1);
        }
        rem -= 1;
    }
    while rem >= 8 {
        // SAFETY: `src` is 8-byte aligned and valid for 8 bytes; `dst_ptr` may be unaligned.
        unsafe {
            let word = core::ptr::read_volatile(src.cast::<u64>());
            core::ptr::write_unaligned(dst_ptr.cast::<u64>(), word);
            src = src.add(8);
            dst_ptr = dst_ptr.add(8);
        }
        rem -= 8;
    }
    while rem > 0 {
        // SAFETY: `rem > 0`; both pointers are valid for 1 byte.
        unsafe {
            *dst_ptr = core::ptr::read_volatile(src);
            src = src.add(1);
            dst_ptr = dst_ptr.add(1);
        }
        rem -= 1;
    }
}

/// Copy `src.len()` bytes into concurrently guest-accessible RAM at `dst` using volatile
/// word/byte stores.
///
/// # Safety
/// `dst` must be valid for writes of `src.len()` bytes and must not overlap `src`.
pub(crate) unsafe fn volatile_copy_to_guest(src: &[u8], mut dst: *mut u8) {
    let mut src_ptr = src.as_ptr();
    let mut rem = src.len();
    while rem > 0 && !(dst as usize).is_multiple_of(8) {
        // SAFETY: `rem > 0`; both pointers are valid for 1 byte.
        unsafe {
            core::ptr::write_volatile(dst, *src_ptr);
            src_ptr = src_ptr.add(1);
            dst = dst.add(1);
        }
        rem -= 1;
    }
    while rem >= 8 {
        // SAFETY: `dst` is 8-byte aligned and valid for 8 bytes; `src_ptr` may be unaligned.
        unsafe {
            let word = core::ptr::read_unaligned(src_ptr.cast::<u64>());
            core::ptr::write_volatile(dst.cast::<u64>(), word);
            src_ptr = src_ptr.add(8);
            dst = dst.add(8);
        }
        rem -= 8;
    }
    while rem > 0 {
        // SAFETY: `rem > 0`; both pointers are valid for 1 byte.
        unsafe {
            core::ptr::write_volatile(dst, *src_ptr);
            src_ptr = src_ptr.add(1);
            dst = dst.add(1);
        }
        rem -= 1;
    }
}

/// Zero `len` bytes in concurrently guest-accessible RAM at `dst` using volatile stores.
///
/// # Safety
/// `dst` must be valid for writes of `len` bytes.
pub(crate) unsafe fn volatile_zero_guest(mut dst: *mut u8, mut len: usize) {
    while len > 0 && !(dst as usize).is_multiple_of(8) {
        // SAFETY: `len > 0`; `dst` is valid for 1 byte.
        unsafe {
            core::ptr::write_volatile(dst, 0);
            dst = dst.add(1);
        }
        len -= 1;
    }
    while len >= 8 {
        // SAFETY: `dst` is 8-byte aligned and valid for 8 bytes.
        unsafe {
            core::ptr::write_volatile(dst.cast::<u64>(), 0);
            dst = dst.add(8);
        }
        len -= 8;
    }
    while len > 0 {
        // SAFETY: `len > 0`; `dst` is valid for 1 byte.
        unsafe {
            core::ptr::write_volatile(dst, 0);
            dst = dst.add(1);
        }
        len -= 1;
    }
}

/// Read-only guest physical memory view used by instruction fetch and Stage-1 page-table walks.
pub trait GuestPhysReader: Send + Sync {
    /// Read `buf.len()` bytes starting at guest physical address `ipa`.
    /// Returns `true` if the entire range was readable, `false` otherwise.
    fn read_phys(&self, ipa: u64, buf: &mut [u8]) -> bool;
}

/// POSIX-SHM backed guest RAM region mapped at `base_ipa` (typically [`RAM_BASE`] = `0x4000_0000`).
///
/// The backing [`OwnedFd`] is retained for `SCM_RIGHTS` sharing with peer host processes
/// (such as `pvg-host`) while the POSIX SHM name is immediately unlinked to prevent leaks.
pub struct GuestMemory {
    fd: OwnedFd,
    ptr: NonNull<u8>,
    size: usize,
    base_ipa: u64,
}

// SAFETY: `GuestMemory` owns a valid `mmap(MAP_SHARED)` host mapping. Concurrent guest/host
// accesses use bounds-checked raw pointer copies without forming aliasing `&mut [u8]` references.
unsafe impl Send for GuestMemory {}
unsafe impl Sync for GuestMemory {}

impl GuestMemory {
    /// Allocate `size` bytes of 16 KiB aligned guest RAM backed by an anonymous POSIX SHM object
    /// at [`RAM_BASE`] (`0x4000_0000`).
    pub fn new(size: usize) -> io::Result<Self> {
        Self::new_shm(RAM_BASE, size)
    }

    /// Allocate `size` bytes of 16 KiB aligned guest RAM backed by an unlinked POSIX SHM object
    /// at `base_ipa`.
    pub fn new_shm(base_ipa: u64, size: usize) -> io::Result<Self> {
        validate_ram_layout(base_ipa, size)?;

        let mut last_err = io::Error::new(io::ErrorKind::AlreadyExists, "failed to allocate unique SHM name");
        for _ in 0..SHM_CREATE_RETRIES {
            let rnd = generate_random_u64()?;
            // 20-byte unpredictable name, well within macOS `PSHMNAMLEN` (31 bytes).
            let name = format!("/gh-{rnd:016x}");
            let cname = CString::new(name)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid SHM name"))?;

            // SAFETY: `cname` is a valid NUL-terminated C string; `shm_open` creates a new SHM fd.
            let raw_fd = unsafe {
                libc::shm_open(
                    cname.as_ptr(),
                    libc::O_RDWR | libc::O_CREAT | libc::O_EXCL,
                    0o600 as libc::c_uint,
                )
            };
            if raw_fd < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::AlreadyExists {
                    last_err = err;
                    continue;
                }
                return Err(err);
            }
            // SAFETY: `raw_fd` is a valid newly opened file descriptor.
            let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };

            // Immediately unlink the SHM name so no kernel entry leaks if the process terminates;
            // the open `OwnedFd` remains valid for `ftruncate`, `mmap`, and `SCM_RIGHTS`.
            // SAFETY: `cname` is a valid NUL-terminated C string.
            unsafe {
                libc::shm_unlink(cname.as_ptr());
            }

            // Set `FD_CLOEXEC` explicitly (macOS `shm_open` does not accept `O_CLOEXEC`).
            // SAFETY: `raw_fd` is open and owned by `fd`.
            if unsafe { libc::fcntl(raw_fd, libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
                return Err(io::Error::last_os_error());
            }

            return Self::from_fd_sized(fd, base_ipa, size);
        }
        Err(last_err)
    }

    /// Allocate `size` bytes of 16 KiB aligned guest RAM backed by an unlinked file in `run_dir`.
    pub fn new_in_dir(run_dir: &Path, base_ipa: u64, size: usize) -> io::Result<Self> {
        validate_ram_layout(base_ipa, size)?;

        let mut last_err = io::Error::new(io::ErrorKind::AlreadyExists, "failed to allocate unique RAM file");
        for _ in 0..SHM_CREATE_RETRIES {
            let rnd = generate_random_u64()?;
            let path = run_dir.join(format!("ram-{rnd:016x}.shm"));
            let cpath = CString::new(path.as_os_str().as_encoded_bytes())
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid path"))?;

            // SAFETY: `cpath` is a valid NUL-terminated path string.
            let raw_fd = unsafe {
                libc::open(
                    cpath.as_ptr(),
                    libc::O_RDWR | libc::O_CREAT | libc::O_EXCL | libc::O_CLOEXEC | libc::O_NOFOLLOW,
                    0o600 as libc::c_uint,
                )
            };
            if raw_fd < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::AlreadyExists {
                    last_err = err;
                    continue;
                }
                return Err(err);
            }
            // SAFETY: `raw_fd` is a valid newly opened file descriptor.
            let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };

            // SAFETY: unlink immediately so no file remains on crash while `fd` stays valid.
            unsafe {
                libc::unlink(cpath.as_ptr());
            }

            return Self::from_fd_sized(fd, base_ipa, size);
        }
        Err(last_err)
    }

    fn from_fd_sized(fd: OwnedFd, base_ipa: u64, size: usize) -> io::Result<Self> {
        let len_off = libc::off_t::try_from(size)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "RAM size overflows off_t"))?;
        let raw_fd = std::os::fd::AsRawFd::as_raw_fd(&fd);

        // SAFETY: `raw_fd` is open and writable.
        if unsafe { libc::ftruncate(raw_fd, len_off) } != 0 {
            return Err(io::Error::last_os_error());
        }

        // SAFETY: `raw_fd` is backed by `size` bytes; `MAP_SHARED` preserves shared visibility
        // across `SCM_RIGHTS` peers and supports `MADV_FREE_REUSABLE`, with 2 MiB VA alignment
        // for regions >= 2 MiB (`PERF-08`).
        let mapped = unsafe { mmap_shared_aligned(raw_fd, size) };
        if mapped == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let ptr = NonNull::new(mapped.cast::<u8>())
            .ok_or_else(|| io::Error::other("mmap returned null pointer"))?;
        if !(ptr.as_ptr() as usize).is_multiple_of(HOST_PAGE_SIZE) {
            // SAFETY: unmap misaligned mapping before returning error.
            unsafe {
                libc::munmap(ptr.as_ptr().cast(), size);
            }
            return Err(io::Error::other(format!(
                "mmap pointer {:p} is not aligned to {HOST_PAGE_SIZE} bytes",
                ptr.as_ptr()
            )));
        }

        Ok(Self { fd, ptr, size, base_ipa })
    }

    /// Base guest physical address of this RAM region.
    pub const fn base_ipa(&self) -> u64 {
        self.base_ipa
    }

    /// Exclusive end guest physical address of this RAM region.
    pub const fn end_ipa(&self) -> u64 {
        self.base_ipa + self.size as u64
    }

    /// Size of the guest RAM region in bytes.
    pub const fn size(&self) -> usize {
        self.size
    }

    /// Base host virtual address pointer (16 KiB aligned).
    pub const fn host_ptr(&self) -> *mut u8 {
        self.ptr.as_ptr()
    }

    /// Borrowed backing SHM file descriptor for `SCM_RIGHTS` sharing.
    pub fn fd(&self) -> BorrowedFd<'_> {
        std::os::fd::AsFd::as_fd(&self.fd)
    }

    /// Raw backing SHM file descriptor for `SCM_RIGHTS` sharing.
    pub fn as_raw_fd(&self) -> RawFd {
        std::os::fd::AsRawFd::as_raw_fd(&self.fd)
    }

    /// Map this RAM region into the active Hypervisor.framework VM at [`Self::base_ipa`].
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub fn map_into_vm(&self, vm: &Vm) -> Result<(), HvError> {
        // SAFETY: `self.ptr` is 16 KiB aligned and owned by `GuestMemory`; caller ensures
        // `GuestMemory` outlives the Stage-2 mapping (or unmaps before drop).
        unsafe { vm.map(self.ptr.as_ptr().cast(), self.base_ipa, self.size, MemoryFlags::READ_WRITE_EXEC) }
    }

    /// Unmap this RAM region from the active Hypervisor.framework VM.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub fn unmap_from_vm(&self, vm: &Vm) -> Result<(), HvError> {
        vm.unmap(self.base_ipa, self.size)
    }

    /// Validate that `[gpa, gpa + len)` lies completely within this RAM region and return
    /// the byte offset from [`Self::base_ipa`].
    #[inline]
    pub fn checked_offset(&self, gpa: u64, len: usize) -> Option<usize> {
        let off_u64 = gpa.checked_sub(self.base_ipa)?;
        let off = usize::try_from(off_u64).ok()?;
        let end = off.checked_add(len)?;
        if end <= self.size { Some(off) } else { None }
    }

    /// Resolve `[gpa, gpa + len)` into a host pointer and length for zero-copy `preadv`/`pwritev`
    /// or DMA scatter/gather operations.
    #[inline]
    pub fn resolve_slices(&self, gpa: u64, len: usize) -> Option<(*mut u8, usize)> {
        let off = self.checked_offset(gpa, len)?;
        // SAFETY: `off + len <= self.size` was verified above.
        let host = unsafe { self.ptr.as_ptr().add(off) };
        Some((host, len))
    }

    /// Copy `dst.len()` bytes out of guest RAM starting at `gpa`.
    pub fn read_bytes(&self, gpa: u64, dst: &mut [u8]) -> Option<()> {
        let (src, len) = self.resolve_slices(gpa, dst.len())?;
        if len == 0 {
            return Some(());
        }
        // SAFETY: `src` is valid for `len` bytes within the mmap, `dst` is non-overlapping
        // caller memory of length `len`.
        unsafe {
            volatile_copy_from_guest(src.cast_const(), dst);
        }
        Some(())
    }

    /// Copy `src.len()` bytes into guest RAM starting at `gpa`.
    pub fn write_bytes(&self, gpa: u64, src: &[u8]) -> Option<()> {
        let (dst, len) = self.resolve_slices(gpa, src.len())?;
        if len == 0 {
            return Some(());
        }
        // SAFETY: `dst` is valid for `len` bytes within the mmap, `src` is non-overlapping
        // caller memory of length `len`.
        unsafe {
            volatile_copy_to_guest(src, dst);
        }
        Some(())
    }

    /// Read a little-endian `u32` at `gpa`.
    pub fn read_u32_le(&self, gpa: u64) -> Option<u32> {
        let mut buf = [0u8; 4];
        self.read_bytes(gpa, &mut buf)?;
        Some(u32::from_le_bytes(buf))
    }

    /// Read a little-endian `u64` at `gpa`.
    pub fn read_u64_le(&self, gpa: u64) -> Option<u64> {
        let mut buf = [0u8; 8];
        self.read_bytes(gpa, &mut buf)?;
        Some(u64::from_le_bytes(buf))
    }

    /// Write a little-endian `u32` at `gpa`.
    pub fn write_u32_le(&self, gpa: u64, val: u32) -> Option<()> {
        self.write_bytes(gpa, &val.to_le_bytes())
    }

    /// Write a little-endian `u64` at `gpa`.
    pub fn write_u64_le(&self, gpa: u64, val: u64) -> Option<()> {
        self.write_bytes(gpa, &val.to_le_bytes())
    }

    /// Discard `[gpa, gpa + len)` back to the host OS using the macOS Stage-2 discard protocol:
    ///
    /// 1. Restrict to full 16 KiB host pages strictly inside `[gpa, gpa + len)`.
    /// 2. Query residency via `mach_vm_page_range_query()` and perform a single volatile byte read
    ///    on each resident page so pages only dirtied through Stage-2 enter this process's page
    ///    table and become cleanable (skipping non-resident pages to avoid faulting them in).
    /// 3. Issue `madvise(MADV_FREE_REUSABLE)` followed by `madvise(MADV_FREE)`.
    ///
    /// Returns `Some(discarded_bytes)` on valid bounds, or `None` if `[gpa, gpa + len)` lies
    /// outside guest RAM.
    pub fn discard_range(&self, gpa: u64, len: usize) -> Option<usize> {
        let off = self.checked_offset(gpa, len)?;
        let end_off = off + len;

        let page = HOST_PAGE_SIZE;
        let aligned_start = off.checked_next_multiple_of(page)?;
        let aligned_end = end_off - (end_off % page);
        if aligned_end <= aligned_start {
            return Some(0);
        }

        let aligned_len = aligned_end - aligned_start;
        // SAFETY: `aligned_start + aligned_len <= self.size`.
        let host_start = unsafe { self.ptr.as_ptr().add(aligned_start) };

        #[cfg(target_os = "macos")]
        {
            // SAFETY: `host_start` is 16 KiB aligned and valid for `aligned_len` bytes.
            unsafe {
                discard_darwin_pages(host_start, aligned_len, page);
            }
        }

        #[cfg(not(target_os = "macos"))]
        {
            let _ = host_start;
        }

        Some(aligned_len)
    }
}

impl GuestPhysReader for GuestMemory {
    fn read_phys(&self, ipa: u64, buf: &mut [u8]) -> bool {
        self.read_bytes(ipa, buf).is_some()
    }
}

impl Drop for GuestMemory {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` and `self.size` originated from `libc::mmap` in `from_fd_sized`.
        unsafe {
            libc::munmap(self.ptr.as_ptr().cast(), self.size);
        }
    }
}

fn validate_ram_layout(base_ipa: u64, size: usize) -> io::Result<()> {
    let page = HOST_PAGE_SIZE as u64;
    if size == 0 || !(size as u64).is_multiple_of(page) || !base_ipa.is_multiple_of(page) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "RAM base 0x{base_ipa:x} and size 0x{size:x} must be non-zero multiples of {HOST_PAGE_SIZE}"
            ),
        ));
    }
    let end = base_ipa
        .checked_add(size as u64)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "RAM IPA range overflow"))?;
    if end > IPA_LIMIT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("RAM end 0x{end:x} exceeds 40-bit IPA limit 0x{IPA_LIMIT:x}"),
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// macOS Mach page residency query + MADV_FREE_REUSABLE discard
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
const VM_PAGE_QUERY_PAGE_PRESENT: i32 = 0x0001;

#[cfg(target_os = "macos")]
unsafe extern "C" {
    static mach_task_self_: libc::mach_port_t;
    fn mach_vm_page_range_query(
        target_map: libc::mach_port_t,
        address: u64,
        size: u64,
        dispositions: u64,
        dispositions_count: *mut u64,
    ) -> libc::kern_return_t;
}

/// # Safety
/// `host` must be aligned to `page` and valid for `length` readable bytes in this process's
/// shared mapping (`length` must be a multiple of `page`).
#[cfg(target_os = "macos")]
unsafe fn discard_darwin_pages(host: *mut u8, length: usize, page: usize) {
    const QUERY_PAGES: usize = 1024;
    let mut disposition = [0i32; QUERY_PAGES];
    let mut done = 0usize;

    // SAFETY: `mach_task_self_` holds the current task's Mach send right (initialized by libSystem).
    let task = unsafe { mach_task_self_ };

    while done < length {
        let span = (length - done).min(QUERY_PAGES * page);
        let mut count = (span / page) as u64;
        // SAFETY: `done + span <= length`.
        let chunk_ptr = unsafe { host.add(done) };

        // SAFETY: `disposition` holds at least `count` `i32` entries; `count` is valid writable.
        let kr = unsafe {
            mach_vm_page_range_query(
                task,
                chunk_ptr as usize as u64,
                span as u64,
                disposition.as_mut_ptr() as usize as u64,
                &mut count,
            )
        };
        if kr == libc::KERN_SUCCESS {
            let n = (count as usize).min(QUERY_PAGES);
            for (i, &disp) in disposition[..n].iter().enumerate() {
                if (disp & VM_PAGE_QUERY_PAGE_PRESENT) != 0 {
                    // SAFETY: `i * page < span`, pulling the Stage-2 dirty page into this
                    // process's page table so `MADV_FREE_REUSABLE` cleans it.
                    let _ = unsafe { core::ptr::read_volatile(chunk_ptr.add(i * page)) };
                }
            }
        }
        done += span;
    }

    // SAFETY: `host..host+length` is a valid shared mmap range owned by `GuestMemory`.
    unsafe {
        libc::madvise(host.cast(), length, libc::MADV_FREE_REUSABLE);
        libc::madvise(host.cast(), length, libc::MADV_FREE);
    }
}

// ---------------------------------------------------------------------------
// Stage-2 Mapper implementations (live HVF + test tracker)
// ---------------------------------------------------------------------------

/// Live Hypervisor.framework [`Stage2Mapper`] backed by `hv_vm_map` / `hv_vm_unmap`.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub struct HvfStage2Mapper {
    vm: Arc<Vm>,
    ipa_limit: u64,
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
impl HvfStage2Mapper {
    pub fn new(vm: Arc<Vm>) -> Self {
        Self::with_ipa_limit(vm, IPA_LIMIT)
    }

    pub fn with_ipa_limit(vm: Arc<Vm>, ipa_limit: u64) -> Self {
        Self { vm, ipa_limit }
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
impl Stage2Mapper for HvfStage2Mapper {
    fn map(&self, host_ptr: *mut u8, ipa: u64, size: usize, writable: bool) -> Result<(), HvError> {
        let page = HOST_PAGE_SIZE as u64;
        if host_ptr.is_null()
            || size == 0
            || !(host_ptr as usize).is_multiple_of(HOST_PAGE_SIZE)
            || !ipa.is_multiple_of(page)
            || !(size as u64).is_multiple_of(page)
        {
            return Err(HvError::BadArgument);
        }
        let end = ipa.checked_add(size as u64).ok_or(HvError::BadArgument)?;
        if end > self.ipa_limit {
            return Err(HvError::BadArgument);
        }
        let flags = if writable { MemoryFlags::READ_WRITE } else { MemoryFlags::READ };
        // SAFETY: alignment and bounds validated; caller upholds backing lifetime per `Stage2Mapper`.
        unsafe { self.vm.map(host_ptr.cast(), ipa, size, flags) }
    }

    fn unmap(&self, ipa: u64, size: usize) -> Result<(), HvError> {
        let page = HOST_PAGE_SIZE as u64;
        if size == 0 || !ipa.is_multiple_of(page) || !(size as u64).is_multiple_of(page) {
            return Err(HvError::BadArgument);
        }
        self.vm.unmap(ipa, size)
    }
}

/// Entitlement-free [`Stage2Mapper`] that records map/unmap operations for unit tests.
pub struct FakeStage2Mapper {
    mappings: std::sync::Mutex<Vec<(usize, u64, usize, bool)>>,
    ipa_limit: u64,
}

impl Default for FakeStage2Mapper {
    fn default() -> Self {
        Self::with_ipa_limit(IPA_LIMIT)
    }
}

impl FakeStage2Mapper {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_ipa_limit(ipa_limit: u64) -> Self {
        Self { mappings: std::sync::Mutex::new(Vec::new()), ipa_limit }
    }

    /// Snapshot of currently active `(host_ptr_addr, ipa, size, writable)` mappings.
    pub fn mappings(&self) -> Vec<(usize, u64, usize, bool)> {
        self.mappings.lock().unwrap().clone()
    }
}

impl Stage2Mapper for FakeStage2Mapper {
    fn map(&self, host_ptr: *mut u8, ipa: u64, size: usize, writable: bool) -> Result<(), HvError> {
        let page = HOST_PAGE_SIZE as u64;
        if host_ptr.is_null() || size == 0 || !ipa.is_multiple_of(page) || !(size as u64).is_multiple_of(page)
        {
            return Err(HvError::BadArgument);
        }
        let end = ipa.checked_add(size as u64).ok_or(HvError::BadArgument)?;
        if end > self.ipa_limit {
            return Err(HvError::BadArgument);
        }
        let mut guard = self.mappings.lock().unwrap();
        for &(_, existing_ipa, existing_size, _) in guard.iter() {
            let existing_end = existing_ipa + existing_size as u64;
            if ipa < existing_end && end > existing_ipa {
                return Err(HvError::Exists);
            }
        }
        guard.push((host_ptr as usize, ipa, size, writable));
        Ok(())
    }

    fn unmap(&self, ipa: u64, size: usize) -> Result<(), HvError> {
        let mut guard = self.mappings.lock().unwrap();
        let pos = guard
            .iter()
            .position(|&(_, m_ipa, m_size, _)| m_ipa == ipa && m_size == size)
            .ok_or(HvError::BadArgument)?;
        guard.remove(pos);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shm_guest_memory_read_write_bounds_and_slices() {
        let size = 4 * HOST_PAGE_SIZE; // 64 KiB
        let mem = GuestMemory::new_shm(RAM_BASE, size).expect("POSIX SHM allocation");
        assert_eq!(mem.base_ipa(), RAM_BASE);
        assert_eq!(mem.size(), size);
        assert_eq!(mem.end_ipa(), RAM_BASE + size as u64);
        assert_eq!((mem.host_ptr() as usize) % HOST_PAGE_SIZE, 0);
        assert!(mem.as_raw_fd() >= 0);

        // Read/write bytes & unaligned little-endian values (exercising volatile head/word/tail paths).
        let payload = b"guesthouse-vmm-shm-test";
        mem.write_bytes(RAM_BASE + 0x101, payload).unwrap();
        let mut readback = vec![0u8; payload.len()];
        mem.read_bytes(RAM_BASE + 0x101, &mut readback).unwrap();
        assert_eq!(&readback, payload);

        mem.write_u64_le(RAM_BASE + 0x200, 0xdead_beef_cafe_babe).unwrap();
        assert_eq!(mem.read_u64_le(RAM_BASE + 0x200), Some(0xdead_beef_cafe_babe));

        // Zero-copy slice resolution.
        let (ptr, len) = mem.resolve_slices(RAM_BASE + 0x101, payload.len()).unwrap();
        assert_eq!(len, payload.len());
        // SAFETY: test holds exclusive access to `mem`.
        let slice = unsafe { core::slice::from_raw_parts(ptr, len) };
        assert_eq!(slice, payload);

        // Bounds checks: below base, past end, overflow.
        assert!(mem.read_bytes(RAM_BASE - 1, &mut [0u8; 4]).is_none());
        assert!(mem.write_bytes(RAM_BASE + size as u64 - 2, &[1, 2, 3, 4]).is_none());
        assert!(mem.resolve_slices(u64::MAX - 4, 8).is_none());
        assert!(mem.resolve_slices(RAM_BASE, size + 1).is_none());
    }

    #[test]
    fn guest_memory_rejects_unaligned_or_oversized_layout() {
        assert!(GuestMemory::new_shm(RAM_BASE, 0).is_err());
        assert!(GuestMemory::new_shm(RAM_BASE + 4096, HOST_PAGE_SIZE).is_err());
        assert!(GuestMemory::new_shm(RAM_BASE, 4096).is_err());
        assert!(GuestMemory::new_shm(IPA_LIMIT, HOST_PAGE_SIZE).is_err());
    }

    #[test]
    fn fake_stage2_mapper_enforces_configured_ipa_limit() {
        let mem = GuestMemory::new_shm(RAM_BASE, HOST_PAGE_SIZE).unwrap();
        let mapper = FakeStage2Mapper::with_ipa_limit(crate::layout::IpaLayout::IPA36.ipa_limit);
        let ok_ipa = crate::layout::IpaLayout::IPA36.pcie_mmio64_base;
        assert!(mapper.map(mem.host_ptr(), ok_ipa, HOST_PAGE_SIZE, true).is_ok());
        assert_eq!(
            mapper.map(mem.host_ptr(), crate::layout::IpaLayout::IPA36.ipa_limit, HOST_PAGE_SIZE, true),
            Err(HvError::BadArgument)
        );
    }

    #[test]
    fn discard_range_handles_resident_and_non_resident_pages_on_shm() {
        let size = 8 * HOST_PAGE_SIZE; // 128 KiB (8 × 16 KiB pages)
        let mem = GuestMemory::new_shm(RAM_BASE, size).expect("POSIX SHM allocation");

        // Dirty pages 1 and 2; leave pages 0, 3..7 untouched (non-resident).
        mem.write_u64_le(RAM_BASE + HOST_PAGE_SIZE as u64, 0x1122_3344_5566_7788).unwrap();
        mem.write_u64_le(RAM_BASE + 2 * HOST_PAGE_SIZE as u64, 0x8877_6655_4433_2211).unwrap();

        // Discard full range covering both resident and non-resident pages.
        let discarded = mem.discard_range(RAM_BASE, size).expect("valid range");
        assert_eq!(discarded, size);

        // Partial sub-page range discards 0 bytes without touching live neighbors.
        mem.write_u64_le(RAM_BASE, 0xaabb_ccdd_eeff_0011).unwrap();
        let partial = mem.discard_range(RAM_BASE + 128, 512).expect("valid sub-page range");
        assert_eq!(partial, 0);
        assert_eq!(mem.read_u64_le(RAM_BASE), Some(0xaabb_ccdd_eeff_0011));

        // Out-of-bounds discard returns None.
        assert!(mem.discard_range(RAM_BASE + size as u64, HOST_PAGE_SIZE).is_none());
    }

    #[test]
    fn file_backed_guest_memory_in_temp_dir() {
        let dir = tempfile::tempdir().unwrap();
        let mem = GuestMemory::new_in_dir(dir.path(), RAM_BASE, 2 * HOST_PAGE_SIZE).unwrap();
        mem.write_u32_le(RAM_BASE + 64, 0x1234_5678).unwrap();
        assert_eq!(mem.read_u32_le(RAM_BASE + 64), Some(0x1234_5678));
    }

    #[test]
    fn default_posix_shm_guest_memory_supports_shared_fd_mapping_and_discard() {
        let size = 4 * HOST_PAGE_SIZE;
        let mem = GuestMemory::new(size).expect("anonymous POSIX SHM allocation");
        assert_eq!(mem.base_ipa(), RAM_BASE);

        // Simulate a peer process mapping the shared SHM fd received via SCM_RIGHTS.
        // SAFETY: `mem.as_raw_fd()` is an open POSIX SHM fd sized to `size` bytes.
        let peer_ptr = unsafe {
            libc::mmap(
                core::ptr::null_mut(),
                size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                mem.as_raw_fd(),
                0,
            )
        };
        assert_ne!(peer_ptr, libc::MAP_FAILED);

        mem.write_u64_le(RAM_BASE + 0x40, 0xfeed_face_cafe_beef).unwrap();
        // SAFETY: `peer_ptr` maps the same `size`-byte SHM object as `mem`.
        let observed = unsafe { core::ptr::read_unaligned(peer_ptr.cast::<u8>().add(0x40).cast::<u64>()) };
        assert_eq!(u64::from_le(observed), 0xfeed_face_cafe_beef);

        // SAFETY: clean up peer test mapping.
        unsafe {
            libc::munmap(peer_ptr, size);
        }

        assert_eq!(mem.discard_range(RAM_BASE, size), Some(size));
    }

    #[test]
    fn shm_and_file_backed_guest_memory_set_fd_cloexec() {
        let shm_mem = GuestMemory::new_shm(RAM_BASE, 2 * HOST_PAGE_SIZE).unwrap();
        // SAFETY: `shm_mem.as_raw_fd()` is a live descriptor.
        let shm_flags = unsafe { libc::fcntl(shm_mem.as_raw_fd(), libc::F_GETFD) };
        assert!(shm_flags >= 0, "fcntl(F_GETFD) failed");
        assert_ne!(shm_flags & libc::FD_CLOEXEC, 0, "POSIX SHM guest RAM fd must have FD_CLOEXEC set");

        let dir = tempfile::tempdir().unwrap();
        let file_mem = GuestMemory::new_in_dir(dir.path(), RAM_BASE, 2 * HOST_PAGE_SIZE).unwrap();
        // SAFETY: `file_mem.as_raw_fd()` is a live descriptor.
        let file_flags = unsafe { libc::fcntl(file_mem.as_raw_fd(), libc::F_GETFD) };
        assert!(file_flags >= 0, "fcntl(F_GETFD) failed");
        assert_ne!(file_flags & libc::FD_CLOEXEC, 0, "file-backed guest RAM fd must have FD_CLOEXEC set");
    }

    #[test]
    fn fake_stage2_mapper_enforces_alignment_and_overlap() {
        let mapper = FakeStage2Mapper::new();
        let mem = GuestMemory::new_shm(RAM_BASE, 2 * HOST_PAGE_SIZE).unwrap();
        let ipa = crate::layout::PCIE_MMIO64_BASE;

        assert_eq!(mapper.map(mem.host_ptr(), ipa + 4096, HOST_PAGE_SIZE, true), Err(HvError::BadArgument));
        mapper.map(mem.host_ptr(), ipa, 2 * HOST_PAGE_SIZE, true).unwrap();
        assert_eq!(
            mapper.map(mem.host_ptr(), ipa + HOST_PAGE_SIZE as u64, HOST_PAGE_SIZE, true),
            Err(HvError::Exists)
        );
        assert_eq!(mapper.mappings().len(), 1);
        mapper.unmap(ipa, 2 * HOST_PAGE_SIZE).unwrap();
        assert!(mapper.mappings().is_empty());
    }

    #[test]
    fn guest_memory_superpage_2mib_alignment_and_shm_roundtrip() {
        let size = 4 * 1024 * 1024; // 4 MiB (>= 2 MiB superpage threshold)
        let mem = GuestMemory::new(size).expect("4 MiB POSIX SHM allocation");
        assert_eq!(
            (mem.host_ptr() as usize) % SUPERPAGE_ALIGN,
            0,
            "GuestMemory >= 2 MiB must be 2 MiB aligned (got {:p})",
            mem.host_ptr()
        );
        // Verify edges of the trimmed mapping are readable/writable, FD_CLOEXEC is set,
        // SCM_RIGHTS peer mapping sees writes, and discard_range succeeds cleanly.
        let flags = unsafe { libc::fcntl(mem.as_raw_fd(), libc::F_GETFD) };
        assert_ne!(flags & libc::FD_CLOEXEC, 0);
        mem.write_u64_le(RAM_BASE, 0x0102_0304_0506_0708).unwrap();
        mem.write_u64_le(RAM_BASE + size as u64 - 8, 0xfeed_face_dead_beef).unwrap();
        assert_eq!(mem.read_u64_le(RAM_BASE), Some(0x0102_0304_0506_0708));
        assert_eq!(mem.read_u64_le(RAM_BASE + size as u64 - 8), Some(0xfeed_face_dead_beef));
        assert_eq!(mem.discard_range(RAM_BASE, size), Some(size));
    }
}
