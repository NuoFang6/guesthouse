//! Class numbers and controls that are the same on every generation. All are in NVIDIA's public
//! open kernel module headers, under these names or close to them.

pub const ROOT_CLIENT: u32 = 0x41;
pub const DEVICE: u32 = 0x80;
pub const SUBDEVICE: u32 = 0x2080;
pub const MEMORY_LOCAL_USER: u32 = 0x40;
pub const MEMORY_SYSTEM: u32 = 0x3E;
pub const VIRTUAL_ADDRESS_SPACE: u32 = 0x90F1;
pub const MEMORY_VIRTUAL: u32 = 0x50A0;
pub const CHANNEL_GROUP: u32 = 0xA06C;
pub const CONTEXT_SHARE: u32 = 0x9067;
pub const DEFERRED_API: u32 = 0x5080;

pub const CONTROL_GET_WORK_SUBMIT_TOKEN: u32 = 0xC36F_0108;
pub const CONTROL_SET_TIMESLICE: u32 = 0xA06C_0103;
pub const CONTROL_SCHEDULE_CHANNEL_GROUP: u32 = 0xA06C_0101;
/// The same for one channel, which is how a channel that joins a running group is started.
pub const CONTROL_SCHEDULE_CHANNEL: u32 = 0xA06F_0103;
pub const CONTROL_GET_CLASS_ENGINE: u32 = 0x906F_0101;
/// Keeps a control for the GPU to run when a channel reaches a method naming it.
pub const CONTROL_DEFERRED_API: u32 = 0x5080_0103;
/// Moves a channel to another ring. Meant to be deferred.
pub const CONTROL_UPDATE_CHANNEL_INFO: u32 = 0x2080_1116;
pub const CONTROL_GET_TIME: u32 = 0x2080_0403;
/// The RM's event buffer (`cl90cd.h`): records the driver writes into memory its user only reads.
pub const EVENT_BUFFER: u32 = 0x90CD;
pub const CONTROL_EVENT_BUFFER_ENABLE: u32 = 0x90CD_0101;
/// Sends this user's context switches on the graphics engine to an event buffer
/// (`NV2080_CTRL_CMD_GR_FECS_BIND_EVTBUF_FOR_UID_V2`).
pub const CONTROL_BIND_CONTEXT_SWITCHES: u32 = 0x2080_1238;
pub const CONTROL_GET_GPU_ID: u32 = 0x2080_0142;
pub const CONTROL_GET_PROBED_IDS: u32 = 0x0000_0214;
pub const CONTROL_GET_ATTACHED_IDS: u32 = 0x0000_0201;
/// The `_V2` form, whose parameters hold no pointer.
pub const CONTROL_GET_GPU_ID_INFO: u32 = 0x0000_0205;
pub const CONTROL_GET_GPU_PCI_INFO: u32 = 0x0000_021B;
pub const CONTROL_EXPORT_OBJECT_TO_FD: u32 = 0x0000_3D05;

/// The RM's engine numbers for the two engines channels run on here.
pub const ENGINE_GRAPHICS: u32 = 1;
pub const ENGINE_COPY_0: u32 = 9;

/// Entries of the bus information control that clear a counter when read. Their names end in `CLEAR`.
pub const BUS_ENTRIES_THAT_CLEAR: [u32; 8] = [0x20, 0x21, 0x22, 0x23, 0x28, 0x29, 0x2A, 0x2B];

/// No public names. A native encoding session takes a slot with the first when it opens and gives it
/// back with the second, which is how these are known: by watching one.
pub const CONTROL_ENCODE_SLOT_TAKE: u32 = 0x2080_8163;
pub const CONTROL_ENCODE_SLOT_GIVE_BACK: u32 = 0x2080_8164;
