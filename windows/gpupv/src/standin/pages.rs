//! Memory for the stand-in's fences and allocations: plain pages, and sections that other processes can open.

use std::io;
use std::os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_ALL_ACCESS, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE,
    MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_NOACCESS, PAGE_READWRITE, PAGE_WRITECOMBINE,
    UnmapViewOfFile, VirtualAlloc, VirtualFree, VirtualProtect,
};

pub const PAGE: usize = 4096;
/// How far apart plain fences are.
const STEP: usize = 64;
const PLACES: usize = PAGE / STEP;

/// Pages of this process alone.
pub struct Pages {
    pub address: usize,
}

impl Pages {
    pub fn new(bytes: usize, write_combined: bool) -> io::Result<Self> {
        let protection = PAGE_READWRITE | if write_combined { PAGE_WRITECOMBINE } else { 0 };
        // SAFETY: new memory, wherever there is room.
        let at = unsafe { VirtualAlloc(std::ptr::null(), bytes, MEM_RESERVE | MEM_COMMIT, protection) };
        if at.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(Self { address: at.expose_provenance() })
        }
    }
}

impl Drop for Pages {
    fn drop(&mut self) {
        // SAFETY: from `VirtualAlloc`, and whoever has an address in it also has a hold of this.
        unsafe { VirtualFree(std::ptr::with_exposed_provenance_mut(self.address), 0, MEM_RELEASE) };
    }
}

/// Memory that another process can open too, by the handle.
pub struct Section {
    handle: OwnedHandle,
    pub address: usize,
}

impl Section {
    /// A new one, all zeroes.
    pub fn new(bytes: usize) -> io::Result<Self> {
        let bytes = bytes as u64;
        // SAFETY: no file, no attributes and no name.
        let handle = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                (bytes >> 32) as u32,
                bytes as u32,
                std::ptr::null(),
            )
        };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: made just now, for this to own.
        Self::mapped(unsafe { OwnedHandle::from_raw_handle(handle) })
    }

    /// Opens it once more. `handle` may be anything, as it comes from another process.
    pub fn by_handle(handle: BorrowedHandle<'_>) -> io::Result<Self> {
        Self::mapped(handle.try_clone_to_owned()?)
    }

    fn mapped(handle: OwnedHandle) -> io::Result<Self> {
        // SAFETY: an open handle. One that isn't a section's is refused.
        let view = unsafe { MapViewOfFile(handle.as_raw_handle(), FILE_MAP_ALL_ACCESS, 0, 0, 0) };
        if view.Value.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { handle, address: view.Value.expose_provenance() })
    }

    pub fn share(&self) -> io::Result<OwnedHandle> {
        self.handle.as_handle().try_clone_to_owned()
    }

    /// Keeps the page at `offset` from being used, so that what is before it ends there.
    pub fn close_page(&self, offset: usize) {
        let mut before = 0;
        // SAFETY: a page of this view, which holds nothing.
        unsafe {
            VirtualProtect(
                std::ptr::with_exposed_provenance(self.address + offset),
                PAGE,
                PAGE_NOACCESS,
                &mut before,
            )
        };
    }
}

impl Drop for Section {
    fn drop(&mut self) {
        let view = MEMORY_MAPPED_VIEW_ADDRESS { Value: std::ptr::with_exposed_provenance_mut(self.address) };
        // SAFETY: from `MapViewOfFile`, and whoever has an address in it also has a hold of this.
        unsafe { UnmapViewOfFile(view) };
    }
}

/// Where a fence's value is.
#[derive(Clone)]
pub struct Cell {
    pub address: usize,
    _memory: Arc<dyn std::any::Any + Send + Sync>,
}

impl Cell {
    /// The first eight bytes at `address`, which is in `memory`.
    pub fn new(address: usize, memory: Arc<dyn std::any::Any + Send + Sync>) -> Self {
        assert!(address.is_multiple_of(8));
        Self { address, _memory: memory }
    }

    fn value(&self) -> &AtomicU64 {
        // SAFETY: aligned, in memory that lives as long as this, and everybody uses it as a whole.
        unsafe { AtomicU64::from_ptr(std::ptr::with_exposed_provenance_mut(self.address)) }
    }

    pub fn get(&self) -> u64 {
        self.value().load(Ordering::SeqCst)
    }

    pub fn set(&self, value: u64) {
        self.value().store(value, Ordering::SeqCst);
    }

    /// Takes one, if there is one.
    pub fn take(&self) -> bool {
        self.value().try_update(Ordering::SeqCst, Ordering::SeqCst, |count| count.checked_sub(1)).is_ok()
    }
}

/// Plain fences share pages, and each takes the first free place, as Windows does it.
#[derive(Default)]
pub struct FencePlaces {
    pages: Vec<(Arc<Pages>, [bool; PLACES])>,
}

impl FencePlaces {
    pub fn take(&mut self) -> io::Result<Cell> {
        Ok(self.take_row(1)?.remove(0))
    }

    /// The first `count` free places that are one after the other.
    pub fn take_row(&mut self, count: usize) -> io::Result<Vec<Cell>> {
        for (pages, used) in &mut self.pages {
            let free =
                (0..=PLACES - count).find(|&first| used[first..first + count].iter().all(|used| !used));
            if let Some(first) = free {
                used[first..first + count].fill(true);
                let cell = |place| Cell::new(pages.address + place * STEP, Arc::clone(pages) as _);
                return Ok((first..first + count).map(cell).collect());
            }
        }
        self.pages.push((Arc::new(Pages::new(PAGE, false)?), [false; PLACES]));
        self.take_row(count)
    }

    pub fn give_back(&mut self, address: usize) {
        for (pages, used) in &mut self.pages {
            if (pages.address..pages.address + PAGE).contains(&address) {
                used[(address - pages.address) / STEP] = false;
            }
        }
    }
}
