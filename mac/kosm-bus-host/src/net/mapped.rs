// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The rings' region as the net helper has it: another process made it and sent its descriptor.

use guesthouse_kosm_bus_proto::{
    KOSM_BUS_PAGE_SIZE, KOSM_NET_HDR_OFF, KosmNetHeader, KosmNetRingCtrl, KosmRingHdr,
};
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::ptr::NonNull;

/// Read-write `MAP_SHARED` view of a received anonymous POSIX SHM FD (`PROX_FDTYPE_PSHM`)
/// used by the out-of-process `NetHelperServer` without modifying `crate::shm::ShmRegion`.
pub(crate) struct MappedNetShm {
    _fd: OwnedFd,
    base: NonNull<u8>,
    size: usize,
}

// SAFETY: `MappedNetShm` owns its mapping and FD; concurrent guest/helper access to mapped
// headers and ring descriptors uses atomic operations or SPSC-synchronized raw pointers.
unsafe impl Send for MappedNetShm {}
unsafe impl Sync for MappedNetShm {}

impl MappedNetShm {
    /// Maps an already-validated `PROX_FDTYPE_PSHM` descriptor of exact size `expected_size`
    /// read-write without calling `ftruncate`.
    pub(crate) fn map_fd(fd: OwnedFd, expected_size: usize) -> io::Result<Self> {
        let page = KOSM_BUS_PAGE_SIZE as usize;
        if expected_size == 0 || !expected_size.is_multiple_of(page) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "mapped net SHM size must be non-zero and 16 KiB aligned",
            ));
        }
        // SAFETY: `fd` is a validated `PROX_FDTYPE_PSHM` descriptor of size `expected_size`;
        // the `MAP_SHARED` mapping is unmapped in `Drop`.
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                expected_size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let base = NonNull::new(ptr.cast::<u8>()).ok_or_else(|| {
            // SAFETY: `ptr` was returned by `mmap`.
            unsafe { libc::munmap(ptr, expected_size) };
            io::Error::other("mmap returned null")
        })?;
        Ok(Self { _fd: fd, base, size: expected_size })
    }

    #[inline]
    pub(crate) fn ptr_at(&self, offset: usize, len: usize) -> Option<*mut u8> {
        let end = offset.checked_add(len)?;
        if end > self.size {
            return None;
        }
        // SAFETY: `offset <= end <= self.size` within the mapped SHM region.
        Some(unsafe { self.base.as_ptr().add(offset) })
    }

    #[inline]
    pub(crate) fn ring_hdr_at(&self, offset: usize) -> &KosmRingHdr {
        assert!(offset.is_multiple_of(align_of::<KosmRingHdr>()));
        let ptr =
            self.ptr_at(offset, size_of::<KosmRingHdr>()).expect("KosmRingHdr offset out of SHM bounds");
        // SAFETY: `self.base` is page-aligned (16 KiB), `offset` is 8-byte aligned,
        // the region stays mapped for `&self`, and all runtime fields are atomics.
        unsafe { &*ptr.cast::<KosmRingHdr>() }
    }

    #[inline]
    pub(crate) fn net_ring_ctrl_at(&self, offset: usize) -> &KosmNetRingCtrl {
        assert!(offset.is_multiple_of(align_of::<KosmNetRingCtrl>()));
        let ptr = self
            .ptr_at(offset, size_of::<KosmNetRingCtrl>())
            .expect("KosmNetRingCtrl offset out of SHM bounds");
        // SAFETY: `self.base` is page-aligned, `offset` is 8-byte aligned, stays mapped for
        // `&self`, and all runtime fields are atomics.
        unsafe { &*ptr.cast::<KosmNetRingCtrl>() }
    }

    #[inline]
    #[allow(dead_code)]
    pub(crate) fn net_header(&self) -> &KosmNetHeader {
        let ptr = self
            .ptr_at(KOSM_NET_HDR_OFF as usize, size_of::<KosmNetHeader>())
            .expect("SHM region smaller than KosmNetHeader");
        // SAFETY: `self.base` is page-aligned (16 KiB >= 4 B), stays mapped for `&self`,
        // and all runtime fields are atomics.
        unsafe { &*ptr.cast::<KosmNetHeader>() }
    }
}

impl Drop for MappedNetShm {
    fn drop(&mut self) {
        // SAFETY: `self.base` and `self.size` were returned by `mmap`.
        unsafe {
            libc::munmap(self.base.as_ptr().cast(), self.size);
        }
    }
}
