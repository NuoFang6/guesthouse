// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The guest's picture, from its RAM into textures that another program can open.
//!
//! The PC's graphics card reads the picture where the guest drew it, so no processor copies a pixel. That
//! takes a view of the RAM that may be written to, as Windows makes no heap from one that may not. So the
//! view stays in here, and a viewer gets the textures alone.
//!
//! On a PC with no card Windows has a program in its place, which does copy with the processor.

use std::io;
use std::mem::ManuallyDrop;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use windows::Win32::Foundation::{GENERIC_ALL, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_UNKNOWN,
    DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1};
use windows::Win32::System::Memory::{
    FILE_MAP_READ, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, UnmapViewOfFile,
};
use windows::Win32::System::Threading::WaitForSingleObject;
use windows::core::Interface;

use super::{DRM_FORMAT_ABGR8888, DRM_FORMAT_XBGR8888, RamFbConfig};
use crate::os::{RawObject, new_notify_event};

/// What a view of a section starts at a multiple of, and what a heap's size is one of.
const GRANULE: usize = 64 * 1024;
/// A row in a buffer starts at a multiple of this for a copy, and is a multiple of the second long.
const ROW_START: usize = D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT as usize;
const ROW_LENGTH: u32 = D3D12_TEXTURE_DATA_PITCH_ALIGNMENT;
/// A copy takes a millisecond. A card that needs this long has hung, and Windows is about to restart it.
const PATIENCE: Duration = Duration::from_secs(2);

/// The card, and what it takes to have it copy.
pub(super) struct Gpu {
    device: ID3D12Device3,
    queue: ID3D12CommandQueue,
    commands: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    fence: ID3D12Fence,
    /// What the fence says after the last copy.
    copies: u64,
    over: OwnedHandle,
}

impl Gpu {
    /// The card with the most memory of its own, which is the one that viewers draw on (`Device` in
    /// `windows/screen/src/d3d.rs`).
    pub(super) fn new() -> io::Result<Self> {
        let mut cards = adapters()?;
        cards.sort_by_key(|(_, memory)| std::cmp::Reverse(*memory));
        let (card, _) = cards.first().ok_or_else(|| io::Error::other("Windows names no graphics card"))?;
        Self::on(card)
    }

    pub(super) fn on(card: &IDXGIAdapter1) -> io::Result<Self> {
        // SAFETY: Windows makes each of these and counts who uses it. Nothing here points to memory of ours.
        unsafe {
            let mut device: Option<ID3D12Device3> = None;
            D3D12CreateDevice(card, D3D_FEATURE_LEVEL_11_0, &mut device)?;
            let device = made(device)?;
            let kind = D3D12_COMMAND_LIST_TYPE_COPY;
            let queue =
                device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: kind, ..Default::default() })?;
            let commands: ID3D12CommandAllocator = device.CreateCommandAllocator(kind)?;
            let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, kind, &commands, None)?;
            list.Close()?;
            let fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
            Ok(Self { device, queue, commands, list, fence, copies: 0, over: new_notify_event()? })
        }
    }

    /// Have the card see the picture that starts `offset` bytes into guest RAM.
    ///
    /// # Safety
    /// `ram` must be a section that guest RAM is in, with all of the picture in it, a multiple of 64 KiB long.
    pub(super) unsafe fn picture(
        &self,
        ram: RawObject,
        offset: usize,
        cfg: &RamFbConfig,
    ) -> io::Result<Picture> {
        if !offset.is_multiple_of(4) || !cfg.stride.is_multiple_of(4) {
            return Err(io::Error::other("the guest's picture starts in the middle of a pixel"));
        }
        let start = offset & !(GRANULE - 1);
        let end = offset + cfg.stride as usize * cfg.height as usize;
        let size = (end - start).next_multiple_of(GRANULE);
        // SAFETY: Windows checks the section and the range. The view is its own mapping, apart from the one
        // that the rest of the VMM uses.
        let view = unsafe {
            MapViewOfFile(
                HANDLE(ram as _),
                FILE_MAP_READ | FILE_MAP_WRITE,
                (start as u64 >> 32) as u32,
                start as u32,
                size,
            )
        };
        let view = View(NonNull::new(view.Value.cast()).ok_or_else(io::Error::last_os_error)?);
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size as u64,
            Height: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER,
            ..flat()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        // SAFETY: the heap is all of a view of `size` bytes, which [`Picture`] keeps as long as both.
        let heap = unsafe {
            let heap: ID3D12Heap = self.device.OpenExistingHeapFromAddress(view.0.as_ptr().cast())?;
            let state = D3D12_RESOURCE_STATE_COPY_SOURCE;
            self.device.CreatePlacedResource(&heap, 0, &desc, state, None, &mut buffer)?;
            heap
        };
        Ok(Picture { buffer: made(buffer)?, _heap: heap, start: offset - start, cfg: *cfg, view })
    }

    /// A texture for pictures of this size and format.
    pub(super) fn texture(&self, width: u32, height: u32, fourcc: u32) -> io::Result<Texture> {
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: width.into(),
            Height: height,
            Format: format_of(fourcc),
            // Direct3D 11, which viewers use, opens no texture that can't be drawn to.
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS,
            ..flat()
        };
        let mut texture: Option<ID3D12Resource> = None;
        // SAFETY: no memory of ours is involved. The handle is a new one that nothing else owns.
        unsafe {
            let state = D3D12_RESOURCE_STATE_COMMON;
            let shared = D3D12_HEAP_FLAG_SHARED;
            self.device.CreateCommittedResource(&heap, shared, &desc, state, None, &mut texture)?;
            let texture = made(texture)?;
            let handle = self.device.CreateSharedHandle(&texture, None, GENERIC_ALL.0, None)?;
            Ok(Texture { texture, handle: OwnedHandle::from_raw_handle(handle.0) })
        }
    }

    /// Copy the picture as it is now, and wait for the end of that. After an error there may be no end to wait
    /// for, so neither this nor what was copied from may be freed: see [`Self::abandon`].
    pub(super) fn copy(&mut self, from: &Picture, to: &Texture) -> io::Result<()> {
        // SAFETY: the last copy is over, so its commands may be reset. Both ends are alive until this one is
        // over too, or else for good, as said above.
        unsafe {
            self.commands.Reset()?;
            self.list.Reset(&self.commands, None)?;
            self.write_commands(from, to);
            self.list.Close()?;
            self.queue.ExecuteCommandLists(&[Some(self.list.cast()?)]);
            self.copies += 1;
            self.queue.Signal(&self.fence, self.copies)?;
            let over = HANDLE(self.over.as_raw_handle());
            self.fence.SetEventOnCompletion(self.copies, over)?;
            if WaitForSingleObject(over, PATIENCE.as_millis() as u32) != WAIT_OBJECT_0 {
                return Err(io::Error::other("the graphics card doesn't answer"));
            }
            // A card that is taken away ends all waits.
            self.device.GetDeviceRemovedReason()?;
        }
        crate::os::take_event(self.over.as_raw_handle() as RawObject);
        Ok(())
    }

    /// Row for row, as a picture that starts anywhere, with rows of any length, can't be named as a whole.
    ///
    /// # Safety
    /// The list must be open, and what it names stay alive until the card is done with it.
    unsafe fn write_commands(&self, from: &Picture, to: &Texture) {
        let to = to.place();
        for row in 0..from.cfg.height {
            let at = from.start + row as usize * from.cfg.stride as usize;
            let before = (at % ROW_START / 4) as u32;
            let width = before + from.cfg.width;
            let source = D3D12_TEXTURE_COPY_LOCATION {
                pResource: ManuallyDrop::new(Some(from.buffer.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: (at - at % ROW_START) as u64,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: format_of(from.cfg.fourcc),
                            Width: width,
                            Height: 1,
                            Depth: 1,
                            RowPitch: (width * 4).next_multiple_of(ROW_LENGTH),
                        },
                    },
                },
            };
            let part = D3D12_BOX { left: before, top: 0, front: 0, right: width, bottom: 1, back: 1 };
            // SAFETY: the caller answers for the list and the resources. The row is in the buffer.
            unsafe { self.list.CopyTextureRegion(&to, 0, row, 0, &source, Some(&part)) };
            drop(ManuallyDrop::into_inner(source.pResource));
        }
        drop(ManuallyDrop::into_inner(to.pResource));
    }

    /// Let go of a card that may still be at a copy, with what that reads. The memory is lost until this
    /// process ends, which is better than having the card read what is somebody else's by then.
    pub(super) fn abandon(self, picture: Option<Picture>) {
        std::mem::forget((self, picture));
    }
}

/// Every card that Windows names, and how much memory of its own it has.
pub(super) fn adapters() -> io::Result<Vec<(IDXGIAdapter1, usize)>> {
    // SAFETY: Windows makes each of these and counts who uses it.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        let cards = (0..).map_while(|index| factory.EnumAdapters1(index).ok());
        cards.map(|card| Ok((card.clone(), card.GetDesc1()?.DedicatedVideoMemory))).collect()
    }
}

fn made<T>(it: Option<T>) -> io::Result<T> {
    it.ok_or_else(|| io::Error::other("Windows made nothing and gave no reason"))
}

/// What both kinds of resource have in common.
fn flat() -> D3D12_RESOURCE_DESC {
    let once = DXGI_SAMPLE_DESC { Count: 1, Quality: 0 };
    D3D12_RESOURCE_DESC { DepthOrArraySize: 1, MipLevels: 1, SampleDesc: once, ..Default::default() }
}

fn format_of(fourcc: u32) -> DXGI_FORMAT {
    match fourcc {
        DRM_FORMAT_XBGR8888 | DRM_FORMAT_ABGR8888 => DXGI_FORMAT_R8G8B8A8_UNORM,
        _ => DXGI_FORMAT_B8G8R8A8_UNORM,
    }
}

/// Our own mapping of the part of guest RAM that the picture is in.
struct View(NonNull<u8>);

// SAFETY: a mapping belongs to no thread, and is only read, with atomic loads.
unsafe impl Send for View {}

impl Drop for View {
    fn drop(&mut self) {
        // SAFETY: mapped by us, and nothing uses it any more.
        let _ = unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.0.as_ptr().cast() }) };
    }
}

/// The picture where the guest draws it.
pub(super) struct Picture {
    // Both go before the view that they are on.
    buffer: ID3D12Resource,
    _heap: ID3D12Heap,
    view: View,
    /// Where the picture starts in the view.
    start: usize,
    pub(super) cfg: RamFbConfig,
}

impl Picture {
    /// A number that is another one when the picture is. The processor reads all of it for that, and writes
    /// nothing. Four sums side by side, as each step has to wait for the one before it in the same sum. No step
    /// loses anything of the sum before it, so a single change is never missed.
    pub(super) fn hash(&self) -> u64 {
        const PRIME: u64 = 0x0000_0100_0000_01b3;
        let mut sums = [0xcbf2_9ce4_8422_2325_u64, 1, 2, 3];
        for row in 0..self.cfg.height as usize {
            // SAFETY: the row is in the view, as `Gpu::picture` was told, and starts at a whole pixel. The
            // guest may be writing to it, so each pixel is an atomic load.
            let pixels = unsafe {
                let first = self.view.0.as_ptr().add(self.start + row * self.cfg.stride as usize);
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

/// One that other programs can open by its handle.
pub(super) struct Texture {
    texture: ID3D12Resource,
    handle: OwnedHandle,
}

impl Texture {
    pub(super) fn handle(&self) -> RawObject {
        self.handle.as_raw_handle() as RawObject
    }

    fn place(&self) -> D3D12_TEXTURE_COPY_LOCATION {
        D3D12_TEXTURE_COPY_LOCATION {
            pResource: ManuallyDrop::new(Some(self.texture.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        }
    }
}
