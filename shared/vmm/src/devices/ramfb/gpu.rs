// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The guest's picture, from its RAM into textures that another program can open.
//!
//! The PC's graphics card reads the picture where the guest drew it, so no processor copies a pixel. That
//! takes a view of the RAM that may be written to, as Windows makes no heap from one that may not. So the
//! view stays in here, and a viewer gets the textures alone.
//!
//! On a PC with no card Windows has a program in its place, which does copy with the processor.
//!
//! Direct3D brings the window system along, which a process has to be without to confine itself. So this
//! program isn't linked to it, and loads it when the first viewer comes.

use std::cmp::Reverse;
use std::ffi::c_void;
use std::io;
use std::mem::{ManuallyDrop, transmute};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::null_mut;

use windows::Win32::Foundation::{GENERIC_ALL, HANDLE};
use windows::Win32::Graphics::Direct3D::{D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_UNKNOWN,
    DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIAdapter1, IDXGIFactory1};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows::core::{GUID, HRESULT, Interface, PCSTR, PCWSTR, s, w};

use super::cards::{Card, Cards, Progress};
use super::view::View;
use super::{DRM_FORMAT_ABGR8888, DRM_FORMAT_XBGR8888};
use crate::os::{RawObject, new_notify_event, take_event};

/// A row in a buffer starts at a multiple of this for a copy, and is a multiple of the second long.
const ROW_START: usize = D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT as usize;
const ROW_LENGTH: u32 = D3D12_TEXTURE_DATA_PITCH_ALIGNMENT;

/// This PC's cards, by Direct3D 12.
pub struct Direct3D;

impl Cards for Direct3D {
    type Adapter = IDXGIAdapter1;
    type Card = Gpu;

    /// The one with the most memory of its own first, as that is the one that viewers draw on (`Device` in
    /// `windows/screen/src/d3d.rs`). One that finds itself on another tries the rest. The last is Windows' own
    /// program for PCs without a card.
    fn list(&self) -> io::Result<Vec<(String, IDXGIAdapter1)>> {
        // SAFETY: Windows makes each of these and counts who uses it.
        let mut cards = unsafe {
            let factory = new_factory()?;
            let cards = (0..).map_while(|index| factory.EnumAdapters1(index).ok());
            cards.map(|card| Ok((card.GetDesc1()?, card))).collect::<io::Result<Vec<_>>>()?
        };
        #[cfg(test)]
        super::test_card::keep_allowed(&mut cards)?;
        let software = |flags| flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0;
        cards.sort_by_key(|(desc, _)| (software(desc.Flags), Reverse(desc.DedicatedVideoMemory)));
        let name = |name: &[u16]| String::from_utf16_lossy(name).trim_end_matches('\0').to_string();
        Ok(cards.into_iter().map(|(desc, card)| (name(&desc.Description), card)).collect())
    }

    fn open(&self, card: &IDXGIAdapter1) -> io::Result<Gpu> {
        Gpu::on(card)
    }
}

/// A function of one of Windows' own libraries, which stays loaded.
pub(super) fn function(library: PCWSTR, name: PCSTR) -> io::Result<unsafe extern "system" fn() -> isize> {
    // SAFETY: both are literals that end in a zero.
    unsafe {
        let library = LoadLibraryExW(library, None, LOAD_LIBRARY_SEARCH_SYSTEM32)?;
        GetProcAddress(library, name).ok_or_else(io::Error::last_os_error)
    }
}

fn new_factory() -> io::Result<IDXGIFactory1> {
    type Create = unsafe extern "system" fn(*const GUID, *mut *mut c_void) -> HRESULT;
    let mut factory = null_mut();
    // SAFETY: the function is of this type in Windows' SDK, and gives an object of the interface asked for.
    unsafe {
        let create: Create = transmute(function(w!("dxgi.dll"), s!("CreateDXGIFactory1"))?);
        create(&IDXGIFactory1::IID, &mut factory).ok()?;
        Ok(IDXGIFactory1::from_raw(factory))
    }
}

fn new_device(card: &IDXGIAdapter1, device: &mut Option<ID3D12Device3>) -> io::Result<()> {
    type Create =
        unsafe extern "system" fn(*mut c_void, D3D_FEATURE_LEVEL, *const GUID, *mut *mut c_void) -> HRESULT;
    #[cfg(test)]
    super::test_card::check(card)?;
    let place = std::ptr::from_mut(device).cast();
    // SAFETY: the function is of this type in Windows' SDK, and puts an object of the interface asked for in
    // the place, which is empty and as large as a pointer to one.
    unsafe {
        let create: Create = transmute(function(w!("d3d12.dll"), s!("D3D12CreateDevice"))?);
        Ok(create(card.as_raw(), D3D_FEATURE_LEVEL_11_0, &ID3D12Device3::IID, place).ok()?)
    }
}

/// The card, and what it takes to have it copy.
pub struct Gpu {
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
    fn on(card: &IDXGIAdapter1) -> io::Result<Self> {
        // SAFETY: Windows makes each of these and counts who uses it. Nothing here points to memory of ours.
        unsafe {
            let mut device: Option<ID3D12Device3> = None;
            new_device(card, &mut device)?;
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

    /// Row for row, as a picture that starts anywhere, with rows of any length, can't be named as a whole.
    ///
    /// # Safety
    /// The list must be open, and what it names stay alive until the card is done with it.
    unsafe fn write_commands(&self, view: &View, from: &ID3D12Resource, to: &Texture) {
        let (cfg, to) = (view.cfg(), to.place());
        for row in 0..cfg.height {
            let at = view.start() + row as usize * cfg.stride as usize;
            let before = (at % ROW_START / 4) as u32;
            let width = before + cfg.width;
            let source = D3D12_TEXTURE_COPY_LOCATION {
                pResource: ManuallyDrop::new(Some(from.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: (at - at % ROW_START) as u64,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: format_of(cfg.fourcc),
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
}

impl Card for Gpu {
    type Picture = Picture;
    type Texture = Texture;

    unsafe fn picture(&self, view: &View) -> io::Result<Picture> {
        let (first, size) = view.memory();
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
        // SAFETY: the heap is all of a view of `size` bytes, which the caller keeps as long as both.
        let heap = unsafe {
            let heap: ID3D12Heap = self.device.OpenExistingHeapFromAddress(first.as_ptr().cast())?;
            let state = D3D12_RESOURCE_STATE_COPY_SOURCE;
            self.device.CreatePlacedResource(&heap, 0, &desc, state, None, &mut buffer)?;
            heap
        };
        Ok(Picture { buffer: made(buffer)?, _heap: heap })
    }

    fn texture(&self, width: u32, height: u32, fourcc: u32) -> io::Result<Texture> {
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

    fn handle(texture: &Texture) -> RawObject {
        texture.handle.as_raw_handle() as RawObject
    }

    unsafe fn copy(&mut self, view: &View, from: &Picture, to: &Texture) -> io::Result<()> {
        // SAFETY: the last copy is over, so its commands may be reset. The caller keeps all that this one uses
        // until it is over too.
        unsafe {
            self.commands.Reset()?;
            self.list.Reset(&self.commands, None)?;
            self.write_commands(view, &from.buffer, to);
            self.list.Close()?;
            let list = Some(self.list.cast()?);
            self.queue.ExecuteCommandLists(&[list]);
            self.copies += 1;
            // The last one may have been seen to be over a moment before Windows signaled it.
            take_event(self.event());
            // From here on there is a copy, so an error can't say that there is none. Windows only fails to
            // signal on a card that is lost, which `progress` finds out. Without the event it is asked anyway
            // when the next picture is due.
            let _ = self.queue.Signal(&self.fence, self.copies);
            let _ = self.fence.SetEventOnCompletion(self.copies, HANDLE(self.over.as_raw_handle()));
        }
        Ok(())
    }

    fn progress(&mut self) -> Progress {
        // SAFETY: no memory is passed.
        let (done, lost) =
            unsafe { (self.fence.GetCompletedValue(), self.device.GetDeviceRemovedReason().is_err()) };
        // The fence of a lost card says this, and all waits for it end.
        if lost || done == u64::MAX {
            return Progress::Lost;
        }
        if done < self.copies {
            return Progress::UnderWay;
        }
        take_event(self.event());
        Progress::Over
    }

    fn event(&self) -> RawObject {
        self.over.as_raw_handle() as RawObject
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

/// A view, as a buffer.
pub struct Picture {
    buffer: ID3D12Resource,
    _heap: ID3D12Heap,
}

/// One that other programs can open by its handle.
pub struct Texture {
    texture: ID3D12Resource,
    handle: OwnedHandle,
}

impl Texture {
    fn place(&self) -> D3D12_TEXTURE_COPY_LOCATION {
        D3D12_TEXTURE_COPY_LOCATION {
            pResource: ManuallyDrop::new(Some(self.texture.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        }
    }
}
