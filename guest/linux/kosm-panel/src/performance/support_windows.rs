//! Windows Direct3D 12 and Direct3D 11 support probes, plus shared dynamic DLL loading.
//! Every DLL is loaded at run time so a missing runtime reports `Missing`, and every COM object
//! and DLL handle is freed before returning.

use super::wire::classify;
use crate::performance::model::Support;
use std::ffi::{CStr, c_void};
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LoadLibraryExW,
};
use windows_sys::core::{GUID, HRESULT};

const IID_IDXGIFACTORY1: GUID = GUID::from_u128(0x770a_ae78_f26f_4dba_a829_253c_83d1_b387);
const IID_ID3D12DEVICE: GUID = GUID::from_u128(0x1898_19f1_1db6_4b57_be54_1821_339b_85f7);

const IUNKNOWN_RELEASE_SLOT: usize = 2;
const IDXGIFACTORY1_ENUM_ADAPTERS1_SLOT: usize = 12;
const IDXGIADAPTER1_GET_DESC1_SLOT: usize = 10;

const DXGI_ADAPTER_FLAG_SOFTWARE: u32 = 2;
const DXGI_ERROR_NOT_FOUND: HRESULT = 0x887A_0002u32 as HRESULT;
const DXGI_ERROR_UNSUPPORTED: HRESULT = 0x887A_0004u32 as HRESULT;
const E_NOINTERFACE: HRESULT = 0x8000_4002u32 as HRESULT;
const E_INVALIDARG: HRESULT = 0x8007_0057u32 as HRESULT;

const D3D_DRIVER_TYPE_UNKNOWN: i32 = 0;
const D3D11_SDK_VERSION: u32 = 7;

const D3D_FEATURE_LEVEL_12_2: i32 = 0xc200;
const D3D_FEATURE_LEVEL_12_1: i32 = 0xc100;
const D3D_FEATURE_LEVEL_12_0: i32 = 0xc000;
const D3D_FEATURE_LEVEL_11_1: i32 = 0xb100;
const D3D_FEATURE_LEVEL_11_0: i32 = 0xb000;

#[repr(C)]
struct DxgiAdapterDesc1 {
    description: [u16; 128],
    vendor_id: u32,
    device_id: u32,
    sub_sys_id: u32,
    revision: u32,
    dedicated_video_memory: usize,
    dedicated_system_memory: usize,
    shared_system_memory: usize,
    adapter_luid_low: u32,
    adapter_luid_high: i32,
    flags: u32,
}

const _: () = assert!(std::mem::offset_of!(DxgiAdapterDesc1, flags) == 272 + 3 * size_of::<usize>() + 8);

pub(super) fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

pub(super) struct Library(HMODULE);

impl Library {
    pub(super) fn open(name: &str, missing_reason: &str) -> Result<Self, Support> {
        let name_w = wide(name);
        // The default directories are the program's and the system's: a DLL in the folder the program
        // was started from is not taken.
        // SAFETY: NUL-terminated UTF-16 DLL name; null return means not available.
        let handle = unsafe { LoadLibraryExW(name_w.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_DEFAULT_DIRS) };
        if handle.is_null() {
            return Err(Support::Missing(missing_reason.to_owned()));
        }
        Ok(Self(handle))
    }

    pub(super) fn symbol<T>(&self, name: &CStr) -> Result<T, Support> {
        // SAFETY: `self.0` is an open module handle and `name` is NUL-terminated ASCII.
        let proc = unsafe { GetProcAddress(self.0, name.as_ptr().cast::<u8>()) };
        let Some(func) = proc else {
            return Err(Support::Failed(format!("DLL is missing {}", name.to_string_lossy())));
        };
        let ptr = func as *const c_void;
        // SAFETY: Non-null export returned for `name` matches `T`, which is a function pointer.
        Ok(unsafe { std::mem::transmute_copy::<*const c_void, T>(&ptr) })
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: Owned module handle loaded in `open`, freed once after all COM/WGL objects drop.
        unsafe { FreeLibrary(self.0) };
    }
}

/// Owned COM interface pointer released via `IUnknown::Release` on drop.
struct ComPtr(*mut c_void);

impl Drop for ComPtr {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is a valid COM object pointer whose vtable slot 2 is `IUnknown::Release`.
            unsafe {
                let vtable = *(self.0 as *const *const *const c_void);
                let release: unsafe extern "system" fn(*mut c_void) -> u32 =
                    std::mem::transmute(*vtable.add(IUNKNOWN_RELEASE_SLOT));
                release(self.0);
            }
        }
    }
}

/// First DXGI adapter and its description. Field order guarantees `adapter` drops before `factory`,
/// and both drop before `_dxgi` unloads.
struct DxgiFirst {
    adapter: ComPtr,
    _factory: ComPtr,
    _dxgi: Library,
    name: String,
    software: bool,
}

fn first_dxgi_adapter() -> Result<DxgiFirst, Support> {
    type PfnCreateDxgiFactory1 = unsafe extern "system" fn(*const GUID, *mut *mut c_void) -> HRESULT;
    type PfnEnumAdapters1 = unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HRESULT;
    type PfnGetDesc1 = unsafe extern "system" fn(*mut c_void, *mut DxgiAdapterDesc1) -> HRESULT;

    let dxgi = Library::open("dxgi.dll", "DXGI (dxgi.dll) is not available")?;
    let create_factory: PfnCreateDxgiFactory1 = dxgi.symbol(c"CreateDXGIFactory1")?;

    let mut raw_factory: *mut c_void = null_mut();
    // SAFETY: Valid `IID_IDXGIFactory1` and output pointer.
    let hr = unsafe { create_factory(&IID_IDXGIFACTORY1, &mut raw_factory) };
    if hr < 0 || raw_factory.is_null() {
        return Err(Support::Failed(format!("CreateDXGIFactory1 failed (0x{:08x})", hr as u32)));
    }
    let factory = ComPtr(raw_factory);

    let mut raw_adapter: *mut c_void = null_mut();
    // SAFETY: `factory.0` implements `IDXGIFactory1`; slot 12 is `EnumAdapters1`.
    let hr = unsafe {
        let vtable = *(factory.0 as *const *const *const c_void);
        let enum_adapters1: PfnEnumAdapters1 =
            std::mem::transmute(*vtable.add(IDXGIFACTORY1_ENUM_ADAPTERS1_SLOT));
        enum_adapters1(factory.0, 0, &mut raw_adapter)
    };
    if hr == DXGI_ERROR_NOT_FOUND {
        return Err(Support::Missing("no DXGI graphics adapter was found".to_owned()));
    }
    if hr < 0 || raw_adapter.is_null() {
        return Err(Support::Failed(format!("EnumAdapters1 failed (0x{:08x})", hr as u32)));
    }
    let adapter = ComPtr(raw_adapter);

    // SAFETY: All-zero initialization is valid for `DxgiAdapterDesc1`.
    let mut desc: DxgiAdapterDesc1 = unsafe { std::mem::zeroed() };
    // SAFETY: `adapter.0` implements `IDXGIAdapter1`; slot 10 is `GetDesc1`.
    let hr = unsafe {
        let vtable = *(adapter.0 as *const *const *const c_void);
        let get_desc1: PfnGetDesc1 = std::mem::transmute(*vtable.add(IDXGIADAPTER1_GET_DESC1_SLOT));
        get_desc1(adapter.0, &mut desc)
    };
    if hr < 0 {
        return Err(Support::Failed(format!("GetDesc1 failed (0x{:08x})", hr as u32)));
    }
    let len = desc.description.iter().position(|c| *c == 0).unwrap_or(desc.description.len());
    let name = String::from_utf16_lossy(&desc.description[..len]);
    let software = (desc.flags & DXGI_ADAPTER_FLAG_SOFTWARE) != 0;

    Ok(DxgiFirst { adapter, _factory: factory, _dxgi: dxgi, name, software })
}

fn feature_level_label(level: i32) -> Option<&'static str> {
    match level {
        D3D_FEATURE_LEVEL_12_2 => Some("12_2"),
        D3D_FEATURE_LEVEL_12_1 => Some("12_1"),
        D3D_FEATURE_LEVEL_12_0 => Some("12_0"),
        D3D_FEATURE_LEVEL_11_1 => Some("11_1"),
        D3D_FEATURE_LEVEL_11_0 => Some("11_0"),
        _ => None,
    }
}

pub(super) fn probe_d3d12() -> Support {
    type PfnD3d12CreateDevice =
        unsafe extern "system" fn(*mut c_void, i32, *const GUID, *mut *mut c_void) -> HRESULT;

    let d3d12 = match Library::open("d3d12.dll", "Direct3D 12 (d3d12.dll) is not available") {
        Ok(lib) => lib,
        Err(support) => return support,
    };
    let create_device: PfnD3d12CreateDevice = match d3d12.symbol(c"D3D12CreateDevice") {
        Ok(func) => func,
        Err(support) => return support,
    };
    let dxgi = match first_dxgi_adapter() {
        Ok(dxgi) => dxgi,
        Err(support) => return support,
    };

    const LEVELS: [(i32, &str); 5] = [
        (D3D_FEATURE_LEVEL_12_2, "12_2"),
        (D3D_FEATURE_LEVEL_12_1, "12_1"),
        (D3D_FEATURE_LEVEL_12_0, "12_0"),
        (D3D_FEATURE_LEVEL_11_1, "11_1"),
        (D3D_FEATURE_LEVEL_11_0, "11_0"),
    ];

    let mut last_hr: HRESULT = DXGI_ERROR_UNSUPPORTED;
    for (level, label) in LEVELS {
        let mut raw_device: *mut c_void = null_mut();
        // SAFETY: Valid DXGI adapter pointer, `D3D_FEATURE_LEVEL`, `IID_ID3D12Device` and output slot.
        let hr = unsafe { create_device(dxgi.adapter.0, level, &IID_ID3D12DEVICE, &mut raw_device) };
        if hr >= 0 && !raw_device.is_null() {
            let device = ComPtr(raw_device);
            let answer = classify(label.to_owned(), dxgi.name.clone(), dxgi.software);
            drop(device);
            drop(dxgi);
            drop(d3d12);
            return answer;
        }
        last_hr = hr;
    }

    if last_hr == DXGI_ERROR_UNSUPPORTED || last_hr == E_NOINTERFACE {
        Support::Missing("the graphics adapter does not support Direct3D 12".to_owned())
    } else {
        Support::Failed(format!("D3D12CreateDevice failed (0x{:08x})", last_hr as u32))
    }
}

pub(super) fn probe_d3d11() -> Support {
    type PfnD3d11CreateDevice = unsafe extern "system" fn(
        *mut c_void,
        i32,
        HMODULE,
        u32,
        *const i32,
        u32,
        u32,
        *mut *mut c_void,
        *mut i32,
        *mut *mut c_void,
    ) -> HRESULT;

    let d3d11 = match Library::open("d3d11.dll", "Direct3D 11 (d3d11.dll) is not available") {
        Ok(lib) => lib,
        Err(support) => return support,
    };
    let create_device: PfnD3d11CreateDevice = match d3d11.symbol(c"D3D11CreateDevice") {
        Ok(func) => func,
        Err(support) => return support,
    };
    let dxgi = match first_dxgi_adapter() {
        Ok(dxgi) => dxgi,
        Err(support) => return support,
    };

    const LEVELS: [i32; 2] = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];

    let try_levels = |levels: &[i32]| -> (HRESULT, *mut c_void, i32, *mut c_void) {
        let mut raw_device: *mut c_void = null_mut();
        let mut actual_level = 0i32;
        let mut raw_context: *mut c_void = null_mut();
        // SAFETY: Valid DXGI adapter pointer (`D3D_DRIVER_TYPE_UNKNOWN` is required with a non-null
        // adapter), valid feature level array and output pointers.
        let hr = unsafe {
            create_device(
                dxgi.adapter.0,
                D3D_DRIVER_TYPE_UNKNOWN,
                null_mut(),
                0,
                levels.as_ptr(),
                levels.len() as u32,
                D3D11_SDK_VERSION,
                &mut raw_device,
                &mut actual_level,
                &mut raw_context,
            )
        };
        (hr, raw_device, actual_level, raw_context)
    };

    let (mut hr, mut raw_device, mut actual_level, mut raw_context) = try_levels(&LEVELS);
    if hr == E_INVALIDARG {
        // Older drivers/runtimes reject 11_1 in the requested list with E_INVALIDARG; retry 11_0 alone.
        (hr, raw_device, actual_level, raw_context) = try_levels(&LEVELS[1..]);
    }

    if hr >= 0 && !raw_device.is_null() {
        let device = ComPtr(raw_device);
        let context = ComPtr(raw_context);
        let answer = match feature_level_label(actual_level) {
            Some(label) => classify(label.to_owned(), dxgi.name.clone(), dxgi.software),
            None => Support::Failed(format!(
                "D3D11CreateDevice returned unknown feature level 0x{actual_level:x}"
            )),
        };
        drop(context);
        drop(device);
        drop(dxgi);
        drop(d3d11);
        return answer;
    }

    if hr == DXGI_ERROR_UNSUPPORTED {
        Support::Missing("the graphics adapter does not support Direct3D 11".to_owned())
    } else {
        Support::Failed(format!("D3D11CreateDevice failed (0x{:08x})", hr as u32))
    }
}
