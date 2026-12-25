//! The calls to the graphics kernel, each as a function that takes and gives plain values.
//!
//! Each block is made here from its fields, so nothing of a guest's reaches Windows only because it was in
//! the message. Whether a handle may be used is for the caller to say.

#[cfg(test)]
mod card_sizes;
mod memory;
mod shared;
#[cfg(test)]
pub(crate) mod software;
mod work;

use std::ffi::c_void;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use guesthouse_messages::Status;
use windows_sys::Wdk::Graphics::Direct3D as d3d;

use crate::Luid;
use crate::kernel::{Block, Graphics};

pub use memory::{
    Locked, MadeAllocations, MapAddresses, NewAllocation, NewAllocations, Reserve, read_shared,
};
pub use shared::{OpenedFence, OpenedResource, Share, SharedKind};
pub use work::{Fence, HardwareQueue, NewContext, NewSyncObject, PagingQueue, Submission, Until};

/// What a call gave besides a failure. Some succeed with more to say, such as that a fence tells when it's done.
pub type Done = Result<Status, Status>;

/// A card, as Windows lists it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Adapter {
    pub handle: u32,
    pub luid: Luid,
}

/// What a process may use of a card's memory, and what it does.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MemoryUse {
    pub budget: u64,
    pub used: u64,
    pub reserved: u64,
    pub reservable: u64,
}

/// Both clocks at one moment.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Clocks {
    pub gpu_hertz: u64,
    pub gpu: u64,
    pub cpu: u64,
}

/// What Windows knows of the access that stopped a device's work. It's zero where it knows nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PageFault {
    pub address: u64,
    pub flags: u32,
    pub error: u32,
    pub stage: i32,
    pub binding: u32,
    pub draw: u64,
}

impl PageFault {
    pub fn is_write(&self) -> bool {
        self.flags & d3d::DXGK_PAGE_FAULT_WRITE as u32 != 0
    }

    /// Whether it was the PC's IOMMU that found it, and not the card's own tables.
    pub fn is_by_the_pc(&self) -> bool {
        self.flags & d3d::DXGK_PAGE_FAULT_IOMMU as u32 != 0
    }
}

/// The most cards that are looked at.
const MOST_ADAPTERS: usize = 32;

#[derive(Clone)]
pub struct Driver {
    kernel: Arc<dyn Graphics>,
    /// Since when each call that destroys memory is under way. There are as many at most as this process has threads.
    destroying: Arc<Mutex<Vec<Instant>>>,
}

fn status(raw: i32) -> Done {
    if raw < 0 { Err(Status(raw as u32)) } else { Ok(Status(raw as u32)) }
}

/// A list's start, or nothing for an empty one, as Windows checks a pointer whose count is zero too.
fn start<T>(list: &[T]) -> *const T {
    if list.is_empty() { std::ptr::null() } else { list.as_ptr() }
}

fn start_mut<T>(list: &mut [T]) -> *mut c_void {
    if list.is_empty() { std::ptr::null_mut() } else { list.as_mut_ptr().cast() }
}

/// Lengths come from messages, which are shorter than this by far.
fn count<T>(list: &[T]) -> u32 {
    u32::try_from(list.len()).expect("shorter than a message")
}

impl Driver {
    pub fn new(kernel: Arc<dyn Graphics>) -> Self {
        Self { kernel, destroying: Arc::default() }
    }

    /// Whether a call that destroys memory hasn't returned for so long.
    pub fn is_stuck(&self, limit: Duration) -> bool {
        let destroying = self.destroying.lock().unwrap_or_else(PoisonError::into_inner);
        destroying.iter().any(|since| since.elapsed() > limit)
    }

    /// # Safety
    /// Each pointer in the block is null, or good for what the count or size beside it says.
    pub(crate) unsafe fn call<B: Block>(&self, block: &mut B) -> Done {
        // SAFETY: `Block` says that this call takes such a block, and the caller vouches for its pointers.
        status(unsafe { self.kernel.call(B::CALL, std::ptr::from_mut(block).cast()) })
    }

    /// The cards of this PC. Each is open until [`Self::close_adapter`].
    pub fn adapters(&self) -> Result<Vec<Adapter>, Status> {
        let mut list = [d3d::D3DKMT_ADAPTERINFO::default(); MOST_ADAPTERS];
        let mut block = d3d::D3DKMT_ENUMADAPTERS2 { NumAdapters: count(&list), pAdapters: list.as_mut_ptr() };
        // SAFETY: the list has room for as many as the block says.
        unsafe { self.call(&mut block) }?;
        let found = list.iter().take(block.NumAdapters as usize);
        Ok(found
            .map(|info| Adapter {
                handle: info.hAdapter,
                luid: Luid { low: info.AdapterLuid.LowPart, high: info.AdapterLuid.HighPart },
            })
            .collect())
    }

    pub fn close_adapter(&self, handle: u32) {
        // SAFETY: a block without pointers.
        let _ = unsafe { self.call(&mut d3d::D3DKMT_CLOSEADAPTER { hAdapter: handle }) };
    }

    /// Asks a card something. `data` is the question, and then the answer.
    pub fn query(&self, adapter: u32, kind: i32, data: &mut [u8]) -> Done {
        let mut block = d3d::D3DKMT_QUERYADAPTERINFO {
            hAdapter: adapter,
            Type: kind,
            pPrivateDriverData: start_mut(data),
            PrivateDriverDataSize: count(data),
        };
        // SAFETY: the data is as long as the block says.
        unsafe { self.call(&mut block) }
    }

    pub fn memory_use(&self, adapter: u32, group: i32) -> Result<MemoryUse, Status> {
        let mut block = d3d::D3DKMT_QUERYVIDEOMEMORYINFO {
            hAdapter: adapter,
            MemorySegmentGroup: group,
            ..Default::default()
        };
        // SAFETY: a block without pointers. No process means this one.
        unsafe { self.call(&mut block) }?;
        Ok(MemoryUse {
            budget: block.Budget,
            used: block.CurrentUsage,
            reserved: block.CurrentReservation,
            reservable: block.AvailableForReservation,
        })
    }

    pub fn clocks(&self, adapter: u32, node: u32) -> Result<Clocks, Status> {
        let mut block =
            d3d::D3DKMT_QUERYCLOCKCALIBRATION { hAdapter: adapter, NodeOrdinal: node, ..Default::default() };
        // SAFETY: a block without pointers.
        unsafe { self.call(&mut block) }?;
        let clock = block.ClockData;
        Ok(Clocks { gpu_hertz: clock.GpuFrequency, gpu: clock.GpuClockCounter, cpu: clock.CpuClockCounter })
    }

    pub fn create_device(&self, adapter: u32, flags: u32) -> Result<u32, Status> {
        let mut block = d3d::D3DKMT_CREATEDEVICE::default();
        block.Anonymous.hAdapter = adapter;
        block.Flags._bitfield = flags;
        // SAFETY: the block's pointers are for the answer only.
        unsafe { self.call(&mut block) }?;
        Ok(block.hDevice)
    }

    pub fn destroy_device(&self, device: u32) -> Done {
        // SAFETY: a block without pointers.
        unsafe { self.call(&mut d3d::D3DKMT_DESTROYDEVICE { hDevice: device }) }
    }

    /// One of the things Windows tells about a device. Gives the block back as Windows left it, in bytes.
    pub fn device_state(&self, device: u32, kind: i32) -> (Status, [u8; DEVICE_STATE_SIZE]) {
        let mut block = d3d::D3DKMT_GETDEVICESTATE { hDevice: device, StateType: kind, ..Default::default() };
        // SAFETY: a block without pointers.
        let status = unsafe { self.call(&mut block) }.unwrap_or_else(|failure| failure);
        // SAFETY: the block is numbers alone and was all zeroes before the call, so each byte has a value, and
        // the sizes are the same.
        (status, unsafe { std::mem::transmute::<d3d::D3DKMT_GETDEVICESTATE, [u8; DEVICE_STATE_SIZE]>(block) })
    }

    /// Where a device's work was as it used memory that isn't there.
    pub fn page_fault(&self, device: u32) -> Result<PageFault, Status> {
        let kind = d3d::D3DKMT_DEVICESTATE_PAGE_FAULT;
        let mut block = d3d::D3DKMT_GETDEVICESTATE { hDevice: device, StateType: kind, ..Default::default() };
        // SAFETY: a block without pointers.
        unsafe { self.call(&mut block) }?;
        // SAFETY: numbers alone, which were all zeroes before the call.
        let (state, error) = unsafe {
            let state = block.Anonymous.PageFaultState;
            (state, std::mem::transmute::<d3d::DXGK_FAULT_ERROR_CODE, u32>(state.FaultErrorCode))
        };
        Ok(PageFault {
            address: state.FaultedVirtualAddress,
            flags: state.PageFaultFlags as u32,
            error,
            stage: state.FaultedPipelineStage,
            binding: state.FaultedBindTableEntry,
            draw: state.FaultedPrimitiveAPISequenceNumber,
        })
    }

    pub fn mark_device_failed(&self, device: u32, reason: i32) -> Done {
        // SAFETY: a block without pointers.
        unsafe { self.call(&mut d3d::D3DKMT_MARKDEVICEASERROR { hDevice: device, Reason: reason }) }
    }

    /// Sets the limit of a device's queued presents, or asks for it. Gives the limit after the call.
    pub fn queued_limit(&self, device: u32, kind: u32, limit: u32) -> Result<u32, Status> {
        let mut block =
            d3d::D3DKMT_SETQUEUEDLIMIT { hDevice: device, Type: kind as i32, ..Default::default() };
        block.Anonymous.QueuedPresentLimit = limit;
        // SAFETY: a block without pointers.
        unsafe { self.call(&mut block) }?;
        // SAFETY: a number, however it's read.
        Ok(unsafe { block.Anonymous.QueuedPresentLimit })
    }
}

pub const DEVICE_STATE_SIZE: usize = size_of::<d3d::D3DKMT_GETDEVICESTATE>();
