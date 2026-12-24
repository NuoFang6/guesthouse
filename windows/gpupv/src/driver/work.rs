//! Contexts, queues, the work they get, and what waits for it.

use std::os::windows::io::{AsRawHandle, BorrowedHandle};

use guesthouse_messages::Status;
use guesthouse_messages::sync::{KIND_CPU_NOTIFICATION, KIND_MONITORED_FENCE};
use windows_sys::Wdk::Graphics::Direct3D as d3d;

use super::{Done, Driver, count, start, start_mut};

pub struct NewContext {
    pub device: u32,
    pub node: u32,
    pub engines: u32,
    pub flags: u32,
    pub client: i32,
    /// The driver may write its own answer over this.
    pub private_data: Vec<u8>,
}

/// Work for a context.
pub struct Submission<'a> {
    pub commands: u64,
    pub commands_length: u32,
    pub flags: u32,
    pub present_token: u64,
    pub contexts: &'a [u32],
    pub primaries: &'a [u32],
    pub history: &'a [u32],
    pub private_data: Vec<u8>,
}

/// A fence that the card and the processor both see.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fence {
    /// Where this process reads its value.
    pub address: usize,
    /// Where the card does.
    pub gpu_address: u64,
}

pub struct NewSyncObject {
    pub handle: u32,
    pub fence: Option<Fence>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PagingQueue {
    pub handle: u32,
    pub sync_object: u32,
    pub fence_address: usize,
}

pub struct HardwareQueue {
    pub handle: u32,
    pub sync_object: u32,
    pub fence: Fence,
    pub private_data: Vec<u8>,
}

/// What objects are raised to, or waited for.
#[derive(Clone, Copy)]
pub enum Until<'a> {
    /// A value for each, as monitored fences have.
    Each(&'a [u64]),
    /// One value for all, for the older fences, or for objects that have none.
    All(u64),
}

impl Driver {
    /// Gives the handle, and the private data as the driver left it.
    pub fn create_context(&self, mut new: NewContext) -> Result<(u32, Vec<u8>), Status> {
        let mut block = d3d::D3DKMT_CREATECONTEXTVIRTUAL {
            hDevice: new.device,
            NodeOrdinal: new.node,
            EngineAffinity: new.engines,
            pPrivateDriverData: start_mut(&mut new.private_data),
            PrivateDriverDataSize: count(&new.private_data),
            ClientHint: new.client,
            ..Default::default()
        };
        block.Flags.Anonymous.Value = new.flags;
        // SAFETY: the private data is as long as the block says.
        unsafe { self.call(&mut block) }?;
        Ok((block.hContext, new.private_data))
    }

    pub fn destroy_context(&self, context: u32) -> Done {
        // SAFETY: a block without pointers.
        unsafe { self.call(&mut d3d::D3DKMT_DESTROYCONTEXT { hContext: context }) }
    }

    /// Sets a context's priority among this process's own.
    pub fn set_context_priority(&self, context: u32, priority: i32) -> Done {
        let mut block =
            d3d::D3DKMT_SETCONTEXTINPROCESSSCHEDULINGPRIORITY { hContext: context, Priority: priority };
        // SAFETY: a block without pointers.
        unsafe { self.call(&mut block) }
    }

    pub fn submit(&self, mut work: Submission<'_>) -> Done {
        let mut block = d3d::D3DKMT_SUBMITCOMMAND {
            Commands: work.commands,
            CommandLength: work.commands_length,
            PresentHistoryToken: work.present_token,
            BroadcastContextCount: count(work.contexts),
            pPrivateDriverData: start_mut(&mut work.private_data),
            PrivateDriverDataSize: count(&work.private_data),
            NumPrimaries: count(work.primaries),
            NumHistoryBuffers: count(work.history),
            HistoryBufferArray: start(work.history).cast_mut(),
            ..Default::default()
        };
        block.Flags._bitfield = work.flags;
        block.BroadcastContext[..work.contexts.len()].copy_from_slice(work.contexts);
        block.WrittenPrimaries[..work.primaries.len()].copy_from_slice(work.primaries);
        // SAFETY: the private data and the list are as long as the block says. Windows only reads the list.
        unsafe { self.call(&mut block) }
    }

    pub fn create_hardware_queue(
        &self,
        context: u32,
        flags: u32,
        mut private_data: Vec<u8>,
    ) -> Result<HardwareQueue, Status> {
        let mut block = d3d::D3DKMT_CREATEHWQUEUE {
            hHwContext: context,
            PrivateDriverDataSize: count(&private_data),
            pPrivateDriverData: start_mut(&mut private_data),
            ..Default::default()
        };
        block.Flags.Anonymous.Value = flags;
        // SAFETY: the private data is as long as the block says.
        unsafe { self.call(&mut block) }?;
        Ok(HardwareQueue {
            handle: block.hHwQueue,
            sync_object: block.hHwQueueProgressFence,
            fence: Fence {
                address: block.HwQueueProgressFenceCPUVirtualAddress.addr(),
                gpu_address: block.HwQueueProgressFenceGPUVirtualAddress,
            },
            private_data,
        })
    }

    pub fn destroy_hardware_queue(&self, queue: u32) -> Done {
        // SAFETY: a block without pointers.
        unsafe { self.call(&mut d3d::D3DKMT_DESTROYHWQUEUE { hHwQueue: queue }) }
    }

    pub fn submit_to_hardware_queue(
        &self,
        queue: u32,
        fence_value: u64,
        (commands, commands_length): (u64, u32),
        mut private_data: Vec<u8>,
    ) -> Done {
        let mut block = d3d::D3DKMT_SUBMITCOMMANDTOHWQUEUE {
            hHwQueue: queue,
            HwQueueProgressFenceId: fence_value,
            CommandBuffer: commands,
            CommandLength: commands_length,
            PrivateDriverDataSize: count(&private_data),
            pPrivateDriverData: start_mut(&mut private_data),
            ..Default::default()
        };
        // SAFETY: the private data is as long as the block says, and there are no primaries.
        unsafe { self.call(&mut block) }
    }

    /// Has queues raise fences once what they got before is done.
    pub fn signal_from_queues(&self, queues: &[u32], objects: &[u32], values: &[u64], flags: u32) -> Done {
        assert_eq!(objects.len(), values.len(), "a value for each");
        let mut block = d3d::D3DKMT_SUBMITSIGNALSYNCOBJECTSTOHWQUEUE {
            BroadcastHwQueueCount: count(queues),
            BroadcastHwQueueArray: start(queues),
            ObjectCount: count(objects),
            ObjectHandleArray: start(objects),
            FenceValueArray: start(values),
            ..Default::default()
        };
        block.Flags.Anonymous.Value = flags;
        // SAFETY: the lists are as long as the counts say.
        unsafe { self.call(&mut block) }
    }

    /// Has a queue wait for fences before what it gets next.
    pub fn wait_in_queue(&self, queue: u32, objects: &[u32], values: &[u64]) -> Done {
        assert_eq!(objects.len(), values.len(), "a value for each");
        let mut block = d3d::D3DKMT_SUBMITWAITFORSYNCOBJECTSTOHWQUEUE {
            hHwQueue: queue,
            ObjectCount: count(objects),
            ObjectHandleArray: start(objects),
            FenceValueArray: start(values),
        };
        // SAFETY: the lists are as long as the count says.
        unsafe { self.call(&mut block) }
    }

    pub fn create_paging_queue(&self, device: u32, priority: i32) -> Result<PagingQueue, Status> {
        let mut block =
            d3d::D3DKMT_CREATEPAGINGQUEUE { hDevice: device, Priority: priority, ..Default::default() };
        // SAFETY: the block's pointer is for the answer only.
        unsafe { self.call(&mut block) }?;
        Ok(PagingQueue {
            handle: block.hPagingQueue,
            sync_object: block.hSyncObject,
            fence_address: block.FenceValueCPUVirtualAddress.addr(),
        })
    }

    pub fn destroy_paging_queue(&self, queue: u32) -> Done {
        // SAFETY: a block without pointers.
        unsafe { self.call(&mut d3d::D3DDDI_DESTROYPAGINGQUEUE { hPagingQueue: queue }) }
    }

    /// Makes a sync object. `initial` is as in a message: a fence's first value, or what the older kinds have in
    /// its place. One to be shared is made to be shared [by a handle](Self::share), also where the flags don't say so.
    pub fn create_sync_object(
        &self,
        device: u32,
        kind: u32,
        flags: u32,
        initial: u64,
    ) -> Result<NewSyncObject, Status> {
        let fence = kind == KIND_MONITORED_FENCE;
        let mut block = d3d::D3DKMT_CREATESYNCHRONIZATIONOBJECT2 { hDevice: device, ..Default::default() };
        block.Info.Type = kind as i32;
        let shared = flags & SHARED != 0;
        block.Info.Flags.Anonymous.Value = flags | if shared { SHARED_BY_HANDLE } else { 0 };
        // The first eight bytes of the union: this, a mutex's state, a semaphore's two counts or a fence's value.
        block.Info.Anonymous.Fence.FenceValue = initial;
        // SAFETY: the block's pointers are for the answer only.
        unsafe { self.call(&mut block) }?;
        // SAFETY: numbers and an address, which any bytes will do for. They are only used for the kind they are for.
        let made = unsafe { block.Info.Anonymous.MonitoredFence };
        Ok(NewSyncObject {
            handle: block.hSyncObject,
            fence: fence.then_some(Fence {
                address: made.FenceValueCPUVirtualAddress.addr(),
                gpu_address: made.FenceValueGPUVirtualAddress,
            }),
        })
    }

    /// Makes a sync object that sets this event each time a context signals it.
    pub fn create_notification(&self, device: u32, event: BorrowedHandle<'_>) -> Result<u32, Status> {
        let mut block = d3d::D3DKMT_CREATESYNCHRONIZATIONOBJECT2 { hDevice: device, ..Default::default() };
        block.Info.Type = KIND_CPU_NOTIFICATION as i32;
        block.Info.Anonymous.CPUNotification.Event = event.as_raw_handle();
        // SAFETY: an open event, of which Windows takes its own hold.
        unsafe { self.call(&mut block) }?;
        Ok(block.hSyncObject)
    }

    pub fn destroy_sync_object(&self, object: u32) -> Done {
        // SAFETY: a block without pointers.
        unsafe { self.call(&mut d3d::D3DKMT_DESTROYSYNCHRONIZATIONOBJECT { hSyncObject: object }) }
    }

    /// Raises fences now.
    pub fn signal_from_cpu(&self, device: u32, objects: &[u32], values: &[u64], flags: u32) -> Done {
        assert_eq!(objects.len(), values.len(), "a value for each");
        let mut block = d3d::D3DKMT_SIGNALSYNCHRONIZATIONOBJECTFROMCPU {
            hDevice: device,
            ObjectCount: count(objects),
            ObjectHandleArray: start(objects),
            FenceValueArray: start(values),
            ..Default::default()
        };
        block.Flags.Anonymous.Value = flags;
        // SAFETY: the lists are as long as the count says.
        unsafe { self.call(&mut block) }
    }

    /// Has contexts signal objects once what they got before is done.
    pub fn signal_from_gpu(&self, contexts: &[u32], objects: &[u32], to: Until<'_>, flags: u32) -> Done {
        let mut block = d3d::D3DKMT_SIGNALSYNCHRONIZATIONOBJECTFROMGPU2 {
            ObjectCount: count(objects),
            ObjectHandleArray: start(objects),
            BroadcastContextCount: count(contexts),
            BroadcastContextArray: start(contexts),
            ..Default::default()
        };
        block.Flags.Anonymous.Value = flags & !WAKE_EVENT;
        match to {
            Until::Each(values) => {
                assert_eq!(objects.len(), values.len(), "a value for each");
                block.Anonymous.MonitoredFenceValueArray = start(values);
            }
            Until::All(value) => block.Anonymous.FenceValue = value,
        }
        // SAFETY: the lists are as long as the counts say.
        unsafe { self.call(&mut block) }
    }

    /// Sets an event once what a context got before is done.
    pub fn wake_from_gpu(&self, context: u32, event: BorrowedHandle<'_>) -> Done {
        let mut block = d3d::D3DKMT_SIGNALSYNCHRONIZATIONOBJECTFROMGPU2 {
            BroadcastContextCount: 1,
            BroadcastContextArray: &context,
            ..Default::default()
        };
        block.Flags.Anonymous.Value = WAKE_EVENT;
        block.Anonymous.CpuEventHandle = event.as_raw_handle();
        // SAFETY: one context, as the count says. Windows takes its own hold of the event.
        unsafe { self.call(&mut block) }
    }

    /// Sets an event once fences are at these values, all of them or `any`.
    pub fn wait_on_cpu(
        &self,
        device: u32,
        objects: &[u32],
        values: &[u64],
        any: bool,
        event: BorrowedHandle<'_>,
    ) -> Done {
        assert_eq!(objects.len(), values.len(), "a value for each");
        let mut block = d3d::D3DKMT_WAITFORSYNCHRONIZATIONOBJECTFROMCPU {
            hDevice: device,
            ObjectCount: count(objects),
            ObjectHandleArray: start(objects),
            FenceValueArray: start(values),
            hAsyncEvent: event.as_raw_handle(),
            ..Default::default()
        };
        block.Flags.Anonymous.Value = u32::from(any);
        // SAFETY: the lists are as long as the count says. Windows takes its own hold of the event.
        unsafe { self.call(&mut block) }
    }

    /// Has a context wait for objects before what it gets next.
    pub fn wait_on_gpu(&self, context: u32, objects: &[u32], until: Until<'_>) -> Done {
        let mut block = d3d::D3DKMT_WAITFORSYNCHRONIZATIONOBJECTFROMGPU {
            hContext: context,
            ObjectCount: count(objects),
            ObjectHandleArray: start(objects),
            ..Default::default()
        };
        match until {
            Until::Each(values) => {
                assert_eq!(objects.len(), values.len(), "a value for each");
                block.Anonymous.MonitoredFenceValueArray = start(values);
            }
            Until::All(value) => block.Anonymous.FenceValue = value,
        }
        // SAFETY: the lists are as long as the count says.
        unsafe { self.call(&mut block) }
    }
}

/// A signal's flag: it sets an event, and changes no object.
const WAKE_EVENT: u32 = 0x2;

/// A sync object's flags.
const SHARED: u32 = 0x1;
const SHARED_BY_HANDLE: u32 = 0x2;
