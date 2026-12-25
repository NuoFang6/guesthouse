//! Windows' own graphics kernel, as a list of calls that each take one block.
//!
//! Everything this crate does to a card goes through [`Graphics`], so the tests' stand-in sees the very
//! blocks that Windows would. The functions themselves are looked up only once a card is chosen. A program
//! with the stand-in has none of them.

use std::ffi::{CStr, c_void};
use std::io;

use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Graphics::Direct3D as d3d;
use windows_sys::Win32::Foundation::{HANDLE, NTSTATUS};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows_sys::core::w;

/// The one call that takes four arguments, as a block like the others.
#[repr(C)]
pub struct ShareObjects {
    pub count: u32,
    pub objects: *const u32,
    pub attributes: *const OBJECT_ATTRIBUTES,
    pub access: u32,
    pub handle: *mut HANDLE,
}

/// A block that one call takes.
///
/// # Safety
/// `CALL` is the call that Windows gives such a block to.
pub unsafe trait Block {
    const CALL: Call;
}

macro_rules! calls {
    ($($call:ident $function:literal $block:ty,)*) => {
        /// A function of the graphics kernel.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum Call {
            $($call,)*
        }

        impl Call {
            const ALL: &[Self] = &[$(Self::$call,)*];

            /// What Windows calls it.
            pub fn name(self) -> &'static CStr {
                match self {
                    $(Self::$call => $function,)*
                }
            }
        }

        // SAFETY: in Windows' header the function of this name takes this block.
        $(unsafe impl Block for $block {
            const CALL: Call = Call::$call;
        })*
    };
}

calls! {
    EnumAdapters c"D3DKMTEnumAdapters2" d3d::D3DKMT_ENUMADAPTERS2,
    CloseAdapter c"D3DKMTCloseAdapter" d3d::D3DKMT_CLOSEADAPTER,
    QueryAdapter c"D3DKMTQueryAdapterInfo" d3d::D3DKMT_QUERYADAPTERINFO,
    QueryVideoMemory c"D3DKMTQueryVideoMemoryInfo" d3d::D3DKMT_QUERYVIDEOMEMORYINFO,
    QueryClock c"D3DKMTQueryClockCalibration" d3d::D3DKMT_QUERYCLOCKCALIBRATION,
    QueryStatistics c"D3DKMTQueryStatistics" d3d::D3DKMT_QUERYSTATISTICS,
    CreateDevice c"D3DKMTCreateDevice" d3d::D3DKMT_CREATEDEVICE,
    DestroyDevice c"D3DKMTDestroyDevice" d3d::D3DKMT_DESTROYDEVICE,
    DeviceState c"D3DKMTGetDeviceState" d3d::D3DKMT_GETDEVICESTATE,
    MarkDeviceFailed c"D3DKMTMarkDeviceAsError" d3d::D3DKMT_MARKDEVICEASERROR,
    SetQueuedLimit c"D3DKMTSetQueuedLimit" d3d::D3DKMT_SETQUEUEDLIMIT,
    CreateAllocation c"D3DKMTCreateAllocation2" d3d::D3DKMT_CREATEALLOCATION,
    DestroyAllocation c"D3DKMTDestroyAllocation2" d3d::D3DKMT_DESTROYALLOCATION2,
    Lock c"D3DKMTLock2" d3d::D3DKMT_LOCK2,
    Unlock c"D3DKMTUnlock2" d3d::D3DKMT_UNLOCK2,
    MakeResident c"D3DKMTMakeResident" d3d::D3DDDI_MAKERESIDENT,
    Evict c"D3DKMTEvict" d3d::D3DKMT_EVICT,
    ReserveAddresses c"D3DKMTReserveGpuVirtualAddress" d3d::D3DDDI_RESERVEGPUVIRTUALADDRESS,
    MapAddresses c"D3DKMTMapGpuVirtualAddress" d3d::D3DDDI_MAPGPUVIRTUALADDRESS,
    UpdateAddresses c"D3DKMTUpdateGpuVirtualAddress" d3d::D3DKMT_UPDATEGPUVIRTUALADDRESS,
    FreeAddresses c"D3DKMTFreeGpuVirtualAddress" d3d::D3DKMT_FREEGPUVIRTUALADDRESS,
    CreatePagingQueue c"D3DKMTCreatePagingQueue" d3d::D3DKMT_CREATEPAGINGQUEUE,
    DestroyPagingQueue c"D3DKMTDestroyPagingQueue" d3d::D3DDDI_DESTROYPAGINGQUEUE,
    CreateContext c"D3DKMTCreateContextVirtual" d3d::D3DKMT_CREATECONTEXTVIRTUAL,
    DestroyContext c"D3DKMTDestroyContext" d3d::D3DKMT_DESTROYCONTEXT,
    SetContextPriority c"D3DKMTSetContextInProcessSchedulingPriority"
        d3d::D3DKMT_SETCONTEXTINPROCESSSCHEDULINGPRIORITY,
    Submit c"D3DKMTSubmitCommand" d3d::D3DKMT_SUBMITCOMMAND,
    CreateHardwareQueue c"D3DKMTCreateHwQueue" d3d::D3DKMT_CREATEHWQUEUE,
    DestroyHardwareQueue c"D3DKMTDestroyHwQueue" d3d::D3DKMT_DESTROYHWQUEUE,
    SubmitToHardwareQueue c"D3DKMTSubmitCommandToHwQueue" d3d::D3DKMT_SUBMITCOMMANDTOHWQUEUE,
    SignalFromHardwareQueue c"D3DKMTSubmitSignalSyncObjectsToHwQueue"
        d3d::D3DKMT_SUBMITSIGNALSYNCOBJECTSTOHWQUEUE,
    WaitInHardwareQueue c"D3DKMTSubmitWaitForSyncObjectsToHwQueue"
        d3d::D3DKMT_SUBMITWAITFORSYNCOBJECTSTOHWQUEUE,
    CreateSyncObject c"D3DKMTCreateSynchronizationObject2" d3d::D3DKMT_CREATESYNCHRONIZATIONOBJECT2,
    DestroySyncObject c"D3DKMTDestroySynchronizationObject" d3d::D3DKMT_DESTROYSYNCHRONIZATIONOBJECT,
    OpenSyncObjectAnywhere c"D3DKMTOpenSyncObjectFromNtHandle" d3d::D3DKMT_OPENSYNCOBJECTFROMNTHANDLE,
    OpenSyncObjectByHandle c"D3DKMTOpenSyncObjectFromNtHandle2" d3d::D3DKMT_OPENSYNCOBJECTFROMNTHANDLE2,
    SignalFromCpu c"D3DKMTSignalSynchronizationObjectFromCpu"
        d3d::D3DKMT_SIGNALSYNCHRONIZATIONOBJECTFROMCPU,
    SignalFromGpu c"D3DKMTSignalSynchronizationObjectFromGpu2"
        d3d::D3DKMT_SIGNALSYNCHRONIZATIONOBJECTFROMGPU2,
    WaitOnCpu c"D3DKMTWaitForSynchronizationObjectFromCpu"
        d3d::D3DKMT_WAITFORSYNCHRONIZATIONOBJECTFROMCPU,
    WaitOnGpu c"D3DKMTWaitForSynchronizationObjectFromGpu"
        d3d::D3DKMT_WAITFORSYNCHRONIZATIONOBJECTFROMGPU,
    ShareObjects c"D3DKMTShareObjects" ShareObjects,
    ResourceInfoByHandle c"D3DKMTQueryResourceInfoFromNtHandle" d3d::D3DKMT_QUERYRESOURCEINFOFROMNTHANDLE,
    OpenResourceByHandle c"D3DKMTOpenResourceFromNtHandle" d3d::D3DKMT_OPENRESOURCEFROMNTHANDLE,
}

/// Whoever answers the calls: Windows, or the tests' stand-in for it.
pub trait Graphics: Send + Sync {
    /// Makes one call. Gives Windows' status, which is below zero for a failure.
    ///
    /// # Safety
    /// `block` is the block that belongs to `call`. Each pointer in it is good for what the count or size
    /// beside it says, and nothing else uses any of that until this returns.
    unsafe fn call(&self, call: Call, block: *mut c_void) -> NTSTATUS;
}

type OneBlock = unsafe extern "system" fn(*mut c_void) -> NTSTATUS;
type Share =
    unsafe extern "system" fn(u32, *const u32, *const OBJECT_ATTRIBUTES, u32, *mut HANDLE) -> NTSTATUS;

/// Windows' own functions.
pub struct Windows {
    /// In the order of [`Call::ALL`].
    functions: Vec<OneBlock>,
}

impl Windows {
    /// Looks the functions up. That alone opens no card.
    pub fn load() -> io::Result<Self> {
        // SAFETY: a literal that ends in a zero, and only System32 is searched.
        let library =
            unsafe { LoadLibraryExW(w!("gdi32.dll"), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        if library.is_null() {
            return Err(io::Error::last_os_error());
        }
        let find = |call: &Call| {
            // SAFETY: a library that is never freed, and a name that ends in a zero.
            let found = unsafe { GetProcAddress(library, call.name().as_ptr().cast()) };
            found.ok_or_else(|| {
                io::Error::other(format!("this Windows has no {}", call.name().to_string_lossy()))
            })
        };
        let functions = Call::ALL.iter().map(|call| {
            // SAFETY: each takes one pointer and gives a status, by Windows' header. The one that doesn't is
            // turned back into what it is before it's called.
            find(call).map(|found| unsafe {
                std::mem::transmute::<unsafe extern "system" fn() -> isize, OneBlock>(found)
            })
        });
        Ok(Self { functions: functions.collect::<io::Result<_>>()? })
    }
}

impl Graphics for Windows {
    unsafe fn call(&self, call: Call, block: *mut c_void) -> NTSTATUS {
        let function = self.functions[call as usize];
        if call != Call::ShareObjects {
            // SAFETY: the caller's promise is what the function asks for.
            return unsafe { function(block) };
        }
        // SAFETY: the function that this name stands for has these arguments, and the block of this call is
        // a `ShareObjects`, whose pointers are good by the caller's promise.
        unsafe {
            let share = std::mem::transmute::<OneBlock, Share>(function);
            let block = &*block.cast::<ShareObjects>();
            share(block.count, block.objects, block.attributes, block.access, block.handle)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_call_is_at_its_own_place_in_the_list() {
        for (place, &call) in Call::ALL.iter().enumerate() {
            assert_eq!(call as usize, place, "{call:?}");
        }
    }

    /// The blocks that the guest's kernel sends whole are as long here as they are there.
    #[test]
    fn the_blocks_have_the_sizes_the_guest_uses() {
        assert_eq!(size_of::<d3d::D3DKMT_CREATESYNCHRONIZATIONOBJECT2>(), 96);
        assert_eq!(size_of::<d3d::D3DDDI_MAPGPUVIRTUALADDRESS>(), 104);
        assert_eq!(size_of::<d3d::D3DDDI_RESERVEGPUVIRTUALADDRESS>(), 72);
        assert_eq!(size_of::<d3d::D3DKMT_SUBMITCOMMAND>(), 384);
        assert_eq!(size_of::<d3d::D3DKMT_SUBMITCOMMANDTOHWQUEUE>(), 56);
        assert_eq!(size_of::<d3d::D3DKMT_GETDEVICESTATE>(), 56);
        assert_eq!(size_of::<d3d::D3DKMT_QUERYSTATISTICS>(), 0x328);
        assert_eq!(size_of::<d3d::D3DDDI_UPDATEGPUVIRTUALADDRESS_OPERATION>(), 64);
    }
}
