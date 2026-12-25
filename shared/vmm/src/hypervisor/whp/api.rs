// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The functions of `WinHvPlatform.dll` and `WinHvEmulation.dll`, looked up when first needed.
//!
//! Both come with an optional part of Windows. Linked in the usual way, a PC without it would
//! refuse to start the program at all, and nobody would be told what to turn on.

use std::ffi::{CStr, c_void};
use std::io;
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::{HANDLE, HMODULE};
use windows_sys::Win32::System::Hypervisor::*;
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows_sys::core::{BOOL, HRESULT, w};

use crate::error::VmmError;

fn load(name: *const u16) -> Result<HMODULE, VmmError> {
    // SAFETY: `name` is one of this module's nul-terminated literals. Only System32 is searched.
    let module = unsafe { LoadLibraryExW(name, std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
    if module.is_null() {
        return Err(VmmError::unsupported(format!(
            "the Windows feature \"Windows Hypervisor Platform\" is not turned on ({})",
            io::Error::last_os_error()
        )));
    }
    Ok(module)
}

fn symbol(module: HMODULE, name: &CStr) -> Result<*const c_void, VmmError> {
    // SAFETY: `module` is a loaded library that is never freed, and `name` is nul-terminated.
    unsafe { GetProcAddress(module, name.as_ptr().cast()) }
        .map(|f| f as *const c_void)
        .ok_or_else(|| VmmError::unsupported(format!("this Windows has no {}", name.to_string_lossy())))
}

macro_rules! functions {
    ($($library:ident { $($name:ident($($arg:ty),* $(,)?);)* })*) => {
        /// One pointer for each function, under the name Windows gives it.
        #[allow(non_snake_case)]
        pub(super) struct Api {
            $($(pub $name: unsafe extern "system" fn($($arg),*) -> HRESULT,)*)*
        }

        impl Api {
            fn load() -> Result<Self, VmmError> {
                $(let $library = load(w_name::$library())?;)*
                Ok(Self {
                    $($($name: {
                        let name = concat!(stringify!($name), "\0").as_bytes();
                        let name = CStr::from_bytes_with_nul(name).expect("a name with one nul, at its end");
                        let found = symbol($library, name)?;
                        // SAFETY: the signature is the one in Windows' own header for this name.
                        unsafe {
                            std::mem::transmute::<*const c_void, unsafe extern "system" fn($($arg),*) -> HRESULT>(found)
                        }
                    },)*)*
                })
            }
        }
    };
}

mod w_name {
    use super::w;

    pub(super) fn platform() -> *const u16 {
        w!("WinHvPlatform.dll")
    }

    pub(super) fn emulation() -> *const u16 {
        w!("WinHvEmulation.dll")
    }
}

functions! {
    platform {
        WHvGetCapability(WHV_CAPABILITY_CODE, *mut c_void, u32, *mut u32);
        WHvCreatePartition(*mut WHV_PARTITION_HANDLE);
        WHvSetPartitionProperty(WHV_PARTITION_HANDLE, WHV_PARTITION_PROPERTY_CODE, *const c_void, u32);
        WHvGetPartitionProperty(WHV_PARTITION_HANDLE, WHV_PARTITION_PROPERTY_CODE, *mut c_void, u32, *mut u32);
        WHvSetupPartition(WHV_PARTITION_HANDLE);
        WHvResetPartition(WHV_PARTITION_HANDLE);
        WHvSuspendPartitionTime(WHV_PARTITION_HANDLE);
        WHvResumePartitionTime(WHV_PARTITION_HANDLE);
        WHvDeletePartition(WHV_PARTITION_HANDLE);
        WHvMapGpaRange(WHV_PARTITION_HANDLE, *const c_void, u64, u64, WHV_MAP_GPA_RANGE_FLAGS);
        WHvUnmapGpaRange(WHV_PARTITION_HANDLE, u64, u64);
        WHvAdviseGpaRange(WHV_PARTITION_HANDLE, *const WHV_MEMORY_RANGE_ENTRY, u32, WHV_ADVISE_GPA_RANGE_CODE, *const c_void, u32);
        WHvCreateVirtualProcessor(WHV_PARTITION_HANDLE, u32, u32);
        WHvDeleteVirtualProcessor(WHV_PARTITION_HANDLE, u32);
        WHvRunVirtualProcessor(WHV_PARTITION_HANDLE, u32, *mut c_void, u32);
        WHvCancelRunVirtualProcessor(WHV_PARTITION_HANDLE, u32, u32);
        WHvGetVirtualProcessorRegisters(
            WHV_PARTITION_HANDLE, u32, *const WHV_REGISTER_NAME, u32, *mut WHV_REGISTER_VALUE,
        );
        WHvSetVirtualProcessorRegisters(
            WHV_PARTITION_HANDLE, u32, *const WHV_REGISTER_NAME, u32, *const WHV_REGISTER_VALUE,
        );
        WHvTranslateGva(
            WHV_PARTITION_HANDLE, u32, u64, WHV_TRANSLATE_GVA_FLAGS, *mut WHV_TRANSLATE_GVA_RESULT, *mut u64,
        );
        WHvRequestInterrupt(WHV_PARTITION_HANDLE, *const WHV_INTERRUPT_CONTROL, u32);
        WHvPostVirtualProcessorSynicMessage(WHV_PARTITION_HANDLE, u32, u32, *const c_void, u32);
        WHvSignalVirtualProcessorSynicEvent(WHV_PARTITION_HANDLE, WHV_SYNIC_EVENT_PARAMETERS, *mut BOOL);
    }
    emulation {
        WHvEmulatorCreateEmulator(*const WHV_EMULATOR_CALLBACKS, *mut *mut c_void);
        WHvEmulatorDestroyEmulator(*const c_void);
        WHvEmulatorTryIoEmulation(
            *const c_void, *const c_void, *const WHV_VP_EXIT_CONTEXT, *const WHV_X64_IO_PORT_ACCESS_CONTEXT,
            *mut WHV_EMULATOR_STATUS,
        );
        WHvEmulatorTryMmioEmulation(
            *const c_void, *const c_void, *const WHV_VP_EXIT_CONTEXT, *const WHV_MEMORY_ACCESS_CONTEXT,
            *mut WHV_EMULATOR_STATUS,
        );
    }
}

type MapFrom =
    unsafe extern "system" fn(WHV_PARTITION_HANDLE, HANDLE, *const c_void, u64, u64, i32) -> HRESULT;
type Advise = unsafe extern "system" fn(
    WHV_PARTITION_HANDLE,
    *const WHV_MEMORY_RANGE_ENTRY,
    u32,
    WHV_ADVISE_GPA_RANGE_CODE,
    *const c_void,
    u32,
) -> HRESULT;

type ReadGpa = unsafe extern "system" fn(
    WHV_PARTITION_HANDLE,
    u32,
    u64,
    WHV_ACCESS_GPA_CONTROLS,
    *mut c_void,
    u32,
) -> HRESULT;

/// What only a graphics card's memory needs. Older versions of Windows lack it, and run every other guest.
pub(super) struct CardApi {
    pub(super) map_from: MapFrom,
    pub(super) advise: Advise,
    pub(super) read: ReadGpa,
}

pub(super) fn card_api() -> Result<&'static CardApi, VmmError> {
    static API: OnceLock<Result<CardApi, VmmError>> = OnceLock::new();
    let load = || {
        let platform = load(w_name::platform())?;
        // SAFETY: the signatures are those in Windows' own header for these names.
        unsafe {
            Ok(CardApi {
                map_from: std::mem::transmute::<*const c_void, MapFrom>(symbol(
                    platform,
                    c"WHvMapGpaRange2",
                )?),
                advise: std::mem::transmute::<*const c_void, Advise>(symbol(platform, c"WHvAdviseGpaRange")?),
                read: std::mem::transmute::<*const c_void, ReadGpa>(symbol(platform, c"WHvReadGpaRange")?),
            })
        }
    };
    API.get_or_init(load).as_ref().map_err(Clone::clone)
}

/// The loaded functions, or why this PC has none.
pub(super) fn api() -> Result<&'static Api, VmmError> {
    static API: OnceLock<Result<Api, VmmError>> = OnceLock::new();
    API.get_or_init(Api::load).as_ref().map_err(Clone::clone)
}

/// Puts registers and exits where Windows wants them. Its own header aligns their 128-bit numbers to 16 bytes,
/// the bindings only to 8, and WinHvPlatform uses instructions that end the program at any other address.
#[repr(C, align(16))]
pub(super) struct Aligned<T>(pub(super) T);

/// Turn a failed call into an error that names it.
pub(super) fn check(call: &str, result: HRESULT) -> Result<(), VmmError> {
    const E_ACCESSDENIED: HRESULT = 0x8007_0005_u32 as HRESULT;
    const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as HRESULT;
    match result {
        r if r >= 0 => Ok(()),
        E_ACCESSDENIED => Err(VmmError::Denied),
        E_OUTOFMEMORY => Err(VmmError::NoResources),
        r => Err(VmmError::hypervisor(format!("{call} failed with 0x{r:08x}"))),
    }
}
