// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What is in a shared region, once it is mapped: the same on every host.

use super::ShmRegion;
#[cfg(unix)]
use guesthouse_kosm_bus_proto::{KOSM_AUDIO_HDR_OFF, KosmAdminPage, KosmAudioHeader};
use guesthouse_kosm_bus_proto::{KOSM_NET_HDR_OFF, KosmNetHeader, KosmNetRingCtrl, KosmRingHdr};
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};

// A test can check which bytes went through the atomic copies without racing another writer.
#[cfg(test)]
thread_local! {
    static READ: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static WRITTEN: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Atomically copies `dst.len()` bytes from guest-writable SHM at `src` into `dst`
/// (`AtomicU64` for 8-byte aligned spans, `AtomicU8` for edges), avoiding data-race UB.
///
/// # Safety
/// `src` must point to at least `dst.len()` readable bytes inside a live mapped SHM region.
pub(crate) unsafe fn shm_read_bytes(src: *const u8, dst: &mut [u8]) {
    #[cfg(test)]
    READ.set(READ.get() + dst.len());
    let (mut s, mut d, mut len) = (src.cast_mut(), dst.as_mut_ptr(), dst.len());
    // SAFETY: Caller guarantees `src[..len]` is mapped SHM and `dst[..len]` is writable;
    // aligned middle loop checks 8-byte alignment before `AtomicU64` loads.
    unsafe {
        while len > 0 && !(s as usize).is_multiple_of(align_of::<AtomicU64>()) {
            *d = AtomicU8::from_ptr(s).load(Ordering::Relaxed);
            s = s.add(1);
            d = d.add(1);
            len -= 1;
        }
        while len >= size_of::<u64>() {
            let word = AtomicU64::from_ptr(s.cast::<u64>()).load(Ordering::Relaxed);
            std::ptr::write_unaligned(d.cast::<u64>(), word);
            s = s.add(size_of::<u64>());
            d = d.add(size_of::<u64>());
            len -= size_of::<u64>();
        }
        while len > 0 {
            *d = AtomicU8::from_ptr(s).load(Ordering::Relaxed);
            s = s.add(1);
            d = d.add(1);
            len -= 1;
        }
    }
}

/// Atomically copies `src.len()` bytes from `src` into guest-writable SHM at `dst`
/// (`AtomicU64` for 8-byte aligned spans, `AtomicU8` for edges), avoiding data-race UB.
///
/// # Safety
/// `dst` must point to at least `src.len()` writable bytes inside a live mapped SHM region.
pub(crate) unsafe fn shm_write_bytes(dst: *mut u8, src: &[u8]) {
    #[cfg(test)]
    WRITTEN.set(WRITTEN.get() + src.len());
    let (mut d, mut s, mut len) = (dst, src.as_ptr(), src.len());
    // SAFETY: Caller guarantees `dst[..len]` is mapped SHM and `src[..len]` is readable;
    // aligned middle loop checks 8-byte alignment before `AtomicU64` stores.
    unsafe {
        while len > 0 && !(d as usize).is_multiple_of(align_of::<AtomicU64>()) {
            AtomicU8::from_ptr(d).store(*s, Ordering::Relaxed);
            d = d.add(1);
            s = s.add(1);
            len -= 1;
        }
        while len >= size_of::<u64>() {
            let word = std::ptr::read_unaligned(s.cast::<u64>());
            AtomicU64::from_ptr(d.cast::<u64>()).store(word, Ordering::Relaxed);
            d = d.add(size_of::<u64>());
            s = s.add(size_of::<u64>());
            len -= size_of::<u64>();
        }
        while len > 0 {
            AtomicU8::from_ptr(d).store(*s, Ordering::Relaxed);
            d = d.add(1);
            s = s.add(1);
            len -= 1;
        }
    }
}

/// Atomically zeroes `len` bytes of guest-writable SHM starting at `dst` using
/// `Relaxed` atomic stores (`AtomicU64` / `AtomicU8`), avoiding data-race UB.
///
/// # Safety
/// `dst` must point to at least `len` writable bytes inside a live mapped SHM region.
pub(crate) unsafe fn shm_zero_bytes(dst: *mut u8, mut len: usize) {
    let mut d = dst;
    // SAFETY: Caller guarantees `dst[..len]` is mapped writable SHM; aligned middle
    // loop checks 8-byte alignment before `AtomicU64` stores.
    unsafe {
        while len > 0 && !(d as usize).is_multiple_of(align_of::<AtomicU64>()) {
            AtomicU8::from_ptr(d).store(0, Ordering::Relaxed);
            d = d.add(1);
            len -= 1;
        }
        while len >= size_of::<u64>() {
            AtomicU64::from_ptr(d.cast::<u64>()).store(0, Ordering::Relaxed);
            d = d.add(size_of::<u64>());
            len -= size_of::<u64>();
        }
        while len > 0 {
            AtomicU8::from_ptr(d).store(0, Ordering::Relaxed);
            d = d.add(1);
            len -= 1;
        }
    }
}

impl ShmRegion {
    /// Bytes read and written on this thread since the last call.
    #[cfg(test)]
    pub(crate) fn take_copy_counts() -> (usize, usize) {
        (READ.replace(0), WRITTEN.replace(0))
    }

    /// Returns a raw pointer to `[offset .. offset + len]` if entirely in bounds.
    #[inline]
    pub fn ptr_at(&self, offset: usize, len: usize) -> Option<*mut u8> {
        let end = offset.checked_add(len)?;
        if end > self.size {
            return None;
        }
        // SAFETY: `offset <= end <= self.size` within the mapped region.
        Some(unsafe { self.base.as_ptr().add(offset) })
    }

    /// Zeroes `[offset .. offset + len]` atomically (used for headers/admin pages while
    /// keeping unused data pages sparse/lazy-faulted).
    pub fn zero_range(&self, offset: usize, len: usize) {
        let ptr = self.ptr_at(offset, len).expect("zero_range offset+len exceeds SHM region");
        // SAFETY: `ptr` is valid for `len` writable bytes inside this mapping.
        unsafe { shm_zero_bytes(ptr, len) };
    }

    /// Borrows a `KosmRingHdr` at 8-byte-aligned `offset` inside this SHM region.
    ///
    /// # Panics
    /// Panics if `offset` is misaligned or `offset + sizeof(KosmRingHdr) > self.size`.
    #[inline]
    pub fn ring_hdr_at(&self, offset: usize) -> &KosmRingHdr {
        assert!(offset.is_multiple_of(align_of::<KosmRingHdr>()));
        let ptr =
            self.ptr_at(offset, size_of::<KosmRingHdr>()).expect("KosmRingHdr offset out of SHM bounds");
        // SAFETY: `self.base` is page-aligned (16 KiB), `offset` is 8-byte aligned,
        // the region stays mapped for `&self`, and all runtime fields are atomics.
        unsafe { &*ptr.cast::<KosmRingHdr>() }
    }

    /// Borrows `KosmAdminPage` at offset 0 of this SHM region.
    ///
    /// # Panics
    /// Panics if `self.size < sizeof(KosmAdminPage)`.
    #[inline]
    #[cfg(unix)]
    pub fn admin_page(&self) -> &KosmAdminPage {
        let ptr = self.ptr_at(0, size_of::<KosmAdminPage>()).expect("SHM region smaller than KosmAdminPage");
        // SAFETY: `self.base` is page-aligned (16 KiB >= 8 B), stays mapped for `&self`,
        // and all runtime fields are atomics.
        unsafe { &*ptr.cast::<KosmAdminPage>() }
    }

    /// Borrows `KosmNetHeader` at `KOSM_NET_HDR_OFF` (offset 0) inside a 16 MiB Net SHM slice.
    ///
    /// # Panics
    /// Panics if `self.size < sizeof(KosmNetHeader)`.
    #[inline]
    pub fn net_header(&self) -> &KosmNetHeader {
        let ptr = self
            .ptr_at(KOSM_NET_HDR_OFF as usize, size_of::<KosmNetHeader>())
            .expect("SHM region smaller than KosmNetHeader");
        // SAFETY: `self.base` is page-aligned (16 KiB >= 4 B), stays mapped for `&self`,
        // and all runtime fields are atomics.
        unsafe { &*ptr.cast::<KosmNetHeader>() }
    }

    /// Borrows `KosmNetRingCtrl` at 8-byte-aligned `offset` inside a Net SHM slice.
    ///
    /// # Panics
    /// Panics if `offset` is misaligned or out of SHM bounds.
    #[inline]
    pub fn net_ring_ctrl_at(&self, offset: usize) -> &KosmNetRingCtrl {
        assert!(offset.is_multiple_of(align_of::<KosmNetRingCtrl>()));
        let ptr = self
            .ptr_at(offset, size_of::<KosmNetRingCtrl>())
            .expect("KosmNetRingCtrl offset out of SHM bounds");
        // SAFETY: `self.base` is page-aligned, `offset` is 8-byte aligned, stays mapped for `&self`,
        // and all runtime fields are atomics.
        unsafe { &*ptr.cast::<KosmNetRingCtrl>() }
    }

    /// Borrows `KosmAudioHeader` at `KOSM_AUDIO_HDR_OFF` (offset 0) inside a 2 MiB Audio SHM slice.
    ///
    /// # Panics
    /// Panics if `self.size < sizeof(KosmAudioHeader)`.
    #[inline]
    #[cfg(unix)]
    pub fn audio_header(&self) -> &KosmAudioHeader {
        let ptr = self
            .ptr_at(KOSM_AUDIO_HDR_OFF as usize, size_of::<KosmAudioHeader>())
            .expect("SHM region smaller than KosmAudioHeader");
        // SAFETY: `self.base` is page-aligned (16 KiB >= 8 B), stays mapped for `&self`,
        // and all runtime fields are atomics.
        unsafe { &*ptr.cast::<KosmAudioHeader>() }
    }
}
