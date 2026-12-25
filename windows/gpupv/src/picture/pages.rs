//! A surface in the guest's own pages, which the processor writes the screen's picture to.
//!
//! The guest names the pages and the sizes, and nothing ties them to each other. So all of it is checked before
//! anything is copied: the rows against how long the surface is and how many pages it has, and each page against
//! what is the guest's memory. That stays where it is for as long as this process has the section, whatever the
//! guest does with the surface meanwhile. If it uses the pages for something else, the picture lands there. The
//! kernel that says so is the one that owns all of that memory.

use std::io;
use std::os::windows::io::{AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle};
use std::ptr::{NonNull, copy_nonoverlapping, null};

use guesthouse_messages::address::PAGE_SIZE;
use guesthouse_messages::queue::Rectangle;
use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP, FILE_MAP_READ, FILE_MAP_WRITE, MEM_COMMIT, MEMORY_BASIC_INFORMATION,
    MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_READWRITE, UnmapViewOfFile, VirtualQuery,
};

use super::bounds::Size;
use super::describe::{InRows, row_length};
use super::{Backing, Gpu, Held};

/// Of a pixel in such a surface, always 32-bit colour with blue first.
pub const PIXEL: usize = 4;
const PAGE: usize = PAGE_SIZE as usize;
/// No larger screen is copied: 7680x4320.
pub const MOST_BYTES: u64 = 7680 * 4320 * PIXEL as u64;

/// All of the guest's memory, as this process sees it.
pub struct View {
    first: NonNull<u8>,
    bytes: u64,
}

// SAFETY: the view is the process's, whichever thread uses it or lets it go.
unsafe impl Send for View {}
// SAFETY: it gives out addresses and never changes. Who uses one says why that is right.
unsafe impl Sync for View {}

impl View {
    pub fn of(section: BorrowedHandle<'_>) -> io::Result<Self> {
        Self::with(section, FILE_MAP_READ | FILE_MAP_WRITE)
    }

    /// One that nobody may write to, as the handle is only good for reading.
    pub fn to_read(section: BorrowedHandle<'_>) -> io::Result<Self> {
        Self::with(section, FILE_MAP_READ)
    }

    fn with(section: BorrowedHandle<'_>, access: FILE_MAP) -> io::Result<Self> {
        // SAFETY: a new view of all of an open section, which Windows checks the handle for.
        let view = unsafe { MapViewOfFile(section.as_raw_handle(), access, 0, 0, 0) };
        let first = NonNull::new(view.Value.cast::<u8>()).ok_or_else(io::Error::last_os_error)?;
        let mut view = Self { first, bytes: 0 };
        loop {
            let mut region = MEMORY_BASIC_INFORMATION::default();
            // SAFETY: a place for the answer, which says what is at any address without touching that.
            let known = unsafe {
                let at = view.first.as_ptr().wrapping_add(view.bytes as usize);
                VirtualQuery(at.cast(), &mut region, size_of_val(&region))
            };
            let is_ours = region.AllocationBase == view.first.as_ptr().cast() && region.State == MEM_COMMIT;
            if known == 0 || !is_ours {
                return Ok(view);
            }
            view.bytes += region.RegionSize as u64;
        }
    }

    /// Where these bytes of the section are, if all of them are in it. Good for as long as the view is there.
    pub fn at(&self, offset: u64, bytes: usize) -> Option<*mut u8> {
        let end = offset.checked_add(bytes as u64)?;
        (end <= self.bytes).then(|| self.first.as_ptr().wrapping_add(offset as usize))
    }
}

impl Drop for View {
    fn drop(&mut self) {
        // SAFETY: a view of our own that nothing points into any more.
        unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.first.as_ptr().cast() }) };
    }
}

/// Memory that processes can share, full of zeros.
pub fn section(bytes: u64) -> io::Result<OwnedHandle> {
    let (high, low) = ((bytes >> 32) as u32, bytes as u32);
    // SAFETY: no attributes, no name and no file.
    let section =
        unsafe { CreateFileMappingW(INVALID_HANDLE_VALUE, null(), PAGE_READWRITE, high, low, null()) };
    if section.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a new handle that nothing else owns.
    Ok(unsafe { OwnedHandle::from_raw_handle(section) })
}

/// Rows of pixels in memory that the processor can read.
pub struct Rows {
    pub first: *const u8,
    /// From one row to the next.
    pub pitch: usize,
    /// Red comes first in each pixel, and blue third.
    pub has_red_first: bool,
    /// Direct3D's number for how the pixels are made up.
    pub format: i32,
}

/// The surface, once it's known that it can be written to.
#[derive(Debug, PartialEq, Eq)]
pub struct Target {
    /// Where in the section each of its pages is, in order.
    pages: Vec<u64>,
    pub size: Size,
    /// From one row to the next.
    pub pitch: usize,
}

impl Target {
    /// `size` is what its private data says. Says what is wrong with it if it can't be written to.
    pub fn new(gpu: &dyn Gpu, held: &Held, size: Size) -> Result<Self, String> {
        let Backing::Guest { pages } = &held.backing else { return Err("it's on the card".into()) };
        let pitch = row_length(gpu.vendor(), &held.private_data).ok_or("its rows have no length")?;
        let (width, height) = (u64::from(size.0), u64::from(size.1));
        if u64::from(pitch) < width * PIXEL as u64 || !(pitch as usize).is_multiple_of(PIXEL) {
            return Err(format!("{width} pixels don't fit in rows of {pitch} bytes"));
        }
        let bytes = u64::from(pitch) * height;
        if bytes > held.bytes || bytes > MOST_BYTES {
            return Err(format!("{height} rows of {pitch} bytes are too many for {:#x}", held.bytes));
        }
        let needed = bytes.div_ceil(PAGE_SIZE) as usize;
        let named = pages.get(..needed).ok_or_else(|| format!("{} pages of {needed}", pages.len()))?;
        let offsets: Option<Vec<u64>> = named.iter().map(|&page| gpu.guest_offset(page, PAGE)).collect();
        let pages = offsets.ok_or("one of its pages isn't the guest's memory")?;
        Ok(Self { pages, size, pitch: pitch as usize })
    }

    /// The pieces that `length` bytes from this one on are in: where in the section each is, and how long.
    pub fn pieces(&self, first: usize, length: usize) -> impl Iterator<Item = (u64, usize)> {
        let mut at = first;
        std::iter::from_fn(move || {
            let left = first + length - at;
            let into = at % PAGE;
            let piece = left.min(PAGE - into);
            let page = (piece > 0).then(|| self.pages[at / PAGE])?;
            at += piece;
            Some((page + into as u64, piece))
        })
    }

    /// Writes a part of a picture with its corner at `to`. The part has to be inside of the surface.
    ///
    /// # Safety
    ///
    /// `rows` has as many rows and pixels as `part`, and nothing writes there meanwhile.
    pub unsafe fn write(&self, view: &View, rows: &Rows, part: &Rectangle, to: (i32, i32)) -> io::Result<()> {
        let (width, height) = ((part.right - part.left) as usize, (part.bottom - part.top) as usize);
        let (left, top) = (to.0 as usize, to.1 as usize);
        assert!(left + width <= self.size.0 as usize && top + height <= self.size.1 as usize);
        for row in 0..height {
            let mut from = rows.first.wrapping_add(row * rows.pitch);
            for (offset, bytes) in self.pieces((top + row) * self.pitch + left * PIXEL, width * PIXEL) {
                let into = view.at(offset, bytes).ok_or_else(no_such_page)?;
                // SAFETY: the piece is a part of the row, as the caller says, and of the view, as `at` does. The two are
                // different memory. Pages and rows start at a multiple of a pixel.
                unsafe { copy_pixels(from, into, bytes, rows.has_red_first) };
                from = from.wrapping_add(bytes);
            }
        }
        Ok(())
    }
}

/// Copies whole pixels, with blue first after that.
///
/// # Safety
///
/// So many bytes are there at both, and the two are different memory. The guest may write to either meanwhile, and what
/// it reads then is its own matter: no reference is made to them.
unsafe fn copy_pixels(from: *const u8, into: *mut u8, bytes: usize, has_red_first: bool) {
    // SAFETY: as the caller says.
    unsafe {
        if has_red_first {
            for at in (0..bytes).step_by(PIXEL) {
                let [red, green, blue, rest] = from.add(at).cast::<[u8; PIXEL]>().read();
                into.add(at).cast::<[u8; PIXEL]>().write([blue, green, red, rest]);
            }
        } else {
            copy_nonoverlapping(from, into, bytes);
        }
    }
}

/// Writes a part of a picture to a surface that is in one piece, with its corner at `to`. `there` is how many bytes of
/// it there are. The sizes are the guest's, so all of it is checked before the first is written.
///
/// # Safety
///
/// So many bytes can be written at `first`, and `rows` has as many rows and pixels as `part`. The two are different
/// memory.
pub unsafe fn write_in_one_piece(
    (first, there): (*mut u8, u64),
    surface: &InRows,
    rows: &Rows,
    part: &Rectangle,
    to: (i32, i32),
) -> Result<(), String> {
    let place = place_of(surface, there, part, to);
    let (start, line, height) = place.ok_or_else(|| {
        let InRows { size: (width, high), pitch } = surface;
        format!("{part:?} at {to:?} isn't in the {there:#x} bytes of {width}x{high} in rows of {pitch}")
    })?;
    for row in 0..height {
        let from = rows.first.wrapping_add(row * rows.pitch);
        let into = first.wrapping_add(start + row * surface.pitch as usize);
        // SAFETY: the last row's end is inside of what is there, as was just found, and so are the others. The row is one
        // of the picture's, as the caller says.
        unsafe { copy_pixels(from, into, line, rows.has_red_first) };
    }
    Ok(())
}

/// Where in the surface the part's first row begins, how many bytes each has, and how many there are. `None` if any of it
/// is outside.
fn place_of(surface: &InRows, there: u64, part: &Rectangle, to: (i32, i32)) -> Option<(usize, usize, usize)> {
    let length = |from: i32, to: i32| u64::try_from(to.checked_sub(from)?).ok().filter(|&it| it > 0);
    let (width, height) = (length(part.left, part.right)?, length(part.top, part.bottom)?);
    let (left, top) = (u64::try_from(to.0).ok()?, u64::try_from(to.1).ok()?);
    let (pitch, pixel) = (u64::from(surface.pitch), PIXEL as u64);
    let (wide, high) = (u64::from(surface.size.0), u64::from(surface.size.1));
    if left.checked_add(width)? > wide || top.checked_add(height)? > high || wide * pixel > pitch {
        return None;
    }
    let end = (top + height - 1).checked_mul(pitch)?.checked_add((left + width) * pixel)?;
    if end > there {
        return None;
    }
    let start = top * pitch + left * pixel;
    Some((usize::try_from(start).ok()?, (width * pixel) as usize, height as usize))
}

/// A number for a picture's pixels, to compare with those of the guest's framebuffer: FNV-1a with 64 bits, over blue,
/// green and red of each, in rows from the top.
///
/// # Safety
///
/// `rows` has so many rows and pixels. Whoever writes there meanwhile makes the number wrong, and no more.
pub unsafe fn number_of(rows: &Rows, (width, height): Size) -> u64 {
    let mut row = vec![0u8; width as usize * PIXEL];
    (0..height as usize).fold(HASH_START, |hash, y| {
        let from = rows.first.wrapping_add(y * rows.pitch);
        // SAFETY: a row of the picture's, as the caller says, and ours is as long.
        unsafe { copy_pixels(from, row.as_mut_ptr(), row.len(), rows.has_red_first) };
        hash_of(hash, &row)
    })
}

pub const HASH_START: u64 = 0xcbf2_9ce4_8422_2325;

/// Goes on with the number for pixels, by some more of them.
pub fn hash_of(hash: u64, pixels: &[u8]) -> u64 {
    let with = |hash: u64, byte: u8| (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
    pixels
        .as_chunks::<PIXEL>()
        .0
        .iter()
        .fold(hash, |hash, &[blue, green, red, _]| with(with(with(hash, blue), green), red))
}

fn no_such_page() -> io::Error {
    io::Error::other("a page is past the end of the guest's memory")
}

#[cfg(test)]
mod tests;
