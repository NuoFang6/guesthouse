//! Objects that one program shares with another. Each has a process of its own here, so the VMM carries a
//! handle from one to the other.
//!
//! Windows' older way, by a number, isn't used here. Where a guest asks for a number, it gets one of the VMM's.

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

use guesthouse_messages::Status;
use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Graphics::Direct3D as d3d;
use windows_sys::Win32::Foundation::{GENERIC_ALL, HANDLE};

use super::{Driver, Fence, count, start_mut};
use crate::kernel::ShareObjects;

/// What it is that is shared. Whoever makes it knows, and says so along with it, as each kind is used in its
/// own way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SharedKind {
    Resource,
    MonitoredFence,
    /// A sync object of one of the kinds before monitored fences.
    OlderSync,
}

/// By what another process can open an object. The handle has no name, so only one that was given it can.
#[derive(Debug)]
pub struct Share {
    pub handle: OwnedHandle,
    pub kind: SharedKind,
}

/// A shared sync object, opened again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenedFence {
    pub handle: u32,
    /// `None` if Windows gave no address, as it should for one that isn't a monitored fence.
    pub fence: Option<Fence>,
}

/// The most private data that a resource may have in all. The guest gave it in a message, which is shorter.
const MOST_PRIVATE_DATA: u32 = 1 << 20;

/// What a resource is made of, as Windows says before it is opened.
struct About {
    runtime: u32,
    resource: u32,
    each: u32,
    count: u32,
}

impl About {
    /// Whether that's what the guest thinks it is opening, and of a size that makes sense.
    fn check(&self, expected: usize) -> Result<(), Status> {
        let sensible = [self.runtime, self.resource, self.each].iter().all(|&size| size <= MOST_PRIVATE_DATA);
        if sensible && self.count as usize == expected { Ok(()) } else { Err(Status::INVALID_PARAMETER) }
    }
}

/// Room for what Windows gives back with a resource.
struct Room {
    runtime: Vec<u8>,
    resource: Vec<u8>,
    each: Vec<u8>,
    infos: Vec<d3d::D3DDDI_OPENALLOCATIONINFO2>,
}

/// A resource, opened again.
pub struct OpenedResource {
    pub resource: u32,
    pub runtime_data: Vec<u8>,
    pub resource_data: Vec<u8>,
    pub each: Vec<(u32, Vec<u8>)>,
}

impl Room {
    fn new(about: &About) -> Self {
        Self {
            runtime: vec![0; about.runtime as usize],
            resource: vec![0; about.resource as usize],
            each: vec![0; about.each as usize],
            infos: vec![Default::default(); about.count as usize],
        }
    }

    fn opened(self, resource: u32) -> OpenedResource {
        let base = self.each.as_ptr().addr();
        let private = |info: &d3d::D3DDDI_OPENALLOCATIONINFO2| {
            let at = info.pPrivateDriverData.addr().checked_sub(base)?;
            let end = at.checked_add(info.PrivateDriverDataSize as usize)?;
            Some(self.each.get(at..end)?.to_vec())
        };
        let each =
            self.infos.iter().map(|info| (info.hAllocation, private(info).unwrap_or_default())).collect();
        OpenedResource { resource, runtime_data: self.runtime, resource_data: self.resource, each }
    }
}

impl Driver {
    /// A handle that any process it's copied to can open the object with. It has no name.
    pub fn share(&self, object: u32) -> Result<OwnedHandle, Status> {
        let attributes =
            OBJECT_ATTRIBUTES { Length: size_of::<OBJECT_ATTRIBUTES>() as u32, ..Default::default() };
        let mut handle: HANDLE = std::ptr::null_mut();
        let mut block = ShareObjects {
            count: 1,
            objects: &object,
            attributes: &attributes,
            access: GENERIC_ALL,
            handle: &mut handle,
        };
        // SAFETY: one object, as the count says, and room for one handle.
        unsafe { self.call(&mut block) }?;
        if handle.is_null() {
            return Err(Status::UNSUCCESSFUL);
        }
        // SAFETY: Windows made the handle just now, for this process to own.
        Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
    }

    /// Opens a sync object for a device. `flags` have to be those it was made with.
    pub fn open_sync_object(&self, device: u32, share: &Share, flags: u32) -> Result<OpenedFence, Status> {
        if share.kind == SharedKind::Resource {
            return Err(Status::INVALID_PARAMETER);
        }
        let mut block = d3d::D3DKMT_OPENSYNCOBJECTFROMNTHANDLE2 {
            hNtHandle: share.handle.as_raw_handle(),
            hDevice: device,
            ..Default::default()
        };
        block.Flags.Anonymous.Value = flags;
        // SAFETY: the block's pointers are for the answer only.
        unsafe { self.call(&mut block) }?;
        // SAFETY: numbers, however they are read, and zeroes where Windows wrote nothing.
        let made = unsafe { block.Anonymous.MonitoredFence };
        let address = made.FenceValueCPUVirtualAddress.addr();
        let fence =
            (address != 0).then_some(Fence { address, gpu_address: made.FenceValueGPUVirtualAddress });
        Ok(OpenedFence { handle: block.hSyncObject, fence })
    }

    /// Opens a sync object of one of the older kinds for all of this process' devices.
    pub fn open_older_sync_object(&self, share: &Share) -> Result<OpenedFence, Status> {
        if share.kind != SharedKind::OlderSync {
            return Err(Status::INVALID_PARAMETER);
        }
        let mut block = d3d::D3DKMT_OPENSYNCOBJECTFROMNTHANDLE {
            hNtHandle: share.handle.as_raw_handle(),
            ..Default::default()
        };
        // SAFETY: a block without pointers. Windows looks at what the handle is for.
        unsafe { self.call(&mut block) }?;
        Ok(OpenedFence { handle: block.hSyncObject, fence: None })
    }

    /// Opens a resource of `expected` allocations for a device.
    pub fn open_resource(
        &self,
        device: u32,
        share: &Share,
        expected: usize,
    ) -> Result<OpenedResource, Status> {
        if share.kind != SharedKind::Resource {
            return Err(Status::INVALID_PARAMETER);
        }
        let handle = share.handle.as_raw_handle();
        let mut info = d3d::D3DKMT_QUERYRESOURCEINFOFROMNTHANDLE {
            hDevice: device,
            hNtHandle: handle,
            ..Default::default()
        };
        // SAFETY: with no room for the runtime's data, Windows only says how much there is.
        unsafe { self.call(&mut info) }?;
        let about = About {
            runtime: info.PrivateRuntimeDataSize,
            resource: info.ResourcePrivateDriverDataSize,
            each: info.TotalPrivateDriverDataSize,
            count: info.NumAllocations,
        };
        about.check(expected)?;
        let mut room = Room::new(&about);
        let mut block = d3d::D3DKMT_OPENRESOURCEFROMNTHANDLE {
            hDevice: device,
            hNtHandle: handle,
            NumAllocations: count(&room.infos),
            pOpenAllocationInfo2: start_mut(&mut room.infos).cast(),
            PrivateRuntimeDataSize: count(&room.runtime),
            pPrivateRuntimeData: start_mut(&mut room.runtime),
            ResourcePrivateDriverDataSize: count(&room.resource),
            pResourcePrivateDriverData: start_mut(&mut room.resource),
            TotalPrivateDriverDataBufferSize: count(&room.each),
            pTotalPrivateDriverDataBuffer: start_mut(&mut room.each),
            ..Default::default()
        };
        // SAFETY: each buffer is as long as the size beside it says.
        unsafe { self.call(&mut block) }?;
        Ok(room.opened(block.hResource))
    }
}
