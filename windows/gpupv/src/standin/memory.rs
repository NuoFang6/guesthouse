//! The stand-in's allocations, resources and addresses.

use std::any::Any;
use std::os::windows::io::{BorrowedHandle, IntoRawHandle};
use std::sync::Arc;

use guesthouse_messages::Status;
use guesthouse_surface_data_core::{amd, nvidia};
use windows_sys::Wdk::Graphics::Direct3D as d3d;

use super::pages::{PAGE, Pages, Section};
use super::{DONE, INVALID, Object, Outcome, PENDING, State, Step, list};
use crate::Vendor;
use crate::kernel::ShareObjects;

pub struct Allocation {
    pub device: u32,
    resource: u32,
    address: usize,
    bytes: usize,
    locked: bool,
    _memory: Arc<dyn Any + Send + Sync>,
}

pub struct Resource {
    pub device: u32,
    /// Where it is, for one that is shared.
    section: Option<Arc<Section>>,
    #[cfg(any(test, feature = "testing"))]
    pub drawing: Option<crate::picture::alone::Drawing>,
}

impl Resource {
    fn new(device: u32, section: Option<Arc<Section>>) -> Self {
        Self {
            device,
            section,
            #[cfg(any(test, feature = "testing"))]
            drawing: None,
        }
    }
}

const NEW_RESOURCE: u32 = 0x1;
const SHARED: u32 = 0x2;
const BY_HANDLE: u32 = 0x40;
const KNOWN_FLAGS: u32 = NEW_RESOURCE | SHARED | BY_HANDLE | 0x4 | 0x100 | 0x200 | 0x400 | 0x4000;
const OWN_PRIORITY: u32 = 0x4;

/// An allocation of at least this many bytes is on the card, where the processor doesn't cache it.
pub const ON_CARD: usize = 0x10_0000;

const MAGIC: u64 = 0x5354_414e_4449_4e52;

/// What a shared resource's section starts with, so that another process can open it: these numbers, then the
/// data they count, and then the memory.
struct Contents {
    runtime: Vec<u8>,
    resource: Vec<u8>,
    /// Private data, and where the memory is and how long.
    each: Vec<(Vec<u8>, usize, usize)>,
}

impl Contents {
    fn header(&self) -> Vec<u8> {
        let mut words = vec![MAGIC, self.runtime.len() as u64, self.resource.len() as u64];
        words.push(self.each.len() as u64);
        for (private, at, bytes) in &self.each {
            words.extend([private.len() as u64, *at as u64, *bytes as u64]);
        }
        let mut header: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        header.extend_from_slice(&self.runtime);
        header.extend_from_slice(&self.resource);
        self.each.iter().for_each(|(private, ..)| header.extend_from_slice(private));
        header
    }

    /// Puts it all in a new section, and says how long the whole is.
    fn place(mut self) -> std::io::Result<(Self, Section)> {
        let mut at = self.header().len().next_multiple_of(PAGE);
        for (_, place, bytes) in &mut self.each {
            *place = at;
            // And a page that nobody can use, to tell where it ends.
            at += *bytes + PAGE;
        }
        let section = Section::new(at)?;
        let header = self.header();
        // SAFETY: the section is new, longer than this, and nobody else knows it yet.
        unsafe {
            let to = std::ptr::with_exposed_provenance_mut::<u8>(section.address);
            to.copy_from_nonoverlapping(header.as_ptr(), header.len());
        }
        Ok((self, section))
    }

    fn read(section: &Section) -> Option<Self> {
        let word = |index: usize| {
            // SAFETY: a section is at least a page, and no resource in a test has a list longer than that. Its
            // start isn't written to after it was made.
            unsafe { std::ptr::with_exposed_provenance::<u64>(section.address).add(index).read() }
        };
        if word(0) != MAGIC {
            return None;
        }
        let count = word(3) as usize;
        let mut at = section.address + 8 * (4 + 3 * count);
        let mut take = |length: u64| {
            // SAFETY: within what `place` wrote, by the lengths it wrote.
            let data = unsafe {
                std::slice::from_raw_parts(std::ptr::with_exposed_provenance::<u8>(at), length as usize)
            };
            at += data.len();
            data.to_vec()
        };
        let (runtime, resource) = (take(word(1)), take(word(2)));
        let each = (0..count).map(|index| {
            let first = 4 + 3 * index;
            (take(word(first)), word(first + 1) as usize, word(first + 2) as usize)
        });
        let each = each.collect();
        Some(Self { runtime, resource, each })
    }

    fn private_bytes(&self) -> u32 {
        self.each.iter().map(|(private, ..)| private.len() as u32).sum()
    }
}

impl State {
    fn allocation(&mut self, handle: u32) -> Result<&mut Allocation, Status> {
        if !matches!(self.objects.get(&handle), Some(Object::Allocation(_))) {
            return Err(self.not_a(handle, "allocation"));
        }
        let Some(Object::Allocation(allocation)) = self.objects.get_mut(&handle) else { unreachable!() };
        Ok(allocation)
    }

    /// As long as its private data says. NVIDIA's has the number in a place of the tests' own, if it describes no
    /// picture.
    fn size_of(&mut self, private: &[u8]) -> Result<usize, Status> {
        let said = match self.vendor {
            // As the driver for this generation does it. The first is for a card that hasn't one.
            Vendor::Amd if self.family == 0 || amd::adapter::wraps_allocations(self.family) => {
                amd::allocation::parse(private).ok().map(|read| read.size)
            }
            Vendor::Amd => amd::allocation::parse_plain(private).ok().map(|read| read.size),
            Vendor::Nvidia => match nvidia::allocation::rows(private) {
                Some(rows) => rows.bytes(0).ok(),
                None => private.first_chunk().map(|bytes| u64::from_le_bytes(*bytes)),
            },
        };
        let Some(size) = said else {
            // The VMM checks AMD's before it gets here.
            if self.vendor == Vendor::Amd {
                self.wrong("private data that the driver can't read".into());
            }
            return Err(INVALID);
        };
        if !(1..=1 << 30).contains(&size) {
            return Err(Status::NO_MEMORY);
        }
        Ok((size as usize).next_multiple_of(PAGE))
    }

    /// # Safety
    /// The block's pointers are good for what is beside them, as for [`super::Graphics::call`].
    pub unsafe fn create_allocations(&mut self, block: &mut d3d::D3DKMT_CREATEALLOCATION) -> Outcome {
        self.device(block.hDevice)?;
        let flags = block.Flags._bitfield;
        if flags & !KNOWN_FLAGS != 0 {
            self.wrong(format!("allocations with flags {flags:#x}"));
        }
        if block.hResource != 0 {
            match self.objects.get(&block.hResource) {
                Some(Object::Resource(resource)) if resource.device == block.hDevice => {}
                _ => return Err(self.not_a(block.hResource, "resource of that device")),
            }
        }
        // SAFETY: the caller's word, for each of these.
        let (runtime, resource, infos) = unsafe {
            (
                list(block.pPrivateRuntimeData.cast::<u8>(), block.PrivateRuntimeDataSize),
                list(block.Anonymous1.pPrivateDriverData.cast::<u8>(), block.PrivateDriverDataSize),
                list(block.Anonymous2.pAllocationInfo2.cast_const(), block.NumAllocations),
            )
        };
        let (Some(runtime), Some(resource), Some(infos)) = (runtime, resource, infos) else {
            self.wrong("a size without data".into());
            return Err(INVALID);
        };
        let mut each = Vec::new();
        for info in infos {
            // SAFETY: a number, however it's read.
            let flags = unsafe { info.Flags.Value };
            if flags & !OWN_PRIORITY != 0 {
                self.wrong(format!("an allocation with flags {flags:#x}"));
            }
            // SAFETY: the caller's word.
            let private = unsafe { list(info.pPrivateDriverData.cast::<u8>(), info.PrivateDriverDataSize) };
            let private = private.unwrap_or_default().to_vec();
            let size = self.size_of(&private)?;
            each.push((private, 0, size));
        }
        if flags & (SHARED | BY_HANDLE) == SHARED {
            return Err(self.shared_by_a_number());
        }
        let no_memory = |_| Status::NO_MEMORY;
        let mut memories: Vec<(usize, usize, Arc<dyn Any + Send + Sync>)> = Vec::new();
        let mut section = None;
        if flags & SHARED != 0 {
            let contents = Contents { runtime: runtime.to_vec(), resource: resource.to_vec(), each };
            let (contents, made) = contents.place().map_err(no_memory)?;
            let made = Arc::new(made);
            for &(_, at, bytes) in &contents.each {
                if self.end_to_end.is_none() {
                    made.close_page(at + bytes);
                }
                memories.push((made.address + at, bytes, Arc::clone(&made) as _));
            }
            section = Some(made);
        } else if let Some(most) = self.end_to_end {
            let whole = each.iter().map(|(_, _, bytes)| bytes.min(&most)).sum();
            let pages = Arc::new(Pages::new(whole, whole >= ON_CARD).map_err(no_memory)?);
            let mut at = pages.address;
            for (_, _, bytes) in each {
                memories.push((at, bytes.min(most), Arc::clone(&pages) as _));
                at += bytes.min(most);
            }
        } else {
            for (_, _, bytes) in each {
                let pages = Pages::new(bytes, bytes >= ON_CARD).map_err(no_memory)?;
                memories.push((pages.address, bytes, Arc::new(pages)));
            }
        }
        if flags & NEW_RESOURCE != 0 {
            let made = Resource::new(block.hDevice, section);
            block.hResource = self.add(Object::Resource(made));
        }
        for (index, (address, bytes, memory)) in memories.into_iter().enumerate() {
            let handle = self.add_allocation(block.hDevice, block.hResource, address, bytes, memory);
            // SAFETY: as many as were read above.
            unsafe { (*block.Anonymous2.pAllocationInfo2.add(index)).hAllocation = handle };
        }
        DONE
    }

    fn add_allocation(
        &mut self,
        device: u32,
        resource: u32,
        address: usize,
        bytes: usize,
        memory: Arc<dyn Any + Send + Sync>,
    ) -> u32 {
        self.add(Object::Allocation(Allocation {
            device,
            resource,
            address,
            bytes,
            locked: false,
            _memory: memory,
        }))
    }

    /// Windows would do it, but ours share by a handle.
    pub fn shared_by_a_number(&mut self) -> Status {
        self.wrong("something was shared by a number and not by a handle".into());
        INVALID
    }

    /// # Safety
    /// As for [`Self::create_allocations`].
    pub unsafe fn destroy_allocations(&mut self, block: &d3d::D3DKMT_DESTROYALLOCATION2) -> Outcome {
        self.device(block.hDevice)?;
        // SAFETY: a number, however it's read.
        let flags = unsafe { block.Flags.Anonymous.Value };
        if flags != 0 && self.has_work(block.hDevice) {
            self.wrong(format!("memory was destroyed with flags {flags:#x} while its device had work"));
        }
        // SAFETY: the caller's word.
        let named = unsafe { list(block.phAllocationList, block.AllocationCount) }.ok_or(INVALID)?;
        let mut gone = named.to_vec();
        if block.hResource != 0 {
            if !matches!(self.objects.remove(&block.hResource), Some(Object::Resource(_))) {
                return Err(self.not_a(block.hResource, "resource"));
            }
            let of_it = self.objects.iter().filter_map(|(&handle, object)| match object {
                Object::Allocation(one) if one.resource == block.hResource => Some(handle),
                _ => None,
            });
            gone.extend(of_it);
        }
        for handle in gone {
            let (device, locked) = {
                let allocation = self.allocation(handle)?;
                (allocation.device, allocation.locked)
            };
            if locked {
                self.wrong(format!("{handle:#x} was destroyed while it was locked"));
            }
            if device != block.hDevice {
                self.wrong(format!("{handle:#x} was destroyed on another device"));
            }
            self.objects.remove(&handle);
        }
        DONE
    }

    pub fn lock(&mut self, block: &mut d3d::D3DKMT_LOCK2) -> Outcome {
        self.device(block.hDevice)?;
        let allocation = self.allocation(block.hAllocation)?;
        block.pData = std::ptr::with_exposed_provenance_mut(allocation.address);
        if std::mem::replace(&mut allocation.locked, true) {
            self.wrong(format!("{:#x} was locked twice", block.hAllocation));
        }
        DONE
    }

    pub fn unlock(&mut self, block: &d3d::D3DKMT_UNLOCK2) -> Outcome {
        self.device(block.hDevice)?;
        let allocation = self.allocation(block.hAllocation)?;
        if !std::mem::replace(&mut allocation.locked, false) {
            self.wrong(format!("{:#x} was unlocked and wasn't locked", block.hAllocation));
        }
        DONE
    }

    fn on_device(&mut self, handles: &[u32], device: u32) -> Outcome {
        for &handle in handles {
            if self.allocation(handle)?.device != device {
                return Err(self.not_a(handle, "allocation of that device"));
            }
        }
        DONE
    }

    /// The next value of a paging queue's fence, which is reached once the card gets to it.
    fn after_paging(&mut self, handle: u32) -> Result<u64, Status> {
        let Some(Object::PagingQueue { fence, raised, .. }) = self.objects.get_mut(&handle) else {
            return Err(self.not_a(handle, "paging queue"));
        };
        *raised += 1;
        let (fence, value) = (*fence, *raised);
        let fence = self.sync(fence)?;
        self.queues.entry(handle).or_default().extend([Step::Work, Step::Raise(fence, value)]);
        Ok(value)
    }

    fn paging_device(&mut self, handle: u32) -> Result<u32, Status> {
        match self.objects.get(&handle) {
            Some(Object::PagingQueue { device, .. }) => Ok(*device),
            _ => Err(self.not_a(handle, "paging queue")),
        }
    }

    /// # Safety
    /// As for [`Self::create_allocations`].
    pub unsafe fn make_resident(&mut self, block: &mut d3d::D3DDDI_MAKERESIDENT) -> Outcome {
        let device = self.paging_device(block.hPagingQueue)?;
        // SAFETY: the caller's word.
        let handles = unsafe { list(block.AllocationList, block.NumAllocations) }.ok_or(INVALID)?;
        self.on_device(handles, device)?;
        block.PagingFenceValue = self.after_paging(block.hPagingQueue)?;
        Ok(PENDING)
    }

    /// # Safety
    /// As for [`Self::create_allocations`].
    pub unsafe fn evict(&mut self, block: &mut d3d::D3DKMT_EVICT) -> Outcome {
        self.device(block.hDevice)?;
        // SAFETY: the caller's word.
        let handles = unsafe { list(block.AllocationList, block.NumAllocations) }.ok_or(INVALID)?;
        block.NumBytesToTrim = 0x77;
        self.on_device(handles, block.hDevice)
    }

    fn choose(&mut self, base: u64, bytes: u64) -> Result<u64, Status> {
        if bytes == 0 || !bytes.is_multiple_of(PAGE as u64) || !base.is_multiple_of(PAGE as u64) {
            self.wrong(format!("addresses {base:#x}, {bytes:#x} long"));
            return Err(INVALID);
        }
        if base != 0 {
            return Ok(base);
        }
        self.next_address += bytes.next_multiple_of(0x1_0000);
        Ok(self.next_address - bytes.next_multiple_of(0x1_0000))
    }

    pub fn reserve(&mut self, block: &mut d3d::D3DDDI_RESERVEGPUVIRTUALADDRESS) -> Outcome {
        // SAFETY: a handle, however it's read.
        self.adapter(unsafe { block.Anonymous1.hAdapter })?;
        // As Windows' documentation has it: whole units, and nothing in the fields that it calls obsolete.
        let bounds =
            if block.BaseAddress == 0 { [block.MinimumAddress, block.MaximumAddress] } else { [0, 0] };
        let numbers = [block.BaseAddress, block.Size, bounds[0], bounds[1]];
        // SAFETY: numbers, however they're read.
        let obsolete = unsafe { (block.Anonymous2.Reserved0, block.Anonymous3.Reserved1) };
        if numbers.iter().any(|number| !number.is_multiple_of(0x1_0000)) || obsolete != (0, 0) {
            return Err(INVALID);
        }
        let at = self.choose(block.BaseAddress, block.Size)?;
        let taken = self.reserved.iter().any(|(&base, &bytes)| at < base + bytes && base < at + block.Size);
        if taken {
            return Err(INVALID);
        }
        self.reserved.insert(at, block.Size);
        block.VirtualAddress = at;
        DONE
    }

    pub fn map(&mut self, block: &mut d3d::D3DDDI_MAPGPUVIRTUALADDRESS) -> Outcome {
        /// Reads as zeroes, or can't be used at all. There's no memory behind either.
        const ZERO: u64 = 1 << 2;
        const NO_ACCESS: u64 = 1 << 3;
        let device = self.paging_device(block.hPagingQueue)?;
        // SAFETY: a number, however it's read.
        let protection = unsafe { block.Protection.Anonymous.Value };
        if (block.hAllocation == 0) != (protection & (ZERO | NO_ACCESS) != 0) {
            return Err(INVALID);
        }
        if protection & ZERO != 0 {
            self.zeroes.push((block.BaseAddress, block.SizeInPages * PAGE as u64));
        }
        if block.hAllocation != 0 {
            self.on_device(&[block.hAllocation], device)?;
            // AMD's driver may round up to larger pages. Nobody relies on that for NVIDIA's.
            let unit = if self.vendor == Vendor::Amd { 0x1_0000 } else { PAGE };
            let pages = (self.allocation(block.hAllocation)?.bytes.next_multiple_of(unit) / PAGE) as u64;
            if block.OffsetInPages.checked_add(block.SizeInPages).is_none_or(|end| end > pages) {
                // For NVIDIA the size is asked of Windows, in this way.
                if self.vendor == Vendor::Amd {
                    self.wrong("addresses for more than there is of an allocation".into());
                }
                return Err(INVALID);
            }
        }
        block.VirtualAddress = self.choose(block.BaseAddress, block.SizeInPages * PAGE as u64)?;
        block.PagingFenceValue = self.after_paging(block.hPagingQueue)?;
        if self.says_mapped { DONE } else { Ok(PENDING) }
    }

    /// # Safety
    /// As for [`Self::create_allocations`].
    pub unsafe fn update(&mut self, block: &d3d::D3DKMT_UPDATEGPUVIRTUALADDRESS) -> Outcome {
        self.device(block.hDevice)?;
        self.context(block.hContext)?;
        let fence = self.sync(block.hFenceObject)?;
        // SAFETY: the caller's word.
        let operations = unsafe { list(block.Operations.cast_const(), block.NumOperations) };
        if operations.is_none_or(<[_]>::is_empty) {
            self.wrong("no changes of addresses".into());
            return Err(INVALID);
        }
        for operation in operations.unwrap_or_default() {
            // SAFETY: the largest of its forms. All are numbers, and are read as such.
            let (whole, protection) = unsafe {
                let whole = operation.Anonymous.MapProtect;
                (whole, whole.Protection.Anonymous.Value)
            };
            let past_a_map = protection | whole.DriverProtection;
            let past_the_others = past_a_map | whole.AllocationOffsetInBytes | whole.AllocationSizeInBytes;
            let unread = match operation.OperationType {
                d3d::D3DDDI_UPDATEGPUVIRTUALADDRESS_MAP_PROTECT => 0,
                d3d::D3DDDI_UPDATEGPUVIRTUALADDRESS_MAP => past_a_map,
                _ => past_the_others,
            };
            if unread != 0 {
                self.wrong(format!("a change of kind {} with more than it has", operation.OperationType));
            }
        }
        // SAFETY: a number, however it's read.
        let do_not_wait = unsafe { block.Flags.Value } & 1 != 0;
        let queue = self.queues.entry(block.hContext).or_default();
        if !do_not_wait {
            queue.push_back(Step::Wait(Arc::clone(&fence), block.FenceValue));
        }
        queue.push_back(Step::Raise(fence, block.FenceValue + 1));
        DONE
    }

    pub fn free(&mut self, block: &d3d::D3DKMT_FREEGPUVIRTUALADDRESS) -> Outcome {
        self.adapter(block.hAdapter)?;
        self.reserved.remove(&block.BaseAddress);
        DONE
    }

    fn contents(&mut self, section: std::io::Result<Section>) -> Result<(Contents, Section), Status> {
        let section = section.map_err(|_| Status::NOT_FOUND)?;
        let contents = Contents::read(&section).ok_or(INVALID)?;
        Ok((contents, section))
    }

    pub fn resource_info_by_handle(
        &mut self,
        block: &mut d3d::D3DKMT_QUERYRESOURCEINFOFROMNTHANDLE,
    ) -> Outcome {
        self.device(block.hDevice)?;
        // SAFETY: the caller's word that this is an open handle.
        let handle = unsafe { BorrowedHandle::borrow_raw(block.hNtHandle) };
        let (contents, _) = self.contents(Section::by_handle(handle))?;
        block.PrivateRuntimeDataSize = contents.runtime.len() as u32;
        block.ResourcePrivateDriverDataSize = contents.resource.len() as u32;
        block.TotalPrivateDriverDataSize = contents.private_bytes();
        block.NumAllocations = contents.each.len() as u32;
        DONE
    }

    /// # Safety
    /// As for [`Self::create_allocations`].
    pub unsafe fn open_resource_by_handle(
        &mut self,
        block: &mut d3d::D3DKMT_OPENRESOURCEFROMNTHANDLE,
    ) -> Outcome {
        self.device(block.hDevice)?;
        // SAFETY: the caller's word that this is an open handle.
        let handle = unsafe { BorrowedHandle::borrow_raw(block.hNtHandle) };
        let (contents, section) = self.contents(Section::by_handle(handle))?;
        // SAFETY: the caller's word, for each buffer and the size beside it.
        block.hResource = unsafe {
            self.opened(
                block.hDevice,
                (contents, section),
                (block.pPrivateRuntimeData, block.PrivateRuntimeDataSize),
                (block.pResourcePrivateDriverData, block.ResourcePrivateDriverDataSize),
                (block.pTotalPrivateDriverDataBuffer, block.TotalPrivateDriverDataBufferSize),
                (block.pOpenAllocationInfo2, block.NumAllocations),
            )
        }?;
        DONE
    }

    /// # Safety
    /// Each pointer is good for the count beside it.
    unsafe fn opened(
        &mut self,
        device: u32,
        (contents, section): (Contents, Section),
        runtime: (*mut std::ffi::c_void, u32),
        resource: (*mut std::ffi::c_void, u32),
        total: (*mut std::ffi::c_void, u32),
        (infos, count): (*mut d3d::D3DDDI_OPENALLOCATIONINFO2, u32),
    ) -> Result<u32, Status> {
        let fits = runtime.1 as usize >= contents.runtime.len()
            && resource.1 as usize >= contents.resource.len()
            && total.1 >= contents.private_bytes()
            && count as usize == contents.each.len();
        if !fits {
            self.wrong("a resource was opened with too little room".into());
            return Err(Status::BUFFER_TOO_SMALL);
        }
        let section = Arc::new(section);
        let made = Resource::new(device, Some(Arc::clone(&section)));
        let handle = self.add(Object::Resource(made));
        let put = |to: *mut std::ffi::c_void, data: &[u8]| {
            // SAFETY: there is room, as was looked at above.
            unsafe { to.cast::<u8>().copy_from_nonoverlapping(data.as_ptr(), data.len()) };
        };
        if !contents.runtime.is_empty() {
            put(runtime.0, &contents.runtime);
        }
        if !contents.resource.is_empty() {
            put(resource.0, &contents.resource);
        }
        let mut used = 0;
        for (index, (private, at, bytes)) in contents.each.iter().enumerate() {
            if self.end_to_end.is_none() {
                section.close_page(at + bytes);
            }
            let allocation =
                self.add_allocation(device, handle, section.address + at, *bytes, Arc::clone(&section) as _);
            let to = total.0.wrapping_byte_add(used);
            put(to, private);
            used += private.len();
            let info = d3d::D3DDDI_OPENALLOCATIONINFO2 {
                hAllocation: allocation,
                pPrivateDriverData: to,
                PrivateDriverDataSize: private.len() as u32,
                ..Default::default()
            };
            // SAFETY: as many as there is room for.
            unsafe { infos.add(index).write(info) };
        }
        Ok(handle)
    }

    /// # Safety
    /// As for [`Self::create_allocations`].
    pub unsafe fn share(&mut self, block: &ShareObjects) -> Outcome {
        // SAFETY: the caller's word.
        let objects = unsafe { list(block.objects, block.count) }.ok_or(INVALID)?;
        let &[object] = objects else {
            self.wrong("more than one thing was shared at once".into());
            return Err(INVALID);
        };
        #[cfg(any(test, feature = "testing"))]
        if let Some(Object::Resource(resource)) = self.objects.get_mut(&object)
            && let Some(contents) = resource.section.as_ref().and_then(|section| Contents::read(section))
            && let Some((private, ..)) = contents.each.first()
            && let Some(drawn) = resource.share_drawn(self.vendor, &contents.runtime, private)
        {
            // SAFETY: room for one handle, by the caller's word.
            unsafe { block.handle.write(drawn?.into_raw_handle()) };
            return DONE;
        }
        let section = match self.objects.get(&object) {
            Some(Object::Resource(resource)) => resource.section.as_ref(),
            Some(Object::Sync(object)) => object.shared_by_handle(),
            _ => return Err(self.not_a(object, "thing to share")),
        };
        let handle = section.ok_or(INVALID)?.share().map_err(|_| Status::NO_MEMORY)?;
        // SAFETY: room for one handle, by the caller's word.
        unsafe { block.handle.write(handle.into_raw_handle()) };
        DONE
    }
}
