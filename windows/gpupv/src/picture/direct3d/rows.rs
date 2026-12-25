//! Surfaces that are plain rows of pixels, which Direct3D has as a buffer.
//!
//! A program's driver may put a screen's surface into memory with its rows in order. Direct3D has no texture like
//! that to share: it would lay out one of its own in another way. But it opens the memory as a buffer, if that was made
//! with what Direct3D writes about one ([`Direct3D::shared_buffer`] makes the model for that). How long the rows are it
//! doesn't know, and is told with each copy.

use std::os::windows::io::{AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle};

use guesthouse_messages::queue::Rectangle;
use windows::Win32::Foundation::{GENERIC_ALL, HANDLE};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::PCWSTR;

use super::{Direct3D, NotRead, buffer_of, in_rows, made};
use crate::copier::wire::bytes_in_rows;
use crate::picture::bounds::{Size, is_inside_both};
use crate::picture::events::Event;

/// All four bytes of a pixel go as they are, whether the fourth means anything or not.
const FORMAT: DXGI_FORMAT = DXGI_FORMAT_B8G8R8A8_UNORM;

/// A buffer with a picture in it, and nothing more.
#[derive(Debug)]
pub struct InRows {
    buffer: ID3D12Resource,
    pub size: Size,
    pub pitch: u32,
}

impl Direct3D {
    /// An error is about this one buffer, as long as the card is there.
    fn not(&self, what: &str, why: &windows::core::Error) -> NotRead {
        let why = format!("{what}: {why}");
        if self.is_lost() { NotRead::Failed(why) } else { NotRead::Refused(why) }
    }

    /// Makes a buffer that others can open.
    pub fn shared_buffer(&self, bytes: u64) -> Result<(ID3D12Resource, OwnedHandle), NotRead> {
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        self.share(&heap, &buffer_of(bytes)).map_err(|e| self.not("Direct3D makes no buffer to share", &e))
    }

    /// Makes a picture that others can open. It lies as Direct3D and the card's driver want it.
    pub fn shared_picture(&self, (width, height): Size) -> Result<(ID3D12Resource, OwnedHandle), NotRead> {
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: width.into(),
            Height: height,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: FORMAT,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS,
            ..Default::default()
        };
        self.share(&heap, &desc).map_err(|e| self.not("Direct3D makes no picture to share", &e))
    }

    fn share(
        &self,
        heap: &D3D12_HEAP_PROPERTIES,
        desc: &D3D12_RESOURCE_DESC,
    ) -> windows::core::Result<(ID3D12Resource, OwnedHandle)> {
        let (flags, state) = (D3D12_HEAP_FLAG_SHARED, D3D12_RESOURCE_STATE_COMMON);
        let mut new: Option<ID3D12Resource> = None;
        // SAFETY: Windows reads the descriptions during the calls. The handle is a new one that nothing else owns.
        unsafe {
            self.device.CreateCommittedResource(heap, flags, desc, state, None, &mut new)?;
            let new = made(new)?;
            let handle = self.device.CreateSharedHandle(&new, None, GENERIC_ALL.0, PCWSTR::null())?;
            Ok((new, OwnedHandle::from_raw_handle(handle.0)))
        }
    }

    /// Opens what has to be a buffer of exactly as many bytes as the picture has in such rows. That there is as much
    /// memory behind it is for the caller to check first.
    pub fn open_rows(&self, handle: BorrowedHandle<'_>, size: Size, pitch: u32) -> Result<InRows, NotRead> {
        let wrong = || NotRead::Refused(format!("no card copies {size:?} in rows of {pitch} bytes"));
        let bytes = bytes_in_rows(size, pitch).ok_or_else(wrong)?;
        let mut buffer: Option<ID3D12Resource> = None;
        // SAFETY: Windows checks what the handle is to, and makes a description of it. What is opened stays when the
        // handle is closed.
        let opened = unsafe {
            let opened = self.device.OpenSharedHandle(HANDLE(handle.as_raw_handle()), &mut buffer);
            opened.and_then(|()| made(buffer)).map(|buffer| (buffer.GetDesc(), buffer))
        };
        let (desc, buffer) = opened.map_err(|e| self.not("the surface doesn't open", &e))?;
        if desc.Dimension != D3D12_RESOURCE_DIMENSION_BUFFER || desc.Width != bytes {
            let (kind, there) = (desc.Dimension.0, desc.Width);
            return Err(NotRead::Refused(format!(
                "to Direct3D it is of kind {kind} and {there:#x} long, and not a buffer of {bytes:#x} bytes"
            )));
        }
        Ok(InRows { buffer, size, pitch })
    }

    /// [`Direct3D::start_read`] for a part of such a picture.
    pub fn start_read_rows(
        &mut self,
        source: &InRows,
        part: &Rectangle,
        end: &Event,
        may_go_on: impl FnOnce(&Self) -> bool,
    ) -> Result<(), NotRead> {
        let (width, height) = (part.right.saturating_sub(part.left), part.bottom.saturating_sub(part.top));
        let size = (width.max(0) as u32, height.max(0) as u32);
        if !is_inside_both(part, (0, 0), source.size, size) {
            return Err(NotRead::Refused("the part isn't inside of the surface".into()));
        }
        let from = in_rows(&source.buffer, (FORMAT, source.size, source.pitch));
        // SAFETY: the caller keeps the surface open until the end, or for good. It was opened only as a buffer with room
        // for all of its rows, and the part was just found to be inside them.
        unsafe { self.read_part((from, part), size, (FORMAT, FORMAT, false), end, may_go_on) }
    }
}
