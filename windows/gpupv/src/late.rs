//! Direct3D, loaded only when it's needed. A program that is linked to it loads Windows' user interface with it, and
//! can't give up win32k calls any more, as the VMM does. That also goes for one that never uses it.

use std::ffi::c_void;
use std::io;
use std::mem::transmute;
use std::ptr::null_mut;

use windows::Win32::Graphics::Direct3D::{D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Dxgi::IDXGIAdapter1;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows::core::{GUID, HRESULT, Interface, PCSTR, PCWSTR, s, w};

/// A function of one of Windows' own libraries, which stays loaded.
///
/// # Safety
/// Both names have to end in a zero, as literals do.
pub unsafe fn function(library: PCWSTR, name: PCSTR) -> io::Result<unsafe extern "system" fn() -> isize> {
    // SAFETY: as the caller says.
    unsafe {
        let library = LoadLibraryExW(library, None, LOAD_LIBRARY_SEARCH_SYSTEM32)?;
        GetProcAddress(library, name).ok_or_else(io::Error::last_os_error)
    }
}

/// What lists the cards.
pub fn factory<T: Interface>() -> io::Result<T> {
    type Create = unsafe extern "system" fn(*const GUID, *mut *mut c_void) -> HRESULT;
    let mut factory = null_mut();
    // SAFETY: the function is of this type in Windows' SDK, and gives an object of the interface asked for.
    unsafe {
        let create: Create = transmute(function(w!("dxgi.dll"), s!("CreateDXGIFactory1"))?);
        create(&T::IID, &mut factory).ok()?;
        Ok(T::from_raw(factory))
    }
}

/// A device of Direct3D 12 on the card.
pub fn device<T: Interface>(card: &IDXGIAdapter1) -> io::Result<T> {
    type Create =
        unsafe extern "system" fn(*mut c_void, D3D_FEATURE_LEVEL, *const GUID, *mut *mut c_void) -> HRESULT;
    let mut device = null_mut();
    // SAFETY: as above, and the card is there for as long as this takes.
    unsafe {
        let create: Create = transmute(function(w!("d3d12.dll"), s!("D3D12CreateDevice"))?);
        create(card.as_raw(), D3D_FEATURE_LEVEL_11_0, &T::IID, &mut device).ok()?;
        Ok(T::from_raw(device))
    }
}
