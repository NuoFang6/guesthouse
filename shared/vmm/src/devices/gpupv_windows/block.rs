// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Memory of this process that a guest's program finds where it had its own. The program has lost the card, but may be
//! in the middle of using what was there.

use std::alloc::{Layout, alloc_zeroed, dealloc};
use std::io::{self, ErrorKind};
use std::ptr::NonNull;

/// It's shown again and again, wherever the program looks. So it needs little of the PC's memory, which may be what
/// the program had to go for.
pub const BLOCK: u64 = 64 << 10;

/// Whole for Windows, and as large pages of the processor's are aligned.
#[repr(align(0x10000))]
struct Memory([u8; BLOCK as usize]);

const LAYOUT: Layout = Layout::new::<Memory>();

/// Only the guest touches it. As it's one program's alone, no other finds what that writes there.
pub struct Block(NonNull<u8>);

// SAFETY: nothing here ever reads or writes it. It's a place, and no thread's.
unsafe impl Send for Block {}

impl Block {
    /// With nothing but zeros.
    pub fn new() -> io::Result<Self> {
        // SAFETY: the layout has a size.
        let memory = unsafe { alloc_zeroed(LAYOUT) };
        NonNull::new(memory).map(Self).ok_or_else(|| ErrorKind::OutOfMemory.into())
    }

    pub fn address(&self) -> u64 {
        self.0.as_ptr().expose_provenance() as u64
    }
}

/// The guest may see nothing of it any more.
impl Drop for Block {
    fn drop(&mut self) {
        // SAFETY: made with this layout, and given back once.
        unsafe { dealloc(self.0.as_ptr(), LAYOUT) };
    }
}
