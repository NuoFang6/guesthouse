//! The stand-in's queues and sync objects.

use std::os::windows::io::{AsRawHandle, BorrowedHandle, OwnedHandle};
use std::sync::Arc;

use guesthouse_messages::Status;
use guesthouse_messages::sync::{KIND_CPU_NOTIFICATION, KIND_MONITORED_FENCE, KIND_MUTEX, KIND_SEMAPHORE};
use guesthouse_messages::wire::{u32_at, u64_at};
use guesthouse_surface_data_core::amd;
use windows_sys::Wdk::Graphics::Direct3D as d3d;
use windows_sys::Win32::Foundation::{GetHandleInformation, HANDLE};
use windows_sys::Win32::System::Threading::SetEvent;

use super::pages::{Cell, PAGE, Section};
use super::{DONE, ENGINES, INVALID, Object, Outcome, State, Submitted, list};
use crate::Vendor;

const BY_HANDLE: u32 = 0x3;
pub const NO_GPU_ACCESS: u32 = 0x80;
const SHARED: u32 = 0x1;
/// All but the one for two cards, and what is reserved.
const KNOWN_FLAGS: u32 = 0x7FB;
/// When the waits end. Who opens a monitored fence may say something else than who made it, as with Windows.
const UNTIL_THE_LAST: u32 = 0x400;
const WAKE_EVENT: u32 = 0x2;
/// Places that a hardware queue takes before its fence.
const GAP: usize = 2;
const MAGIC: u64 = 0x5354_414e_4649_5859;

pub struct SyncObject {
    pub device: u32,
    kind: u32,
    pub flags: u32,
    /// A fence's value, or how many may still pass.
    cell: Cell,
    section: Option<Arc<Section>>,
    /// It's a queue's own.
    of_queue: bool,
    /// Set by each signal, for the kind that has no value.
    event: Option<OwnedHandle>,
}

impl SyncObject {
    pub fn shared_by_handle(&self) -> Option<&Arc<Section>> {
        self.section.as_ref().filter(|_| self.flags & BY_HANDLE == BY_HANDLE)
    }

    fn counts(&self) -> bool {
        [KIND_MUTEX, KIND_SEMAPHORE].contains(&self.kind)
    }

    fn raise(&self, value: u64) {
        if let Some(event) = &self.event {
            return set(event);
        }
        self.cell.set(if self.counts() { self.cell.get() + 1 } else { value });
    }

    /// Whether a wait for this value is over. It takes from what counts.
    fn reached(&self, value: u64) -> bool {
        if self.counts() { self.cell.take() } else { self.cell.get() >= value }
    }
}

/// Something that a queue does in its turn.
pub enum Step {
    Work,
    Raise(Arc<SyncObject>, u64),
    Wait(Arc<SyncObject>, u64),
    Wake(OwnedHandle),
}

/// Somebody who waits on the processor.
pub struct CpuWait {
    objects: Vec<(Arc<SyncObject>, u64)>,
    any: bool,
    event: OwnedHandle,
}

fn set(event: &OwnedHandle) {
    // SAFETY: an event, or at least an open handle, which Windows checks.
    unsafe { SetEvent(event.as_raw_handle()) };
}

/// A hold of our own of an event that a block names.
///
/// # Safety
/// It's an open handle.
unsafe fn own(event: HANDLE) -> Result<OwnedHandle, Status> {
    // SAFETY: the caller's word.
    unsafe { BorrowedHandle::borrow_raw(event) }.try_clone_to_owned().map_err(|_| INVALID)
}

fn gpu_address(cell: &Cell) -> u64 {
    0x10_0000_0000 + (cell.address as u64 & 0xFFFF_FFFF)
}

impl State {
    /// Gets on with everything that can be done now.
    pub fn step(&mut self) {
        let mut moved = true;
        while std::mem::take(&mut moved) {
            for (handle, queue) in &mut self.queues {
                let pages = matches!(self.objects.get(handle), Some(Object::PagingQueue { .. }));
                while let Some(step) = queue.front() {
                    match step {
                        Step::Work if self.held || (pages && self.holds_paging) => break,
                        Step::Work => {}
                        Step::Raise(object, value) => object.raise(*value),
                        Step::Wait(object, value) if !object.reached(*value) => break,
                        Step::Wait(..) => {}
                        Step::Wake(event) => set(event),
                    }
                    queue.pop_front();
                    moved = true;
                }
            }
        }
        self.waits.retain(|wait| {
            let mut each = wait.objects.iter().map(|(object, value)| object.reached(*value));
            let over = if wait.any { each.any(|reached| reached) } else { each.all(|reached| reached) };
            if over {
                set(&wait.event);
            }
            !over
        });
    }

    pub fn sync(&mut self, handle: u32) -> Result<Arc<SyncObject>, Status> {
        match self.objects.get(&handle) {
            Some(Object::Sync(object)) => Ok(Arc::clone(object)),
            _ => Err(self.not_a(handle, "sync object")),
        }
    }

    pub fn context(&mut self, handle: u32) -> Result<u32, Status> {
        match self.objects.get(&handle) {
            Some(Object::Context { device }) => Ok(*device),
            _ => Err(self.not_a(handle, "context")),
        }
    }

    fn queue(&mut self, handle: u32) -> Result<u32, Status> {
        match self.objects.get(&handle) {
            Some(Object::HardwareQueue { device, .. }) => Ok(*device),
            _ => Err(self.not_a(handle, "hardware queue")),
        }
    }

    /// # Safety
    /// The block's pointers are good for what is beside them, as for [`super::Graphics::call`].
    pub unsafe fn create_context(&mut self, block: &mut d3d::D3DKMT_CREATECONTEXTVIRTUAL) -> Outcome {
        self.device(block.hDevice)?;
        // SAFETY: a number, however it's read.
        let flags = unsafe { block.Flags.Anonymous.Value };
        if flags & 0x4 != 0 || block.NodeOrdinal >= ENGINES {
            self.wrong(format!("a context on engine {} with flags {flags:#x}", block.NodeOrdinal));
        }
        if !(0..d3d::D3DKMT_CLIENTHINT_MAX).contains(&block.ClientHint) {
            self.wrong(format!("a context for programs of kind {:#x}", block.ClientHint));
        }
        // SAFETY: the caller's word.
        let private = unsafe { list(block.pPrivateDriverData.cast::<u8>(), block.PrivateDriverDataSize) };
        let private = private.ok_or(INVALID)?;
        if self.vendor == Vendor::Amd && amd::context::check(private).is_err() {
            self.wrong("a context's private data that the driver can't read".into());
            return Err(INVALID);
        }
        // Without data NVIDIA's driver makes one only for signals and waits.
        if self.vendor == Vendor::Nvidia && private.is_empty() && flags & 0x8 == 0 {
            return Err(Status(0xC000_0001));
        }
        if self.vendor == Vendor::Nvidia
            && private.is_empty()
            && block.ClientHint == d3d::D3DKMT_CLIENTHINT_CDD
        {
            return Err(Status(0xC000_0017));
        }
        if self.vendor == Vendor::Nvidia && !private.is_empty() {
            if let Err(why) = self.look_at_names(private) {
                self.wrong(why);
                return Err(INVALID);
            }
            // SAFETY: the data is longer than this. It's the driver's own answer.
            unsafe { block.pPrivateDriverData.cast::<u32>().add(8).write_unaligned(0x600D) };
        }
        block.hContext = self.add(Object::Context { device: block.hDevice });
        DONE
    }

    /// NVIDIA's driver looks up events in the process that it's in, so they have to be there.
    fn look_at_names(&mut self, private: &[u8]) -> Result<(), String> {
        let word =
            |at| u32_at(private, at).map_err(|_| "a context's private data that is too short".to_string());
        match (word(4)?, private.len()) {
            (0x10000, 3204) => {}
            (0x10004, 3573) => return Ok(()),
            (version, bytes) => {
                return Err(format!("a context's private data of version {version:#x}, {bytes} bytes"));
            }
        }
        if word(0xC40)? != std::process::id() {
            return Err("a context that names another program".into());
        }
        self.events = 0;
        for at in [0xC48, 0xC50, 0xC58] {
            let event =
                u64_at(private, at).map_err(|_| "a context without a place for its events".to_string())?;
            let mut flags = 0;
            let handle = std::ptr::with_exposed_provenance_mut(event as usize);
            // SAFETY: Windows checks the handle, and there is a place for the answer.
            if event != 0 && unsafe { GetHandleInformation(handle, &raw mut flags) } == 0 {
                return Err("a context that names an event which isn't there".into());
            }
            self.events += usize::from(event != 0);
        }
        Ok(())
    }

    /// Whether the card isn't through with what a device's contexts and queues were given.
    pub fn has_work(&self, device: u32) -> bool {
        let is_its = |queue| self.objects.get(queue).and_then(Object::device) == Some(device);
        self.queues.iter().any(|(queue, steps)| !steps.is_empty() && is_its(queue))
    }

    /// A context or a hardware queue of this device goes, with what it still had to do.
    fn drop_queue(&mut self, handle: u32, device: u32) {
        let steps = self.queues.remove(&handle).unwrap_or_default();
        if self.hangs_at_the_end && steps.iter().any(|step| matches!(step, Step::Work)) {
            self.reset_by(Some(device));
        }
    }

    pub fn destroy_context(&mut self, handle: u32) -> Outcome {
        let device = self.context(handle)?;
        let has_queue = self
            .objects
            .values()
            .any(|object| matches!(object, Object::HardwareQueue { context, .. } if *context == handle));
        if has_queue && !self.kept_something {
            self.wrong("a context was destroyed before its queues".into());
        }
        self.objects.remove(&handle);
        self.drop_queue(handle, device);
        DONE
    }

    /// # Safety
    /// As for [`Self::create_context`].
    pub unsafe fn submit(&mut self, block: &d3d::D3DKMT_SUBMITCOMMAND) -> Outcome {
        // SAFETY: the caller's word, for both.
        let (private, history) = unsafe {
            (
                list(block.pPrivateDriverData.cast::<u8>(), block.PrivateDriverDataSize),
                list(block.HistoryBufferArray.cast_const(), block.NumHistoryBuffers),
            )
        };
        let (Some(private), Some(history)) = (private, history) else {
            self.wrong("a size without data".into());
            return Err(INVALID);
        };
        let contexts = block.BroadcastContext.get(..block.BroadcastContextCount as usize).ok_or(INVALID)?;
        if contexts.is_empty() || block.NumPrimaries != 0 || block.PresentHistoryToken != 0 {
            self.wrong("work for no context, for a screen or with a token".into());
        }
        if self.vendor == Vendor::Amd && amd::command_data::check(private, block.Commands).is_err() {
            self.wrong("work's private data that the driver can't read".into());
            return Err(INVALID);
        }
        for &handle in history {
            if !matches!(self.objects.get(&handle), Some(Object::Allocation(_))) {
                return Err(self.not_a(handle, "allocation"));
            }
        }
        for &context in contexts {
            self.context(context)?;
            self.queues.entry(context).or_default().push_back(Step::Work);
        }
        self.submitted.push(Submitted {
            queue: contexts[0],
            commands: block.Commands,
            length: block.CommandLength,
            private_data: private.to_vec(),
        });
        DONE
    }

    /// A new fence at the first free place.
    fn plain_fence(&mut self, device: u32) -> Result<(u32, Cell), Status> {
        let cell = self.fences.take().map_err(|_| Status::NO_MEMORY)?;
        cell.set(0);
        let object = SyncObject {
            device,
            kind: KIND_MONITORED_FENCE,
            flags: 0,
            cell: cell.clone(),
            section: None,
            of_queue: true,
            event: None,
        };
        Ok((self.add(Object::Sync(Arc::new(object))), cell))
    }

    fn forget_fence(&mut self, handle: u32) {
        if let Some(Object::Sync(object)) = self.objects.remove(&handle) {
            self.fences.give_back(object.cell.address);
        }
    }

    pub fn create_paging_queue(&mut self, block: &mut d3d::D3DKMT_CREATEPAGINGQUEUE) -> Outcome {
        self.device(block.hDevice)?;
        let (fence, cell) = self.plain_fence(block.hDevice)?;
        let queue = Object::PagingQueue { device: block.hDevice, fence, raised: 0 };
        block.hPagingQueue = self.add(queue);
        block.hSyncObject = fence;
        block.FenceValueCPUVirtualAddress = std::ptr::with_exposed_provenance_mut(cell.address);
        DONE
    }

    pub fn destroy_paging_queue(&mut self, handle: u32) -> Outcome {
        let Some(Object::PagingQueue { fence, .. }) = self.objects.get(&handle) else {
            return Err(self.not_a(handle, "paging queue"));
        };
        let fence = *fence;
        self.forget_fence(fence);
        self.objects.remove(&handle);
        self.queues.remove(&handle);
        DONE
    }

    /// # Safety
    /// As for [`Self::create_context`].
    pub unsafe fn create_hardware_queue(&mut self, block: &mut d3d::D3DKMT_CREATEHWQUEUE) -> Outcome {
        let device = self.context(block.hHwContext)?;
        // SAFETY: a number, however it's read.
        let flags = unsafe { block.Flags.Anonymous.Value };
        if flags & !0x6 != 0 || self.vendor == Vendor::Amd {
            self.wrong(format!("a hardware queue with flags {flags:#x}"));
        }
        self.queue_flags = flags;
        let size = block.PrivateDriverDataSize;
        // SAFETY: the caller's word.
        let private = unsafe { list(block.pPrivateDriverData.cast::<u8>(), size) };
        // As NVIDIA's, it names an allocation by the handle that this process has for it.
        let at = if size == 180 { 0x24 } else { 0 };
        let named = private.and_then(|private| u32_at(private, at).ok());
        if !matches!(named.and_then(|named| self.objects.get(&named)), Some(Object::Allocation(_))) {
            return Err(INVALID);
        }
        self.queue_named = named.unwrap_or_default();
        let gap = self.fences.take_row(GAP).map_err(|_| Status::NO_MEMORY)?;
        let gap = gap.iter().map(|cell| cell.address).collect();
        let (fence, cell) = self.plain_fence(device)?;
        let queue = Object::HardwareQueue { context: block.hHwContext, device, fence, gap };
        block.hHwQueue = self.add(queue);
        block.hHwQueueProgressFence = fence;
        block.HwQueueProgressFenceCPUVirtualAddress = std::ptr::with_exposed_provenance_mut(cell.address);
        block.HwQueueProgressFenceGPUVirtualAddress = gpu_address(&cell);
        if size >= 8 {
            // SAFETY: there is room for this by the size. It's the driver's own answer.
            unsafe { block.pPrivateDriverData.cast::<u32>().add(1).write_unaligned(0x600D) };
        }
        DONE
    }

    pub fn destroy_hardware_queue(&mut self, handle: u32) -> Outcome {
        let device = self.queue(handle)?;
        if let Some(Object::HardwareQueue { fence, gap, .. }) = self.objects.remove(&handle) {
            self.forget_fence(fence);
            gap.into_iter().for_each(|address| self.fences.give_back(address));
        }
        self.drop_queue(handle, device);
        DONE
    }

    /// # Safety
    /// As for [`Self::create_context`].
    pub unsafe fn submit_to_queue(&mut self, block: &d3d::D3DKMT_SUBMITCOMMANDTOHWQUEUE) -> Outcome {
        self.queue(block.hHwQueue)?;
        if block.NumPrimaries != 0 || !block.WrittenPrimaries.is_null() {
            self.wrong("work for a screen".into());
        }
        // SAFETY: the caller's word.
        let private = unsafe { list(block.pPrivateDriverData.cast::<u8>(), block.PrivateDriverDataSize) };
        let private_data = private.ok_or(INVALID)?.to_vec();
        let Some(Object::HardwareQueue { fence, .. }) = self.objects.get(&block.hHwQueue) else {
            return Err(INVALID);
        };
        let fence = *fence;
        let fence = self.sync(fence)?;
        let queue = self.queues.entry(block.hHwQueue).or_default();
        queue.push_back(Step::Work);
        queue.push_back(Step::Raise(fence, block.HwQueueProgressFenceId));
        self.submitted.push(Submitted {
            queue: block.hHwQueue,
            commands: block.CommandBuffer,
            length: block.CommandLength,
            private_data,
        });
        DONE
    }

    pub fn create_sync_object(&mut self, block: &mut d3d::D3DKMT_CREATESYNCHRONIZATIONOBJECT2) -> Outcome {
        self.device(block.hDevice)?;
        let kind = block.Info.Type as u32;
        // SAFETY: numbers, however they are read.
        let (flags, initial) =
            unsafe { (block.Info.Flags.Anonymous.Value, block.Info.Anonymous.Fence.FenceValue) };
        let known = match kind {
            // As Windows does.
            KIND_CPU_NOTIFICATION => flags == 0,
            kind => flags & !KNOWN_FLAGS == 0 && (kind <= 3 || kind == KIND_MONITORED_FENCE),
        };
        if !known {
            self.wrong(format!("a sync object of kind {kind} with flags {flags:#x}"));
            return Err(INVALID);
        }
        if flags & BY_HANDLE == SHARED {
            return Err(self.shared_by_a_number());
        }
        let event = if kind == KIND_CPU_NOTIFICATION {
            // SAFETY: with this kind the union has an event, open by the caller's word.
            Some(unsafe { own(block.Info.Anonymous.CPUNotification.Event) }?)
        } else {
            None
        };
        let plain = kind == KIND_MONITORED_FENCE && flags & BY_HANDLE != BY_HANDLE;
        let (cell, section) = if plain {
            (self.fences.take().map_err(|_| Status::NO_MEMORY)?, None)
        } else {
            // The value has a page of its own. What it is stands on the next one.
            let section = Section::new(2 * PAGE).map_err(|_| Status::NO_MEMORY)?;
            let section = Arc::new(section);
            for (place, word) in [MAGIC, u64::from(kind), u64::from(flags)].into_iter().enumerate() {
                Cell::new(section.address + PAGE + 8 * place, Arc::clone(&section) as _).set(word);
            }
            (Cell::new(section.address, Arc::clone(&section) as _), Some(section))
        };
        // A mutex says if it's free, and a semaphore has its most before its first count.
        cell.set(match kind {
            KIND_MUTEX => u64::from(initial as u32 != 0),
            KIND_SEMAPHORE => initial >> 32,
            _ => initial,
        });
        let device = block.hDevice;
        let object = SyncObject { device, kind, flags, cell: cell.clone(), section, of_queue: false, event };
        block.hSyncObject = self.add(Object::Sync(Arc::new(object)));
        if kind == KIND_MONITORED_FENCE {
            block.Info.Anonymous.MonitoredFence.FenceValueCPUVirtualAddress =
                std::ptr::with_exposed_provenance_mut(cell.address);
            let on_the_card = if flags & NO_GPU_ACCESS == 0 { gpu_address(&cell) } else { 0 };
            block.Info.Anonymous.MonitoredFence.FenceValueGPUVirtualAddress = on_the_card;
        }
        DONE
    }

    pub fn destroy_sync_object(&mut self, handle: u32) -> Outcome {
        if self.sync(handle)?.of_queue {
            self.wrong("a queue's own fence was destroyed".into());
            return Err(INVALID);
        }
        self.forget_fence(handle);
        DONE
    }

    /// Opens what is in a section, if it was made with these flags. With none given any will do.
    fn open_sync(
        &mut self,
        device: u32,
        section: Section,
        flags: Option<u32>,
    ) -> Result<(u32, Cell), Status> {
        let section = Arc::new(section);
        let word =
            |place: usize| Cell::new(section.address + PAGE + 8 * place, Arc::clone(&section) as _).get();
        // A resource's section is longer than this too, so it's safe to look.
        let free = if word(1) == u64::from(KIND_MONITORED_FENCE) { UNTIL_THE_LAST } else { 0 };
        if word(0) != MAGIC || flags.is_some_and(|flags| (u64::from(flags) ^ word(2)) & !u64::from(free) != 0)
        {
            return Err(INVALID);
        }
        let cell = Cell::new(section.address, Arc::clone(&section) as _);
        let (kind, flags) = (word(1) as u32, word(2) as u32);
        let (cell_too, section) = (cell.clone(), Some(section));
        let object =
            SyncObject { device, kind, flags, cell: cell_too, section, of_queue: false, event: None };
        Ok((self.add(Object::Sync(Arc::new(object))), cell))
    }

    pub fn open_sync_object_anywhere(
        &mut self,
        block: &mut d3d::D3DKMT_OPENSYNCOBJECTFROMNTHANDLE,
    ) -> Outcome {
        // SAFETY: the caller's word that this is an open handle.
        let handle = unsafe { BorrowedHandle::borrow_raw(block.hNtHandle) };
        let section = Section::by_handle(handle).map_err(|_| INVALID)?;
        // This older call has no device.
        let (object, _) = self.open_sync(0, section, None)?;
        // Windows refuses it for a monitored fence.
        if self.sync(object)?.kind == KIND_MONITORED_FENCE {
            self.forget_fence(object);
            return Err(INVALID);
        }
        block.hSyncObject = object;
        DONE
    }

    pub fn open_sync_object_by_handle(
        &mut self,
        block: &mut d3d::D3DKMT_OPENSYNCOBJECTFROMNTHANDLE2,
    ) -> Outcome {
        self.device(block.hDevice)?;
        // SAFETY: the caller's word that this is an open handle, and a number however it's read.
        let (handle, flags) =
            unsafe { (BorrowedHandle::borrow_raw(block.hNtHandle), block.Flags.Anonymous.Value) };
        let section = Section::by_handle(handle).map_err(|_| INVALID)?;
        let (object, cell) = self.open_sync(block.hDevice, section, Some(flags))?;
        block.hSyncObject = object;
        // The older kinds have none here.
        if (self.sync(object)?.kind == KIND_MONITORED_FENCE) != self.mixes_up_kinds {
            block.Anonymous.MonitoredFence.FenceValueCPUVirtualAddress =
                std::ptr::with_exposed_provenance_mut(cell.address);
            block.Anonymous.MonitoredFence.FenceValueGPUVirtualAddress = gpu_address(&cell);
        }
        DONE
    }

    /// Objects of this device, each with its value.
    ///
    /// # Safety
    /// Both lists are null, or as long as `count` says.
    unsafe fn objects_at(
        &mut self,
        device: u32,
        objects: *const u32,
        values: *const u64,
        count: u32,
    ) -> Result<Vec<(Arc<SyncObject>, u64)>, Status> {
        // SAFETY: the caller's word.
        let (objects, values) = unsafe { (list(objects, count), list(values, count)) };
        let (Some(objects), Some(values)) = (objects, values) else {
            self.wrong("a count without a list".into());
            return Err(INVALID);
        };
        let mut all = Vec::new();
        for (&handle, &value) in objects.iter().zip(values) {
            let object = self.sync(handle)?;
            if object.device != device && object.device != 0 {
                self.wrong(format!("{handle:#x} was used on another device"));
                return Err(INVALID);
            }
            all.push((object, value));
        }
        Ok(all)
    }

    /// # Safety
    /// As for [`Self::create_context`].
    pub unsafe fn signal_from_cpu(
        &mut self,
        block: &d3d::D3DKMT_SIGNALSYNCHRONIZATIONOBJECTFROMCPU,
    ) -> Outcome {
        self.device(block.hDevice)?;
        let (objects, values) = (block.ObjectHandleArray, block.FenceValueArray);
        // SAFETY: the caller's word.
        let all = unsafe { self.objects_at(block.hDevice, objects, values, block.ObjectCount) }?;
        all.iter().for_each(|(object, value)| object.raise(*value));
        DONE
    }

    /// The values of a union that has a list for monitored fences and one number for the others.
    ///
    /// # Safety
    /// If the first object is a monitored fence, `each` is good for `count`.
    unsafe fn either(
        &mut self,
        device: u32,
        objects: *const u32,
        count: u32,
        each: *const u64,
        all: u64,
    ) -> Result<Vec<(Arc<SyncObject>, u64)>, Status> {
        // SAFETY: the caller of `call` vouches for this list.
        let first = unsafe { list(objects, count) }.and_then(|handles| handles.first().copied());
        let Some(first) = first else {
            self.wrong("a signal or a wait without objects".into());
            return Err(INVALID);
        };
        if self.sync(first)?.kind == KIND_MONITORED_FENCE {
            // SAFETY: the caller's word.
            return unsafe { self.objects_at(device, objects, each, count) };
        }
        let values = vec![all; count as usize];
        // SAFETY: a list of that length.
        unsafe { self.objects_at(device, objects, values.as_ptr(), count) }
    }

    /// # Safety
    /// As for [`Self::create_context`].
    pub unsafe fn signal_from_gpu(
        &mut self,
        block: &d3d::D3DKMT_SIGNALSYNCHRONIZATIONOBJECTFROMGPU2,
    ) -> Outcome {
        // SAFETY: the caller's word.
        let contexts = unsafe { list(block.BroadcastContextArray, block.BroadcastContextCount) };
        let contexts = contexts.ok_or(INVALID)?.to_vec();
        let device = self.context(*contexts.first().ok_or(INVALID)?)?;
        // SAFETY: a number, however it's read.
        if unsafe { block.Flags.Anonymous.Value } & WAKE_EVENT != 0 {
            // SAFETY: with this flag the union has an event.
            let event = unsafe { own(block.Anonymous.CpuEventHandle) }?;
            self.queues.entry(contexts[0]).or_default().push_back(Step::Wake(event));
            return DONE;
        }
        // SAFETY: the union has a list if the objects are monitored fences, by the caller's word.
        let all = unsafe {
            let (each, one) = (block.Anonymous.MonitoredFenceValueArray, block.Anonymous.FenceValue);
            self.either(device, block.ObjectHandleArray, block.ObjectCount, each, one)
        }?;
        for context in contexts {
            self.context(context)?;
            let steps = all.iter().map(|(object, value)| Step::Raise(Arc::clone(object), *value));
            self.queues.entry(context).or_default().extend(steps);
        }
        DONE
    }

    /// # Safety
    /// As for [`Self::create_context`].
    pub unsafe fn signal_from_queues(
        &mut self,
        block: &d3d::D3DKMT_SUBMITSIGNALSYNCOBJECTSTOHWQUEUE,
    ) -> Outcome {
        // SAFETY: the caller's word.
        let queues = unsafe { list(block.BroadcastHwQueueArray, block.BroadcastHwQueueCount) };
        for &queue in queues.ok_or(INVALID)? {
            let device = self.queue(queue)?;
            let (objects, values) = (block.ObjectHandleArray, block.FenceValueArray);
            // SAFETY: the caller's word.
            let all = unsafe { self.objects_at(device, objects, values, block.ObjectCount) }?;
            let steps = all.into_iter().map(|(object, value)| Step::Raise(object, value));
            self.queues.entry(queue).or_default().extend(steps);
        }
        DONE
    }

    /// # Safety
    /// As for [`Self::create_context`].
    pub unsafe fn wait_in_queue(&mut self, block: &d3d::D3DKMT_SUBMITWAITFORSYNCOBJECTSTOHWQUEUE) -> Outcome {
        let device = self.queue(block.hHwQueue)?;
        let (objects, values) = (block.ObjectHandleArray, block.FenceValueArray);
        // SAFETY: the caller's word.
        let all = unsafe { self.objects_at(device, objects, values, block.ObjectCount) }?;
        let steps = all.into_iter().map(|(object, value)| Step::Wait(object, value));
        self.queues.entry(block.hHwQueue).or_default().extend(steps);
        DONE
    }

    /// # Safety
    /// As for [`Self::create_context`].
    pub unsafe fn wait_on_gpu(&mut self, block: &d3d::D3DKMT_WAITFORSYNCHRONIZATIONOBJECTFROMGPU) -> Outcome {
        let device = self.context(block.hContext)?;
        // SAFETY: the union has a list if the objects are monitored fences, by the caller's word.
        let all = unsafe {
            let (each, one) = (block.Anonymous.MonitoredFenceValueArray, block.Anonymous.FenceValue);
            self.either(device, block.ObjectHandleArray, block.ObjectCount, each, one)
        }?;
        // As Windows does. There's nothing to wait for.
        if all.iter().any(|(object, _)| object.event.is_some()) {
            return Err(INVALID);
        }
        let steps = all.into_iter().map(|(object, value)| Step::Wait(object, value));
        self.queues.entry(block.hContext).or_default().extend(steps);
        DONE
    }

    /// # Safety
    /// As for [`Self::create_context`].
    pub unsafe fn wait_on_cpu(&mut self, block: &d3d::D3DKMT_WAITFORSYNCHRONIZATIONOBJECTFROMCPU) -> Outcome {
        self.device(block.hDevice)?;
        let (objects, values) = (block.ObjectHandleArray, block.FenceValueArray);
        // SAFETY: the caller's word, also that the event is an open handle.
        let (objects, event) = unsafe {
            (self.objects_at(block.hDevice, objects, values, block.ObjectCount)?, own(block.hAsyncEvent)?)
        };
        // SAFETY: a number, however it's read.
        let any = unsafe { block.Flags.Anonymous.Value } & 1 != 0;
        self.waits.push(CpuWait { objects, any, event });
        DONE
    }
}
