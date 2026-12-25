//! Copies by Direct3D 12, from surfaces that it opens by their handles: to others, or to memory that the processor
//! reads.
//!
//! What it reads of a surface when it opens that is the guest's, so it isn't relied on. This is only ever done in a
//! jailed process, and never in the VMM.
//!
//! Windows' own part of it works in a jailed process, which may make no code at run time. A card's driver may need
//! more than the process of a guest's program has, so the screen's copies are made in a process of their own
//! (`copier.rs`).

use std::fmt::Display;
use std::mem::ManuallyDrop;
use std::os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle};

use guesthouse_messages::queue::Rectangle;
use windows::Win32::Foundation::{HANDLE, LUID};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::{DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIAdapter1, IDXGIFactory4};
use windows::core::{Interface, Result};

use super::bounds::{Size, is_inside_both};
use super::events::Event;
use super::pages::{PIXEL, Rows};
use super::{Gpu, Held, Part};
use crate::{Luid, late};

#[cfg(any(test, feature = "testing"))]
pub mod alone;
pub mod keeper;
pub mod rows;

/// Surfaces that stay open. A program that duplicates the screen has a few, and the screen two or three.
const MOST_OPEN: usize = 6;

/// A surface that is open, and what Direct3D says it is.
#[derive(Clone)]
pub struct Opened {
    surface: ID3D12Resource,
    pub(crate) size: Size,
    format: DXGI_FORMAT,
}

/// The card, and what it takes to have it copy.
pub struct Direct3D {
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    commands: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    fence: ID3D12Fence,
    /// What the fence says after the last copy.
    copies: u64,
    /// The one that was used last is the last.
    open: Vec<(Held, Opened)>,
    /// What the last read went to.
    read: Option<Read>,
    is_broken: bool,
}

/// Memory of the PC's that the card copies to and the processor reads. The next read takes it again.
struct Read {
    buffer: ID3D12Resource,
    bytes: usize,
    pitch: usize,
    format: DXGI_FORMAT,
    has_red_first: bool,
}

/// Why a picture wasn't read.
#[derive(Debug, PartialEq, Eq)]
pub enum NotRead {
    /// It's none that can be. The card has nothing to do with that.
    Refused(String),
    /// The card or its driver failed, or took too long.
    Failed(String),
}

impl NotRead {
    fn why(self) -> String {
        match self {
            Self::Refused(why) | Self::Failed(why) => why,
        }
    }
}

// SAFETY: Direct3D 12 and DXGI let any thread call what they make, and one at a time has this.
unsafe impl Send for Direct3D {}

/// Windows' own renderer, which works in software, and never a card of this PC's.
pub fn warp() -> Result<Luid> {
    // SAFETY: no memory is passed.
    let desc = unsafe {
        let factory: IDXGIFactory4 = late::factory()?;
        let adapter: IDXGIAdapter1 = factory.EnumWarpAdapter()?;
        adapter.GetDesc1()?
    };
    assert!(desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0);
    Ok(Luid { low: desc.AdapterLuid.LowPart, high: desc.AdapterLuid.HighPart })
}

impl Direct3D {
    /// An error names the call that failed.
    pub fn on(card: Luid) -> std::result::Result<Self, String> {
        fn named<T, E: Display>(
            call: &str,
            result: std::result::Result<T, E>,
        ) -> std::result::Result<T, String> {
            result.map_err(|e| format!("{call}: {e}"))
        }
        let luid = LUID { LowPart: card.low, HighPart: card.high };
        // SAFETY: Windows makes each of these and counts who uses it. Nothing here points to memory of ours but
        // the place for the device.
        unsafe {
            let factory: IDXGIFactory4 = named("CreateDXGIFactory1", late::factory())?;
            let card: IDXGIAdapter1 = named("EnumAdapterByLuid", factory.EnumAdapterByLuid(luid))?;
            // The tests here never draw on a card of the PC's, but for the one step that is asked for by its name.
            #[cfg(test)]
            assert!(
                std::env::var("GUESTHOUSE_GPU_STEP").is_ok_and(|step| step == "screen")
                    || card.GetDesc1().unwrap().Flags
                        & windows::Win32::Graphics::Dxgi::DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32
                        != 0
            );
            let device: ID3D12Device = named("D3D12CreateDevice", late::device(&card))?;
            let kind = D3D12_COMMAND_LIST_TYPE_COPY;
            let desc = D3D12_COMMAND_QUEUE_DESC { Type: kind, ..Default::default() };
            let queue = named("CreateCommandQueue", device.CreateCommandQueue(&desc))?;
            let commands: ID3D12CommandAllocator =
                named("CreateCommandAllocator", device.CreateCommandAllocator(kind))?;
            let list: ID3D12GraphicsCommandList =
                named("CreateCommandList", device.CreateCommandList(0, kind, &commands, None))?;
            named("Close", list.Close())?;
            let fence = named("CreateFence", device.CreateFence(0, D3D12_FENCE_FLAG_NONE))?;
            let (open, read, is_broken) = (vec![], None, false);
            Ok(Self { device, queue, commands, list, fence, copies: 0, open, read, is_broken })
        }
    }

    /// It can't be used any more, and nothing of it is under way.
    pub fn is_lost(&self) -> bool {
        // SAFETY: no memory is passed.
        self.is_broken || unsafe { self.device.GetDeviceRemovedReason() }.is_err()
    }

    /// Starts a copy, which signals `end` when it is over, also if the card is lost on the way. The last one
    /// has to be over. After an error nothing is under way.
    pub fn start(&mut self, gpu: &dyn Gpu, part: &Part, end: &Event) -> std::result::Result<(), String> {
        let source = self.open(gpu, &part.source).map_err(|e| format!("the source doesn't open: {e}"))?;
        let target = self.open(gpu, &part.target).map_err(|e| format!("the target doesn't open: {e}"))?;
        // It copies pixels as they are, and only between surfaces with the same ones, as Direct3D asks for.
        let kinds = (kind_of(source.format), kind_of(target.format));
        if kinds.0.is_none() || kinds.0 != kinds.1 {
            return Err(format!("format {} doesn't go to {}", source.format.0, target.format.0));
        }
        // What it goes by is its own data, which needn't say the same as the driver's.
        if !is_inside_both(&part.from, part.to, source.size, target.size) {
            let [(width, height), (to_width, to_height)] = [source.size, target.size];
            return Err(format!("to it they are {width}x{height} and {to_width}x{to_height}"));
        }
        // SAFETY: both are open in `self`, and the part was just found to be inside both.
        unsafe { self.run((whole(&source.surface), &part.from), (whole(&target.surface), part.to), end) }
    }

    /// Starts a copy of a part of a surface to memory that the processor can read, and signals `end` as
    /// [`Self::start`] does. Then [`Self::read`] has it. The surface has to be as large as they say. The calls
    /// before the copy may take any time, so `may_go_on` is asked last of all. The caller keeps the surface open until
    /// the end, or for good if that doesn't come.
    pub fn start_read(
        &mut self,
        source: &Opened,
        (whole_size, part): ((u32, u32), &Rectangle),
        end: &Event,
        may_go_on: impl FnOnce(&Self) -> bool,
    ) -> std::result::Result<(), NotRead> {
        use NotRead::Refused;
        let (format, has_red_first) = match kind_of(source.format) {
            Some(1) => (DXGI_FORMAT_B8G8R8A8_UNORM, false),
            Some(2) => (DXGI_FORMAT_B8G8R8X8_UNORM, false),
            Some(3) => (DXGI_FORMAT_R8G8B8A8_UNORM, true),
            _ => return Err(Refused(format!("its pixels are of format {}", source.format.0))),
        };
        // As above, by Direct3D's own data. A part that is inside has sides above zero.
        let (width, height) = (part.right.saturating_sub(part.left), part.bottom.saturating_sub(part.top));
        let size = (width.max(0) as u32, height.max(0) as u32);
        if source.size != whole_size || !is_inside_both(part, (0, 0), source.size, size) {
            return Err(Refused(format!("to Direct3D it is {}x{}", source.size.0, source.size.1)));
        }
        let pixels = (format, source.format, has_red_first);
        // SAFETY: the surface is open for as long as the copier has it, which forgets none while a copy is under way.
        // The part was just found to be inside of it.
        unsafe { self.read_part((whole(&source.surface), part), size, pixels, end, may_go_on) }
    }

    /// Starts a copy of a part, which is so large, to memory for the processor. Its pixels go there in the first format.
    /// The second is what the log says of them.
    ///
    /// # Safety
    /// As for [`Self::run`], for the source.
    unsafe fn read_part(
        &mut self,
        (from, part): (D3D12_TEXTURE_COPY_LOCATION, &Rectangle),
        size: Size,
        (format, format_there, has_red_first): (DXGI_FORMAT, DXGI_FORMAT, bool),
        end: &Event,
        may_go_on: impl FnOnce(&Self) -> bool,
    ) -> std::result::Result<(), NotRead> {
        let let_go = |place: D3D12_TEXTURE_COPY_LOCATION| drop(ManuallyDrop::into_inner(place.pResource));
        let pitch = (size.0 * PIXEL as u32).next_multiple_of(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT);
        let bytes = pitch as usize * size.1 as usize;
        // No copy is under way, so the memory of the last one may go.
        let kept = self.read.take().filter(|read| read.bytes == bytes).map(|read| read.buffer);
        let buffer = match kept.map_or_else(|| self.buffer(D3D12_HEAP_TYPE_READBACK, bytes), Ok) {
            Ok(buffer) => buffer,
            Err(e) => {
                let_go(from);
                return Err(NotRead::Failed(format!("there is no memory for {bytes:#x} bytes: {e}")));
            }
        };
        let to = in_rows(&buffer, (format, size, pitch));
        self.read = Some(Read { buffer, bytes, pitch: pitch as usize, format: format_there, has_red_first });
        if !may_go_on(self) {
            let_go(from);
            let_go(to);
            // The card has nothing of it yet, so the next copy may go better.
            return Err(NotRead::Refused("the calls before the copy took too long".into()));
        }
        // SAFETY: the caller answers for the source. `self` has the buffer, which was made for that many rows.
        unsafe { self.run((from, part), (to, (0, 0)), end) }.map_err(NotRead::Failed)
    }

    /// Has the card not get to the end of the next copy for a while, or never.
    #[cfg(any(test, feature = "testing"))]
    pub fn hold_up(&self, what: super::ScreensCopies) {
        use super::ScreensCopies::{Endless, Late};
        if ![Endless, Late].contains(&what) {
            return;
        }
        // SAFETY: our own queue, and a fence that Windows counts the users of. No memory is passed.
        let fence: ID3D12Fence = unsafe {
            let fence = self.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            self.queue.Wait(&fence, 1).unwrap();
            fence
        };
        if what == Late {
            std::thread::spawn(move || {
                std::thread::sleep(keeper::PATIENCE + std::time::Duration::from_millis(500));
                // SAFETY: as above.
                unsafe { fence.Signal(1) }
            });
        } else {
            // Windows ends the wait for one that is gone.
            std::mem::forget(fence);
        }
    }

    /// Shows what the last read brought. It has to be over.
    pub fn read<T>(&self, look: impl FnOnce(&Rows) -> T) -> Result<T> {
        let Read { buffer, bytes, pitch, format, has_red_first } = made(self.read.as_ref())?;
        let mut first = std::ptr::null_mut();
        // SAFETY: the card is through with the buffer, and it stays mapped for as long as `look` has its address.
        // The processor writes nothing there, as the empty range at the end says.
        unsafe {
            buffer.Map(0, Some(&D3D12_RANGE { Begin: 0, End: *bytes }), Some(&mut first))?;
            let (first, format) = (first.cast_const().cast(), format.0);
            let seen = look(&Rows { first, pitch: *pitch, has_red_first: *has_red_first, format });
            buffer.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
            Ok(seen)
        }
    }

    /// Memory of the PC's that the card reads or writes.
    fn buffer(&self, kind: D3D12_HEAP_TYPE, bytes: usize) -> Result<ID3D12Resource> {
        let heap = D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
        let desc = buffer_of(bytes as u64);
        // The one state that each of the two may have.
        let state = if kind == D3D12_HEAP_TYPE_READBACK {
            D3D12_RESOURCE_STATE_COPY_DEST
        } else {
            D3D12_RESOURCE_STATE_GENERIC_READ
        };
        let mut buffer = None;
        // SAFETY: Windows reads both descriptions during the call, and there is a place for the buffer.
        unsafe {
            let flags = D3D12_HEAP_FLAG_NONE;
            self.device.CreateCommittedResource(&heap, flags, &desc, state, None, &mut buffer)?;
        }
        made(buffer)
    }

    /// Has the card copy a part to where its corner goes, and drops both ends. After an error nothing is under way,
    /// and this can't be used any more.
    ///
    /// # Safety
    /// Both have to be held by `self` or its owner, who keep them until `end` is signaled or for good. The part has
    /// to be inside the source, and inside the target with its corner there.
    unsafe fn run(
        &mut self,
        (from, part): (D3D12_TEXTURE_COPY_LOCATION, &Rectangle),
        (to, corner): (D3D12_TEXTURE_COPY_LOCATION, (i32, i32)),
        end: &Event,
    ) -> std::result::Result<(), String> {
        // None of them is below zero, as the part is inside both.
        let [left, top, right, bottom] = [part.left, part.top, part.right, part.bottom].map(|at| at as u32);
        let area = D3D12_BOX { left, top, front: 0, right, bottom, back: 1 };
        // SAFETY: the last copy is over, so its commands may be reset. The caller answers for both sides and the part.
        // The event is a live one, and Windows has its own hold on it from the call on.
        let begun = unsafe {
            (|| {
                self.commands.Reset()?;
                self.list.Reset(&self.commands, None)?;
                self.list.CopyTextureRegion(&to, corner.0 as u32, corner.1 as u32, 0, &from, Some(&area));
                self.list.Close()?;
                let list = Some(self.list.cast()?);
                self.copies += 1;
                // First, as after the next line there is no way back.
                self.fence.SetEventOnCompletion(self.copies, HANDLE(end.handle().as_raw_handle()))?;
                self.queue.ExecuteCommandLists(&[list]);
                // It only fails if the card is lost, and then nothing runs on it any more.
                self.queue.Signal(&self.fence, self.copies)
            })()
        };
        for side in [from, to] {
            drop(ManuallyDrop::into_inner(side.pResource));
        }
        begun.map_err(|e: windows::core::Error| {
            self.is_broken = true;
            e.to_string()
        })
    }

    #[cfg(test)]
    pub(crate) fn luid(&self) -> Luid {
        // SAFETY: it only says a number.
        let LUID { LowPart: low, HighPart: high } = unsafe { self.device.GetAdapterLuid() };
        Luid { low, high }
    }

    fn open_any(&self, handle: BorrowedHandle<'_>) -> Result<ID3D12Resource> {
        let mut opened: Option<ID3D12Resource> = None;
        // SAFETY: Windows checks what the handle is to. What is opened stays when the handle is closed.
        let result = unsafe { self.device.OpenSharedHandle(HANDLE(handle.as_raw_handle()), &mut opened) };
        result.and_then(|()| made(opened))
    }

    /// How much memory Direct3D would take for a new surface like this one.
    pub fn room_for(&self, opened: &Opened) -> u64 {
        // SAFETY: Windows reads the description, which it made itself, during the call.
        unsafe { self.device.GetResourceAllocationInfo(0, &[opened.surface.GetDesc()]) }.SizeInBytes
    }

    /// The surface stays when the handle is closed.
    pub fn open_handle(&self, handle: BorrowedHandle<'_>) -> std::result::Result<Opened, NotRead> {
        let surface = self.open_any(handle).map_err(|e| {
            // That's about this one surface, as long as the card is there.
            let why = format!("the surface doesn't open: {e}");
            if self.is_lost() { NotRead::Failed(why) } else { NotRead::Refused(why) }
        })?;
        // SAFETY: Windows makes a description of it.
        let desc = unsafe { surface.GetDesc() };
        let is_flat = desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
            && desc.SampleDesc.Count == 1
            && desc.DepthOrArraySize == 1;
        if !is_flat {
            return Err(NotRead::Refused("the surface is no plain picture".into()));
        }
        let size = (u32::try_from(desc.Width).unwrap_or(u32::MAX), desc.Height);
        Ok(Opened { surface, size, format: desc.Format })
    }

    fn open(&mut self, gpu: &dyn Gpu, held: &Held) -> std::result::Result<Opened, String> {
        let open = match self.open.iter().position(|(open, _)| open.backing == held.backing) {
            Some(at) => self.open.remove(at),
            None => {
                let handle = gpu.share(held).map_err(|status| format!("no handle, {:#x}", status.0))?;
                let opened = self.open_handle(handle.as_handle());
                let opened = opened.map_err(NotRead::why)?;
                (held.clone(), opened)
            }
        };
        // No copy is under way, so the card is through with those that go. After a change of the screen's size the
        // old surfaces are of no use to anybody, and as large as the new ones.
        self.open.retain(|(held, _)| !held.is_the_last());
        if self.open.len() >= MOST_OPEN {
            self.open.remove(0);
        }
        self.open.push(open.clone());
        Ok(open.1)
    }
}

/// Formats with the same number have the same pixels, and one can be copied to the other. Of those that a
/// screen can have.
fn kind_of(format: DXGI_FORMAT) -> Option<u32> {
    Some(match format {
        DXGI_FORMAT_B8G8R8A8_TYPELESS | DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => 1,
        DXGI_FORMAT_B8G8R8X8_TYPELESS | DXGI_FORMAT_B8G8R8X8_UNORM | DXGI_FORMAT_B8G8R8X8_UNORM_SRGB => 2,
        DXGI_FORMAT_R8G8B8A8_TYPELESS | DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => 3,
        DXGI_FORMAT_R10G10B10A2_TYPELESS | DXGI_FORMAT_R10G10B10A2_UNORM => 4,
        DXGI_FORMAT_R16G16B16A16_TYPELESS | DXGI_FORMAT_R16G16B16A16_FLOAT => 5,
        _ => return None,
    })
}

fn made<T>(it: Option<T>) -> Result<T> {
    it.ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_FAIL))
}

fn buffer_of(bytes: u64) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    }
}

/// The first picture in a surface. The resource in it has to be dropped by hand.
fn whole(surface: &ID3D12Resource) -> D3D12_TEXTURE_COPY_LOCATION {
    D3D12_TEXTURE_COPY_LOCATION {
        pResource: ManuallyDrop::new(Some(surface.clone())),
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
    }
}

/// A picture in rows at the start of a buffer, with its format, its size and the length of a row. The resource in
/// it has to be dropped by hand.
fn in_rows(
    buffer: &ID3D12Resource,
    (format, (width, height), pitch): (DXGI_FORMAT, (u32, u32), u32),
) -> D3D12_TEXTURE_COPY_LOCATION {
    let rows = D3D12_SUBRESOURCE_FOOTPRINT {
        Format: format,
        Width: width,
        Height: height,
        Depth: 1,
        RowPitch: pitch,
    };
    D3D12_TEXTURE_COPY_LOCATION {
        pResource: ManuallyDrop::new(Some(buffer.clone())),
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: 0, Footprint: rows },
        },
    }
}

#[cfg(test)]
mod tests;
