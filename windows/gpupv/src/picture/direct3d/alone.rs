//! The screen's copy with no guest, for a try on a card. It makes a surface as a guest's Direct3D would, and has
//! it copied by [`Copies`] and the copier, with the same calls and the same limits as for a guest. What are other
//! processes there are threads of this one here, and what is a guest's memory is some of this process' own.
//!
//! What gets to the card, all of it by Direct3D 12 and from this process:
//!
//! 1. A device with one queue for copies, twice: one draws the surface, and the copier has its own.
//! 2. Once: a shared texture, and a buffer to write it from.
//! 3. For each copy: one copy to the texture, with another picture each time, so that one that does nothing isn't
//!    taken for right. Then the surface is opened by its handle if it isn't yet, and one copy goes from it to a
//!    buffer in the PC's memory. Each has a fence behind it.
//!
//! After the first thing that isn't right the card gets nothing more.

use std::os::windows::io::{AsHandle, BorrowedHandle, FromRawHandle, OwnedHandle};
use std::sync::Arc;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use guesthouse_messages::Status;
use guesthouse_messages::address::PAGE_SIZE;
use guesthouse_messages::standard::StandardSurface;
use windows::Win32::Foundation::GENERIC_ALL;
use windows::core::PCWSTR;
use windows_sys::Win32::System::Threading::SetEvent;

use super::super::copies::{Copies, Work};
use super::super::describe::describe;
use super::super::events::wait_for_any;
use super::super::log::Log;
use super::super::pages::{MOST_BYTES, Target, View, section};
use super::super::request::{Desktop, Onto};
use super::super::wire::FromProgram;
use super::super::{Backing, Copier, Point, Reply, ScreensCopies, Surface};
use super::keeper::PATIENCE;
pub use super::warp;
use super::*;
pub use crate::copier::wire::Screen;
use crate::copier::wire::bytes_in_rows;
use crate::copier::{
    self,
    local::{Holds, Local},
};
use crate::pipe::Kernel;
use crate::{Place, ProgramId, Vendor, Which, process};

/// The kind of surface that the kernel has a finished picture copied to, and its format.
const STAGING: u32 = 3;
const X8R8G8B8: u32 = 22;
/// What is everywhere that no copy may write to.
const GUARD: u8 = 0xA5;
/// The first copy has a device to start. More than all the limits in [`Copies`] together.
const LONGEST: Duration = Duration::from_secs(5 * PATIENCE.as_secs());

/// The PC's card by this maker, as a guest's program finds it, and its name. It's open only meanwhile.
pub fn card(vendor: Vendor, at: Option<Place>) -> std::result::Result<(Luid, String), String> {
    let (driver, card) = process::open(Which { kernel: Kernel::Windows, vendor, at })?;
    driver.close_adapter(card.adapter);
    Ok((card.luid, process::about(&card)))
}

/// Another one for each number, in rows without gaps. No two of its pixels are the same.
pub fn picture((width, height): (u32, u32), number: u32) -> Vec<u8> {
    let pixel = move |x: u32, y: u32| (x | y << 12).wrapping_add(number).wrapping_mul(0x9e37_79b9);
    let pixels = (0..height).flat_map(|y| (0..width).map(move |x| pixel(x, y)));
    pixels.flat_map(u32::to_le_bytes).collect()
}

/// In the place of a guest's program. Its work is always done.
struct Nobody {
    vendor: Vendor,
    card: Luid,
    /// The screen's surface.
    drawn: OwnedHandle,
    /// Its memory, and how much.
    memory: OwnedHandle,
    bytes: u64,
    copier: Arc<Local>,
}

impl Gpu for Nobody {
    fn vendor(&self) -> Vendor {
        self.vendor
    }

    fn luid(&self) -> Luid {
        self.card
    }

    fn program(&self) -> ProgramId {
        ProgramId::KERNEL
    }

    fn hold(&self, _allocation: u32) -> Option<Held> {
        None
    }

    fn allocations(&self) -> Vec<u32> {
        Vec::new()
    }

    fn read_start(&self, _held: &Held, _into: &mut [u8]) -> usize {
        0
    }

    fn share(&self, _held: &Held) -> std::result::Result<OwnedHandle, Status> {
        self.drawn.try_clone().map_err(|_| Status::NO_MEMORY)
    }

    fn point_after(&self, _queue: u32) -> std::result::Result<Point, Status> {
        let shared = self.memory.try_clone().map_err(|_| Status::NO_MEMORY)?;
        Ok(Point { fence: 0, shared: Arc::new(shared), value: 0 })
    }

    fn wake_at(&self, _point: &Point, event: BorrowedHandle<'_>) -> std::result::Result<(), Status> {
        // SAFETY: a live event of the caller's.
        unsafe { SetEvent(event.as_raw_handle()) };
        Ok(())
    }

    fn copier(&self) -> Option<Arc<dyn Copier>> {
        Some(Arc::clone(&self.copier) as _)
    }

    fn guest_memory(&self) -> Option<BorrowedHandle<'_>> {
        Some(self.memory.as_handle())
    }

    fn guest_offset(&self, address: u64, bytes: usize) -> Option<u64> {
        (address.checked_add(bytes as u64)? <= self.bytes).then_some(address)
    }

    fn tell(&self, bytes: &[u8]) {
        if let Some(FromProgram::Note(text)) = FromProgram::parse(bytes) {
            eprintln!("{text}");
        }
    }
}

/// A surface on the card with something drawn on it, and memory to have it copied to. Dropping it gives all of that
/// back, unless the card may still use it. Then it's there for as long as the process.
pub struct Alone {
    gpu: Arc<Nobody>,
    copies: Copies,
    source: Held,
    pages: Held,
    size: (u32, u32),
    view: View,
    /// What has to be in all of the memory after a copy.
    wanted: Vec<u8>,
    drawing: Drawing,
    /// How many pictures there were.
    pictures: u32,
    is_over: bool,
}

/// Direct3D on the card, twice: for the drawing and for the copier.
pub struct Started {
    on: Screen,
    vendor: Vendor,
    card: Luid,
    for_drawing: Direct3D,
    for_copier: copier::Started,
}

/// Starts it on this card and on no other, and asks nothing of that yet.
pub fn start(on: Screen) -> std::result::Result<Started, String> {
    let (vendor, card) = match on {
        Screen::Card(vendor, at) => (vendor, self::card(vendor, at)?.0),
        Screen::Warp => (Vendor::Amd, warp().map_err(|e| e.to_string())?),
    };
    let for_drawing = Direct3D::on(card).map_err(|e| format!("Direct3D doesn't start: {e}"))?;
    Ok(Started { on, vendor, card, for_drawing, for_copier: copier::start(on)? })
}

impl Alone {
    /// Each wait in here has a limit.
    pub fn new(started: Started, size: (u32, u32)) -> std::result::Result<Self, String> {
        Self::with(started, size, Arc::new(|| ScreensCopies::Made))
    }

    /// `holds` says what becomes of each copy.
    fn with(started: Started, size: (u32, u32), holds: Holds) -> std::result::Result<Self, String> {
        let Started { on, vendor, card, for_drawing, for_copier } = started;
        let (width, height) = size;
        // As the guest's kernel asks, with rows as long as the messages make them.
        let surface = StandardSurface {
            kind: STAGING,
            width,
            height,
            format: X8R8G8B8,
            pitch: width
                .saturating_mul(PIXEL as u32)
                .checked_next_multiple_of(256)
                .ok_or("it is too wide")?,
            refresh: (0, 0),
            source: 0,
        };
        let private_data: Arc<[u8]> = describe(vendor, &surface).ok_or("there is no such screen")?.into();
        let pitch = super::super::describe::row_length(vendor, &private_data).ok_or("no rows")?;
        let bytes = u64::from(pitch) * u64::from(height);
        if bytes > MOST_BYTES {
            return Err(format!("a screen of {width}x{height} is too large"));
        }
        let drawing = Drawing::with(for_drawing, size)?;
        let drawn = drawing.handle.try_clone().map_err(|e| e.to_string())?;

        // With a page before and one behind, and the others in the wrong order.
        let count = bytes.div_ceil(PAGE_SIZE);
        let bytes_there = (count + 2) * PAGE_SIZE;
        let memory = section(bytes_there).map_err(|e| format!("no memory: {e}"))?;
        let view = View::of(memory.as_handle()).map_err(|e| format!("no memory: {e}"))?;
        let copier = Local::on(on, Some(for_copier), holds, |state| eprintln!("{state}"));
        let copier = Arc::new(copier.map_err(|e| format!("no copier: {e}"))?);
        copier.is_ready()?;
        let gpu = Arc::new(Nobody { vendor, card, drawn, memory, bytes: bytes_there, copier });
        let source = Surface {
            private_data,
            resource_data: Arc::new([]),
            runtime_data: Arc::new([]),
            bytes,
            primary: true,
            rows: None,
            is_shareable: true,
            backing: Backing::Host { resource: 1, allocation: 1 },
        };
        let pages = Backing::Guest { pages: (1..=count).rev().map(|page| page * PAGE_SIZE).collect() };
        let pages = Held::new(Surface { primary: false, backing: pages, ..source.clone() }, Arc::new(()));
        let source = Held::new(source, Arc::new(()));

        Target::new(&*gpu, &pages, size)?;
        let wanted = vec![GUARD; bytes_there as usize];
        let log = Arc::new(Log::new(Arc::clone(&gpu) as _));
        let copies = Copies::new(Arc::clone(&gpu) as _, log, Arc::default())
            .map_err(|e| format!("no threads: {e}"))?;
        Ok(Self { gpu, copies, source, pages, size, view, wanted, drawing, pictures: 0, is_over: false })
    }

    /// Draws another picture, has it copied once, looks at all of the memory, and says how long the copy took.
    /// After an error the card gets nothing more from here, and the next call fails at once.
    pub fn copy(&mut self) -> std::result::Result<Duration, String> {
        if self.is_over {
            return Err("no copy was begun, as one before it failed".into());
        }
        self.is_over = true;
        self.draw()?;
        let took = self.copy_drawn()?;
        self.is_over = false;
        Ok(took)
    }

    fn draw(&mut self) -> std::result::Result<(), String> {
        self.pictures += 1;
        let picture = picture(self.size, self.pictures);
        self.drawing.draw(&picture)?;
        let target = Target::new(&*self.gpu, &self.pages, self.size)?;
        let row = self.size.0 as usize * PIXEL;
        for (y, pixels) in picture.chunks_exact(row).enumerate() {
            let mut done = 0;
            for (offset, bytes) in target.pieces(y * target.pitch, row) {
                self.wanted[offset as usize..][..bytes].copy_from_slice(&pixels[done..done + bytes]);
                done += bytes;
            }
        }
        Ok(())
    }

    fn copy_drawn(&mut self) -> std::result::Result<Duration, String> {
        self.memory().fill(GUARD);
        let (right, bottom) = (self.size.0 as i32, self.size.1 as i32);
        let from = Rectangle { left: 0, top: 0, right, bottom };
        let (source, target) = (self.source.clone(), self.pages.clone());
        let part = Part { queue: 0, source, target, from, to: (0, 0) };
        let target = Onto::Pages(Target::new(&*self.gpu, &self.pages, self.size)?);
        let (gives, answer) = channel();
        let begun = Instant::now();
        let reply = Reply::new(move |status| gives.send(status).unwrap_or(()));
        let started = self.copies.start(Work::Screen(Desktop { part, whole: self.size, target }), reply);
        started.map_err(|(status, _)| format!("no copy was begun: {:#x}", status.0))?;
        match answer.recv_timeout(LONGEST) {
            Ok(Some(Status::SUCCESS)) => {}
            Ok(status) => return Err(format!("the copy failed: {:#x}", status.map_or(0, |it| it.0))),
            Err(_) => return Err("the copy has no end".into()),
        }
        let took = begun.elapsed();
        self.look().map(|()| took)
    }

    /// Whether the picture is there, and nothing else was touched.
    fn look(&mut self) -> std::result::Result<(), String> {
        let there = self.memory().to_vec();
        match there.iter().zip(&self.wanted).position(|(is, wanted)| is != wanted) {
            None => Ok(()),
            Some(at) => Err(format!("{:#x} is at {at:#x}, and not {:#x}", there[at], self.wanted[at])),
        }
    }

    fn memory(&mut self) -> &mut [u8] {
        let bytes = self.wanted.len();
        let first = self.view.at(0, bytes).expect("the section is as long as that");
        // SAFETY: all of it is in the view, which lives as long as `self`. No copy is under way: each was waited
        // for, and one that the guest was told an error of writes nothing any more.
        unsafe { std::slice::from_raw_parts_mut(first, bytes) }
    }
}

/// A surface that others can open, on a device of its own, and what it's drawn with.
pub struct Drawing {
    direct3d: Direct3D,
    target: ID3D12Resource,
    /// How far its rows are apart, if it's a buffer.
    rows: Option<u32>,
    pub handle: OwnedHandle,
    buffer: ID3D12Resource,
    size: (u32, u32),
    pitch: usize,
}

const DRAWN: DXGI_FORMAT = DXGI_FORMAT_B8G8R8A8_UNORM;

impl Drawing {
    pub fn on(card: Luid, size: (u32, u32)) -> std::result::Result<Self, String> {
        Self::with(Direct3D::on(card).map_err(|e| format!("Direct3D doesn't start: {e}"))?, size)
    }

    /// The same with its rows in order, as a driver may make a screen's surface. That's a buffer to Direct3D.
    pub fn in_rows(card: Luid, size: (u32, u32), pitch: u32) -> std::result::Result<Self, String> {
        let direct3d = Direct3D::on(card).map_err(|e| format!("Direct3D doesn't start: {e}"))?;
        let bytes = bytes_in_rows(size, pitch).ok_or("no card copies such rows")?;
        let (target, handle) = direct3d.shared_buffer(bytes).map_err(NotRead::why)?;
        let buffer = direct3d.buffer(D3D12_HEAP_TYPE_UPLOAD, bytes as usize);
        let buffer = buffer.map_err(|e| format!("nothing to draw from: {e}"))?;
        Ok(Self { direct3d, target, rows: Some(pitch), handle, buffer, size, pitch: pitch as usize })
    }

    fn with(direct3d: Direct3D, size: (u32, u32)) -> std::result::Result<Self, String> {
        let (width, height) = size;
        let pitch = (width as usize * PIXEL).next_multiple_of(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT as usize);
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: width.into(),
            Height: height,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DRAWN,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS,
            ..Default::default()
        };
        let (shared, state) = (D3D12_HEAP_FLAG_SHARED, D3D12_RESOURCE_STATE_COMMON);
        let mut texture: Option<ID3D12Resource> = None;
        // SAFETY: Windows reads the descriptions during the calls. The handle is a new one that nothing else owns.
        let made = unsafe {
            (|| {
                direct3d.device.CreateCommittedResource(&heap, shared, &desc, state, None, &mut texture)?;
                let texture = made(texture.take())?;
                let handle =
                    direct3d.device.CreateSharedHandle(&texture, None, GENERIC_ALL.0, PCWSTR::null())?;
                let handle = OwnedHandle::from_raw_handle(handle.0);
                let buffer = direct3d.buffer(D3D12_HEAP_TYPE_UPLOAD, pitch * height as usize)?;
                Ok((texture, handle, buffer))
            })()
        };
        let (texture, handle, buffer) =
            made.map_err(|e: windows::core::Error| format!("no surface to copy: {e}"))?;
        Ok(Self { direct3d, target: texture, rows: None, handle, buffer, size, pitch })
    }

    /// Puts this picture on it. After an error it may not be called again.
    pub fn draw(&mut self, picture: &[u8]) -> std::result::Result<(), String> {
        let (width, height) = self.size;
        let row = width as usize * PIXEL;
        let mut first = std::ptr::null_mut();
        // SAFETY: the card is through with the buffer. It has room for `height` rows of `pitch` bytes, and at most
        // as many are written, each at most as long.
        let written = unsafe {
            self.buffer.Map(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }), Some(&mut first)).map(|()| {
                for (y, pixels) in picture.chunks_exact(row).take(height as usize).enumerate() {
                    let to = first.cast::<u8>().add(y * self.pitch);
                    to.copy_from_nonoverlapping(pixels.as_ptr(), row);
                }
                self.buffer.Unmap(0, None);
            })
        };
        written.map_err(|e| format!("nothing can be drawn: {e}"))?;
        let part = Rectangle { left: 0, top: 0, right: width as i32, bottom: height as i32 };
        let end = Event::new().map_err(|e| e.to_string())?;
        let from = in_rows(&self.buffer, (DRAWN, self.size, self.pitch as u32));
        let to = match self.rows {
            Some(pitch) => in_rows(&self.target, (DRAWN, self.size, pitch)),
            None => whole(&self.target),
        };
        // SAFETY: both are held here until the end, or for good if that doesn't come. Both are as large as the part.
        unsafe { self.direct3d.run((from, &part), (to, (0, 0)), &end) }?;
        let until = Instant::now() + PATIENCE;
        while !end.is_signaled() && Instant::now() < until {
            wait_for_any([&end].into_iter(), Some(until)).map_err(|e| e.to_string())?;
        }
        if !end.is_signaled() {
            // The card may still be at it, so what it uses stays for as long as the process.
            let Direct3D { device, queue, commands, list, .. } = &self.direct3d;
            std::mem::forget((device.clone(), queue.clone(), commands.clone(), list.clone()));
            std::mem::forget((self.target.clone(), self.buffer.clone()));
            return Err("the card doesn't get to the end of drawing the surface".into());
        }
        if self.direct3d.is_lost() { Err("the card was lost".into()) } else { Ok(()) }
    }
}

#[cfg(test)]
mod tests;
