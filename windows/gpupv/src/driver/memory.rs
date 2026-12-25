//! Allocations, and the addresses that the card reaches them by.

use std::ffi::c_void;
use std::sync::PoisonError;
use std::time::Instant;

use guesthouse_messages::Status;
use guesthouse_messages::address::PAGE_SIZE;
use windows_sys::Wdk::Graphics::Direct3D as d3d;
use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, PAGE_WRITECOMBINE, VirtualQuery};

use super::{Done, Driver, count, start, start_mut};

const SHARED: u32 = 0x2;
const SHARED_BY_HANDLE: u32 = 0x40;

/// Allocations to make in one call.
pub struct NewAllocations<'a> {
    pub device: u32,
    /// The resource to add them to, or zero.
    pub resource: u32,
    pub flags: u32,
    pub runtime_data: &'a [u8],
    pub resource_data: &'a [u8],
    pub each: Vec<NewAllocation>,
}

pub struct NewAllocation {
    pub flags: u32,
    /// The driver writes its own answer over this.
    pub private_data: Vec<u8>,
}

/// What was made.
pub struct MadeAllocations {
    pub resource: u32,
    /// The handles, each with its private data as the driver left it.
    pub each: Vec<(u32, Vec<u8>)>,
}

/// An allocation's memory, as this process sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Locked {
    pub address: usize,
    pub bytes: u64,
    /// The processor keeps it in its caches. Otherwise writes are combined and reads are slow.
    pub cached: bool,
}

impl Locked {
    /// Only what belongs to the allocation, by its size, in whole pages.
    /// It's never more than Windows' region has, whatever that size says.
    pub fn within(self, size: u64) -> Self {
        let most = size.max(1).checked_next_multiple_of(PAGE_SIZE).unwrap_or(u64::MAX);
        Self { bytes: self.bytes.min(most), ..self }
    }

    /// Whether one begins in the middle of the other. No two allocations do, but the same one can be open twice.
    pub fn is_in_the_way_of(&self, other: &Self) -> bool {
        let (first, second) = if self.address < other.address { (self, other) } else { (other, self) };
        let between = (second.address - first.address) as u64;
        between != 0 && between < first.bytes
    }
}

/// Addresses for a program to set aside.
#[derive(Debug, Clone, Copy)]
pub struct Reserve {
    pub base: u64,
    pub lowest: u64,
    pub limit: u64,
    pub bytes: u64,
    pub kind: i32,
    pub driver_protection: u64,
}

/// An allocation, or a part of it, to map for the card.
#[derive(Debug, Clone, Copy)]
pub struct MapAddresses {
    pub paging_queue: u32,
    pub base: u64,
    pub lowest: u64,
    pub limit: u64,
    pub allocation: u32,
    pub first_page: u64,
    pub pages: u64,
    pub protection: u64,
    pub driver_protection: u64,
}

impl Driver {
    /// A resource to be shared is made to be shared [by a handle](Self::share), also where the flags don't say so.
    pub fn create_allocations(&self, mut new: NewAllocations<'_>) -> Result<MadeAllocations, Status> {
        let mut infos: Vec<d3d::D3DDDI_ALLOCATIONINFO2> = new
            .each
            .iter_mut()
            .map(|one| {
                let mut info = d3d::D3DDDI_ALLOCATIONINFO2 {
                    pPrivateDriverData: start_mut(&mut one.private_data),
                    PrivateDriverDataSize: count(&one.private_data),
                    ..Default::default()
                };
                info.Flags.Value = one.flags;
                info
            })
            .collect();
        let mut block = d3d::D3DKMT_CREATEALLOCATION {
            hDevice: new.device,
            hResource: new.resource,
            pPrivateRuntimeData: start(new.runtime_data).cast(),
            PrivateRuntimeDataSize: count(new.runtime_data),
            PrivateDriverDataSize: count(new.resource_data),
            NumAllocations: count(&infos),
            ..Default::default()
        };
        block.Anonymous1.pPrivateDriverData = start(new.resource_data).cast();
        block.Anonymous2.pAllocationInfo2 = infos.as_mut_ptr();
        let shared = new.flags & SHARED != 0;
        block.Flags._bitfield = new.flags | if shared { SHARED_BY_HANDLE } else { 0 };
        // SAFETY: every pointer is to a buffer that lives until the end of this function, as long as the count
        // beside it says. The private data of each stays where it is, as its `Vec` isn't touched.
        unsafe { self.call(&mut block) }?;
        let handles = infos.iter().map(|info| info.hAllocation);
        let private = new.each.into_iter().map(|one| one.private_data);
        Ok(MadeAllocations { resource: block.hResource, each: handles.zip(private).collect() })
    }

    /// Destroys a whole resource, or with none the allocations named.
    /// Windows takes the memory back once the card is through with all that was queued before. It's asked for neither of
    /// two things: to go by the caller's word that the card is through already, and to return only once the memory is
    /// back. So this doesn't wait for the card.
    pub fn destroy_allocations(&self, device: u32, resource: u32, handles: &[u32]) -> Done {
        let mut block = d3d::D3DKMT_DESTROYALLOCATION2 {
            hDevice: device,
            hResource: resource,
            phAllocationList: start(handles),
            AllocationCount: count(handles),
            ..Default::default()
        };
        let destroying = || self.destroying.lock().unwrap_or_else(PoisonError::into_inner);
        let since = Instant::now();
        destroying().push(since);
        // SAFETY: the list is as long as the count says.
        let done = unsafe { self.call(&mut block) };
        // Two that began at the same moment are as good as each other.
        let mut left = destroying();
        if let Some(at) = left.iter().position(|one| *one == since) {
            left.swap_remove(at);
        }
        done
    }

    /// Finds an allocation's memory by locking it, which holds until [`Self::unlock`]. The length is that of the
    /// whole region, which can hold more allocations after this one: see [`Locked::within`].
    pub fn lock(&self, device: u32, allocation: u32) -> Result<Locked, Status> {
        let mut block = d3d::D3DKMT_LOCK2 { hDevice: device, hAllocation: allocation, ..Default::default() };
        // SAFETY: the block's pointer is for the answer only.
        unsafe { self.call(&mut block) }?;
        let mut region = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: asks about an address without touching it, with room for the answer.
        let known = unsafe {
            VirtualQuery(block.pData.cast_const(), &mut region, size_of::<MEMORY_BASIC_INFORMATION>())
        };
        let address = block.pData.addr();
        let end = region.BaseAddress.addr() + region.RegionSize;
        if known == 0 || address == 0 || end <= address {
            let _ = self.unlock(device, allocation);
            return Err(Status::UNSUCCESSFUL);
        }
        let cached = region.Protect & PAGE_WRITECOMBINE == 0;
        Ok(Locked { address, bytes: (end - address) as u64, cached })
    }

    pub fn unlock(&self, device: u32, allocation: u32) -> Done {
        // SAFETY: a block without pointers.
        unsafe { self.call(&mut d3d::D3DKMT_UNLOCK2 { hDevice: device, hAllocation: allocation }) }
    }

    /// Gives the status, which may say that a fence tells when it's done, that fence's value, and how many
    /// bytes the program should give up first.
    pub fn make_resident(&self, paging_queue: u32, allocations: &[u32], flags: u32) -> (Status, u64, u64) {
        let mut block = d3d::D3DDDI_MAKERESIDENT {
            hPagingQueue: paging_queue,
            NumAllocations: count(allocations),
            AllocationList: start(allocations),
            ..Default::default()
        };
        block.Flags.Anonymous.Value = flags;
        // SAFETY: the list is as long as the count says, and without a list of priorities each has the usual.
        let status = unsafe { self.call(&mut block) }.unwrap_or_else(|failure| failure);
        (status, block.PagingFenceValue, block.NumBytesToTrim)
    }

    /// Gives how many bytes the program should give up besides.
    pub fn evict(&self, device: u32, allocations: &[u32], flags: u32) -> Result<u64, Status> {
        let mut block = d3d::D3DKMT_EVICT {
            hDevice: device,
            NumAllocations: count(allocations),
            AllocationList: start(allocations),
            ..Default::default()
        };
        block.Flags.Anonymous.Value = flags;
        // SAFETY: the list is as long as the count says.
        unsafe { self.call(&mut block) }?;
        Ok(block.NumBytesToTrim)
    }

    /// Gives where the addresses are.
    pub fn reserve_addresses(&self, adapter: u32, ask: &Reserve) -> Result<u64, Status> {
        let mut block = d3d::D3DDDI_RESERVEGPUVIRTUALADDRESS {
            BaseAddress: ask.base,
            MinimumAddress: ask.lowest,
            MaximumAddress: ask.limit,
            Size: ask.bytes,
            ..Default::default()
        };
        block.Anonymous1.hAdapter = adapter;
        block.Anonymous2.ReservationType = ask.kind;
        block.Anonymous3.DriverProtection = ask.driver_protection;
        // SAFETY: a block without pointers.
        unsafe { self.call(&mut block) }?;
        Ok(block.VirtualAddress)
    }

    /// Gives the status, which may say that a fence tells when it's done, where it is, and that fence's value.
    pub fn map_addresses(&self, ask: &MapAddresses) -> (Status, u64, u64) {
        let mut block = d3d::D3DDDI_MAPGPUVIRTUALADDRESS {
            hPagingQueue: ask.paging_queue,
            BaseAddress: ask.base,
            MinimumAddress: ask.lowest,
            MaximumAddress: ask.limit,
            hAllocation: ask.allocation,
            OffsetInPages: ask.first_page,
            SizeInPages: ask.pages,
            DriverProtection: ask.driver_protection,
            ..Default::default()
        };
        block.Protection.Anonymous.Value = ask.protection;
        // SAFETY: a block without pointers.
        let status = unsafe { self.call(&mut block) }.unwrap_or_else(|failure| failure);
        (status, block.VirtualAddress, block.PagingFenceValue)
    }

    /// Changes mappings once `fence` is at `value`, unless told not to wait, and raises it by one after. Each
    /// operation is as the guest's kernel wrote it, 64 bytes of numbers.
    pub fn update_addresses(
        &self,
        (device, context, fence): (u32, u32, u32),
        value: u64,
        do_not_wait: bool,
        operations: &[u8],
    ) -> Done {
        let (each, rest) = operations.as_chunks::<OPERATION_SIZE>();
        debug_assert!(rest.is_empty(), "whole operations");
        let mut each: Vec<d3d::D3DDDI_UPDATEGPUVIRTUALADDRESS_OPERATION> = each
            .iter()
            // SAFETY: the sizes are the same, and any bytes will do for a block of numbers.
            .map(|bytes| unsafe {
                std::mem::transmute::<[u8; OPERATION_SIZE], d3d::D3DDDI_UPDATEGPUVIRTUALADDRESS_OPERATION>(
                    *bytes,
                )
            })
            .collect();
        let mut block = d3d::D3DKMT_UPDATEGPUVIRTUALADDRESS {
            hDevice: device,
            hContext: context,
            hFenceObject: fence,
            NumOperations: count(&each),
            Operations: start_mut(&mut each).cast(),
            FenceValue: value,
            ..Default::default()
        };
        block.Flags.Value = u32::from(do_not_wait);
        // SAFETY: the list is as long as the count says.
        unsafe { self.call(&mut block) }
    }

    pub fn free_addresses(&self, adapter: u32, base: u64, bytes: u64) -> Done {
        let mut block =
            d3d::D3DKMT_FREEGPUVIRTUALADDRESS { hAdapter: adapter, BaseAddress: base, Size: bytes };
        // SAFETY: a block without pointers.
        unsafe { self.call(&mut block) }
    }
}

const OPERATION_SIZE: usize = size_of::<d3d::D3DDDI_UPDATEGPUVIRTUALADDRESS_OPERATION>();

/// Reads from memory that this process has locked, which the card or the guest may write at any time.
///
/// # Safety
/// `address` is good for `into.len()` bytes until this returns.
pub unsafe fn read_shared(address: usize, into: &mut [u8]) {
    for (place, byte) in into.iter_mut().enumerate() {
        // SAFETY: inside the range that the caller vouches for. Others may write there, hence volatile.
        *byte = unsafe { std::ptr::with_exposed_provenance::<u8>(address + place).read_volatile() };
    }
}

const _: () = assert!(size_of::<*mut c_void>() == 8, "the guest's blocks are for 64 bits");
