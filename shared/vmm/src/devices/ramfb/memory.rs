// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The guest's picture, from its RAM into memory that a viewer can read, `--frame-memory`. It is the way for a
//! VMM in a sandbox: Direct3D doesn't start there, and no handle can be put in a viewer from there.
//!
//! The processor copies each picture that differs from the last, and the viewer has its graphics card take it
//! from there. A viewer that was given only that memory sees nothing else of the guest's.

use std::io;
use std::ops::Range;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use guesthouse_frames_core::memory::{PLACE, PLACES, SIZE, VIEWERS};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Memory::{
    FILE_MAP_WRITE, MEM_COMMIT, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_READWRITE, UnmapViewOfFile,
    VirtualAlloc,
};

use super::cards::{Card, Cards, Progress};
use super::view::View;
use crate::os::{RawObject, new_notify_event, signal_event};

/// A section that whoever started this process made for its pictures, with all of it mapped.
pub struct FrameMemory {
    first: NonNull<u8>,
}

// SAFETY: a mapping belongs to no thread. Only `Copier` writes to it, and nothing here reads it.
unsafe impl Send for FrameMemory {}
// SAFETY: as above.
unsafe impl Sync for FrameMemory {}

impl FrameMemory {
    /// One that is smaller than the pictures may need is refused.
    pub fn map(section: &OwnedHandle) -> io::Result<Self> {
        // SAFETY: Windows checks the section and whether it is this large.
        let view = unsafe { MapViewOfFile(HANDLE(section.as_raw_handle()), FILE_MAP_WRITE, 0, 0, SIZE) };
        let first = NonNull::new(view.Value.cast()).ok_or_else(io::Error::last_os_error)?;
        Ok(Self { first })
    }

    /// The memory at `bytes`, with something behind it from here on. That stays until all who share it are
    /// gone, as Windows takes nothing back from a section.
    fn take(&self, bytes: Range<usize>) -> io::Result<NonNull<u8>> {
        assert!(bytes.start < bytes.end && bytes.end <= SIZE);
        // SAFETY: inside of our own mapping.
        let first = unsafe { self.first.add(bytes.start) };
        // SAFETY: it changes nothing of what is there already.
        let taken =
            unsafe { VirtualAlloc(Some(first.as_ptr().cast()), bytes.len(), MEM_COMMIT, PAGE_READWRITE) };
        if taken.is_null() { Err(io::Error::last_os_error()) } else { Ok(first) }
    }
}

impl Drop for FrameMemory {
    fn drop(&mut self) {
        // SAFETY: mapped by us, and nothing uses it any more.
        let _ = unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.first.as_ptr().cast() }) };
    }
}

/// The processor in the place of a card, for one viewer.
pub struct Processor {
    memory: Arc<FrameMemory>,
    /// The viewer's first place.
    first: usize,
    /// How many slots the viewer got so far. Each gets the next place, so a ring of three takes none that it may
    /// still have of the ring before.
    slots: Arc<AtomicUsize>,
    /// Always signaled, as a copy is over when it returns.
    over: Arc<OwnedHandle>,
}

impl Processor {
    #[cfg(test)]
    pub fn new(memory: FrameMemory) -> io::Result<Self> {
        Self::at(Arc::new(memory), 0)
    }

    /// One for each viewer that there may be. None draws where another's pictures are.
    pub fn for_each_viewer(memory: FrameMemory) -> io::Result<Vec<Self>> {
        let memory = Arc::new(memory);
        (0..VIEWERS).map(|viewer| Self::at(Arc::clone(&memory), viewer * PLACES)).collect()
    }

    fn at(memory: Arc<FrameMemory>, first: usize) -> io::Result<Self> {
        let over = new_notify_event()?;
        signal_event(over.as_raw_handle() as RawObject)?;
        Ok(Self { memory, first, slots: Arc::default(), over: Arc::new(over) })
    }
}

impl Cards for Processor {
    type Adapter = ();
    type Card = Copier;

    const GIVES_HANDLES: bool = false;

    fn list(&self) -> io::Result<Vec<(String, ())>> {
        Ok(vec![("the processor".to_string(), ())])
    }

    fn open(&self, (): &()) -> io::Result<Copier> {
        let Self { memory, first, slots, over } = self;
        let (memory, slots, over) = (Arc::clone(memory), Arc::clone(slots), Arc::clone(over));
        Ok(Copier { memory, first: *first, slots, over })
    }

    /// So the next one's first ring is where this one's was, and takes no memory besides.
    fn start_over(&self) {
        self.slots.store(0, Ordering::Relaxed);
    }
}

pub struct Copier {
    memory: Arc<FrameMemory>,
    first: usize,
    slots: Arc<AtomicUsize>,
    over: Arc<OwnedHandle>,
}

/// Where a slot is, and what is there of it.
pub struct Slot {
    at: usize,
    first: NonNull<u8>,
    size: usize,
}

// SAFETY: it points into the mapping, which is there for as long as the `Copier` that is given it.
unsafe impl Send for Slot {}

impl Card for Copier {
    type Picture = ();
    type Texture = Slot;

    unsafe fn picture(&self, _view: &View) -> io::Result<()> {
        Ok(())
    }

    fn texture(&self, width: u32, height: u32, _fourcc: u32) -> io::Result<Slot> {
        let size = width as usize * 4 * height as usize;
        if size == 0 || size > PLACE {
            return Err(io::Error::other(format!("there is no room for {width}x{height} pixels")));
        }
        let at = (self.first + self.slots.fetch_add(1, Ordering::Relaxed) % PLACES) * PLACE;
        Ok(Slot { at, first: self.memory.take(at..at + size)?, size })
    }

    /// Not a handle, but where the slot starts in the memory.
    fn handle(slot: &Slot) -> RawObject {
        slot.at as RawObject
    }

    unsafe fn copy(&mut self, view: &View, (): &(), to: &Slot) -> io::Result<()> {
        let cfg = view.cfg();
        if cfg.width as usize * 4 * cfg.height as usize > to.size {
            return Err(io::Error::other("the picture is larger than its slot"));
        }
        // SAFETY: there is room for it, that is this process's to write to, and nothing refers to it.
        unsafe { view.copy_to(to.first) };
        Ok(())
    }

    fn progress(&mut self) -> Progress {
        Progress::Over
    }

    fn event(&self) -> RawObject {
        self.over.as_raw_handle() as RawObject
    }
}
