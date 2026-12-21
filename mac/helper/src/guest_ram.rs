// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! The guest's memory, from the files QEMU hands over. With `guest_memory`, this is where the
//! process's `unsafe` is.
//!
//! QEMU's RAM is a shared memory object that QEMU made and nobody can open by name. Its forwarding
//! device sends the file of each range over the socket, and each is mapped here, shared, so that
//! this process and the guest see the same pages.

use crate::guest_memory::{GuestMemory, PAGE_BYTES, Range};
use crate::link::MESSAGE_BYTES;
use std::any::Any;
use std::io::{self, Read};
use std::mem;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Room for the one file a message may bring, in the form `recvmsg` wants: a header and an `int`.
const CONTROL_ROOM: usize = 64;

/// One range as QEMU names it.
pub struct Shared {
    pub guest_address: u64,
    pub length: u64,
    pub file_offset: u64,
    pub file: OwnedFd,
}

/// The mappings behind a [`GuestMemory`], unmapped when the last user of it has gone.
struct Mappings(Vec<(*mut libc::c_void, usize)>);

// SAFETY: the mappings are this value's alone, and it does nothing with them but unmap them.
unsafe impl Send for Mappings {}
// SAFETY: as above.
unsafe impl Sync for Mappings {}

impl Drop for Mappings {
    fn drop(&mut self) {
        for &(start, length) in &self.0 {
            // SAFETY: each pair came from `mmap` in `map`, and is unmapped once, here.
            unsafe { libc::munmap(start, length) };
        }
    }
}

/// Reads one message, and the file that came with it if one did.
pub fn receive(stream: &mut UnixStream) -> io::Result<([u8; MESSAGE_BYTES], Option<OwnedFd>)> {
    let mut message = [0u8; MESSAGE_BYTES];
    let mut control = [0u64; CONTROL_ROOM / 8];
    let mut part = libc::iovec { iov_base: message.as_mut_ptr().cast(), iov_len: MESSAGE_BYTES };
    // SAFETY: all zeroes is a valid `msghdr`, and the fields that matter are set below.
    let mut header: libc::msghdr = unsafe { mem::zeroed() };
    header.msg_iov = &raw mut part;
    header.msg_iovlen = 1;
    header.msg_control = control.as_mut_ptr().cast();
    header.msg_controllen = CONTROL_ROOM as _;

    let got = loop {
        // SAFETY: the header names one buffer of `MESSAGE_BYTES` bytes and a control buffer of
        // `CONTROL_ROOM`, both alive through the call.
        let got = unsafe { libc::recvmsg(stream.as_raw_fd(), &raw mut header, 0) };
        if got >= 0 {
            break got as usize;
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    };
    if got == 0 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }

    let mut file = None;
    // SAFETY: the kernel filled the control buffer the header names, and these calls walk it as
    // the header's length bounds it.
    let mut entry = unsafe { libc::CMSG_FIRSTHDR(&raw const header) };
    while !entry.is_null() {
        // SAFETY: `entry` is a control message inside the buffer, by the walk above.
        let (level, kind, length) =
            unsafe { ((*entry).cmsg_level, (*entry).cmsg_type, (*entry).cmsg_len as usize) };
        // SAFETY: only the length is computed, from a constant.
        let one_file = unsafe { libc::CMSG_LEN(mem::size_of::<libc::c_int>() as u32) } as usize;
        if level == libc::SOL_SOCKET && kind == libc::SCM_RIGHTS && length >= one_file {
            // SAFETY: a rights message of at least this length holds one descriptor, which may not
            // be aligned, and which is this process's to own from now on.
            let descriptor = unsafe { ptr::read_unaligned(libc::CMSG_DATA(entry).cast::<libc::c_int>()) };
            // SAFETY: the descriptor is open and nothing else holds it.
            let owned = unsafe { OwnedFd::from_raw_fd(descriptor) };
            // SAFETY: setting a flag on a descriptor this process owns.
            unsafe { libc::fcntl(owned.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
            file = file.or(Some(owned));
        }
        // SAFETY: the walk stays inside the control buffer the header names.
        entry = unsafe { libc::CMSG_NXTHDR(&raw const header, entry) };
    }
    // A stream may hand over less than a whole message at once. The file comes with the first byte.
    stream.read_exact(&mut message[got..])?;
    Ok((message, file))
}

/// Maps every range, and gives them back as guest memory that unmaps itself.
pub fn map(shared: Vec<Shared>) -> io::Result<GuestMemory> {
    let on_a_page = |value: u64| value.is_multiple_of(PAGE_BYTES);
    let mut mappings = Mappings(Vec::new());
    let mut ranges = Vec::new();
    for range in shared {
        let length = usize::try_from(range.length).ok().filter(|&length| length != 0);
        let offset = libc::off_t::try_from(range.file_offset).ok();
        let (Some(length), Some(offset)) = (length, offset) else {
            return Err(io::Error::other("a range of guest memory with no size, or one beyond all files"));
        };
        if !on_a_page(range.guest_address) || !on_a_page(range.length) || !on_a_page(range.file_offset) {
            return Err(io::Error::other(format!(
                "the range at {:#x} doesn't lie on the device's pages",
                range.guest_address
            )));
        }
        // A range past the file's end would map, and fail at first use. So it is refused here.
        let file_bytes = std::fs::File::from(range.file.try_clone()?).metadata()?.len();
        if range.file_offset.checked_add(range.length).is_none_or(|end| end > file_bytes) {
            return Err(io::Error::other(format!(
                "the range at {:#x} runs past the end of its file",
                range.guest_address
            )));
        }
        // SAFETY: a new shared mapping of a file QEMU handed over, at an address of the kernel's
        // choosing, touches nothing that exists. The range lies within the file, as just checked.
        let start = unsafe {
            libc::mmap(
                ptr::null_mut(),
                length,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                range.file.as_raw_fd(),
                offset,
            )
        };
        if start == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        mappings.0.push((start, length));
        ranges.push(Range {
            guest_address: range.guest_address,
            length: range.length,
            host_address: start.cast(),
        });
    }
    // SAFETY: each range was mapped just now, readable and writable, for its whole length, stays
    // mapped for as long as `mappings` lives, and no reference into it exists here.
    unsafe { GuestMemory::from_ranges(ranges, Box::new(mappings)) }.map_err(io::Error::other)
}

/// The shared memory backing BAR 2 (`KOSM_BAR_HOSTMEM`), mapped once from QEMU's `HOSTMEM`
/// descriptor and unmapped when the last holder drops.
#[derive(Clone)]
pub struct HostMem {
    shared: Arc<HostMemInner>,
}

struct HostMemInner {
    base: *mut u8,
    length: u64,
    gpa: AtomicU64,
    _owner: Box<dyn Any + Send + Sync>,
}

// SAFETY: the pointer is to memory kept mapped by `_owner` that any thread and the guest may touch.
unsafe impl Send for HostMemInner {}
// SAFETY: as above.
unsafe impl Sync for HostMemInner {}

impl HostMem {
    /// Maps a BAR 2 hostmem file descriptor of `length` bytes (`MAP_SHARED | PROT_READ | PROT_WRITE`).
    pub fn map(file: OwnedFd, length: u64) -> io::Result<Self> {
        let Some(len_usize) = usize::try_from(length).ok().filter(|&len| len != 0) else {
            return Err(io::Error::other("hostmem has no size, or exceeds address space"));
        };
        if !length.is_multiple_of(PAGE_BYTES) {
            return Err(io::Error::other(format!("hostmem size {length:#x} is not 16 KiB aligned")));
        }
        let file_bytes = std::fs::File::from(file.try_clone()?).metadata()?.len();
        if length > file_bytes {
            return Err(io::Error::other(format!(
                "hostmem size {length:#x} runs past the end of its file ({file_bytes:#x})"
            )));
        }
        // SAFETY: a new shared mapping of the shm descriptor QEMU handed over, verified to fit
        // within the backing file.
        let start = unsafe {
            libc::mmap(
                ptr::null_mut(),
                len_usize,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                0,
            )
        };
        if start == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let mappings = Mappings(vec![(start, len_usize)]);
        if !(start as u64).is_multiple_of(PAGE_BYTES) || (start as u64).checked_add(length).is_none() {
            return Err(io::Error::other("hostmem mapping is not page-aligned"));
        }
        Ok(Self {
            shared: Arc::new(HostMemInner {
                base: start.cast(),
                length,
                gpa: AtomicU64::new(0),
                _owner: Box::new(mappings),
            }),
        })
    }

    /// Zeroed memory of this process's own as a BAR 2 hostmem aperture, for tests.
    #[cfg(any(test, feature = "test-memory"))]
    pub fn for_test(length: u64) -> Self {
        use std::alloc::{Layout, alloc_zeroed, dealloc};
        struct Owned(*mut u8, Layout);
        // SAFETY: the allocation is owned solely by this value and freed once on drop.
        unsafe impl Send for Owned {}
        // SAFETY: as above.
        unsafe impl Sync for Owned {}
        impl Drop for Owned {
            fn drop(&mut self) {
                // SAFETY: allocated with this layout, freed once.
                unsafe { dealloc(self.0, self.1) };
            }
        }
        assert!(length > 0 && length.is_multiple_of(PAGE_BYTES));
        let layout = Layout::from_size_align(length as usize, PAGE_BYTES as usize).expect("a layout");
        // SAFETY: the layout has non-zero size.
        let start = unsafe { alloc_zeroed(layout) };
        assert!(!start.is_null());
        Self {
            shared: Arc::new(HostMemInner {
                base: start,
                length,
                gpa: AtomicU64::new(0),
                _owner: Box::new(Owned(start, layout)),
            }),
        }
    }

    pub fn len(&self) -> u64 {
        self.shared.length
    }

    pub fn is_empty(&self) -> bool {
        self.shared.length == 0
    }

    pub fn set_gpa(&self, gpa: u64) {
        self.shared.gpa.store(gpa, Ordering::Release);
    }

    pub fn gpa(&self) -> u64 {
        self.shared.gpa.load(Ordering::Acquire)
    }

    /// Resolves a `REGION_WINDOW` offset and size inside BAR 2, requiring 16 KiB alignment and
    /// bounds `[offset, offset + size) <= self.len()`.
    pub fn window_pointer(&self, offset: u64, size: u64) -> Option<*mut u8> {
        if size == 0 || !offset.is_multiple_of(PAGE_BYTES) || !size.is_multiple_of(PAGE_BYTES) {
            return None;
        }
        let end = offset.checked_add(size)?;
        if end > self.shared.length {
            return None;
        }
        // SAFETY: `[offset, end)` lies inside the mapped hostmem region.
        Some(unsafe { self.shared.base.add(offset as usize) })
    }

    /// Resolves a `REGION_GUEST` guest physical address inside BAR 2 when BAR 2 is mapped at a
    /// non-zero GPA and holds `[address, address + length)`.
    pub fn guest_pointer(&self, address: u64, length: u64) -> Option<*mut u8> {
        let gpa = self.gpa();
        if gpa == 0 || length == 0 {
            return None;
        }
        let end = address.checked_add(length)?;
        let bar_end = gpa.checked_add(self.shared.length)?;
        if address < gpa || end > bar_end {
            return None;
        }
        // SAFETY: `[address - gpa, address - gpa + length)` lies inside the mapped hostmem region.
        Some(unsafe { self.shared.base.add((address - gpa) as usize) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// A file of `bytes` bytes, as QEMU's memory object would be, deleted once it is open.
    fn file_of(bytes: u64) -> OwnedFd {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("pvg-host-ram-{}-{id}-{bytes}", std::process::id()));
        let mut file = std::fs::File::options().read(true).write(true).create_new(true).open(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        file.write_all(&vec![0; bytes as usize]).unwrap();
        file.into()
    }

    fn shared(length: u64, file_offset: u64, file_bytes: u64) -> Shared {
        Shared { guest_address: 0x4000_0000, length, file_offset, file: file_of(file_bytes) }
    }

    #[test]
    fn a_range_is_mapped_only_where_its_file_has_the_bytes() {
        assert!(map(vec![shared(2 * PAGE_BYTES, 0, 2 * PAGE_BYTES)]).is_ok());
        assert!(map(vec![shared(PAGE_BYTES, PAGE_BYTES, 2 * PAGE_BYTES)]).is_ok());
        for (length, offset) in
            [(3 * PAGE_BYTES, 0), (2 * PAGE_BYTES, PAGE_BYTES), (PAGE_BYTES, 2 * PAGE_BYTES)]
        {
            let refused =
                map(vec![shared(length, offset, 2 * PAGE_BYTES)]).err().map(|error| error.to_string());
            assert_eq!(
                refused.as_deref(),
                Some("the range at 0x40000000 runs past the end of its file"),
                "{length:#x} at {offset:#x}"
            );
        }
    }

    #[test]
    fn hostmem_maps_validates_window_and_resolves_gpa() {
        let hm = HostMem::map(file_of(4 * PAGE_BYTES), 4 * PAGE_BYTES).unwrap();
        assert_eq!(hm.len(), 4 * PAGE_BYTES);
        assert_eq!(hm.gpa(), 0);

        let base = hm.window_pointer(0, PAGE_BYTES).unwrap();
        let mid = hm.window_pointer(2 * PAGE_BYTES, 2 * PAGE_BYTES).unwrap();
        assert_eq!(mid as usize - base as usize, (2 * PAGE_BYTES) as usize);

        // Alignment and bounds checks for REGION_WINDOW.
        assert!(hm.window_pointer(0, 0).is_none());
        assert!(hm.window_pointer(4096, PAGE_BYTES).is_none());
        assert!(hm.window_pointer(0, 4096).is_none());
        assert!(hm.window_pointer(3 * PAGE_BYTES, 2 * PAGE_BYTES).is_none());
        assert!(hm.window_pointer(u64::MAX - PAGE_BYTES + 1, PAGE_BYTES).is_none());

        // GPA fallback requires a non-zero GPA and in-bounds address range.
        assert!(hm.guest_pointer(0x80_0000_0000, PAGE_BYTES).is_none());
        hm.set_gpa(0x80_0000_0000);
        assert_eq!(hm.gpa(), 0x80_0000_0000);
        let at_gpa = hm.guest_pointer(0x80_0000_0000 + PAGE_BYTES, PAGE_BYTES).unwrap();
        assert_eq!(at_gpa as usize - base as usize, PAGE_BYTES as usize);
        assert!(hm.guest_pointer(0x80_0000_0000 - PAGE_BYTES, PAGE_BYTES).is_none());
        assert!(hm.guest_pointer(0x80_0000_0000 + 3 * PAGE_BYTES, 2 * PAGE_BYTES).is_none());
        hm.set_gpa(0);
        assert!(hm.guest_pointer(0x80_0000_0000, PAGE_BYTES).is_none());

        // File shorter than requested size is rejected.
        assert!(HostMem::map(file_of(PAGE_BYTES), 2 * PAGE_BYTES).is_err());
        assert!(HostMem::map(file_of(2 * PAGE_BYTES), PAGE_BYTES + 4096).is_err());
    }
}
