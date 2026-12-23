// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The guest's picture where the guest draws it.

use std::io;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU32, Ordering};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Memory::{
    FILE_MAP_READ, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, UnmapViewOfFile,
};

use super::RamFbConfig;
use crate::mem::volatile_copy_from_guest;
use crate::os::RawObject;

/// What a view of a section starts at a multiple of. Direct3D 12 also wants a heap's size to be one.
const GRANULE: usize = 64 * 1024;

/// A mapping of the part of guest RAM that a picture is in, apart from the one that the rest of the VMM uses.
pub struct View {
    first: NonNull<u8>,
    size: usize,
    /// Where the picture starts in it.
    start: usize,
    cfg: RamFbConfig,
}

// SAFETY: a mapping belongs to no thread, and is only read here, with atomic loads.
unsafe impl Send for View {}

impl View {
    /// Of the picture that starts `offset` bytes into guest RAM.
    ///
    /// # Safety
    /// `ram` must be a section that guest RAM is in, with all of the picture in it, a multiple of 64 KiB long.
    pub(super) unsafe fn new(ram: RawObject, offset: usize, cfg: &RamFbConfig) -> io::Result<Self> {
        if !offset.is_multiple_of(4) || !cfg.stride.is_multiple_of(4) {
            return Err(io::Error::other("the guest's picture starts in the middle of a pixel"));
        }
        let start = offset & !(GRANULE - 1);
        let end = offset + cfg.stride as usize * cfg.height as usize;
        let size = (end - start).next_multiple_of(GRANULE);
        // SAFETY: Windows checks the section and the range.
        let view = unsafe {
            MapViewOfFile(
                HANDLE(ram as _),
                FILE_MAP_READ | FILE_MAP_WRITE,
                (start as u64 >> 32) as u32,
                start as u32,
                size,
            )
        };
        let first = NonNull::new(view.Value.cast()).ok_or_else(io::Error::last_os_error)?;
        Ok(Self { first, size, start: offset - start, cfg: *cfg })
    }

    /// All of the mapping: whole granules, as a graphics card's driver wants them.
    pub(super) fn memory(&self) -> (NonNull<u8>, usize) {
        (self.first, self.size)
    }

    /// Where the picture starts in that.
    pub(super) fn start(&self) -> usize {
        self.start
    }

    pub(super) fn cfg(&self) -> &RamFbConfig {
        &self.cfg
    }

    /// Copy the picture with the processor, each row right after the one before it.
    ///
    /// # Safety
    /// There must be room for it at `to`, for this process to write to, that nothing else here refers to.
    pub(super) unsafe fn copy_to(&self, to: NonNull<u8>) {
        let length = self.cfg.width as usize * 4;
        for row in 0..self.cfg.height as usize {
            // SAFETY: the row is in the view, as `new` was told, and the caller answers for where it goes. The guest
            // may be writing to it, which these loads allow for.
            unsafe {
                let from = self.first.as_ptr().add(self.start + row * self.cfg.stride as usize);
                let to = std::slice::from_raw_parts_mut(to.as_ptr().add(row * length), length);
                volatile_copy_from_guest(from, to);
            }
        }
    }

    /// A number that is another one when the picture is. The processor reads all of it for that, and writes
    /// nothing. Four sums side by side, as each step has to wait for the one before it in the same sum. No step
    /// loses anything of the sum before it, so a single change is never missed.
    pub(super) fn hash(&self) -> u64 {
        const PRIME: u64 = 0x0000_0100_0000_01b3;
        let mut sums = [0xcbf2_9ce4_8422_2325_u64, 1, 2, 3];
        for row in 0..self.cfg.height as usize {
            // SAFETY: the row is in the view, as `new` was told, and starts at a whole pixel. The guest may be
            // writing to it, so each pixel is an atomic load.
            let pixels = unsafe {
                let first = self.first.as_ptr().add(self.start + row * self.cfg.stride as usize);
                std::slice::from_raw_parts(first.cast::<AtomicU32>(), self.cfg.width as usize)
            };
            let load = |pixel: &AtomicU32| u64::from(pixel.load(Ordering::Relaxed));
            let (eights, rest) = pixels.as_chunks::<8>();
            for eight in eights {
                for (sum, two) in sums.iter_mut().zip(eight.as_chunks::<2>().0) {
                    *sum = (*sum ^ (load(&two[0]) | load(&two[1]) << 32)).wrapping_mul(PRIME).rotate_left(23);
                }
            }
            for pixel in rest {
                sums[0] = (sums[0] ^ load(pixel)).wrapping_mul(PRIME).rotate_left(23);
            }
        }
        sums.iter().fold(0, |all, sum| (all ^ sum).wrapping_mul(PRIME).rotate_left(23))
    }
}

impl Drop for View {
    fn drop(&mut self) {
        // SAFETY: mapped by us, and nothing uses it any more.
        let _ = unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.first.as_ptr().cast() }) };
    }
}
